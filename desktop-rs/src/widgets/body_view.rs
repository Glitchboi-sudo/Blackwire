//! Visor de mensajes HTTP (equivale a `http_view.py`): pestañas **Pretty · Raw ·
//! Hex · Render**, resaltado de sintaxis, búsqueda con navegación y menú
//! contextual.
//!
//! - Pretty reformatea JSON/XML; Raw queda crudo; Hex hace volcado hexadecimal;
//!   Render dibuja el HTML como un navegador, sin ejecutar nada (`web_render`).
//! - Es de solo lectura: el buffer que recibe el `TextEdit` es un `&str`, así
//!   que se puede seleccionar y copiar pero no alterar la evidencia.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{Color32, FontId, RichText};

use super::web_render::{Page, WebRender};

const HIGHLIGHT_BG: Color32 = Color32::from_rgb(0x9e, 0x6a, 0x03);
const HIGHLIGHT_FG: Color32 = Color32::from_rgb(0xff, 0xdf, 0x5d);
const CURRENT_BG: Color32 = Color32::from_rgb(0xff, 0xdf, 0x5d);
const CURRENT_FG: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x1a);

/// Qué contiene el texto: decide el resaltado y qué parte se reformatea.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Línea inicial + headers + línea en blanco + body.
    Message,
    /// Solo headers (`Nombre: valor`).
    Headers,
    /// Solo body.
    Body,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Pretty,
    Raw,
    Hex,
    Render,
}

struct RLine {
    text: String,
    size: f32,
    strong: bool,
    dim: bool,
}

struct Cache {
    key: CacheKey,
    display: String,
    job: LayoutJob,
    matches: Vec<(usize, usize)>,
    regex_error: Option<String>,
    /// `None` si no hay HTML que dibujar.
    page: Option<Page>,
    /// Versión simplificada, para cuando no hay Chromium.
    render: Vec<RLine>,
}

#[derive(PartialEq)]
struct CacheKey {
    text_hash: u64,
    url: Option<String>,
    mode: Mode,
    search: String,
    case_sensitive: bool,
    use_regex: bool,
    current: usize,
    theme_idx: usize,
    font_size: f32,
}

pub struct BodyView {
    mode: Mode,
    search: String,
    case_sensitive: bool,
    use_regex: bool,
    /// Coincidencia activa (índice) y si hay que desplazarse hasta ella.
    current: usize,
    scroll_to_match: bool,
    focus_search: bool,
    wrap: bool,
    /// Última selección no pisada por el clic derecho (rango de caracteres).
    selection: std::ops::Range<usize>,
    /// URL de la que salió el mensaje: resuelve las rutas relativas en Render.
    url: Option<String>,
    web: WebRender,
    cache: Option<Cache>,
}

impl BodyView {
    pub fn new() -> Self {
        Self {
            mode: Mode::Pretty,
            search: String::new(),
            case_sensitive: false,
            use_regex: false,
            current: 0,
            scroll_to_match: false,
            focus_search: false,
            wrap: true,
            selection: 0..0,
            url: None,
            web: WebRender::default(),
            cache: None,
        }
    }

    /// URL del mensaje que se va a mostrar.
    pub fn set_url(&mut self, url: &str) {
        if self.url.as_deref() != Some(url) {
            self.url = Some(url.to_string());
        }
    }

    /// Como [`Self::set_url`], tomada de la primera línea del request.
    pub fn set_url_from(&mut self, request: &str) {
        let line = request.lines().next().unwrap_or_default();
        self.set_url(line.split_whitespace().nth(1).unwrap_or_default());
    }

    /// Como [`Self::new`] pero abre en Raw (salidas que deben verse exactas).
    pub fn raw() -> Self {
        Self { mode: Mode::Raw, ..Self::new() }
    }

    /// Muestra un mensaje HTTP completo.
    pub fn show_message(&mut self, ui: &mut egui::Ui, text: &str) {
        self.show_with(ui, text, Kind::Message, |_, _| {});
    }

