//! Menú contextual común de los textos: lo seleccionado (o el valor bajo el
//! puntero) se manda a otra herramienta.
//!
//! Lo usan [`super::BodyView`] y [`super::CodeEditor`], así que está en todas las
//! pantallas. Para añadirlo a otro `TextEdit`, basta con llamar a [`attach`] con
//! su salida; para un destino nuevo, añadirlo en [`send_items`].

use std::ops::Range;
use std::sync::Arc;

use egui::text_edit::TextEditOutput;

use crate::ctx::{TabAction, send_from_ui};
use crate::tabs::chepy::decode_jwt;

/// Tokens que se listan de un mismo mensaje.
const MAX_JWTS: usize = 12;
/// A partir de aquí no se buscan tokens en todo el texto.
const MAX_SCAN: usize = 4 * 1024 * 1024;

/// Sobre qué actúa el menú. Se calcula una vez, al abrirlo.
#[derive(Clone, Default)]
struct Target {
    /// Selección o, si no hay, el valor bajo el puntero.
    picked: String,
    /// JWT de lo elegido; si no hay, los de todo el texto.
    jwts: Vec<Jwt>,
    jwt_in_picked: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Jwt {
    token: String,
    /// Algo reconocible: algoritmo, sujeto y final del token.
    label: String,
}

/// Añade el menú a un `TextEdit` ya dibujado. `text` es lo que muestra; `extra`
/// pinta las opciones propias de cada pantalla.
pub fn attach(
    ui: &egui::Ui,
    out: &TextEditOutput,
    text: &str,
    extra: impl FnOnce(&mut egui::Ui),
) {
    let resp = &out.response;
    let id = resp.id.with("selection_menu");
    // El clic derecho colapsa la selección antes de abrir el menú: se conserva
    // la última que hubo sin él.
    let secondary = ui.input(|i| {
        i.pointer.secondary_down()
            || i.pointer.button_released(egui::PointerButton::Secondary)
    });
    if !secondary && !resp.context_menu_opened() {
        let range = out.cursor_range.map(|r| r.as_sorted_char_range());
        let range: Range<usize> =
            range.map_or(0..0, |r| r.start.into()..r.end.into());
        ui.data_mut(|d| d.insert_temp(id, range));
    }
    if resp.secondary_clicked() {
        let selected = ui.data(|d| d.get_temp::<Range<usize>>(id)).unwrap_or_default();
        let pointer = resp.interact_pointer_pos().map(|pos| {
            usize::from(out.galley.cursor_from_pos(pos - out.galley_pos).index)
        });
        let target = Arc::new(Target::new(text, selected, pointer));
        ui.data_mut(|d| d.insert_temp(id, target));
    }
    resp.context_menu(|ui| {
        let target = ui.data(|d| d.get_temp::<Arc<Target>>(id)).unwrap_or_default();
        copy_items(ui, &target, text);
        ui.separator();
        send_items(ui, &target);
        extra(ui);
    });
}

impl Target {
    fn new(text: &str, selected: Range<usize>, pointer: Option<usize>) -> Self {
        let mut picked = char_slice(text, selected);
        if picked.trim().is_empty() {
            picked = pointer.map_or("", |at| value_at(text, at));
        }
        let mut jwts = find_jwts(picked);
        let jwt_in_picked = !jwts.is_empty();
        if !jwt_in_picked && text.len() <= MAX_SCAN {
            jwts = find_jwts(text);
        }
        Self { picked: picked.to_string(), jwts, jwt_in_picked }
    }
}

fn copy_items(ui: &mut egui::Ui, target: &Target, text: &str) {
    if !target.picked.is_empty() {
        ui.weak(preview(&target.picked, 44));
    }
    let copy = egui::Button::new("Copiar");
    if ui.add_enabled(!target.picked.is_empty(), copy).clicked() {
        ui.ctx().copy_text(target.picked.clone());
        ui.close();
    }
    if ui.button("Copiar todo").clicked() {
        ui.ctx().copy_text(text.to_string());
        ui.close();
    }
}

fn send_items(ui: &mut egui::Ui, target: &Target) {
    let send = |ui: &mut egui::Ui, action: TabAction| {
        send_from_ui(ui, action);
        ui.close();
    };
    match &target.jwts[..] {
        [] => {}
        [jwt] if target.jwt_in_picked => {
            if ui.button("JWT → Decoder").on_hover_text(&jwt.label).clicked() {
                send(ui, TabAction::SendToJwt(jwt.token.clone()));
            }
        }
        jwts => {
            let place = if target.jwt_in_picked { "la selección" } else { "el texto" };
            ui.menu_button(format!("JWT en {place} ({})", jwts.len()), |ui| {
                for jwt in jwts {
                    if ui.button(&jwt.label).clicked() {
                        send(ui, TabAction::SendToJwt(jwt.token.clone()));
                    }
                }
            });
        }
    }
    let picked = &target.picked;
    if picked.is_empty() {
        ui.weak("Selecciona texto para enviarlo a otra herramienta");
        return;
    }
    if ui.button("Enviar a Decoder").clicked() {
        send(ui, TabAction::SendToCipher(picked.clone()));
    }
    ui.menu_button("Enviar a Comparer", |ui| {
        let (label, request, response) =
            (preview(picked, 30), picked.clone(), picked.clone());
        if ui.button("Lado A").clicked() {
            send(ui, TabAction::SetCompareA { label, request, response });
        } else if ui.button("Lado B").clicked() {
            send(ui, TabAction::SetCompareB { label, request, response });
        }
    });
    if let Some(url) = as_url(picked) {
        let (method, headers_raw, body) = ("GET".into(), String::new(), String::new());
        if ui.button("URL → Repeater").clicked() {
            send(ui, TabAction::SendToRepeater { method, url, headers_raw, body });
        } else if ui.button("URL → Intruder").clicked() {
            send(ui, TabAction::SendToIntruder { method, url, headers_raw, body });
        }
    }
    ui.menu_button("Decodificar y copiar", |ui| {
        for (label, kind) in [("URL", "url"), ("Base64", "b64")] {
            if ui.button(label).clicked() {
                let action = match decode(picked.trim(), kind) {
                    Some(text) => TabAction::CopyText {
                        text,
                        notice: format!("Decodificado ({label}) y copiado"),
                    },
                    None => TabAction::Notify("No se pudo decodificar".into()),
                };
                send(ui, action);
            }
        }
    });
}

/// Una sola línea y con el final a la vista: en un token es lo que distingue.
fn preview(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= max {
        return line;
    }
    let tail = 8;
    let head: String = chars[..max - tail - 1].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{head}…{end}")
}

/// Subcadena por índices de carácter (los que usa el cursor de egui).
fn char_slice(text: &str, range: Range<usize>) -> &str {
    let byte = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    if range.start >= range.end { "" } else { &text[byte(range.start)..byte(range.end)] }
}

/// Valor completo (token, URL, número…) que rodea a un carácter.
fn value_at(text: &str, at: usize) -> &str {
    let at = text.char_indices().nth(at).map_or(text.len(), |(i, _)| i);
    let edge = |c: char| c.is_whitespace() || "\"'`<>{}[](),;\\".contains(c);
    let start = text[..at].rfind(edge).map_or(0, |i| {
        i + text[i..].chars().next().map_or(1, char::len_utf8)
    });
    let end = text[at..].find(edge).map_or(text.len(), |i| at + i);
    &text[start..end]
}

fn find_jwts(text: &str) -> Vec<Jwt> {
    static JWT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"ey[\w-]+\.[\w-]+\.[\w-]*").expect("regex fija")
    });
    let mut found: Vec<Jwt> = Vec::new();
    for m in JWT.find_iter(text) {
        let token = m.as_str();
        if found.len() == MAX_JWTS || found.iter().any(|j| j.token == token) {
            continue;
        }
        let Some((header, payload, _)) = decode_jwt(token) else { continue };
        if !header.is_object() {
            continue;
        }
        let mut label = header["alg"].as_str().unwrap_or("JWT").to_string();
        let who = ["preferred_username", "email", "sub", "iss"];
        if let Some(key) = who.into_iter().find(|k| payload[k].is_string()) {
            let value = payload[key].as_str().unwrap_or_default();
            label.push_str(&format!("  {key}={}", preview(value, 32)));
        }
        let tail = &token[token.len().saturating_sub(8)..];
        found.push(Jwt { token: token.into(), label: format!("{label}  …{tail}") });
    }
    found
}

