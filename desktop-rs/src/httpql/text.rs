//! Texto libre → comparaciones: dónde y cómo se busca lo que se escribe tal cual.

use std::sync::LazyLock;

use serde_json::Value;

use super::{comparison, join};

/// Busca en la URL, los headers y el body, de request y response.
pub fn anywhere(text: &str, quoted: bool) -> Value {
    let mut places = vec![
        in_field("req", "host", text, quoted),
        in_field("req", "path", text, quoted),
        in_field("req", "raw", text, quoted),
        in_field("resp", "raw", text, quoted),
    ];
    places.extend(host_and_path(text));
    join("or", places)
}

/// Host y ruta son campos separados: `api.x.com/v1/users` cruza los dos.
fn host_and_path(text: &str) -> Option<Value> {
    let rest = text.split_once("://").map_or(text, |(_, rest)| rest);
    let (host, path) = rest.split_once('/')?;
    let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':');
    if host.is_empty() || !host.chars().all(valid) || path.contains(' ') {
        return None;
    }
    let host = format!("(?i){}$", regex::escape(host));
    let path = format!("(?i)^/{}", regex::escape(path));
    Some(join(
        "and",
        vec![
            comparison("req", "host", "regex", &host),
            comparison("req", "path", "regex", &path),
        ],
    ))
}

/// Busca en un campo, sin distinguir mayúsculas.
pub fn in_field(ns: &str, field: &str, text: &str, quoted: bool) -> Value {
    if !quoted && is_regex(text) {
        // También literal: `/login?id=7` es un regex válido que no se encuentra a
        // sí mismo.
        let regex = comparison(ns, field, "regex", &pattern(text));
        return join("or", vec![in_field(ns, field, text, true), regex]);
    }
    // `cont` (LIKE) es unas diez veces más rápido y no bloquea el backend. Sus
    // comodines dejan pasar de más, y entonces lo confirma un regex.
    let raw = field == "raw";
    let mut like = String::new();
    let mut chars = text.chars().peekable();
    let mut exact = true;
    while let Some(c) = chars.next() {
        match c {
            ':' if raw => {
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                like.push('%');
                exact = false;
            }
            // Como en un regex: cualquier carácter.
            '.' if !quoted => like.push('_'),
            '_' | '%' => {
                like.push(c);
                exact = false;
            }
            c => like.push(c),
        }
    }
    let fast = comparison(ns, field, "cont", &like);
    if exact {
        return fast;
    }
    let mut literal = regex::escape(text);
    if !quoted {
        literal = literal.replace(r"\.", ".");
    }
    let literal = format!("(?i){}", loosen_colons(&literal));
    join("and", vec![fast, comparison(ns, field, "regex", &literal)])
}

/// ¿Necesita el motor de regex? Con solo puntos (`example.com`) basta `LIKE`, y si
/// no compila se busca literal.
pub fn is_regex(text: &str) -> bool {
    text.contains(['\\', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '^', '$'])
        && python_accepts(text)
}

/// El backend usa `re` de Python, que con un patrón no válido no encuentra nada.
fn python_accepts(text: &str) -> bool {
    // Sintaxis que aquí compila y allí no.
    let foreign = [
        r"\p", r"\P", r"\h", r"\H", r"\K", r"\G", r"\z", r"\e", r"\x{", r"\u{", "[[:",
        "&&", "(?<", "(?|", "(?(", "(?-", r"\k", r"\g", r"\R", r"\X", r"\O",
    ];
    let lookbehind = text.replace("(?<=", "").replace("(?<!", "");
    // Flags a mitad de patrón, o un repetidor sin nada que repetir.
    static MISPLACED: LazyLock<regex::Regex> = LazyLock::new(|| {
        let pattern = r"\(\?[a-z]+\)|(?:^|[(|^]|\(\?:|[^\\][*+?}])\{\d|[*+?}]\+";
        regex::Regex::new(pattern).expect("regex fija")
    });
    let body = leading_flags(text).map_or(text, |(_, body)| body);
    fancy_regex::Regex::new(text).is_ok()
        && !foreign.iter().any(|f| lookbehind.contains(f))
        && !MISPLACED.is_match(body)
}

