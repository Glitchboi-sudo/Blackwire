//! Filtro del historial: HTTPQL o texto libre.
//!
//! - Sin sintaxis reconocible, **toda** la entrada es texto a buscar como regex en
//!   la URL, los headers y el body, así que nunca da error.
//! - `campo:valor` con nombres cortos (`status:4xx`, `host:api`, `method:post`).
//! - HTTPQL completo: `req.path cont x`, `resp.code.gte:400`, `resp.code >= 400`.
//! - `AND`, `OR`, `NOT` y paréntesis combinan cualquiera de los anteriores.
//!
//! Produce el AST JSON que el backend compila a SQL en `backend/utils/httpql.py`
//! (campo `ast` de POST /api/requests/search). Todo se expresa con comparaciones
//! que el backend ya conoce.

mod text;

use serde_json::{Value, json};

pub use text::is_regex;

const REQ_FIELDS: &[&str] =
    &["method", "host", "path", "port", "ext", "query", "raw", "len", "tls", "source",
      "tag", "note"];
const RESP_FIELDS: &[&str] = &["code", "raw", "len"];
const STR_OPS: &[&str] =
    &["eq", "ne", "cont", "ncont", "like", "nlike", "regex", "nregex"];
const NUM_OPS: &[&str] = &["eq", "ne", "gt", "gte", "lt", "lte"];
const EXT_OPS: &[&str] = &["eq", "ne", "cont", "ncont"];
const BOOL_OPS: &[&str] = &["eq", "ne"];
/// Los más largos primero: `>=` no debe leerse como `>`.
const SYMBOLS: &[(&str, &str)] = &[
    ("!=", "ne"),
    ("!~", "nregex"),
    (">=", "gte"),
    ("<=", "lte"),
    ("==", "eq"),
    ("=", "eq"),
    ("~", "regex"),
    (">", "gt"),
    ("<", "lt"),
];
/// Nombres cortos. Con texto se usan con `:`; los numéricos, también con `>=`…
const ALIASES: &[(&str, &str, &str)] = &[
    ("method", "req", "method"),
    ("host", "req", "host"),
    ("path", "req", "path"),
    ("query", "req", "query"),
    ("ext", "req", "ext"),
    ("port", "req", "port"),
    ("tls", "req", "tls"),
    ("source", "req", "source"),
    ("tag", "req", "tag"),
    ("note", "req", "note"),
    ("req", "req", "raw"),
    ("resp", "resp", "raw"),
    ("status", "resp", "code"),
    ("code", "resp", "code"),
    ("len", "resp", "len"),
    ("size", "resp", "len"),
];

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Open,
    Close,
    And,
    Or,
    Not,
    /// Cláusula ya traducida a AST.
    Clause(Value),
    /// Texto entre comillas: se busca tal cual.
    Quoted(String),
    /// Palabras sueltas seguidas: una sola expresión.
    Text(String),
}

struct Token {
    tok: Tok,
    pos: usize,
    end: usize,
}

/// Cláusula y posición donde sigue la entrada; `None` si ahí no hay ninguna.
type Clause = Result<Option<(Value, usize)>, String>;

/// Cómo se entiende lo escrito, para contárselo al usuario.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    Empty,
    Text { text: String, regex: bool },
    Query,
}

pub fn reading(query: &str) -> Reading {
    let input: Vec<char> = query.trim().chars().collect();
    match tokenize(&input).map(|t| free_text(&input, &t)) {
        _ if input.is_empty() => Reading::Empty,
        Ok(Some((text, quoted))) => {
            let regex = !quoted && is_regex(&text);
            Reading::Text { text, regex }
        }
        _ => Reading::Query,
    }
}

/// Interpreta el filtro. `Ok(None)` si está vacío (sin filtro).
pub fn parse(query: &str) -> Result<Option<Value>, String> {
    let input: Vec<char> = query.trim().chars().collect();
    if input.is_empty() {
        return Ok(None);
    }
    let tokens = tokenize(&input)?;
    if let Some((text, quoted)) = free_text(&input, &tokens) {
        return Ok(Some(text::anywhere(&text, quoted)));
    }
    let mut p = Parser { tokens, pos: 0, end: input.len() };
    let ast = p.parse_or()?;
    match p.peek() {
        Some(_) => Err(format!("Unexpected input at position {}", p.here())),
        None => Ok(Some(ast)),
    }
}