    /// Muestra `text`; `menu` añade acciones al menú contextual y recibe la
    /// selección (o todo el texto si no hay).
    pub fn show_with(
        &mut self,
        ui: &mut egui::Ui,
        text: &str,
        kind: Kind,
        menu: impl FnOnce(&mut egui::Ui, &str),
    ) {
        ui.push_id("body_view", |ui| self.contents(ui, text, kind, menu));
    }

    fn contents(
        &mut self,
        ui: &mut egui::Ui,
        text: &str,
        kind: Kind,
        menu: impl FnOnce(&mut egui::Ui, &str),
    ) {
        ui.set_max_width(ui.available_width());
        self.toolbar(ui);
        let font_size = egui::TextStyle::Monospace.resolve(ui.style()).size;
        self.refresh(text, kind, font_size);
        ui.separator();
        if self.mode == Mode::Render {
            let cache = self.cache.as_ref().expect("cache recién calculada");
            let drawn = cache.page.as_ref().is_some_and(|p| self.web.show(ui, p));
            // Con página pero sin texto, `web` ya explicó el motivo.
            if !drawn && (cache.page.is_none() || !cache.render.is_empty()) {
                render_ui(ui, &cache.render);
            }
            return;
        }

        let wrap = self.wrap && self.mode != Mode::Hex;
        let cache = self.cache.as_ref().expect("cache recién calculada");
        let mut layouter = |ui: &egui::Ui, _: &dyn egui::TextBuffer, width: f32| {
            let mut job = cache.job.clone();
            job.wrap.max_width = if wrap { width } else { f32::INFINITY };
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let scroll = if wrap {
            egui::ScrollArea::vertical()
        } else {
            egui::ScrollArea::both()
        };
        let mut open_find = false;
        let mut toggle_wrap = false;
        scroll.auto_shrink([false, false]).show(ui, |ui| {
            let mut buffer = cache.display.as_str();
            let out = egui::TextEdit::multiline(&mut buffer)
                .font(egui::TextStyle::Monospace)
                .desired_width(f32::INFINITY)
                .layouter(&mut layouter)
                .show(ui);
            let resp = &out.response;

            if self.scroll_to_match {
                self.scroll_to_match = false;
                if let Some((start, _)) = cache.matches.get(self.current) {
                    let index = cache.display[..*start].chars().count();
                    let rect = out.galley.pos_from_cursor(CCursor::new(index));
                    ui.scroll_to_rect(
                        rect.translate(out.galley_pos.to_vec2()),
                        Some(egui::Align::Center),
                    );
                }
            }
            // El clic derecho colapsa la selección del TextEdit antes de abrir
            // el menú: conservar la anterior.
            let secondary = ui.input(|i| {
                i.pointer.secondary_down()
                    || i.pointer.button_released(egui::PointerButton::Secondary)
            });
            if !secondary && !resp.context_menu_opened() {
                self.selection = out
                    .cursor_range
                    .map(|r| r.as_sorted_char_range())
                    .map_or(0..0, |r| r.start.into()..r.end.into());
            }
            if (resp.has_focus() || resp.hovered())
                && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F))
            {
                open_find = true;
            }
            let selection = self.selection.clone();
            resp.context_menu(|ui| {
                let picked = char_slice(&cache.display, selection.clone());
                if ui
                    .add_enabled(!picked.is_empty(), egui::Button::new("Copiar"))
                    .clicked()
                {
                    ui.ctx().copy_text(picked.to_string());
                    ui.close();
                }
                if ui.button("Copiar todo").clicked() {
                    ui.ctx().copy_text(cache.display.clone());
                    ui.close();
                }
                ui.separator();
                menu(ui, if picked.is_empty() { &cache.display } else { picked });
                ui.separator();
                if ui.button("Buscar…  Ctrl+F").clicked() {
                    open_find = true;
                    ui.close();
                }
                let mut on = self.wrap;
                if ui.checkbox(&mut on, "Ajuste de línea").clicked() {
                    toggle_wrap = true;
                    ui.close();
                }
            });
        });
        if toggle_wrap {
            self.wrap = !self.wrap;
        }
        self.focus_search |= open_find;
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            for (m, label) in [
                (Mode::Pretty, "Pretty"),
                (Mode::Raw, "Raw"),
                (Mode::Hex, "Hex"),
                (Mode::Render, "Render"),
            ] {
                if ui.add(egui::Button::selectable(self.mode == m, label)).clicked() {
                    self.mode = m;
                    self.current = 0;
                    self.selection = 0..0;
                }
            }
            if self.mode == Mode::Render {
                return;
            }
            ui.separator();
            let input = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Buscar… (Enter: siguiente)")
                    .desired_width(150.0),
            );
            if std::mem::take(&mut self.focus_search) {
                input.request_focus();
            }
            if input.changed() {
                self.current = 0;
                self.scroll_to_match = true;
            }
            let (total, error) = self
                .cache
                .as_ref()
                .map_or((0, None), |c| (c.matches.len(), c.regex_error.clone()));
            let mut step = 0isize;
            if input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                step = if ui.input(|i| i.modifiers.shift) { -1 } else { 1 };
                input.request_focus();
            }
            ui.checkbox(&mut self.case_sensitive, "Aa")
                .on_hover_text("Distinguir mayúsculas (con regex siempre distingue)");
            ui.checkbox(&mut self.use_regex, ".*")
                .on_hover_text("Interpretar la búsqueda como expresión regular");
            if self.search.is_empty() {
                return;
            }
            if ui.small_button("▲").on_hover_text("Buscar anterior").clicked() {
                step = -1;
            }
            if ui.small_button("▼").on_hover_text("Buscar siguiente").clicked() {
                step = 1;
            }
            if step != 0 && total > 0 {
                self.current =
                    (self.current as isize + step).rem_euclid(total as isize) as usize;
                self.scroll_to_match = true;
            }
            match error {
                Some(e) => {
                    ui.colored_label(crate::theme::current().red, "regex inválida")
                        .on_hover_text(e);
                }
                None => {
                    let n = if total == 0 { 0 } else { self.current.min(total - 1) + 1 };
                    ui.weak(format!("{n}/{total}"));
                }
            }
        });
    }

    fn refresh(&mut self, text: &str, kind: Kind, font_size: f32) {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        kind.hash(&mut hasher);
        let key = CacheKey {
            text_hash: hasher.finish(),
            url: self.url.clone(),
            mode: self.mode,
            search: self.search.clone(),
            case_sensitive: self.case_sensitive,
            use_regex: self.use_regex,
            current: self.current,
            theme_idx: crate::theme::current_index(),
            font_size,
        };
        if self.cache.as_ref().is_some_and(|c| c.key == key) {
            return;
        }
        if self.cache.as_ref().is_some_and(|c| c.key.text_hash != key.text_hash) {
            self.selection = 0..0;
        }

        let theme = crate::theme::current();
        let mut cache = Cache {
            key,
            display: String::new(),
            job: LayoutJob::default(),
            matches: Vec::new(),
            regex_error: None,
            page: None,
            render: Vec::new(),
        };
        if self.mode == Mode::Render {
            let (head, body) = match kind {
                Kind::Message => split_message(text).unwrap_or(("", "")),
                _ => ("", text),
            };
            cache.page = Page::new(head, body, self.url.as_deref());
            if cache.page.is_some() {
                cache.render = html_preview(body);
            }
        } else {
            cache.display = match self.mode {
                Mode::Pretty => pretty(text, kind),
                Mode::Hex => hexdump(text),
                _ => text.to_string(),
            };
            (cache.matches, cache.regex_error) = find_matches(
                &cache.display,
                &self.search,
                self.case_sensitive,
                self.use_regex,
            );
            let styles = match self.mode {
                Mode::Hex => Vec::new(),
                _ => syntax_spans(&cache.display, theme, kind),
            };
            cache.job = search_job(
                &cache.display,
                &styles,
                theme.txt2,
                font_size,
                &cache.matches,
                self.current,
            );
        }
        self.cache = Some(cache);
    }
}

