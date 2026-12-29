//! Servidor MCP por stdio (`blackwire-desktop --mcp`), port de `mcp_server/`.
//!
//! JSON-RPC 2.0, un mensaje por línea. Expone las 10 herramientas originales y las
//! de Intruder, Collections, autorización y hallazgos (`mcp/tools.rs`) sobre el
//! REST del backend. **Puerta de seguridad**: salvo `blackwire_status`, cada
//! llamada consulta `/api/mcp/status` y se rechaza si la puerta está cerrada
//! (el tráfico interceptado puede contener credenciales vivas).
//!
//! stdout es el transporte: aquí nunca se imprime nada más en él.

use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::api::ApiClient;
use crate::runtime::{Runtime, mcp_lock_path};

mod tools;

const PROTOCOLS: [&str; 4] = ["2025-06-18", "2025-03-26", "2024-11-05", "2025-11-25"];
const INSTRUCTIONS: &str = "Tools to drive Blackwire, a Burp-Suite-like HTTP/HTTPS \
intercepting proxy. Use list_recent_requests / search_requests to find traffic, \
get_request to inspect one, and send_request to replay/modify a request \
(Repeater). run_intruder fuzzes marked positions, test_authorization replays a request \
as other users, and create_finding records a confirmed issue with its evidence. Intercepted traffic may contain live secrets — handle with care. If \
a tool reports the MCP gate is disabled, ask the user to enable it in the Blackwire \
app (status bar → MCP → Enable).";
const GATE_CLOSED: &str = "Blackwire MCP is disabled. Enable it in the Blackwire app \
(status bar → MCP → Enable) and try again.";

fn schema(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required})
}

fn tools() -> Vec<Value> {
    let tool = |name: &str, description: &str, input: Value| {
        json!({"name": name, "description": description, "inputSchema": input})
    };
    let none = || schema(json!({}), &[]);
    vec![
        tool(
            "blackwire_status",
            "Report Blackwire health: MCP gate state, proxy status and active \
             project. Always available (does not require the gate). Call this first \
             to check whether the MCP gate is enabled before using the other tools.",
            none(),
        ),
        tool(
            "list_recent_requests",
            "List the most recent requests captured by the proxy (lightweight rows: \
             method, url, status, timing). Use get_request to fetch full \
             headers/body of one.",
            schema(json!({"limit": {"type": "integer", "default": 100}}), &[]),
        ),
        tool(
            "search_requests",
            "Search proxy history. Plain text or a regex is searched in URL, headers \
             and body; 'status:4xx method:post host:api' and full HTTPQL \
             ('req.method.eq:POST') filter by field, combined with AND/OR/NOT. Mirrors \
             the filter bar in the app. An empty or invalid query returns an \
             error — use list_recent_requests for an unfiltered recent view.",
            schema(
                json!({"query": {"type": "string"},
                       "page_size": {"type": "integer", "default": 200}}),
                &["query"],
            ),
        ),
        tool(
            "get_request",
            "Fetch the full detail of one request: headers, body and response. Set \
             include_response_body=false to omit a large response body. The returned \
             data may contain live credentials, cookies or tokens — handle with care.",
            schema(
                json!({"request_id": {"type": "integer"},
                       "include_response_body": {"type": "boolean", "default": true}}),
                &["request_id"],
            ),
        ),
        tool(
            "send_request",
            "Send an HTTP request (Repeater). This is a powerful write action: it \
             issues a real network request, recorded in the history with source \
             'mcp'. {{name}} placeholders use the session variables. Returns \
             {status_code, headers, body, elapsed, size, ...} or {error}.",
            schema(
                json!({"method": {"type": "string"}, "url": {"type": "string"},
                       "headers": {"type": "object"},
                       "body": {"type": "string", "default": ""},
                       "follow_redirects": {"type": "boolean", "default": false}}),
                &["method", "url"],
            ),
        ),
        tool("get_scope", "List the current scope rules (include/exclude).", none()),
        tool(
            "add_scope_rule",
            "Add a scope rule. rule_type is 'include' or 'exclude'.",
            schema(
                json!({"pattern": {"type": "string"},
                       "rule_type": {"type": "string", "enum": ["include", "exclude"],
                                     "default": "include"}}),
                &["pattern"],
            ),
        ),
        tool(
            "decode",
            "Run a chain of decode/encode/hash operations (Decoder/Cipher). \
             `operations` is a list of {\"name\": <op>, \"args\": {...}} applied in \
             order, e.g. [{\"name\": \"from_base64\", \"args\": {}}].",
            schema(
                json!({"input_text": {"type": "string"},
                       "operations": {"type": "array", "items": {"type": "object"}}}),
                &["input_text", "operations"],
            ),
        ),
        tool(
            "list_projects",
            "List Blackwire projects (each is an isolated capture database).",
            none(),
        ),
        tool("current_project", "Return the active Blackwire project.", none()),
    ]
    .into_iter()
    .chain(tools::list())
    .collect()
}

