//! Herramientas MCP de Intruder, Collections, Session, autorización y hallazgos.

use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{Server, ToolResult, count, schema};
use crate::rawhttp;
use crate::runners::grep::{self, GrepConfig};
use crate::runners::intruder::{
    self as runner, Attack, AttackType, IntruderResult, PayloadConfig, PoolConfig,
};

/// Un agente no debe lanzar por su cuenta ataques enormes.
const MAX_REQUESTS: usize = 2000;
const MAX_SECONDS: u64 = 600;
/// Texto de cada body al devolver un hallazgo.
const MAX_BODY: usize = 2000;

pub(super) fn list() -> Vec<Value> {
    let tool = |name: &str, description: &str, input: Value| {
        json!({"name": name, "description": description, "inputSchema": input})
    };
    let none = || schema(json!({}), &[]);
    let strings = || json!({"type": "array", "items": {"type": "string"}});
    let id = || json!({"type": "integer"});
    let text = || json!({"type": "string"});
    let severity = json!({"type": "string",
                          "enum": ["critical", "high", "medium", "low", "info"]});
    let finding = json!({
        "title": text(), "severity": severity,
        "status": {"type": "string",
                   "enum": ["open", "confirmed", "fixed", "accepted", "false_positive"]},
        "target": text(), "cvss": text(), "cwe": text(), "description": text(),
        "steps": text(), "impact": text(), "remediation": text(),
    });
    let mut new_finding = finding.clone();
    new_finding["request_ids"] = json!({"type": "array", "items": id()});
    let mut edit_finding = finding;
    edit_finding["finding_id"] = id();
    vec![
        tool(
            "send_raw_request",
            "Send bytes exactly as written over HTTP/1.1 (request smuggling, malformed \
             headers, wrong Content-Length). `raw` is the full message and must contain \
             its own \\r\\n line ends; nothing is added or fixed. `url` only gives scheme, \
             host and port. `trailing` in the result holds data received after the first \
             response.",
            schema(json!({"url": text(), "raw": text()}), &["url", "raw"]),
        ),
        tool(
            "run_intruder",
            "Run a payload attack. Mark positions as §name§ in url, headers or body. \
             `payloads` has one list of strings per position, in order. attack_type: \
             targeted (one position at a time), broadcast (same payload everywhere), \
             parallel (lists in step), matrix (every combination). Sends real traffic: at \
             most 2000 requests. Returns status counts, anomalous rows and the first \
             results; `matches` and `extracts` are regexes evaluated on each response. \
             The attack is saved in the app.",
            schema(
                json!({
                    "method": {"type": "string", "default": "GET"}, "url": text(),
                    "headers": {"type": "object"}, "body": text(),
                    "payloads": {"type": "array", "items": strings()},
                    "attack_type": {"type": "string", "default": "targeted",
                        "enum": ["targeted", "broadcast", "parallel", "matrix"]},
                    "matches": strings(), "extracts": strings(),
                    "concurrency": {"type": "integer", "default": 5},
                    "delay_ms": {"type": "integer", "default": 0},
                    "follow_redirects": {"type": "boolean", "default": false},
                    "max_seconds": {"type": "integer", "default": 50},
                    "limit": {"type": "integer", "default": 50}}),
                &["url", "payloads"],
            ),
        ),
        tool("list_collections", "List request collections.", none()),
        tool(
            "get_collection",
            "List the requests of a collection, with their ids.",
            schema(json!({"collection_id": id()}), &["collection_id"]),
        ),
        tool(
            "run_collection_item",
            "Send one request of a collection. {{name}} placeholders take their value \
             from `variables`, then from the session variables.",
            schema(
                json!({"collection_id": id(), "item_id": id(),
                       "variables": {"type": "object"}}),
                &["collection_id", "item_id"],
            ),
        ),
        tool(
            "import_api",
            "Create a collection from an API description: `content` with OpenAPI, \
             Swagger, Postman or GraphQL introspection text, or `graphql_url` to query \
             the schema of a live endpoint. Returns the variables that still need a value.",
            schema(
                json!({"content": text(), "graphql_url": text(), "base_url": text(),
                       "name": text(), "headers": {"type": "object"}}),
                &[],
            ),
        ),
        tool(
            "get_session_variables",
            "Session variables usable as {{name}} in every tool. Values may be live \
             credentials.",
            none(),
        ),
        tool(
            "set_session_variables",
            "Set session variables ({name: value}); null deletes one.",
            schema(json!({"variables": {"type": "object"}}), &["variables"]),
        ),
        tool(
            "list_identities",
            "Users configured for authorization testing (names only).",
            none(),
        ),
        tool(
            "test_authorization",
            "Replay a captured request as every configured identity and without a \
             session, and compare the answers. Verdicts: bypass (same content: likely \
             IDOR or missing access control), review, blocked. Methods that change data \
             are skipped unless allow_unsafe is true; ask the user first.",
            schema(
                json!({"request_id": id(),
                       "allow_unsafe": {"type": "boolean", "default": false}}),
                &["request_id"],
            ),
        ),
        tool("list_findings", "List findings, most severe first.", none()),
        tool(
            "get_finding",
            "Full finding with its evidence (long bodies are cut).",
            schema(json!({"finding_id": id()}), &["finding_id"]),
        ),
        tool(
            "create_finding",
            "Record a finding. `request_ids` are history requests copied as evidence: \
             the steps of the attack, in order. Text fields accept Markdown.",
            schema(new_finding, &["title", "severity"]),
        ),
        tool(
            "update_finding",
            "Change fields of a finding; the ones not given stay the same.",
            schema(edit_finding, &["finding_id"]),
        ),
        tool(
            "add_finding_evidence",
            "Copy a history request into a finding as its last step, with a note on what \
             it proves.",
            schema(
                json!({"finding_id": id(), "request_id": id(), "note": text()}),
                &["finding_id", "request_id"],
            ),
        ),
        tool(
            "order_finding_evidence",
            "Reorder the evidence steps of a finding. `evidence_ids` lists all of them \
             (the `id` of each evidence in get_finding), in the new order.",
            schema(
                json!({"finding_id": id(),
                       "evidence_ids": {"type": "array", "items": id()}}),
                &["finding_id", "evidence_ids"],
            ),
        ),
        tool(
            "export_findings",
            "Findings as Markdown or JSON, with known credential fields redacted.",
            schema(
                json!({"format": {"type": "string", "enum": ["md", "json"],
                                  "default": "md"}}),
                &[],
            ),
        ),
    ]
}

