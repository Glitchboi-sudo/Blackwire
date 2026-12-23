//! Parser HTTPQL: port fiel del parser del frontend (frontend/src/utils/parsing.js).
//!
//! Produce el AST JSON que el backend compila a SQL en `backend/utils/httpql.py`
//! (campo `ast` de POST /api/requests/search).

use serde_json::{json, Value};

const REQ_FIELDS: &[&str] = &["method", "host", "path", "port", "ext", "query", "raw", "len", "tls"];
const RESP_FIELDS: &[&str] = &["code", "raw", "len"];
const STR_OPS: &[&str] = &["eq", "ne", "cont", "ncont", "like", "nlike", "regex", "nregex"];
const NUM_OPS: &[&str] = &["eq", "ne", "gt", "gte", "lt", "lte"];
const BOOL_OPS: &[&str] = &["eq", "ne"];

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    LParen,
    RParen,
    Colon,
    Str(String),
    Ident(String),
    And,
    Or,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    pos: usize,
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '_' | '.' | '%' | '*' | '?' | '-' | '/' | '&' | '+' | '=' | '@' | ':')
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '(' {
            tokens.push(Token { tok: Tok::LParen, pos: i });
            i += 1;
            continue;
        }
        if c == ')' {
            tokens.push(Token { tok: Tok::RParen, pos: i });
            i += 1;
            continue;
        }
        if c == ':' {
            tokens.push(Token { tok: Tok::Colon, pos: i });
            i += 1;
            continue;
        }
        if c == '"' {
            let mut s = String::new();
            let mut j = i + 1;
            let mut esc = false;
            while j < chars.len() {
                if esc {
                    s.push(chars[j]);
                    esc = false;
                } else if chars[j] == '\\' {
                    esc = true;
                } else if chars[j] == '"' {
                    break;
                } else {
                    s.push(chars[j]);
                }
                j += 1;
            }
            if j >= chars.len() {
                return Err(format!("Unterminated string at position {i}"));
            }
            tokens.push(Token { tok: Tok::Str(s), pos: i });
            i = j + 1;
            continue;
        }
        if is_word_char(c) {
            let mut j = i;
            while j < chars.len() && is_word_char(chars[j]) {
                j += 1;
            }
            let w: String = chars[i..j].iter().collect();
            // Si la palabra contiene ':', el primer ':' separa field.op del valor;
            // se emite solo el prefijo y el ':' se tokeniza en la próxima iteración.
            if let Some(colon_idx) = w.find(':') {
                if colon_idx > 0 {
                    let word: String = w.chars().take(colon_idx).collect();
                    tokens.push(Token { tok: Tok::Ident(word), pos: i });
                    i += colon_idx;
                    continue;
                }
            }
            let upper = w.to_uppercase();
            let tok = if upper == "AND" {
                Tok::And
            } else if upper == "OR" {
                Tok::Or
            } else {
                Tok::Ident(w.clone())
            };
            tokens.push(Token { tok, pos: i });
            i += w.chars().count();
            continue;
        }
        return Err(format!("Unexpected character '{c}' at position {i}"));
    }
    tokens.push(Token { tok: Tok::Eof, pos: chars.len() });
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        static EOF: Token = Token { tok: Tok::Eof, pos: 0 };
        self.tokens.get(self.pos).unwrap_or(&EOF)
    }

    fn advance(&mut self) -> Token {
        let t = self.tokens[self.pos.min(self.tokens.len() - 1)].clone();
        self.pos += 1;
        t
    }

    fn parse_or(&mut self) -> Result<Value, String> {
        let mut left = self.parse_and()?;
        while self.peek().tok == Tok::Or {
            self.advance();
            let right = self.parse_and()?;
            if left.get("type").and_then(|t| t.as_str()) == Some("or") {
                left["children"].as_array_mut().expect("or children").push(right);
            } else {
                left = json!({ "type": "or", "children": [left, right] });
            }
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Value, String> {
        let mut left = self.parse_atom()?;
        loop {
            match self.peek().tok {
                Tok::And => {
                    self.advance();
                    let right = self.parse_atom()?;
                    left = merge_and(left, right);
                }
                // AND implícito: el próximo token abre una nueva cláusula.
                Tok::Ident(_) | Tok::Str(_) | Tok::LParen => {
                    let right = self.parse_atom()?;
                    left = merge_and(left, right);
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_atom(&mut self) -> Result<Value, String> {
        let tok = self.peek().clone();
        match &tok.tok {
            Tok::LParen => {
                self.advance();
                let expr = self.parse_or()?;
                if self.peek().tok != Tok::RParen {
                    return Err(format!("Expected ) at position {}", self.peek().pos));
                }
                self.advance();
                Ok(expr)
            }
            Tok::Str(v) => {
                self.advance();
                Ok(json!({ "type": "shorthand", "value": v }))
            }
            Tok::Ident(ident) => {
                let ident = ident.clone();
                self.advance();
                // preset:value
                if ident == "preset" && self.peek().tok == Tok::Colon {
                    self.advance();
                    let val = self.parse_value()?;
                    return Ok(json!({ "type": "preset", "name": val }));
                }
                // Dos formas equivalentes:
                //   ns.field.op:value   (Caido)
                //   ns.field op value   (natural)
                // El operador puede ir en mayúsculas.
                let parts: Vec<&str> = ident.split('.').collect();
                let (ns, field, op) = match parts[..] {
                    [ns, field, op] => (ns, field, op.to_ascii_lowercase()),
                    [ns, field] => {
                        let next = self.peek().clone();
                        let op = match &next.tok {
                            Tok::Ident(w) => w.to_ascii_lowercase(),
                            _ => String::new(),
                        };
                        if ![STR_OPS, NUM_OPS].concat().contains(&op.as_str()) {
                            return Err(format!(
                                "Expected an operator (eq, ne, cont, gt…) after \
                                 \"{ident}\" at position {}",
                                next.pos
                            ));
                        }
                        self.advance();
                        (ns, field, op)
                    }
                    _ => {
                        return Err(format!(
                            "Expected namespace.field.operator at position {}, \
                             got \"{ident}\"",
                            tok.pos
                        ));
                    }
                };
                if ns != "req" && ns != "resp" {
                    return Err(format!("Unknown namespace \"{ns}\" at position {}", tok.pos));
                }
                let valid_fields = if ns == "req" { REQ_FIELDS } else { RESP_FIELDS };
                if !valid_fields.contains(&field) {
                    return Err(format!("Unknown field \"{ns}.{field}\" at position {}", tok.pos));
                }
                let valid_ops = operators(field);
                if !valid_ops.contains(&op.as_str()) {
                    return Err(format!("Operator \"{op}\" not valid for {ns}.{field}"));
                }
                if self.peek().tok == Tok::Colon {
                    self.advance();
                }
                let val = self.parse_value()?;
                Ok(json!({
                    "type": "comparison",
                    "namespace": ns,
                    "field": field,
                    "operator": op,
                    "value": val,
                }))
            }
            _ => Err(format!("Unexpected token at position {}", tok.pos)),
        }
    }

    fn parse_value(&mut self) -> Result<String, String> {
        let tok = self.peek().clone();
        match tok.tok {
            Tok::Str(v) => {
                self.advance();
                Ok(v)
            }
            Tok::Ident(v) => {
                self.advance();
                Ok(v)
            }
            _ => Err(format!("Expected value at position {}", tok.pos)),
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
        _ => STR_OPS,
    }
}

fn merge_and(left: Value, right: Value) -> Value {
    if left.get("type").and_then(|t| t.as_str()) == Some("and") {
        let mut left = left;
        left["children"].as_array_mut().expect("and children").push(right);
        left
    } else {
        json!({ "type": "and", "children": [left, right] })
    }
}

/// Parsea una query HTTPQL. Devuelve `Ok(None)` si la query está vacía (sin
/// filtro) y `Err(msg)` con el mismo texto de error que el parser del frontend.
pub fn parse(query: &str) -> Result<Option<Value>, String> {
    let input = query.trim();
    if input.is_empty() {
        return Ok(None);
    }
    let tokens = tokenize(input)?;
    let mut p = Parser { tokens, pos: 0 };
    let ast = p.parse_or()?;
    if p.peek().tok != Tok::Eof {
        return Err(format!("Unexpected input at position {}", p.peek().pos));
    }
    Ok(Some(ast))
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
    fn shorthand_string() {
        assert_eq!(ast("\"secret token\""), json!({"type":"shorthand","value":"secret token"}));
    }

    #[test]
    fn shorthand_escaped_quote() {
        assert_eq!(ast("\"a\\\"b\""), json!({"type":"shorthand","value":"a\"b"}));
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
    fn error_unknown_namespace() {
        let e = parse("foo.method.eq:1").unwrap_err();
        assert_eq!(e, "Unknown namespace \"foo\" at position 0");
    }

    #[test]
    fn error_unknown_field() {
        let e = parse("req.foo.eq:1").unwrap_err();
        assert_eq!(e, "Unknown field \"req.foo\" at position 0");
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
    fn error_missing_operator_segment() {
        let e = parse("req.method:GET").unwrap_err();
        assert!(e.starts_with("Expected an operator"), "{e}");
        assert!(e.ends_with("after \"req.method\" at position 10"), "{e}");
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
    fn error_unterminated_string() {
        let e = parse("req.raw.cont:\"abc").unwrap_err();
        assert_eq!(e, "Unterminated string at position 13");
    }

    #[test]
    fn error_unexpected_character() {
        let e = parse("req.method.eq:GET #").unwrap_err();
        assert_eq!(e, "Unexpected character '#' at position 18");
    }

    #[test]
    fn error_unclosed_paren() {
        let e = parse("(resp.code.eq:200").unwrap_err();
        assert_eq!(e, "Expected ) at position 17");
    }

    #[test]
    fn error_trailing_input() {
        let e = parse("req.method.eq:GET:extra").unwrap_err();
        assert_eq!(e, "Unexpected input at position 17");
    }

    #[test]
    fn error_lone_and() {
        let e = parse("AND").unwrap_err();
        assert_eq!(e, "Unexpected token at position 0");
    }
}