fn count(v: &Value) -> usize {
    v.as_array().map_or(0, Vec::len)
}

/// Resultado de una herramienta + resumen para el registro de actividad.
type ToolResult = Result<(Value, String), String>;

struct Server {
    api: ApiClient,
}

impl Server {
    async fn get(&self, path: &str) -> Result<Value, String> {
        self.api.get::<Value>(path).await.map_err(|e| e.to_string())
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.api.post::<Value>(path, body).await.map_err(|e| e.to_string())
    }

    /// Mejor esfuerzo: un fallo al registrar nunca rompe la herramienta.
    async fn log(&self, tool: &str, ok: bool, summary: &str) {
        let body = json!({"tool": tool, "ok": ok, "summary": summary});
        let _ = self.post("/api/mcp/activity", &body).await;
    }

    async fn status(&self) -> Value {
        let mut out = json!({"base_url": self.api.base()});
        match self.get("/api/mcp/status").await {
            Ok(v) => out["mcp"] = v,
            Err(e) => {
                out["error"] = json!(format!("Cannot reach Blackwire backend: {e}"));
                return out;
            }
        }
        for (key, path) in
            [("proxy", "/api/proxy/status"), ("project", "/api/projects/current")]
        {
            out[key] = self.get(path).await.unwrap_or_else(|e| json!({"error": e}));
        }
        out
    }

    async fn call(&self, name: &str, args: &Map<String, Value>) -> Value {
        if name == "blackwire_status" {
            return self.status().await;
        }
        match self.get("/api/mcp/status").await {
            Err(e) => {
                return json!({"error": format!("Cannot reach Blackwire backend: {e}")});
            }
            Ok(s) if s["enabled"] != true => return json!({"error": GATE_CLOSED}),
            Ok(_) => {}
        }
        match self.dispatch(name, args).await {
            Ok((value, summary)) => {
                self.log(name, true, &summary).await;
                value
            }
            Err(e) => {
                self.log(name, false, &e).await;
                json!({"error": e})
            }
        }
    }