type Args = Map<String, Value>;

fn number(args: &Args, key: &str) -> Result<i64, String> {
    args.get(key).and_then(Value::as_i64).ok_or(format!("missing argument: {key}"))
}

fn text<'a>(args: &'a Args, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn needed<'a>(args: &'a Args, key: &str) -> Result<&'a str, String> {
    match text(args, key) {
        "" => Err(format!("missing argument: {key}")),
        v => Ok(v),
    }
}

/// Objeto opcional: otro tipo es un error del agente, no un valor vacío.
fn object(args: &Args, key: &str) -> Result<Value, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(json!({})),
        Some(v) if v.is_object() => Ok(v.clone()),
        Some(_) => Err(format!("{key} must be an object")),
    }
}

fn strings(v: Option<&Value>, key: &str) -> Result<Vec<String>, String> {
    let error = || format!("{key} must be a list of strings");
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let list = v.as_array().ok_or_else(error)?;
    list.iter()
        .map(|item| match item {
            Value::String(s) => Ok(s.clone()),
            Value::Number(n) => Ok(n.to_string()),
            _ => Err(error()),
        })
        .collect()
}

/// Ataque pedido por el agente, con sus límites comprobados.
fn attack(args: &Args) -> Result<Attack, String> {
    let kind = match text(args, "attack_type") {
        "" | "targeted" => AttackType::Targeted,
        "broadcast" => AttackType::Broadcast,
        "parallel" => AttackType::Parallel,
        "matrix" => AttackType::Matrix,
        other => return Err(format!("unknown attack_type: {other}")),
    };
    let int = |key: &str, default: i64, max: i64| {
        args.get(key).and_then(Value::as_i64).unwrap_or(default).clamp(0, max)
    };
    let lists = args.get("payloads").and_then(Value::as_array);
    let lists = lists.ok_or("payloads must be a list of lists")?;
    let mut payloads = Vec::new();
    for list in lists {
        let items = strings(Some(list), "payloads")?;
        if items.iter().any(|p| p.is_empty() || p.contains(['\n', '\r'])) {
            return Err("payloads cannot be empty or contain line breaks".into());
        }
        payloads.push(PayloadConfig { items: items.join("\n"), ..Default::default() });
    }
    let (url, body) = (needed(args, "url")?, text(args, "body"));
    let headers = rawhttp::headers_to_lines(&object(args, "headers")?);
    let positions = runner::parse_positions(url, &headers, body).len();
    if positions == 0 {
        return Err("no §position§ marked in url, headers or body".into());
    }
    let lists = if kind == AttackType::Broadcast { 1 } else { positions };
    if payloads.len() != lists {
        return Err(format!("{lists} payload lists needed, {} given", payloads.len()));
    }
    if kind == AttackType::Broadcast {
        payloads.resize(positions, payloads[0].clone());
    }
    let counts: Vec<usize> = payloads.iter().map(PayloadConfig::count).collect();
    match runner::compute_total(kind, &counts) {
        0 => return Err("no payloads".into()),
        n if n > MAX_REQUESTS => {
            return Err(format!("{n} requests; the limit is {MAX_REQUESTS}"));
        }
        _ => {}
    }
    let method = Some(text(args, "method")).filter(|m| !m.is_empty()).unwrap_or("GET");
    let follow = args.get("follow_redirects").and_then(Value::as_bool);
    Ok(Attack {
        kind,
        method: method.into(),
        url: url.into(),
        headers,
        body: body.into(),
        payloads,
        pool: PoolConfig {
            concurrency: int("concurrency", 5, 20) as usize,
            delay_ms: int("delay_ms", 0, 60_000) as u64,
            follow_redirects: follow.unwrap_or(false),
            ..Default::default()
        },
        grep: GrepConfig {
            matches: strings(args.get("matches"), "matches")?.join("\n"),
            extracts: strings(args.get("extracts"), "extracts")?.join("\n"),
        },
    })
}

