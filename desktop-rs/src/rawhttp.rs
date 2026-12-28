//! Conversión entre campos estructurados y texto HTTP crudo (`rawhttp.py`).
//!
//! La URL se corta a mano y no con el crate `url`, que normaliza `/../` y
//! `%2e%2e`: un payload de path traversal debe verse y exportarse tal cual.

use serde_json::{Map, Value};

use crate::models::RequestDetail;

/// `(netloc, ruta con query)` de una URL, sin normalizar nada.
pub fn split_url(url: &str) -> (&str, String) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let cut = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, path) = rest.split_at(cut);
    let path = path.split('#').next().unwrap_or_default();
    let path =
        if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
    (netloc, path)
}

/// Host (con puerto) para el header `Host`: el netloc sin credenciales.
pub fn host_header(url: &str) -> &str {
    let netloc = split_url(url).0;
    netloc.rsplit_once('@').map_or(netloc, |(_, host)| host)
}

/// Valor de header como texto (los no-string se serializan).
fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// Valores de un header: uno repetido llega como lista.
pub fn header_values(v: &Value) -> impl Iterator<Item = String> {
    let list = v.as_array().map_or(std::slice::from_ref(v), Vec::as_slice);
    list.iter().map(text)
}

/// Headers como líneas `Nombre: valor`, en su orden original.
pub fn headers_to_lines(headers: &Value) -> String {
    match headers {
        Value::Object(map) => map
            .iter()
            .flat_map(|(k, v)| header_values(v).map(move |v| format!("{k}: {v}")))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

/// Líneas `Nombre: valor` a mapa; ignora las que no tienen nombre. Los valores de
/// un nombre repetido forman una lista.
pub fn lines_to_headers(raw: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let pairs = raw.lines().filter_map(|l| l.split_once(':'));
    for (name, value) in pairs.map(|(k, v)| (k.trim(), Value::from(v.trim()))) {
        match out.get_mut(name) {
            _ if name.is_empty() => {}
            Some(Value::Array(list)) => list.push(value),
            Some(old) => *old = Value::Array(vec![old.take(), value]),
            None => {
                out.insert(name.to_string(), value);
            }
        }
    }
    out
}

/// Mensaje para el envío crudo: `(URL del servidor, texto exacto)`. Solo cambia la
/// primera línea (ruta en vez de URL) y los saltos de línea de la cabecera; los del
/// body, si `crlf`. No añade ni corrige headers.
pub fn wire_request(raw: &str, crlf: bool) -> Result<(String, String), String> {
    let parsed = parse_request(raw);
    if parsed.method.is_empty() || !parsed.url.contains("://") {
        return Err("La primera línea debe ser «MÉTODO URL»".into());
    }
    let first = raw.lines().next().unwrap_or_default().trim();
    let version = first
        .rsplit_once(' ')
        .map(|(_, v)| v)
        .filter(|v| v.starts_with("HTTP/"))
        .unwrap_or("HTTP/1.1");
    let path = split_url(&parsed.url).1;
    let mut out = format!("{} {path} {version}\r\n", parsed.method);
    for line in parsed.headers_raw.lines() {
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.push_str(&wire_body(&parsed.body, crlf));
    Ok((parsed.url, out))
}

/// Body tal como saldrá: con `crlf`, todos los saltos de línea son `\r\n`.
pub fn wire_body(body: &str, crlf: bool) -> String {
    if crlf {
        body.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        body.to_string()
    }
}

fn message(first: String, headers: &str, body: &str) -> String {
    let mut out = first;
    if !headers.trim().is_empty() {
        out.push('\n');
        out.push_str(headers);
    }
    if !body.is_empty() {
        out.push_str("\n\n");
        out.push_str(body);
    }
    out
}

/// Request editable: `MÉTODO URL`, headers, línea en blanco y body.
pub fn format_request(method: &str, url: &str, headers: &str, body: &str) -> String {
    message(format!("{method} {url}").trim().to_string(), headers, body)
}

/// Response para mostrar: `HTTP <status>`, headers y body.
pub fn format_response(status: Option<i64>, headers: &str, body: &str) -> String {
    let first = status.map_or("(sin respuesta)".into(), |s| format!("HTTP {s}"));
    message(first, headers, body)
}

pub struct RawRequest {
    pub method: String,
    pub url: String,
    /// Líneas `Nombre: valor` tal como se escribieron.
    pub headers_raw: String,
    pub body: String,
}

/// Inverso de [`format_request`]. Acepta también `GET /x HTTP/1.1` pegado de
/// otra herramienta: completa la URL con el header `Host`.
pub fn parse_request(raw: &str) -> RawRequest {
    let (head, body) = match crate::widgets::split_message(raw) {
        Some((h, b)) => (h, b),
        None => (raw, ""),
    };
    let mut lines = head.lines();
    let first = lines.next().unwrap_or_default().trim();
    let (method, target) = first.split_once(' ').unwrap_or((first, ""));
    let mut url = target.trim();
    if let Some((before, version)) = url.rsplit_once(' ') {
        if version.starts_with("HTTP/") {
            url = before.trim_end();
        }
    }
    let headers_raw = lines.collect::<Vec<_>>().join("\n");
    let mut url = url.to_string();
    if url.starts_with('/') {
        let host = lines_to_headers(&headers_raw)
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("host"))
            .map(|(_, v)| text(v));
        if let Some(host) = host {
            url = format!("https://{host}{url}");
        }
    }
    RawRequest { method: method.to_string(), url, headers_raw, body: body.to_string() }
}

fn shell_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

/// Comando `curl` equivalente.
pub fn to_curl(d: &RequestDetail) -> String {
    let mut parts = vec![
        "curl".to_string(),
        "-X".to_string(),
        d.method.to_uppercase(),
        shell_quote(&d.url),
    ];
    for line in headers_to_lines(&d.headers).lines() {
        parts.push("-H".into());
        parts.push(shell_quote(line));
    }
    if let Some(b) = d.body.as_deref().filter(|b| !b.is_empty()) {
        parts.push("--data-raw".into());
        parts.push(shell_quote(b));
    }
    parts.join(" ")
}

/// Request apto para `sqlmap -r`: ruta relativa y `Host` garantizado.
pub fn to_sqlmap(d: &RequestDetail) -> String {
    let headers = headers_to_lines(&d.headers);
    let mut lines =
        vec![format!("{} {} HTTP/1.1", d.method.to_uppercase(), split_url(&d.url).1)];
    let has_host = headers.lines().any(|l| {
        l.split_once(':').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("host"))
    });
    let host = host_header(&d.url);
    if !has_host && !host.is_empty() {
        lines.push(format!("Host: {host}"));
    }
    lines.extend(headers.lines().map(str::to_string));
    lines.push(String::new());
    lines.push(d.body.clone().unwrap_or_default());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn detail() -> RequestDetail {
        RequestDetail {
            method: "post".into(),
            url: "http://u:p@ex.com:81/a/../%2e%2e/b?x=1#f".into(),
            headers: json!({"Zeta": "1", "Alfa": "it's"}),
            body: Some("k='v'".into()),
            ..Default::default()
        }
    }

    #[test]
    fn url_is_not_normalised() {
        let url = detail().url;
        let (netloc, path) = split_url(&url);
        assert_eq!((netloc, path.as_str()), ("u:p@ex.com:81", "/a/../%2e%2e/b?x=1"));
        assert_eq!(split_url("http://h").1, "/");
        assert_eq!(split_url("http://h?q=1").1, "/?q=1");
    }

    #[test]
    fn sqlmap_adds_host_and_keeps_header_order() {
        assert_eq!(
            to_sqlmap(&detail()),
            "POST /a/../%2e%2e/b?x=1 HTTP/1.1\nHost: ex.com:81\nZeta: 1\n\
             Alfa: it's\n\nk='v'"
        );
    }

    #[test]
    fn curl_escapes_single_quotes() {
        let cmd = to_curl(&detail());
        assert!(cmd.starts_with("curl -X POST 'http://u:p@"), "{cmd}");
        assert!(cmd.contains(r"-H 'Alfa: it'\''s'"), "{cmd}");
        assert!(cmd.ends_with(r"--data-raw 'k='\''v'\'''"), "{cmd}");
    }

    #[test]
    fn request_round_trip() {
        let raw = format_request("GET", "http://h/a", "B: 2\nA: 1", "x\n\ny");
        let r = parse_request(&raw);
        assert_eq!((r.method.as_str(), r.url.as_str()), ("GET", "http://h/a"));
        assert_eq!((r.headers_raw.as_str(), r.body.as_str()), ("B: 2\nA: 1", "x\n\ny"));
    }

    #[test]
    fn repeated_headers_round_trip() {
        let raw = "A: 1\nSet-Cookie: x=1, y\nSet-Cookie: z=2\nSet-Cookie: w";
        let map = lines_to_headers(raw);
        assert_eq!(map["Set-Cookie"], json!(["x=1, y", "z=2", "w"]));
        assert_eq!(headers_to_lines(&Value::Object(map)), raw);
        assert!(lines_to_headers(": sin nombre\nsin dos puntos").is_empty());
    }

    #[test]
    fn wire_request_only_touches_the_first_line_and_line_ends() {
        let raw = "POST http://h:81/a/../b?x#f\nHost : z\nroto\nX: 1\nX: 2\n\n0\n\nGET";
        let (url, wire) = wire_request(raw, true).unwrap();
        assert_eq!(url, "http://h:81/a/../b?x#f");
        assert_eq!(
            wire,
            "POST /a/../b?x HTTP/1.1\r\nHost : z\r\nroto\r\nX: 1\r\nX: 2\r\n\r\n\
             0\r\n\r\nGET"
        );
        assert!(wire_request(raw, false).unwrap().1.ends_with("\r\n\r\n0\n\nGET"));
        let (url, wire) = wire_request("GET /x HTTP/1.0\nHost: h", false).unwrap();
        assert_eq!((url.as_str(), wire.as_str()),
                   ("https://h/x", "GET /x HTTP/1.0\r\nHost: h\r\n\r\n"));
        assert!(wire_request("GET /x\nA: 1", false).is_err());
    }

    #[test]
    fn pasted_request_line_is_completed_from_host() {
        let r = parse_request("GET /a?b=1 HTTP/1.1\r\nHost: h:8443\r\n\r\n");
        assert_eq!(r.url, "https://h:8443/a?b=1");
        assert_eq!(r.body, "");
    }
}