impl Default for BodyView {
    fn default() -> Self {
        Self::new()
    }
}

fn render_ui(ui: &mut egui::Ui, lines: &[RLine]) {
    // Lienzo claro independiente del tema: el HTML suele asumir fondo blanco.
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new()
            .fill(Color32::from_rgb(0xfa, 0xfa, 0xfa))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if lines.is_empty() {
                    ui.colored_label(
                        Color32::from_rgb(0x77, 0x77, 0x77),
                        "Sin contenido HTML para renderizar",
                    );
                }
                for ln in lines {
                    let gray = if ln.dim { 0x88 } else { 0x1a };
                    let mut t = RichText::new(&ln.text)
                        .size(ln.size)
                        .color(Color32::from_gray(gray));
                    if ln.strong {
                        t = t.strong();
                    }
                    ui.label(t);
                }
            });
    });
}

/// Subcadena por índices de carácter (los que usa el cursor de egui).
fn char_slice(text: &str, range: std::ops::Range<usize>) -> &str {
    let byte = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    if range.start >= range.end { "" } else { &text[byte(range.start)..byte(range.end)] }
}

/// Separa head y body en la primera línea en blanco (LF o CRLF).
pub fn split_message(text: &str) -> Option<(&str, &str)> {
    let lf = text.find("\n\n").map(|i| (i, 2));
    let crlf = text.find("\r\n\r\n").map(|i| (i, 4));
    let (at, len) = match (lf, crlf) {
        (Some(a), Some(b)) => if a.0 < b.0 { a } else { b },
        (a, b) => a.or(b)?,
    };
    Some((&text[..at], &text[at + len..]))
}