    async fn dispatch(&self, name: &str, args: &Map<String, Value>) -> ToolResult {
        let text = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default();
        let int = |k: &str, d: i64| args.get(k).and_then(Value::as_i64).unwrap_or(d);
        let flag = |k: &str, d: bool| args.get(k).and_then(Value::as_bool).unwrap_or(d);
        let need = |k: &str| match text(k) {
            "" => Err(format!("missing argument: {k}")),
            v => Ok(v.to_string()),
        };
        match name {
            "list_recent_requests" => {
                let limit = int("limit", 100);
                let rows = self.get(&format!("/api/requests?limit={limit}")).await?;
                let n = count(&rows);
                let summary = format!("limit={limit} -> {n}");
                Ok((json!({"count": n, "requests": rows}), summary))
            }
            "search_requests" => {
                let query = need("query")?;
                let ast = crate::httpql::parse(&query)
                    .map_err(|e| format!("Invalid HTTPQL: {e}"))?
                    .ok_or("query is empty; use list_recent_requests instead")?;
                let body = json!({"page": 1, "page_size": int("page_size", 200),
                                  "query": query, "ast": ast,
                                  "saved_only": false, "in_scope_only": false});
                let res = self.post("/api/requests/search", &body).await?;
                let rows = &res["requests"];
                let n = count(rows);
                let total = res["total"].as_i64().unwrap_or(n as i64);
                let out = json!({"total": total, "count": n, "requests": rows});
                Ok((out, format!("{query:?} -> {total}")))
            }
            "get_request" => {
                let id = args
                    .get("request_id")
                    .and_then(Value::as_i64)
                    .ok_or("missing argument: request_id")?;
                let mut detail =
                    self.get(&format!("/api/v2/requests/{id}/detail")).await?;
                if !flag("include_response_body", true) {
                    if let Some(obj) = detail.as_object_mut() {
                        obj.remove("response_body");
                    }
                }
                Ok((detail, format!("id={id}")))
            }
            "send_request" => {
                let (method, url) = (need("method")?, need("url")?);
                let headers = args.get("headers").filter(|h| h.is_object());
                let body = json!({"method": method, "url": url,
                                  "headers": headers.cloned().unwrap_or(json!({})),
                                  "body": text("body"),
                                  "follow_redirects": flag("follow_redirects", false),
                                  "source": "mcp"});
                let res = self
                    .post("/api/repeater/send-raw", &body)
                    .await
                    .map_err(|e| format!("{method} {url}: {e}"))?;
                Ok((res, format!("{method} {url}")))
            }
            "get_scope" => {
                let rules = self.get("/api/scope").await?["rules"].take();
                let n = count(&rules);
                Ok((json!({"count": n, "rules": rules}), format!("{n} rules")))
            }
            "add_scope_rule" => {
                let pattern = need("pattern")?;
                let kind = match text("rule_type") {
                    "" | "include" => "include",
                    "exclude" => "exclude",
                    _ => return Err("rule_type must be 'include' or 'exclude'".into()),
                };
                let body =
                    json!({"pattern": pattern, "rule_type": kind, "enabled": true});
                let res = self.post("/api/scope/rules", &body).await?;
                Ok((res, format!("{kind}:{pattern}")))
            }
            "decode" => {
                let ops = args.get("operations").cloned().unwrap_or(json!([]));
                let body = json!({"input": text("input_text"), "operations": ops});
                let res = self.post("/api/chepy/bake", &body).await?;
                Ok((res, format!("{} ops", count(&body["operations"]))))
            }
            "list_projects" => {
                let projects = self.get("/api/projects").await?;
                let n = count(&projects);
                let out = json!({"count": n, "projects": projects});
                Ok((out, format!("{n} projects")))
            }
            "current_project" => {
                Ok((self.get("/api/projects/current").await?, String::new()))
            }
            _ => self.dispatch_more(name, args).await,
        }
    }

    /// Respuesta a un mensaje JSON-RPC (`None` para notificaciones).
    async fn handle(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").filter(|id| !id.is_null())?.clone();
        let params = &msg["params"];
        let result = match msg["method"].as_str() {
            Some("initialize") => Ok(json!({
                "protocolVersion": negotiate(params["protocolVersion"].as_str()),
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "blackwire", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            })),
            Some("ping") => Ok(json!({})),
            Some("tools/list") => Ok(json!({"tools": tools()})),
            Some("tools/call") => {
                let name = params["name"].as_str().unwrap_or_default();
                if tools().iter().any(|t| t["name"] == name) {
                    let empty = Map::new();
                    let args = params["arguments"].as_object().unwrap_or(&empty);
                    let out = self.call(name, args).await;
                    Ok(json!({
                        "content": [{"type": "text", "text": out.to_string()}],
                        "isError": out.get("error").is_some_and(|e| !e.is_null()),
                    }))
                } else {
                    Err((-32602, format!("unknown tool: {name}")))
                }
            }
            Some(m) => Err((-32601, format!("method not found: {m}"))),
            // Respuesta a algo que no pedimos, o mensaje malformado.
            None => return None,
        };
        Some(match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": code, "message": message}}),
        })
    }
}