/// Toda la entrada como texto, si no contiene ninguna sintaxis.
fn free_text(input: &[char], tokens: &[Token]) -> Option<(String, bool)> {
    let plain = |t: &Token| matches!(t.tok, Tok::Text(_) | Tok::Quoted(_));
    if !tokens.iter().all(plain) {
        return None;
    }
    match tokens {
        [Token { tok: Tok::Quoted(s), .. }] if !s.is_empty() => Some((s.clone(), true)),
        _ => Some((input.iter().collect(), false)),
    }
}

fn tokenize(input: &[char]) -> Result<Vec<Token>, String> {
    let mut out: Vec<Token> = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < input.len() {
        let c = input[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let single = match c {
            '(' if opens_group(input, i) => {
                depth += 1;
                Some(Tok::Open)
            }
            ')' if depth > 0 => {
                depth -= 1;
                Some(Tok::Close)
            }
            '-' if excludes(input, i + 1) => Some(Tok::Not),
            _ => None,
        };
        let (tok, end) = if let Some(tok) = single {
            (tok, i + 1)
        } else if let Some((clause, end)) = clause(input, i)? {
            (Tok::Clause(clause), end)
        } else if let Some((s, end)) = quoted(input, i).filter(|q| ends_word(input, q.1)) {
            (Tok::Quoted(s), end)
        } else {
            let end = word_end(input, i);
            let word: String = input[i..end].iter().collect();
            // En minúsculas solo unen tras una condición: "terms and conditions"
            // es texto.
            let joins = matches!(
                out.last().map(|t| &t.tok),
                Some(Tok::Clause(_) | Tok::Close)
            );
            let tok = match word.as_str() {
                "AND" | "&&" => Tok::And,
                "OR" | "||" => Tok::Or,
                "NOT" => Tok::Not,
                w if joins && w.eq_ignore_ascii_case("and") => Tok::And,
                w if joins && w.eq_ignore_ascii_case("or") => Tok::Or,
                _ => Tok::Text(word),
            };
            (tok, end)
        };
        match (&tok, out.last_mut()) {
            (Tok::Text(_), Some(Token { tok: Tok::Text(prev), pos, end: last })) => {
                *prev = input[*pos..end].iter().collect();
                *last = end;
            }
            _ => out.push(Token { tok, pos: i, end }),
        }
        i = end;
    }
    Ok(out)
}

/// `-` niega solo delante de una condición o un texto entre comillas.
fn excludes(input: &[char], at: usize) -> bool {
    matches!(clause(input, at), Ok(Some(_)))
        || quoted(input, at).is_some_and(|q| ends_word(input, q.1))
}

fn ends_word(input: &[char], at: usize) -> bool {
    input.get(at).is_none_or(|c| c.is_whitespace() || *c == ')')
}

/// Fin de una palabra: un espacio o un `)` que no abrió ella misma.
fn word_end(input: &[char], start: usize) -> usize {
    let mut depth = 0usize;
    let mut i = start;
    while i < input.len() && !input[i].is_whitespace() {
        match input[i] {
            '\\' => i += 1,
            '(' => depth += 1,
            ')' if depth == 0 && i > start => return i,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    i.min(input.len())
}

/// ¿El paréntesis agrupa condiciones o es parte de un regex como `(a|b)`?
fn opens_group(input: &[char], open: usize) -> bool {
    let mut depth = 0usize;
    let mut i = open;
    while i < input.len() {
        let starts = i > open
            && (input[i - 1].is_whitespace() || matches!(input[i - 1], '(' | '-'));
        if starts && !input[i].is_whitespace() {
            if !matches!(clause(input, i), Ok(None)) {
                return true;
            }
            let word: String = input[i..word_end(input, i)].iter().collect();
            if matches!(word.as_str(), "AND" | "OR" | "NOT" | "&&" | "||") {
                return true;
            }
        }
        match input[i] {
            '"' => {
                if let Some((_, end)) = quoted(input, i) {
                    i = end;
                    continue;
                }
            }
            '\\' => i += 1,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return false;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// Texto entre comillas dobles; `\"` y `\\` se escapan.
fn quoted(input: &[char], start: usize) -> Option<(String, usize)> {
    if input.get(start) != Some(&'"') {
        return None;
    }
    let mut s = String::new();
    let mut i = start + 1;
    loop {
        match input.get(i)? {
            '"' => return Some((s, i + 1)),
            '\\' if matches!(input.get(i + 1), Some('"' | '\\')) => {
                s.push(input[i + 1]);
                i += 2;
            }
            c => {
                s.push(*c);
                i += 1;
            }
        }
    }
}

struct Val {
    text: String,
    quoted: bool,
    end: usize,
}

fn value(input: &[char], at: usize) -> Result<Val, String> {
    if input.get(at) == Some(&'"') {
        let (text, end) =
            quoted(input, at).ok_or(format!("Unterminated string at position {at}"))?;
        return Ok(Val { text, quoted: true, end });
    }
    if input.get(at).is_none_or(|c| c.is_whitespace() || *c == ')') {
        return Err(format!("Expected value at position {at}"));
    }
    let end = word_end(input, at);
    Ok(Val { text: input[at..end].iter().collect(), quoted: false, end })
}

fn skip_spaces(input: &[char], mut at: usize) -> usize {
    while input.get(at).is_some_and(|c| c.is_whitespace()) {
        at += 1;
    }
    at
}

fn symbol(input: &[char], at: usize) -> Option<(&'static str, usize)> {
    SYMBOLS.iter().find_map(|(sym, op)| {
        let hit = sym.chars().enumerate().all(|(n, c)| input.get(at + n) == Some(&c));
        hit.then_some((*op, at + sym.len()))
    })
}

fn clause(input: &[char], at: usize) -> Clause {
    let len = input[at.min(input.len())..]
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
        .count();
    let end = at + len;
    let name: String = input[at.min(input.len())..end.min(input.len())].iter().collect();
    if name == "preset" && input.get(end) == Some(&':') {
        let v = value(input, end + 1)?;
        return Ok(Some((json!({ "type": "preset", "name": v.text }), v.end)));
    }
    if name.starts_with("req.") || name.starts_with("resp.") {
        return full_clause(input, at, &name, end).map(Some);
    }
    match ALIASES.iter().find(|a| a.0 == name) {
        Some((alias, ns, field)) => Ok(alias_clause(input, end, alias, ns, field)),
        None => Ok(None),
    }
}

/// `ns.campo op valor`, `ns.campo.op:valor`, `ns.campo >= valor` o
/// `ns.campo:valor`.
fn full_clause(
    input: &[char],
    at: usize,
    name: &str,
    end: usize,
) -> Result<(Value, usize), String> {
    let mut parts = name.splitn(3, '.');
    let ns = parts.next().unwrap_or_default();
    let field = parts.next().unwrap_or_default();
    let fields = if ns == "req" { REQ_FIELDS } else { RESP_FIELDS };
    if !fields.contains(&field) {
        return Err(format!(
            "Unknown field \"{ns}.{field}\" at position {at}; use {}",
            fields.join(", ")
        ));
    }
    let next = skip_spaces(input, end);
    let (op, from) = if let Some(op) = parts.next() {
        let from = if input.get(next) == Some(&':') { next + 1 } else { next };
        (op.to_ascii_lowercase(), from)
    } else if input.get(end) == Some(&':') {
        let v = value(input, skip_spaces(input, end + 1))?;
        let ast = by_value(ns, field, &v)
            .ok_or(format!("Value \"{}\" not valid for {ns}.{field}", v.text))?;
        return Ok((ast, v.end));
    } else if let Some((op, from)) = symbol(input, next) {
        (op.to_string(), from)
    } else {
        let stop = input[next..].iter().take_while(|c| c.is_ascii_alphabetic()).count();
        let word: String = input[next..next + stop].iter().collect();
        let word = word.to_ascii_lowercase();
        if ![STR_OPS, NUM_OPS].concat().contains(&word.as_str()) {
            return Err(format!(
                "Expected an operator (eq, ne, cont, gt…) after \"{name}\" at \
                 position {next}"
            ));
        }
        // También `req.path regex:valor`.
        let after = next + stop;
        (word, if input.get(after) == Some(&':') { after + 1 } else { after })
    };
    if !operators(field).contains(&op.as_str()) {
        return Err(format!("Operator \"{op}\" not valid for {ns}.{field}"));
    }
    let v = value(input, skip_spaces(input, from))?;
    Ok((comparison(ns, field, &op, &v.text), v.end))
}

/// `host:api`, `status:4xx`, `len>10k`. Lo que no encaje es texto: `Host: x`,
/// `url=…` o `code=abc` se buscan tal cual.
fn alias_clause(
    input: &[char],
    end: usize,
    alias: &str,
    ns: &str,
    field: &str,
) -> Option<(Value, usize)> {
    if input.get(end) == Some(&':') {
        let v = value(input, end + 1).ok()?;
        // `req:` y `resp:` buscan en el mensaje entero, también con regex.
        return Some((by_value(ns, field, &v)?, v.end));
    }
    if operators(field) != NUM_OPS || alias == "port" && input.get(end) == Some(&'=') {
        return None;
    }
    let (op, from) = symbol(input, skip_spaces(input, end))?;
    let v = value(input, skip_spaces(input, from)).ok()?;
    let number = number(&v.text)?;
    operators(field)
        .contains(&op)
        .then(|| (comparison(ns, field, op, &number.to_string()), v.end))
}

/// Condición de `campo:valor` según el tipo del campo.
fn by_value(ns: &str, field: &str, v: &Val) -> Option<Value> {
    let any = |items: Vec<Value>| join("or", items);
    match field {
        "method" => {
            let names: Vec<&str> = v.text.split([',', '|']).collect();
            let valid = |n: &&str| {
                !n.is_empty() && n.chars().all(|c| c.is_ascii_alphabetic())
            };
            names.iter().all(valid).then(|| {
                let eq = |n: &&str| comparison(ns, field, "eq", &n.to_ascii_uppercase());
                any(names.iter().map(eq).collect())
            })
        }
        "code" => {
            let codes = v.text.split([',', '|']).map(status);
            codes.collect::<Option<Vec<_>>>().map(any)
        }
        "ext" => {
            let exts = v.text.split([',', '|']).filter(|e| !e.is_empty());
            let exts: Vec<_> = exts.map(|e| comparison(ns, field, "eq", e)).collect();
            (!exts.is_empty()).then(|| any(exts))
        }
        "port" | "len" => {
            number(&v.text).map(|n| comparison(ns, field, "eq", &n.to_string()))
        }
        "tls" => {
            let known = ["true", "false", "1", "0", "yes", "no"];
            let value = v.text.to_ascii_lowercase();
            known.contains(&value.as_str()).then(|| comparison(ns, field, "eq", &value))
        }
        _ => Some(text::in_field(ns, field, &v.text, v.quoted)),
    }
}

/// `404`, `4xx` o `400-499`.
fn status(text: &str) -> Option<Value> {
    let range = |from: u32, to: u32| {
        let bound = |op, n: u32| comparison("resp", "code", op, &n.to_string());
        json!({ "type": "and", "children": [bound("gte", from), bound("lte", to)] })
    };
    let code = |s: &str| s.parse::<u32>().ok().filter(|n| (100..1000).contains(n));
    let lower = text.to_ascii_lowercase();
    if let Some(class) = lower.strip_suffix("xx") {
        let class: u32 = class.parse().ok().filter(|c| (1..=9).contains(c))?;
        return Some(range(class * 100, class * 100 + 99));
    }
    if let Some((from, to)) = lower.split_once('-') {
        return Some(range(code(from)?, code(to)?));
    }
    code(&lower).map(|n| comparison("resp", "code", "eq", &n.to_string()))
}

/// Entero, con `k` o `m` opcional para tamaños.
fn number(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let (digits, unit) = match lower.strip_suffix(['k', 'm']) {
        Some(d) if lower.ends_with('k') => (d, 1024),
        Some(d) => (d, 1024 * 1024),
        None => (lower.as_str(), 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(unit)
}

fn comparison(ns: &str, field: &str, op: &str, value: &str) -> Value {
    json!({
        "type": "comparison",
        "namespace": ns,
        "field": field,
        "operator": op,
        "value": value,
    })
}

fn join(kind: &str, mut items: Vec<Value>) -> Value {
    match items.len() {
        1 => items.remove(0),
        _ => json!({ "type": kind, "children": items }),
    }
}

/// Niega un AST. El backend no tiene `NOT`: se niega cada comparación.
fn negate(node: Value) -> Result<Value, String> {
    let kind = node["type"].as_str().unwrap_or_default();
    if let "and" | "or" = kind {
        let other = if kind == "and" { "or" } else { "and" };
        let children = node["children"].as_array().cloned().unwrap_or_default();
        let children: Result<Vec<_>, _> = children.into_iter().map(negate).collect();
        return Ok(json!({ "type": other, "children": children? }));
    }
    if kind != "comparison" {
        return Err("NOT can't be applied to a preset".into());
    }
    let opposite = match node["operator"].as_str().unwrap_or_default() {
        "eq" => "ne",
        "ne" => "eq",
        "cont" => "ncont",
        "ncont" => "cont",
        "like" => "nlike",
        "nlike" => "like",
        "regex" => "nregex",
        "nregex" => "regex",
        "gt" => "lte",
        "lte" => "gt",
        "lt" => "gte",
        _ => "lt",
    };
    let mut node = node;
    node["operator"] = json!(opposite);
    Ok(node)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// Longitud de la entrada, para situar los errores al final.
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos).map(|t| &t.tok)
    }

    fn here(&self) -> usize {
        self.tokens.get(self.pos).map_or(self.end, |t| t.pos)
    }

    fn parse_or(&mut self) -> Result<Value, String> {
        let mut items = vec![self.parse_and()?];
        while self.peek() == Some(&Tok::Or) {
            self.pos += 1;
            items.push(self.parse_and()?);
        }
        Ok(join("or", items))
    }

    fn parse_and(&mut self) -> Result<Value, String> {
        let mut items = vec![self.parse_atom()?];
        loop {
            match self.peek() {
                Some(Tok::And) => self.pos += 1,
                // AND implícito: el próximo token abre otra condición.
                Some(Tok::Clause(_) | Tok::Quoted(_) | Tok::Text(_)) => {}
                Some(Tok::Open | Tok::Not) => {}
                _ => return Ok(join("and", items)),
            }
            items.push(self.parse_atom()?);
        }
    }

    fn parse_atom(&mut self) -> Result<Value, String> {
        let at = self.here();
        let tok = self.peek().cloned();
        self.pos += 1;
        match tok {
            Some(Tok::Not) => negate(self.parse_atom()?),
            Some(Tok::Open) => {
                let expr = self.parse_or()?;
                if self.peek() != Some(&Tok::Close) {
                    return Err(format!("Expected ) at position {}", self.here()));
                }
                self.pos += 1;
                Ok(expr)
            }
            Some(Tok::Clause(ast)) => Ok(ast),
            Some(Tok::Quoted(s)) => Ok(text::anywhere(&s, true)),
            Some(Tok::Text(s)) => Ok(text::anywhere(&s, false)),
            _ => Err(format!("Expected a condition at position {at}")),
        }
    }
}

/// Campos disponibles como `ns.campo` (para el constructor visual).
pub fn field_names() -> Vec<String> {
    let req = REQ_FIELDS.iter().map(|f| format!("req.{f}"));
    req.chain(RESP_FIELDS.iter().map(|f| format!("resp.{f}"))).collect()
}

/// Operadores válidos según el tipo del campo.
pub fn operators(field: &str) -> &'static [&'static str] {
    match field {
        "port" | "len" | "code" => NUM_OPS,
        "tls" => BOOL_OPS,
        "ext" => EXT_OPS,
        _ => STR_OPS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ast(q: &str) -> Value {
        parse(q).expect("parse ok").expect("ast presente")
    }

    #[test]
    fn empty_query_has_no_ast() {
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("   \t "), Ok(None));
    }

    #[test]
    fn simple_comparison() {
        assert_eq!(
            ast("resp.code.gte:400"),
            json!({"type":"comparison","namespace":"resp","field":"code","operator":"gte","value":"400"})
        );
    }

    #[test]
    fn quoted_value() {
        assert_eq!(
            ast("req.method.eq:\"GET\""),
            json!({"type":"comparison","namespace":"req","field":"method","operator":"eq","value":"GET"})
        );
    }

    #[test]
    fn unquoted_value() {
        assert_eq!(
            ast("req.method.eq:GET"),
            json!({"type":"comparison","namespace":"req","field":"method","operator":"eq","value":"GET"})
        );
    }

    #[test]
    fn explicit_and() {
        assert_eq!(
            ast("resp.code.gte:200 AND resp.code.lt:300"),
            json!({"type":"and","children":[
                {"type":"comparison","namespace":"resp","field":"code","operator":"gte","value":"200"},
                {"type":"comparison","namespace":"resp","field":"code","operator":"lt","value":"300"}
            ]})
        );
    }

    #[test]
    fn implicit_and() {
        assert_eq!(
            ast("req.method.eq:\"GET\" resp.code.lt:400"),
            json!({"type":"and","children":[
                {"type":"comparison","namespace":"req","field":"method","operator":"eq","value":"GET"},
                {"type":"comparison","namespace":"resp","field":"code","operator":"lt","value":"400"}
            ]})
        );
    }

    #[test]
    fn and_flattens_left_associative() {
        let a = ast("req.method.eq:GET AND req.tls.eq:true AND resp.code.eq:200");
        assert_eq!(a["type"], "and");
        assert_eq!(a["children"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn or_flattens() {
        let a = ast("resp.code.eq:200 OR resp.code.eq:404 OR resp.code.eq:500");
        assert_eq!(a["type"], "or");
        assert_eq!(a["children"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn or_lower_precedence_than_and() {
        let a = ast("req.method.eq:GET AND req.tls.eq:true OR resp.code.eq:500");
        assert_eq!(a["type"], "or");
        let children = a["children"].as_array().unwrap();
        assert_eq!(children[0]["type"], "and");
        assert_eq!(children[1]["field"], "code");
    }

    #[test]
    fn parentheses_group() {
        let a = ast("(resp.code.eq:200 OR resp.code.eq:404) AND req.method.eq:\"GET\"");
        assert_eq!(a["type"], "and");
        let children = a["children"].as_array().unwrap();
        assert_eq!(children[0]["type"], "or");
        assert_eq!(children[1]["operator"], "eq");
    }

    #[test]
    fn preset_reference() {
        assert_eq!(ast("preset:auth"), json!({"type":"preset","name":"auth"}));
        assert_eq!(ast("preset:\"mi preset\""), json!({"type":"preset","name":"mi preset"}));
    }

    #[test]
    fn builtin_presets_parse() {
        for q in [
            "resp.code.gte:400",
            "resp.code.gte:500",
            "req.method.eq:\"GET\"",
            "req.method.eq:\"POST\"",
            "resp.code.gte:200 AND resp.code.lt:300",
            "resp.code.gte:300 AND resp.code.lt:400",
        ] {
            assert!(parse(q).is_ok(), "preset falló: {q}");
        }
    }

    #[test]
    fn field_coverage() {
        for q in [
            "req.host.cont:example.com",
            "req.path.eq:\"/api/login\"",
            "req.port.eq:8080",
            "req.ext.eq:js",
            "req.query.cont:\"id=\"",
            "req.raw.cont:\"Authorization\"",
            "req.len.gt:1000",
            "req.tls.eq:true",
            "req.tls.ne:false",
            "resp.raw.regex:\"token=[a-z]+\"",
            "resp.len.lte:5000",
            "resp.code.ne:200",
        ] {
            assert!(parse(q).is_ok(), "falló: {q}");
        }
    }

    #[test]
    fn case_insensitive_and_or() {
        let a = ast("req.method.eq:GET and resp.code.eq:200");
        assert_eq!(a["type"], "and");
        let o = ast("resp.code.eq:200 or resp.code.eq:404");
        assert_eq!(o["type"], "or");
    }

    #[test]
    fn error_bad_operator_for_field() {
        let e = parse("req.method.gt:1").unwrap_err();
        assert_eq!(e, "Operator \"gt\" not valid for req.method");
        let e = parse("resp.code.cont:1").unwrap_err();
        assert_eq!(e, "Operator \"cont\" not valid for resp.code");
        let e = parse("req.tls.cont:1").unwrap_err();
        assert_eq!(e, "Operator \"cont\" not valid for req.tls");
    }

    #[test]
    fn natural_syntax_matches_the_dotted_form() {
        for (natural, dotted) in [
            ("resp.code eq 200", "resp.code.eq:200"),
            ("req.host CONT example", "req.host.cont:example"),
            ("req.path.regex \"a b\"", "req.path.regex:\"a b\""),
            (
                "resp.code eq 200 AND req.method eq GET",
                "resp.code.eq:200 AND req.method.eq:GET",
            ),
        ] {
            let ast = parse(natural).unwrap();
            assert!(ast.is_some());
            assert_eq!(ast, parse(dotted).unwrap(), "{natural}");
        }
    }

    #[test]
    fn error_operator_without_value() {
        let e = parse("req.method.eq").unwrap_err();
        assert_eq!(e, "Expected value at position 13");
    }

    #[test]
    fn error_missing_value() {
        let e = parse("req.method.eq:").unwrap_err();
        assert_eq!(e, "Expected value at position 14");
    }

    #[test]
    fn plain_words_are_text_and_never_fail() {
        for q in [
            "invalid token",
            "terms and conditions",
            "foo.method.eq:1",
            "Host: manager.example.com",
            "Content-Type:application/json",
            "\"role\": \"admin\"",
            "url=http://x/?a=1&b[]=2#z",
            "code=abc",
            "(admin|root)",
            "user(s)? [0-9]{3}",
            "SELECT * FROM (x",
            "a)",
            "ñandú 100%",
            "-5",
            "\"sin cerrar",
            "\\",
        ] {
            let Reading::Text { text, .. } = reading(q) else { panic!("no es texto: {q}") };
            assert_eq!(text, q);
            assert!(parse(q).unwrap().is_some(), "{q}");
        }
        let quoted = Reading::Text { text: "a.b".into(), regex: false };
        assert_eq!(reading("\"a.b\""), quoted);
        assert_eq!(reading("status:404"), Reading::Query);
        assert_eq!(reading("  "), Reading::Empty);
    }

    #[test]
    fn short_names_match_the_full_syntax() {
        for (short, full) in [
            ("status:404", "resp.code.eq:404"),
            ("status:4xx", "resp.code.gte:400 AND resp.code.lte:499"),
            ("code:200-204", "resp.code >= 200 AND resp.code <= 204"),
            ("status:401,403", "resp.code eq 401 OR resp.code eq 403"),
            ("code >= 500", "resp.code gte 500"),
            ("method:post", "req.method eq POST"),
            ("ext:js", "req.ext eq js"),
            ("size>10k", "resp.len gt 10240"),
            ("tls:false", "req.tls eq false"),
            ("req.host:api", "host:api"),
            ("resp.code:5xx", "status:5xx"),
            ("req.path ~ ^/api", "req.path regex ^/api"),
        ] {
            assert_eq!(parse(short).unwrap(), parse(full).unwrap(), "{short}");
        }
    }

    #[test]
    fn text_mixes_with_conditions() {
        let a = ast("status:200 invalid token");
        assert_eq!(a["children"][1], ast("\"invalid token\""));
        assert_eq!(ast("(foo OR bar) AND status:200")["children"][0]["type"], "or");
        // Un paréntesis sin condiciones dentro es regex, no un grupo.
        let a = ast("(admin|root) AND status:200");
        assert_eq!(a["children"][0], ast("(admin|root)"));
        let a = ast("req.path regex /api/v[0-9]+/(a|b) AND method:get");
        assert_eq!(a["children"][0]["value"], "/api/v[0-9]+/(a|b)");
    }

    #[test]
    fn not_negates_everything_below() {
        assert_eq!(ast("NOT resp.code eq 200"), ast("resp.code ne 200"));
        assert_eq!(ast("-method:get"), ast("req.method ne GET"));
        assert_eq!(
            ast("NOT (method:get OR size > 5)"),
            ast("req.method ne GET AND resp.len lte 5"),
        );
        let text = ast("NOT foo").to_string();
        assert!(!text.contains("\"cont\"") && !text.contains("\"or\""), "{text}");
        assert!(parse("NOT preset:x").is_err());
    }

    #[test]
    fn mistakes_in_real_queries_are_reported() {
        for (q, want) in [
            ("req.foo.eq:1", "Unknown field \"req.foo\" at position 0"),
            ("req.method GET", "Expected an operator"),
            ("req.raw.cont:\"abc", "Unterminated string at position 13"),
            ("(resp.code.eq:200", "Expected ) at position 17"),
            ("status:200 AND", "Expected a condition at position 14"),
            ("AND", "Expected a condition at position 0"),
        ] {
            let e = parse(q).unwrap_err();
            assert!(e.starts_with(want), "{q}: {e}");
        }
    }
}