fn pretty(text: &str, kind: Kind) -> String {
    match kind {
        Kind::Headers => text.to_string(),
        Kind::Body => pretty_body(text).unwrap_or_else(|| text.to_string()),
        Kind::Message => split_message(text)
            .and_then(|(head, body)| Some(format!("{head}\n\n{}", pretty_body(body)?)))
            .unwrap_or_else(|| text.to_string()),
    }
}

/// JSON indentado o XML bien formado; `None` si no es ninguno de los dos.
pub fn pretty_body(body: &str) -> Option<String> {
    match body.trim_start().chars().next()? {
        '{' | '[' => {
            let value: serde_json::Value = serde_json::from_str(body).ok()?;
            serde_json::to_string_pretty(&value).ok()
        }
        '<' => pretty_xml(body),
        _ => None,
    }
}

fn pretty_xml(body: &str) -> Option<String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(body);
    let mut writer = quick_xml::Writer::new_with_indent(Vec::new(), ' ', 2);
    let mut depth = 0i32;
    let mut elements = 0;
    loop {
        match reader.read_event().ok()? {
            Event::Eof => break,
            // Los espacios entre etiquetas los pone el indentado.
            Event::Text(t) if t.trim().is_empty() => {}
            ev => {
                match &ev {
                    Event::Start(_) => depth += 1,
                    Event::End(_) => depth -= 1,
                    _ => {}
                }
                elements += i32::from(matches!(ev, Event::Start(_) | Event::Empty(_)));
                writer.write_event(ev).ok()?;
            }
        }
    }
    // Etiquetas sin cerrar (HTML suelto): no es XML, dejarlo como está.
    if depth != 0 || elements == 0 {
        return None;
    }
    String::from_utf8(writer.into_inner()).ok()
}

/// Volcado hex (offset · bytes · ASCII), 16 bytes por línea.
fn hexdump(text: &str) -> String {
    let data = text.as_bytes();
    let mut out = String::new();
    for (i, chunk) in data.chunks(16).enumerate() {
        let mut hex = String::new();
        for b in chunk {
            hex.push_str(&format!("{b:02x} "));
        }
        while hex.len() < 48 {
            hex.push(' ');
        }
        let ascii: String = chunk
            .iter()
            .map(|&b| if (32..127).contains(&b) { b as char } else { '.' })
            .collect();
        out.push_str(&format!("{:08x}  {} {}\n", i * 16, hex, ascii));
    }
    out
}