/// Acorta los bodies de la evidencia.
fn trim_bodies(finding: &mut Value) {
    for e in finding["evidence"].as_array_mut().into_iter().flatten() {
        for key in ["body", "response_body"] {
            let Some(body) = e[key].as_str() else { continue };
            let total = body.chars().count();
            if total > MAX_BODY {
                let head: String = body.chars().take(MAX_BODY).collect();
                e[key] = json!(format!("{head}\n[… {} more characters]", total - MAX_BODY));
            }
        }
    }
}

impl Server {
    async fn put(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.api.put::<Value>(path, body).await.map_err(|e| e.to_string())
    }

    pub(super) async fn dispatch_more(&self, name: &str, args: &Args) -> ToolResult {
        match name {
            "send_raw_request" => {
                let (url, raw) = (needed(args, "url")?, needed(args, "raw")?);
                let body = json!({"url": url, "raw": raw, "source": "mcp"});
                let res = self.post("/api/repeater/send-raw", &body).await?;
                Ok((res, format!("raw {url}")))
            }
            "run_intruder" => self.intruder(args).await,
            "list_collections" => {
                let list = self.get("/api/collections").await?;
                let n = count(&list);
                Ok((json!({"count": n, "collections": list}), format!("{n} collections")))
            }
            "get_collection" => {
                let id = number(args, "collection_id")?;
                let items = self.get(&format!("/api/collections/{id}/items")).await?;
                let n = count(&items);
                Ok((json!({"count": n, "items": items}), format!("id={id} -> {n}")))
            }
            "run_collection_item" => {
                let cid = number(args, "collection_id")?;
                let iid = number(args, "item_id")?;
                let path = format!("/api/collections/{cid}/items/{iid}/execute");
                let body = json!({"variables": object(args, "variables")?});
                Ok((self.post(&path, &body).await?, format!("{cid}/{iid}")))
            }
            "import_api" => {
                let headers = object(args, "headers")?;
                let (url, content) = (text(args, "graphql_url"), text(args, "content"));
                let res = if !url.is_empty() {
                    let body = json!({"url": url, "headers": headers,
                                      "name": text(args, "name")});
                    self.post("/api/collections/import-graphql", &body).await?
                } else if !content.is_empty() {
                    let body = json!({"content": content, "name": text(args, "name"),
                                      "base_url": text(args, "base_url")});
                    self.post("/api/collections/import", &body).await?
                } else {
                    return Err("content or graphql_url is required".into());
                };
                let summary = format!("{} -> {} items", res["format"], res["items"]);
                Ok((res, summary))
            }
            "get_session_variables" => {
                Ok((self.get("/api/session/variables").await?, String::new()))
            }
            "set_session_variables" => {
                let vars = object(args, "variables")?;
                let names: Vec<_> =
                    vars.as_object().into_iter().flatten().map(|(k, _)| k.as_str()).collect();
                let summary = names.join(", ");
                self.put("/api/session/variables", &vars).await?;
                Ok((json!({"set": names}), summary))
            }
            "list_identities" => {
                let list = self.get("/api/authz/identities").await?;
                let rows: Vec<_> = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|i| json!({"id": i["id"], "name": i["name"]}))
                    .collect();
                Ok((json!({"identities": rows}), format!("{} identities", rows.len())))
            }
            "test_authorization" => {
                let id = number(args, "request_id")?;
                let unsafe_ok = args.get("allow_unsafe").and_then(Value::as_bool);
                let body = json!({"request_id": id,
                                  "allow_unsafe": unsafe_ok.unwrap_or(false)});
                let res = self.post("/api/authz/test", &body).await?;
                let verdicts: Vec<_> = res["results"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r["verdict"].as_str())
                    .collect();
                let summary = format!("id={id} -> {}", verdicts.join(", "));
                Ok((res, summary))
            }
            "list_findings" => {
                let list = self.get("/api/findings").await?;
                let n = count(&list);
                Ok((json!({"count": n, "findings": list}), format!("{n} findings")))
            }
            "get_finding" => {
                let id = number(args, "finding_id")?;
                let mut res = self.get(&format!("/api/findings/{id}")).await?;
                trim_bodies(&mut res);
                Ok((res, format!("id={id}")))
            }
            "create_finding" => {
                let title = needed(args, "title")?.to_string();
                needed(args, "severity")?;
                let ids = args.get("request_ids").and_then(Value::as_array);
                let evidence: Vec<_> = ids
                    .into_iter()
                    .flatten()
                    .map(|id| json!({ "request_id": id }))
                    .collect();
                let mut body = args.clone();
                body.remove("request_ids");
                body.insert("evidence".into(), evidence.into());
                let res = self.post("/api/findings", &Value::Object(body)).await?;
                Ok((res, title))
            }
            "update_finding" => {
                let id = number(args, "finding_id")?;
                let mut body = args.clone();
                body.remove("finding_id");
                let path = format!("/api/findings/{id}");
                Ok((self.put(&path, &Value::Object(body)).await?, format!("id={id}")))
            }
            "add_finding_evidence" => {
                let id = number(args, "finding_id")?;
                let rid = number(args, "request_id")?;
                let body = json!({"request_id": rid, "note": text(args, "note")});
                let path = format!("/api/findings/{id}/evidence");
                Ok((self.post(&path, &body).await?, format!("{rid} -> finding {id}")))
            }
            "order_finding_evidence" => {
                let id = number(args, "finding_id")?;
                let path = format!("/api/findings/{id}/evidence/order");
                let body = json!({ "ids": args.get("evidence_ids") });
                Ok((self.put(&path, &body).await?, format!("id={id}")))
            }
            "export_findings" => {
                let format = if text(args, "format") == "json" { "json" } else { "md" };
                // Sin opción de incluir credenciales: el agente no las necesita aquí.
                let path = format!("/api/findings/export?format={format}&redact=true");
                let out = self.api.get_text(&path).await.map_err(|e| e.to_string())?;
                Ok((json!({"format": format, "content": out}), format.into()))
            }
            _ => Err(format!("unknown tool: {name}")),
        }
    }

    async fn intruder(&self, args: &Args) -> ToolResult {
        let attack = attack(args)?;
        let seconds = args.get("max_seconds").and_then(Value::as_u64).unwrap_or(50);
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50);
        let (cancel, stop) = watch::channel(false);
        let (tx, rx) = mpsc::channel();
        let run = runner::run_attack(self.api.clone(), attack.clone(), stop, tx);
        tokio::pin!(run);
        let time = Duration::from_secs(seconds.clamp(1, MAX_SECONDS));
        let finished = tokio::time::timeout(time, &mut run).await.is_ok();
        if !finished {
            // Los que están en curso terminan: sus resultados también cuentan.
            let _ = cancel.send(true);
            run.await;
        }
        let mut done: Vec<_> = rx.try_iter().collect();
        done.sort_by_key(|(r, _)| r.num);
        let (rows, analysis): (Vec<_>, Vec<_>) =
            done.into_iter().map(|(r, a)| (Arc::new(r), a)).unzip();
        let matches = grep::patterns(&attack.grep.matches);
        let extracts = grep::patterns(&attack.grep.extracts);
        let odd = grep::anomalies(&rows, &analysis, &matches);

        let row = |i: usize| {
            let (r, a): (&IntruderResult, _) = (&rows[i], &analysis[i]);
            let mut out = json!({
                "num": r.num, "payload": r.payload, "status": r.status,
                "length": r.length, "time_ms": r.time,
                "request_id": r.response.request_id,
            });
            if !r.error.is_empty() {
                out["error"] = json!(r.error);
            }
            if let Some(reason) = &odd[i] {
                out["anomaly"] = json!(reason);
            }
            let hits: Vec<_> =
                matches.iter().zip(&a.matches).filter(|(_, m)| **m).map(|(p, _)| p).collect();
            if !hits.is_empty() {
                out["matched"] = json!(hits);
            }
            if !extracts.is_empty() {
                let found: Map<_, _> = extracts
                    .iter()
                    .zip(&a.extracts)
                    .map(|(p, v)| (p.to_string(), json!(v)))
                    .collect();
                out["extracted"] = found.into();
            }
            out
        };
        let mut statuses: BTreeMap<String, usize> = BTreeMap::new();
        for r in &rows {
            *statuses.entry(r.status.to_string()).or_default() += 1;
        }
        let limit = usize::try_from(limit).unwrap_or(50).min(MAX_REQUESTS);
        let anomalous: Vec<_> =
            (0..rows.len()).filter(|&i| odd[i].is_some()).take(limit).map(row).collect();
        let first: Vec<_> = (0..rows.len().min(limit)).map(row).collect();
        let summary = format!("{} {} -> {} requests", attack.method, attack.url, rows.len());
        let saved = self.save_attack(&attack, &rows).await;
        Ok((
            json!({
                "requests": rows.len(), "finished": finished, "status_counts": statuses,
                "anomalies": anomalous, "results": first,
                "attack_id": saved.ok(),
            }),
            summary,
        ))
    }

    /// Guarda el ataque como lo hace la app, para verlo en Intruder.
    async fn save_attack(
        &self,
        attack: &Attack,
        rows: &[Arc<IntruderResult>],
    ) -> Result<Value, String> {
        let payloads: Map<_, _> = attack
            .payloads
            .iter()
            .enumerate()
            .map(|(i, p)| (i.to_string(), serde_json::to_value(p).unwrap_or_default()))
            .collect();
        let target: String = attack.url.chars().take(46).collect();
        let results: Vec<_> =
            rows.iter().filter_map(|r| serde_json::to_value(&**r).ok()).collect();
        let body = json!({
            "name": format!("MCP · {} {target}", attack.method),
            "config": {
                "method": attack.method, "url": attack.url, "headers": attack.headers,
                "body": attack.body, "attackType": attack.kind.id(), "payloads": payloads,
                "concurrency": attack.pool.concurrency, "delay": attack.pool.delay_ms,
                "followRedirects": attack.pool.follow_redirects,
                "record": attack.pool.record, "grep": attack.grep,
            },
            "results": results, "total": results.len(),
        });
        let res = self.post("/api/intruder/attacks", &body).await?;
        Ok(res["id"].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(v: Value) -> Result<Attack, String> {
        attack(v.as_object().unwrap())
    }

    #[test]
    fn attack_arguments_are_checked() {
        let ok = build(json!({
            "url": "http://h/§a§", "headers": {"X": "§b§"}, "attack_type": "matrix",
            "payloads": [["1", 2], ["x"]], "concurrency": 999, "matches": ["err"],
        }))
        .unwrap();
        assert_eq!((ok.payloads[0].items.as_str(), ok.pool.concurrency), ("1\n2", 20));
        assert_eq!((ok.method.as_str(), ok.grep.matches.as_str()), ("GET", "err"));
        assert!(!ok.pool.follow_redirects);

        let big: Vec<_> = (0..60).map(|i| i.to_string()).collect();
        for (bad, reason) in [
            (json!({"url": "http://h/", "payloads": [["1"]]}), "position"),
            (json!({"url": "http://h/§a§"}), "list of lists"),
            (json!({"url": "http://h/§a§", "payloads": []}), "1 payload lists"),
            (json!({"url": "http://h/§a§", "payloads": [[]]}), "no payloads"),
            (json!({"url": "http://h/§a§", "payloads": [["a\nb"]]}), "line breaks"),
            (json!({"url": "http://h/§a§", "payloads": [[{}]]}), "strings"),
            (json!({"url": "http://h/§a§", "payloads": [["1"]], "headers": "X: 1"}),
             "object"),
            (json!({"url": "http://h/§a§§b§", "payloads": [big, big],
                    "attack_type": "matrix"}), "limit"),
        ] {
            let error = build(bad).err().unwrap();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn broadcast_needs_a_single_list() {
        let a = build(json!({"url": "http://h/§a§/§b§", "attack_type": "broadcast",
                             "payloads": [["1", "2"]]}))
        .unwrap();
        assert_eq!(a.payloads.len(), 2);
    }

    #[test]
    fn long_evidence_is_cut() {
        let mut f = json!({"evidence": [{"body": "é".repeat(2100), "response_body": null}]});
        trim_bodies(&mut f);
        assert!(f["evidence"][0]["body"].as_str().unwrap().ends_with("[… 100 more characters]"));
        assert!(f["evidence"][0]["response_body"].is_null());
    }
}