fn negotiate(requested: Option<&str>) -> &'static str {
    PROTOCOLS
        .iter()
        .find(|p| Some(**p) == requested)
        .copied()
        .unwrap_or(PROTOCOLS[0])
}

/// Borra el marcador al salir, también si el bucle termina con error.
struct Marker;

impl Marker {
    fn write() -> Self {
        let path = mcp_lock_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, std::process::id().to_string());
        Self
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        let path = mcp_lock_path();
        // Otra sesión MCP pudo reclamarlo después: no borrar su marcador.
        let mine = std::fs::read_to_string(&path)
            .is_ok_and(|s| s.trim() == std::process::id().to_string());
        if mine {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn reachable(api: &ApiClient) -> bool {
    api.get::<Value>("/api/proxy/status").await.is_ok()
}

/// Arranca el backend si nadie lo hizo; esta sesión pasa a ser su dueña.
async fn ensure_backend(api: &ApiClient) -> Option<Runtime> {
    if reachable(api).await {
        return None;
    }
    let runtime = Runtime::new(api.base());
    if let Err(e) = runtime.start(&|line| eprintln!("{line}")) {
        eprintln!("blackwire-mcp: {e:#}");
        return None;
    }
    for _ in 0..60 {
        if reachable(api).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Some(runtime)
}

/// Bucle principal: termina cuando el cliente cierra stdin.
pub fn run(base_url: &str) -> anyhow::Result<()> {
    let secs = std::env::var("BLACKWIRE_MCP_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0 && *s < 86_400.0)
        .unwrap_or(15.0);
    let api = ApiClient::with_timeout(base_url, Duration::from_secs_f64(secs));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let owned = rt.block_on(ensure_backend(&api));
    let marker = Marker::write();
    let server = Server { api };
    let result = serve(&rt, &server);
    drop(marker);
    if let Some(runtime) = owned {
        runtime.stop();
    }
    result
}

fn serve(rt: &tokio::runtime::Runtime, server: &Server) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => rt.block_on(server.handle(&msg)),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": e.to_string()}})),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle(msg: Value) -> Option<Value> {
        // Puerto 9 (discard): nunca hay backend.
        let api =
            ApiClient::with_timeout("http://127.0.0.1:9", Duration::from_millis(300));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(Server { api }.handle(&msg))
    }

    #[test]
    fn initialize_negotiates_version() {
        let r = handle(json!({"id": 1, "method": "initialize",
            "params": {"protocolVersion": "2024-11-05"}}))
        .unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(negotiate(Some("1999-01-01")), PROTOCOLS[0]);
    }

    #[test]
    fn notifications_get_no_reply() {
        assert!(handle(json!({"method": "notifications/initialized"})).is_none());
    }

    #[test]
    fn exposes_every_tool_once() {
        let r = handle(json!({"id": 2, "method": "tools/list"})).unwrap();
        let tools = r["result"]["tools"].as_array().unwrap();
        let names: std::collections::HashSet<_> =
            tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!((names.len(), tools.len()), (27, 27));
        for t in tools {
            // Lo obligatorio está descrito.
            for key in t["inputSchema"]["required"].as_array().unwrap() {
                let key = key.as_str().unwrap();
                assert!(t["inputSchema"]["properties"].get(key).is_some(), "{t}");
            }
        }
    }

    #[test]
    fn unknown_method_and_tool_are_errors() {
        let r = handle(json!({"id": 3, "method": "nope"})).unwrap();
        assert_eq!(r["error"]["code"], -32601);
        let r = handle(json!({"id": 4, "method": "tools/call",
            "params": {"name": "nope"}}))
        .unwrap();
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn unreachable_backend_never_runs_a_tool() {
        let r = handle(json!({"id": 5, "method": "tools/call",
            "params": {"name": "send_request",
                       "arguments": {"method": "GET", "url": "http://x/"}}}))
        .unwrap();
        assert_eq!(r["result"]["isError"], true);
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Cannot reach"), "{text}");
    }
}