/// Rangos de bytes de todos los matches; con regex inválido devuelve el error y ningún match.
fn find_matches(
    text: &str,
    search: &str,
    case_sensitive: bool,
    use_regex: bool,
) -> (Vec<(usize, usize)>, Option<String>) {
    if search.is_empty() {
        return (Vec::new(), None);
    }
    let pattern = if use_regex {
        search.to_string()
    } else {
        regex::escape(search)
    };
    match regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive && !use_regex)
        .build()
    {
        Ok(re) => (
            re.find_iter(text)
                .filter(|m| !m.is_empty())
                .map(|m| (m.start(), m.end()))
                .collect(),
            None,
        ),
        Err(err) => (Vec::new(), Some(err.to_string())),
    }
}

/// Colores del tema para el resaltado.
struct Palette {
    method: Color32,
    url: Color32,
    http: Color32,
    header_name: Color32,
    header_value: Color32,
    key: Color32,
    string: Color32,
    number: Color32,
    literal: Color32,
}

fn palette(t: &crate::theme::Theme) -> Palette {
    Palette {
        method: t.purple,
        url: t.accent,
        http: t.txt3,
        header_name: t.cyan,
        header_value: t.txt2,
        key: t.accent,
        string: t.green,
        number: t.orange,
        literal: t.purple,
    }
}

/// Spans (inicio, fin, color) de sintaxis, ordenados y sin solaparse.
fn syntax_spans(
    text: &str,
    theme: &crate::theme::Theme,
    kind: Kind,
) -> Vec<(usize, usize, Color32)> {
    let p = palette(theme);
    let mut spans: Vec<(usize, usize, Color32)> = Vec::new();
    let mut off = 0usize;
    let mut in_body = kind == Kind::Body;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if in_body {
            json_spans(trimmed, off, &p, &mut spans);
        } else if trimmed.trim().is_empty() {
            in_body = true;
        } else if i == 0 && kind == Kind::Message {
            if trimmed.starts_with("HTTP/") || trimmed.starts_with("HTTP ") {
                if let Some(code) = trimmed
                    .split_whitespace()
                    .nth(1)
                    .and_then(|c| c.parse::<i64>().ok())
                {
                    let col = crate::theme::status_color(code);
                    let cs = code.to_string();
                    if let Some(pos) = trimmed.find(&cs) {
                        spans.push((off + pos, off + pos + cs.len(), col));
                    }
                } else {
                    spans.push((off, off + trimmed.len(), p.http));
                }
            } else {
                let mut it = trimmed.split_whitespace();
                if let (Some(m), Some(u)) = (it.next(), it.next()) {
                    let ms = 0;
                    spans.push((off + ms, off + ms + m.len(), p.method));
                    if let Some(rest) = trimmed.get(m.len()..) {
                        if let Some(us) = rest.find(u) {
                            let us = m.len() + us;
                            spans.push((off + us, off + us + u.len(), p.url));
                        }
                    }
                }
            }
        } else if let Some(colon) = trimmed.find(':') {
            spans.push((off, off + colon, p.header_name));
            spans.push((off + colon, off + trimmed.len(), p.header_value));
        }
        off += line.len();
    }
    spans
}