fn as_url(text: &str) -> Option<String> {
    // Al seleccionar a mano es fácil llevarse las comillas del JSON.
    let text = text.trim().trim_matches(['"', '\'']);
    let url = url::Url::parse(text).ok()?;
    let web = matches!(url.scheme(), "http" | "https") && url.host().is_some();
    web.then(|| text.to_string())
}

fn decode(text: &str, kind: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let bytes = if kind == "url" {
        percent_decode(text)
    } else {
        use base64::Engine as _;
        use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
        let config = GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent);
        // Admite también el alfabeto URL-safe (JWT) y saltos de línea.
        let clean: String = text
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| match c {
                '-' => '+',
                '_' => '/',
                c => c,
            })
            .collect();
        GeneralPurpose::new(&base64::alphabet::STANDARD, config).decode(clean).ok()?
    };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `%XX` → byte; lo que no sea un escape válido se deja igual (y `+` también).
fn percent_decode(text: &str) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let src = text.as_bytes();
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        let pair = (src.get(i + 1).copied(), src.get(i + 2).copied());
        if let (b'%', (Some(a), Some(b))) = (src[i], pair) {
            if let (Some(a), Some(b)) = (hex(a), hex(b)) {
                out.push(a * 16 + b);
                i += 3;
                continue;
            }
        }
        out.push(src[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_selection() {
        assert_eq!(decode("a%20b%C3%B1+%zz", "url").unwrap(), "a bñ+%zz");
        assert_eq!(decode("aG9sYQ", "b64").unwrap(), "hola");
        assert_eq!(decode("aG9s\nYQ==", "b64").unwrap(), "hola");
        assert_eq!(decode("eyJhIjoiPz8_In0", "b64").unwrap(), r#"{"a":"???"}"#);
        assert!(decode("", "url").is_none());
        assert!(decode("***", "b64").is_none());
    }

    // {"alg":"HS256"} . {"sub":"ana"} y {"alg":"none"} . {"iss":"x"} sin firma.
    const A: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhbmEifQ.c2lnbmF0dXJl";
    const B: &str = "eyJhbGciOiJub25lIn0.eyJpc3MiOiJ4In0.";

    #[test]
    fn finds_every_jwt_once() {
        let text = format!("{{\"a\":\"{A}\",\"b\":\"{B}\",\"c\":\"{A}\",\"d\":\"eyX.y.z\"}}");
        let found = find_jwts(&text);
        let tokens: Vec<_> = found.iter().map(|j| j.token.as_str()).collect();
        assert_eq!(tokens, [A, B]);
        assert_eq!(found[0].label, "HS256  sub=ana  …bmF0dXJl");
    }

    #[test]
    fn right_click_without_selection_takes_the_whole_value() {
        let text = format!("Año: 1\nAuthorization: Bearer {A}\n\n{{\"u\":\"https://x.y/a?b=1\"}}");
        let at = |needle: &str| text[..text.find(needle).unwrap()].chars().count() + 3;
        let t = Target::new(&text, 0..0, Some(at("eyJzdWI")));
        assert_eq!((t.picked.as_str(), t.jwt_in_picked), (A, true));
        let t = Target::new(&text, 0..0, Some(at("https")));
        assert_eq!(as_url(&t.picked).as_deref(), Some("https://x.y/a?b=1"));
        assert_eq!(as_url("http://a/b\"").as_deref(), Some("http://a/b"));
        assert!(!t.jwt_in_picked && t.jwts.len() == 1, "ofrece los del texto");
    }

    #[test]
    fn a_selection_wins_over_the_pointer() {
        let t = Target::new("año nuevo", 1..3, Some(6));
        assert_eq!(t.picked, "ño");
        assert_eq!(Target::new("x", 5..9, Some(99)).picked, "x");
        assert_eq!(Target::new("", 0..0, Some(0)).picked, "");
    }

    #[test]
    fn preview_keeps_both_ends() {
        assert_eq!(preview("a\n b", 10), "a b");
        assert_eq!(preview("0123456789abcdefghij", 14), "01234…cdefghij");
    }
}