fn pattern(text: &str) -> String {
    let (flags, body) = leading_flags(text).unwrap_or(("(?im)", text));
    format!("{flags}{}", loosen_colons(body))
}

/// `(?s)abc` → `("(?s)", "abc")`: Python solo admite los flags al principio.
fn leading_flags(text: &str) -> Option<(&str, &str)> {
    let end = text.strip_prefix("(?")?.find(|c: char| !"aimsux".contains(c))? + 2;
    (end > 2 && text[end..].starts_with(')')).then(|| text.split_at(end + 1))
}

/// Los headers se guardan como JSON (`"Host": "x"`): hace que `Host: x`, como se
/// ve en pantalla, los encuentre.
fn loosen_colons(pattern: &str) -> String {
    let mut out = String::new();
    let mut in_class = false;
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push(c);
                out.extend(chars.next());
                continue;
            }
            '[' => in_class = true,
            ']' => in_class = false,
            ':' if !in_class && !opens_flags(&out) => {
                while chars.next_if_eq(&' ').is_some() {}
                // `: *`, `: +`… : el cuantificador era del espacio.
                chars.next_if(|c| matches!(c, '*' | '+' | '?'));
                out.push_str(r#""?:\s*"?"#);
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

/// ¿Acaba en `(?` o `(?i`? Ahí el `:` es sintaxis, no texto.
fn opens_flags(pattern: &str) -> bool {
    let head = pattern.trim_end_matches(|c: char| c.is_ascii_lowercase());
    head.ends_with("(?")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(text: &str, quoted: bool, haystack: &str) -> bool {
        fn eval(n: &Value, hay: &str) -> bool {
            let list = || n["children"].as_array().unwrap().iter();
            match n["type"].as_str().unwrap() {
                "and" => list().all(|c| eval(c, hay)),
                "or" => list().any(|c| eval(c, hay)),
                _ => {
                    let value = n["value"].as_str().unwrap();
                    let pattern = if n["operator"] == "regex" {
                        value.to_string()
                    } else {
                        let like = regex::escape(value).replace('%', ".*");
                        format!("(?is){}", like.replace('_', "."))
                    };
                    fancy_regex::Regex::new(&pattern).unwrap().is_match(hay).unwrap()
                }
            }
        }
        eval(&in_field("req", "raw", text, quoted), haystack)
    }

    const RAW: &str = r#"{"Host": "api.x.com", "Authorization": "Bearer abc"} {"user_id":7,"role":"admin","u":"/login?id=7"}"#;

    #[test]
    fn finds_what_the_user_sees() {
        for text in [
            "bearer",
            "Authorization: Bearer",
            "host: api",
            "\"role\":\"admin\"",
            "\"role\": \"admin\"",
            "user_id",
            "/login?id=7",
            "role.{1,5}admin",
            "bearer [a-c]{3}",
            "authorization: *bearer",
            "(?i)BEARER",
            "id=[0-9]+",
            "(?i:HOST): (?:api|www)",
            "user.id",
            "host: api.x.com",
        ] {
            assert!(hits(text, false, RAW), "{text}");
        }
        for text in ["user-id", "role: root", "id=[a-z]+", "(?s)BEARER"] {
            assert!(!hits(text, false, RAW), "{text}");
        }
        assert!(hits("login?id=7", true, RAW) && !hits("id=[0-9]+", true, RAW));
        assert!(!hits("user.id", true, RAW), "entre comillas el punto es literal");
        assert!(!hits("user_id", false, "userXid"), "`_` no es un comodín");
    }

    #[test]
    fn broken_or_foreign_regex_is_searched_literally() {
        for text in ["foo(", "a[0", "*x", r"\p{L}", "(?<n>a)", "arr[]=1", "{2}", "a(?i)b"] {
            assert!(!is_regex(text), "{text}");
            assert!(hits(text, false, &format!("-- {text} --")), "{text}");
        }
        assert!(is_regex("(?<=a)b") && !is_regex("example.com"));
    }

    #[test]
    fn a_url_matches_host_plus_path() {
        let ast = anywhere("https://api.x.com/v1/me", false).to_string();
        assert!(ast.contains(r"(?i)api\\.x\\.com$"), "{ast}");
        assert!(ast.contains("(?i)^/v1/me"), "{ast}");
        assert!(host_and_path("/v1/me").is_none());
    }
}