/// Resalta tokens JSON dentro de una línea: claves, strings, números y literales.
fn json_spans(line: &str, base: usize, p: &Palette, out: &mut Vec<(usize, usize, Color32)>) {
    let b = line.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        let c = b[i];
        if c == b'"' {
            let start = i;
            i += 1;
            while i < n {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let end = i.min(n);
            let mut j = end;
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let is_key = j < n && b[j] == b':';
            out.push((
                base + start,
                base + end,
                if is_key { p.key } else { p.string },
            ));
        } else if c.is_ascii_digit() || (c == b'-' && i + 1 < n && b[i + 1].is_ascii_digit()) {
            let start = i;
            i += 1;
            while i < n
                && (b[i].is_ascii_digit()
                    || matches!(b[i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                i += 1;
            }
            out.push((base + start, base + i, p.number));
        } else if line.get(i..).is_some_and(|r| r.starts_with("true")) {
            out.push((base + i, base + i + 4, p.literal));
            i += 4;
        } else if line.get(i..).is_some_and(|r| r.starts_with("false")) {
            out.push((base + i, base + i + 5, p.literal));
            i += 5;
        } else if line.get(i..).is_some_and(|r| r.starts_with("null")) {
            out.push((base + i, base + i + 4, p.literal));
            i += 4;
        } else {
            i += 1;
        }
    }
}

/// LayoutJob combinando color base, sintaxis y búsqueda (esta gana). `styles`
/// y `ranges` van ordenados: un solo recorrido, lineal en el tamaño del texto.
fn search_job(
    text: &str,
    styles: &[(usize, usize, Color32)],
    base_color: Color32,
    size: f32,
    ranges: &[(usize, usize)],
    current: usize,
) -> LayoutJob {
    let mut bounds: Vec<usize> = vec![0, text.len()];
    bounds.extend(styles.iter().flat_map(|(s, e, _)| [*s, *e]));
    bounds.extend(ranges.iter().flat_map(|(s, e)| [*s, *e]));
    bounds.retain(|b| *b <= text.len() && text.is_char_boundary(*b));
    bounds.sort_unstable();
    bounds.dedup();

    let current = current.min(ranges.len().saturating_sub(1));
    let (mut si, mut ri) = (0, 0);
    let mut job = LayoutJob::default();
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        while styles.get(si).is_some_and(|s| s.1 <= a) {
            si += 1;
        }
        while ranges.get(ri).is_some_and(|r| r.1 <= a) {
            ri += 1;
        }
        let mut fmt = TextFormat::simple(FontId::monospace(size), base_color);
        if ranges.get(ri).is_some_and(|r| r.0 <= a) {
            (fmt.background, fmt.color) = if ri == current {
                (CURRENT_BG, CURRENT_FG)
            } else {
                (HIGHLIGHT_BG, HIGHLIGHT_FG)
            };
        } else if let Some(s) = styles.get(si).filter(|s| s.0 <= a) {
            fmt.color = s.2;
        }
        job.append(&text[a..b], 0.0, fmt);
    }
    job
}

/// Texto resaltado para los editores (`CodeEditor`).
pub fn highlight_job(text: &str, kind: Kind, size: f32) -> LayoutJob {
    let theme = crate::theme::current();
    search_job(text, &syntax_spans(text, theme, kind), theme.txt, size, &[], 0)
}

/// Vista previa HTML segura: quita script/style, decodifica entidades y mapea
/// etiquetas básicas a líneas con tamaño/negrita. Sin ejecutar JS ni pedir red.
fn html_preview(html: &str) -> Vec<RLine> {
    let mut cleaned = html.to_string();
    for pat in [
        r"(?is)<script\b[^>]*>.*?</script>",
        r"(?is)<style\b[^>]*>.*?</style>",
        r"(?is)<title\b[^>]*>.*?</title>",
        r"(?s)<!--.*?-->",
    ] {
        if let Ok(re) = regex::RegexBuilder::new(pat).build() {
            cleaned = re.replace_all(&cleaned, "").to_string();
        }
    }

    let re_tag = regex::Regex::new(r"(?s)<[^>]*>").unwrap();
    let mut lines: Vec<RLine> = Vec::new();
    let mut cur = String::new();
    let mut cur_size = 14.0f32;
    let mut cur_strong = false;
    let mut pos = 0;

    for m in re_tag.find_iter(&cleaned) {
        if m.start() > pos {
            cur.push_str(&decode_entities(&cleaned[pos..m.start()]));
        }
        let tag = m.as_str().to_lowercase();
        let closing = tag.starts_with("</");
        let name: String = tag
            .trim_start_matches('<')
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if matches!(
            name.as_str(),
            "br" | "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
        ) {
            flush_lines(&mut lines, &mut cur, cur_size, cur_strong);
            if name == "li" && !closing {
                cur.push_str("• ");
            }
        }
        if !closing {
            match name.as_str() {
                "h1" => {
                    cur_size = 24.0;
                    cur_strong = true;
                }
                "h2" => {
                    cur_size = 21.0;
                    cur_strong = true;
                }
                "h3" => {
                    cur_size = 18.0;
                    cur_strong = true;
                }
                "h4" | "h5" | "h6" => {
                    cur_size = 16.0;
                    cur_strong = true;
                }
                "strong" | "b" => cur_strong = true,
                _ => {}
            }
        } else {
            match name.as_str() {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    cur_size = 14.0;
                    cur_strong = false;
                }
                "strong" | "b" => cur_strong = false,
                _ => {}
            }
        }
        pos = m.end();
    }
    if pos < cleaned.len() {
        cur.push_str(&decode_entities(&cleaned[pos..]));
    }
    flush_lines(&mut lines, &mut cur, cur_size, cur_strong);
    lines
}

fn flush_lines(lines: &mut Vec<RLine>, cur: &mut String, size: f32, strong: bool) {
    for part in cur.split('\n') {
        let t = part.trim();
        if !t.is_empty() {
            lines.push(RLine {
                text: t.to_string(),
                size: size.max(13.0),
                strong,
                dim: false,
            });
        }
    }
    cur.clear();
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        // Al final: `&amp;lt;` es el texto `&lt;`, no `<`.
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_keeps_key_order_and_big_integers() {
        let out = pretty_body(r#"{"z":123456789012345678901234567890,"a":1}"#).unwrap();
        assert!(out.find("\"z\"").unwrap() < out.find("\"a\"").unwrap());
        assert!(out.contains("123456789012345678901234567890"));
    }

    #[test]
    fn pretty_message_only_touches_the_body() {
        let out = pretty("POST /x HTTP/1.1\nA: {1}\n\n{\"a\":1}", Kind::Message);
        assert_eq!(out, "POST /x HTTP/1.1\nA: {1}\n\n{\n  \"a\": 1\n}");
    }

    #[test]
    fn xml_is_indented_but_loose_html_is_not() {
        let xml = pretty_body("<a><b x=\"1\">t &amp; u</b><c/></a>").unwrap();
        assert_eq!(xml, "<a>\n  <b x=\"1\">t &amp; u</b>\n  <c/>\n</a>");
        assert!(pretty_body("<html><br><p>hola</html>").is_none());
        assert!(pretty_body("<p>sin cerrar").is_none());
    }

    #[test]
    fn split_accepts_lf_and_crlf() {
        assert_eq!(split_message("a\r\nb\r\n\r\nc\n\nd"), Some(("a\r\nb", "c\n\nd")));
        assert_eq!(split_message("a\n\nb"), Some(("a", "b")));
        assert_eq!(split_message("a"), None);
    }

    #[test]
    fn job_covers_the_whole_text() {
        let text = "HTTP 200\nX-ñ: ü\n\n{\"k\": [1, true, \"ñ\"]}";
        let theme = crate::theme::current();
        let spans = syntax_spans(text, theme, Kind::Message);
        assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0), "spans solapados");
        let (hits, _) = find_matches(text, "ñ", false, false);
        assert_eq!(hits.len(), 2);
        let job = search_job(text, &spans, theme.txt, 12.0, &hits, 1);
        assert_eq!(job.text, text);
        assert!(job.sections.iter().any(|s| s.format.background == CURRENT_BG));
    }

    #[test]
    fn char_slice_uses_characters() {
        assert_eq!(char_slice("añb", 1..2), "ñ");
        assert_eq!(char_slice("añb", 2..99), "b");
        assert_eq!(char_slice("añb", 2..1), "");
    }

    #[test]
    fn blocked_iframes_still_show_their_fallback_text() {
        let lines = html_preview("<iframe src=/x>Request unsuccessful. ID: 1</iframe>");
        assert_eq!(lines[0].text, "Request unsuccessful. ID: 1");
        assert!(html_preview("<head><script src=a></script></head>").is_empty());
    }

    #[test]
    fn preview_never_shows_scripts() {
        let lines = html_preview("<script>alert(1)</script><h1>T</h1>&amp;lt;b");
        let text: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(text, ["T", "&lt;b"]);
    }
}
