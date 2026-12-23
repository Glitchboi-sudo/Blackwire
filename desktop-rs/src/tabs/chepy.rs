//! Tab Decoder: recetas Chepy vía backend (/api/chepy/*) y JWT local
//! (decodificar, recomponer, firmar y verificar HS256).

use std::sync::mpsc::{Receiver, channel};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};

use crate::ctx::{AppCtx, TabAction};
use crate::models::{ChepyBakeResult, ChepyCatalog};
use crate::widgets::{Axis, BodyView, CodeEditor, Highlight, Kind, split};

use super::Tab;
use super::webhook_site::take;

type Rx<T> = Receiver<Result<T, String>>;

const JWT_ATTACKS: &[(&str, &str, Option<&str>)] = &[
    (
        "1. Algorithm Confusion (alg=none)",
        "Cambia el campo \"alg\" del header a \"none\" y elimina la firma. Algunas \
         implementaciones no verifican la firma cuando alg es none.",
        Some("{\"alg\": \"none\", \"typ\": \"JWT\"}"),
    ),
    (
        "2. Key Confusion (RS256 → HS256)",
        "Cambia \"alg\" de RS256 (asimétrico) a HS256 (simétrico). Si el servidor usa la \
         clave pública como secret HMAC, puedes forjar firmas.",
        None,
    ),
    (
        "3. Weak Secret Brute Force",
        "Si se usa HS256/HS512 con un secret débil, la firma puede romperse offline. \
         Usa hashcat (-m 16500) o jwt_tool.",
        None,
    ),
    (
        "4. JKU/X5U Header Injection",
        "Añade headers \"jku\" (JWK Set URL) o \"x5u\" (X.509 URL) apuntando a claves \
         controladas por el atacante. Si no se validan, el servidor puede aceptar tokens forjados.",
        None,
    ),
    (
        "5. Kid Header Injection",
        "El parámetro \"kid\" (Key ID) puede explotarse para path traversal o SQL injection \
         si se usa sin sanitizar en la búsqueda de la clave.",
        None,
    ),
];

const JWT_TIME_CLAIMS: &[(&str, &str)] = &[
    ("exp", "Expira"),
    ("iat", "Emitido (iat)"),
    ("nbf", "No antes (nbf)"),
    ("auth_time", "Auth time"),
];

#[derive(PartialEq, Eq, Clone, Copy)]
enum SubTab {
    Cipher,
    Jwt,
}

/// Valor como texto, sin comillas si ya es una cadena.
fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// Operación de la receta: schema del catálogo + valores de args editados.
struct RecipeOp {
    name: String,
    label: String,
    params: Vec<Value>,
    args: Map<String, Value>,
}

impl RecipeOp {
    fn from_catalog(op: &Value) -> Option<Self> {
        let name = op["name"].as_str()?.to_string();
        let label = op["label"].as_str().unwrap_or(&name).to_string();
        let params = op["params"].as_array().cloned().unwrap_or_default();
        let args = params
            .iter()
            .filter_map(|p| {
                let default = p.get("default").cloned().unwrap_or_else(|| json!(""));
                Some((p["name"].as_str()?.to_string(), default))
            })
            .collect();
        Some(Self { name, label, params, args })
    }
}

#[derive(Clone, Copy)]
enum StepAction {
    Up(usize),
    Down(usize),
    Remove(usize),
}

pub struct ChepyTab {
    sub: SubTab,
    catalog: Option<ChepyCatalog>,
    catalog_rx: Option<Rx<ChepyCatalog>>,
    catalog_error: Option<String>,
    op_filter: String,
    recipe: Vec<RecipeOp>,
    input: String,
    /// Último resultado: salida exacta o error.
    output: Option<Result<String, String>>,
    bake_rx: Option<Rx<ChepyBakeResult>>,
    out_view: BodyView,
    fracs: [f32; 3],
    jwt: Jwt,
}

impl ChepyTab {
    pub fn new() -> Self {
        Self {
            sub: SubTab::Cipher,
            catalog: None,
            catalog_rx: None,
            catalog_error: None,
            op_filter: String::new(),
            recipe: Vec::new(),
            input: String::new(),
            output: None,
            bake_rx: None,
            // Raw: Pretty reescribiría una salida que sea JSON.
            out_view: BodyView::raw(),
            fracs: [0.22, 0.42, 0.42],
            jwt: Jwt::default(),
        }
    }

    fn load_catalog(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.catalog_rx = Some(rx);
        self.catalog_error = None;
        crate::bridge::fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/chepy/operations").await })
        });
    }

    fn bake(&mut self, ctx: &AppCtx) {
        let recipe = self.recipe.iter();
        let ops: Vec<Value> =
            recipe.map(|op| json!({ "name": op.name, "args": op.args })).collect();
        let body = json!({ "input": self.input, "operations": ops });
        let (tx, rx) = channel();
        self.bake_rx = Some(rx);
        crate::bridge::fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.post("/api/chepy/bake", &body).await })
        });
    }

    fn cipher_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let nothing = self.catalog.is_none() && self.catalog_rx.is_none();
        if nothing && self.catalog_error.is_none() {
            self.load_catalog(ctx);
        }
        let [mut a, mut b, mut c] = self.fracs;
        split(ui, "catalog", Axis::Horizontal, &mut a, 0.22, 140.0, |left, rest| {
            self.catalog_ui(left, ctx);
            split(
                rest,
                "recipe",
                Axis::Horizontal,
                &mut b,
                0.42,
                180.0,
                |mid, right| {
                    self.recipe_ui(mid);
                    split(
                        right,
                        "io",
                        Axis::Vertical,
                        &mut c,
                        0.42,
                        70.0,
                        |top, bottom| {
                            self.input_ui(top);
                            self.output_ui(bottom, ctx);
                        },
                    );
                },
            );
        });
        self.fracs = [a, b, c];
    }

    fn catalog_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.strong("Operaciones");
        ui.add(
            egui::TextEdit::singleline(&mut self.op_filter)
                .hint_text("Buscar operación…")
                .desired_width(f32::INFINITY),
        );
        if let Some(e) = &self.catalog_error {
            ui.colored_label(crate::theme::current().red, e);
            if ui.button("Reintentar").clicked() {
                self.load_catalog(ctx);
            }
            return;
        }
        let Some(catalog) = &self.catalog else {
            ui.spinner();
            return;
        };
        let query = self.op_filter.trim().to_lowercase();
        let mut picked = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (category, ops) in &catalog.operations {
                let ops = ops.as_array().map(Vec::as_slice).unwrap_or_default();
                let hit = |op: &&Value| {
                    [&op["name"], &op["label"]]
                        .iter()
                        .any(|v| text(v).to_lowercase().contains(&query))
                };
                let ops: Vec<&Value> = ops.iter().filter(hit).collect();
                if ops.is_empty() {
                    continue;
                }
                // Buscando se despliegan todas las categorías con resultados.
                egui::CollapsingHeader::new(category)
                    .id_salt(("chepy_category", category))
                    .open((!query.is_empty()).then_some(true))
                    .show(ui, |ui| {
                        for op in ops {
                            let label = op["label"].as_str().or(op["name"].as_str());
                            let label = format!("+ {}", label.unwrap_or("?"));
                            if ui.selectable_label(false, label).clicked() {
                                picked = RecipeOp::from_catalog(op);
                            }
                        }
                    });
            }
        });
        self.recipe.extend(picked);
    }

    fn recipe_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Receta");
            ui.weak(format!("{} pasos", self.recipe.len()));
            let clear = egui::Button::new("Limpiar receta");
            if ui.add_enabled(!self.recipe.is_empty(), clear).clicked() {
                self.recipe.clear();
            }
        });
        if self.recipe.is_empty() {
            ui.weak("Agrega operaciones del panel izquierdo para armar la receta.");
        }
        let mut action = None;
        let last = self.recipe.len().saturating_sub(1);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (i, op) in self.recipe.iter_mut().enumerate() {
                ui.push_id(i, |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        action = step_ui(ui, i, last, op).or(action);
                    });
                });
            }
        });
        match action {
            Some(StepAction::Up(i)) => self.recipe.swap(i, i - 1),
            Some(StepAction::Down(i)) => self.recipe.swap(i, i + 1),
            Some(StepAction::Remove(i)) => {
                self.recipe.remove(i);
            }
            None => {}
        }
    }

    fn input_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Input");
            let clear = egui::Button::new("Limpiar");
            if ui.add_enabled(!self.input.is_empty(), clear).clicked() {
                self.input.clear();
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("chepy_input")
            .auto_shrink([false, false])
            .show(ui, |ui| CodeEditor::new(&mut self.input).desired_rows(6).show(ui));
    }

    fn output_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let baking = self.bake_rx.is_some();
        ui.horizontal(|ui| {
            // Sin operaciones devuelve la entrada tal cual, como el original.
            if ui.add_enabled(!baking, egui::Button::new("Bake")).clicked() {
                self.bake(ctx);
            }
            ui.strong("Output");
            if let Some(Ok(output)) = &self.output {
                if ui.button("Copiar").clicked() {
                    ui.ctx().copy_text(output.clone());
                }
            }
        });
        if baking {
            ui.weak("Procesando…");
            return;
        }
        match &self.output {
            Some(Ok(output)) => {
                self.out_view.show_with(ui, output, Kind::Body, |_| {});
            }
            Some(Err(e)) => {
                ui.colored_label(crate::theme::current().red, format!("Error: {e}"));
            }
            None => {
                ui.weak("Pulsa Bake para ver el resultado.");
            }
        }
    }
}

fn step_ui(
    ui: &mut egui::Ui,
    i: usize,
    last: usize,
    op: &mut RecipeOp,
) -> Option<StepAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.colored_label(crate::theme::current().accent, (i + 1).to_string());
        ui.strong(&op.label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (icon, hint, on, step) in [
                ("✕", "Quitar", true, StepAction::Remove(i)),
                ("▼", "Bajar paso", i < last, StepAction::Down(i)),
                ("▲", "Subir paso", i > 0, StepAction::Up(i)),
            ] {
                let button = ui.add_enabled(on, egui::Button::new(icon));
                if button.on_hover_text(hint).clicked() {
                    action = Some(step);
                }
            }
        });
    });
    let RecipeOp { params, args, .. } = op;
    for param in params.iter() {
        param_ui(ui, param, args);
    }
    action
}

/// Editor de un argumento según su schema
/// (`{name, type: string|select|boolean, default, label, options}`).
fn param_ui(ui: &mut egui::Ui, schema: &Value, args: &mut Map<String, Value>) {
    let Some(name) = schema["name"].as_str() else { return };
    let Some(value) = args.get_mut(name) else { return };
    ui.horizontal(|ui| {
        ui.weak(schema["label"].as_str().unwrap_or(name));
        match schema["type"].as_str().unwrap_or("string") {
            "select" => {
                let options = schema["options"].as_array().cloned().unwrap_or_default();
                egui::ComboBox::from_id_salt(name).selected_text(text(value)).show_ui(
                    ui,
                    |ui| {
                        for option in options {
                            let option = option.get("value").cloned().unwrap_or(option);
                            let label = text(&option);
                            ui.selectable_value(value, option, label);
                        }
                    },
                );
            }
            "boolean" | "checkbox" => {
                let mut on = value.as_bool().unwrap_or(false);
                if ui.checkbox(&mut on, "").changed() {
                    *value = Value::Bool(on);
                }
            }
            _ => {
                let mut edited = text(value);
                let edit = egui::TextEdit::singleline(&mut edited).desired_width(180.0);
                if ui.add(edit).changed() {
                    *value = Value::String(edited);
                }
            }
        }
    });
}

impl Tab for ChepyTab {
    fn tick(&mut self, _ctx: &AppCtx) {
        match take(&mut self.catalog_rx) {
            Some(Ok(catalog)) => self.catalog = Some(catalog),
            Some(Err(e)) => self.catalog_error = Some(e),
            None => {}
        }
        if let Some(result) = take(&mut self.bake_rx) {
            self.output = Some(result.and_then(|r| match r.error {
                Some(e) => Err(e),
                None => Ok(r.output.unwrap_or_default()),
            }));
        }
    }

    fn on_action(&mut self, action: &TabAction) {
        match action {
            TabAction::SendToCipher(text) => {
                self.input = text.clone();
                self.sub = SubTab::Cipher;
            }
            TabAction::SendToJwt(token) => {
                self.jwt.token = token.clone();
                self.jwt.decode();
                self.sub = SubTab::Jwt;
            }
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.sub, SubTab::Cipher, "Cipher");
            ui.selectable_value(&mut self.sub, SubTab::Jwt, "JWT");
        });
        ui.separator();
        match self.sub {
            SubTab::Cipher => self.cipher_ui(ui, ctx),
            SubTab::Jwt => self.jwt.ui(ui),
        }
    }
}

// --- JWT ---

/// Lo que se muestra de los claims; se recalcula solo si cambia el texto.
#[derive(Default)]
struct Claims {
    source: (String, String),
    alg: Option<String>,
    times: Vec<(&'static str, String)>,
    exp: Option<f64>,
}

impl Claims {
    fn parse(header: &str, payload: &str) -> Self {
        let json = |raw| serde_json::from_str::<Value>(raw).unwrap_or(Value::Null);
        let (h, p) = (json(header), json(payload));
        let times = JWT_TIME_CLAIMS.iter().filter_map(|(key, label)| {
            Some((*label, format_epoch(number(&p[*key])? as i64)))
        });
        Self {
            source: (header.into(), payload.into()),
            alg: h.is_object().then(|| h.get("alg").map_or("?".into(), text)),
            times: times.collect(),
            exp: number(&p["exp"]),
        }
    }
}

/// Número de un claim; se aceptan los que llegan como texto.
fn number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| n.is_finite())
}

fn now() -> f64 {
    let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    elapsed.map_or(0.0, |d| d.as_secs_f64())
}

#[derive(Default)]
struct Jwt {
    token: String,
    header: String,
    payload: String,
    signature: String,
    secret: String,
    /// Último mensaje y si es un error.
    message: Option<(String, bool)>,
    claims: Claims,
}

impl Jwt {
    fn decode(&mut self) {
        let Some((header, payload, signature)) = decode_jwt(self.token.trim()) else {
            self.message = Some(("token inválido".into(), true));
            return;
        };
        self.header = json_ascii(&header, true);
        self.payload = json_ascii(&payload, true);
        self.signature = signature;
        self.message = None;
    }

    fn encode(&mut self) {
        let parse = |raw: &str| {
            serde_json::from_str::<Value>(if raw.trim().is_empty() {
                "{}"
            } else {
                raw
            })
        };
        let (header, payload) = match (parse(&self.header), parse(&self.payload)) {
            (Ok(h), Ok(p)) => (h, p),
            (Err(e), _) | (_, Err(e)) => {
                let text = format!("header/payload no es JSON válido: {e}");
                self.message = Some((text, true));
                return;
            }
        };
        let secret = self.secret.as_bytes();
        if !secret.is_empty() && header["alg"] == "HS256" {
            self.token = sign_jwt(&header, &payload, secret);
            self.message = Some(("firmado con HS256".into(), false));
        } else {
            self.token = encode_jwt(&header, &payload, self.signature.trim());
            self.message = Some(("recompuesto (sin firmar)".into(), false));
        }
    }

    fn verify(&mut self) {
        let result = verify_jwt(self.token.trim(), self.secret.as_bytes());
        self.message = Some(match result {
            Ok(()) => ("Firma válida (HS256)".into(), false),
            Err(e) => (format!("Firma inválida: {e}"), true),
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            self.token_ui(ui);
            self.claims_ui(ui);
            let theme = crate::theme::current();
            ui.columns(2, |cols| {
                let sides = [
                    ("Header", &mut self.header, theme.accent),
                    ("Payload", &mut self.payload, theme.green),
                ];
                for (ui, (label, value, color)) in cols.iter_mut().zip(sides) {
                    ui.colored_label(color, label);
                    CodeEditor::new(value)
                        .highlight(Highlight::Body)
                        .desired_rows(10)
                        .show(ui);
                }
            });
            ui.horizontal(|ui| {
                ui.colored_label(theme.orange, "Firma:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.signature)
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY),
                );
            });
            self.secret_ui(ui);
            ui.add_space(10.0);
            egui::CollapsingHeader::new("Ataques comunes de JWT").show(ui, |ui| {
                for (title, body, code) in JWT_ATTACKS {
                    ui.strong(*title);
                    ui.label(*body);
                    if let Some(code) = code {
                        ui.monospace(*code);
                    }
                    ui.add_space(6.0);
                }
            });
        });
    }

    fn token_ui(&mut self, ui: &mut egui::Ui) {
        ui.strong("Token JWT");
        ui.add(
            egui::TextEdit::multiline(&mut self.token)
                .font(egui::TextStyle::Monospace)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("eyJhbGci..."),
        );
        let theme = crate::theme::current();
        let parts: Vec<&str> = self.token.trim().split('.').collect();
        if let [header, payload, signature] = parts[..] {
            let mut job = egui::text::LayoutJob::default();
            let font = egui::FontId::monospace(11.0);
            for (part, color) in [
                (header, theme.accent),
                (".", theme.txt3),
                (payload, theme.green),
                (".", theme.txt3),
                (signature, theme.orange),
            ] {
                let format = egui::TextFormat::simple(font.clone(), color);
                job.append(part, 0.0, format);
            }
            job.wrap.break_anywhere = true;
            ui.label(job);
        }
        ui.horizontal(|ui| {
            if ui.button("Decodificar").clicked() {
                self.decode();
            }
            if ui.button("Recomponer").clicked() {
                self.encode();
            }
            if let Some((text, error)) = &self.message {
                ui.colored_label(if *error { theme.red } else { theme.green }, text);
            }
        });
    }

    fn claims_ui(&mut self, ui: &mut egui::Ui) {
        let source = &self.claims.source;
        if source.0 != self.header || source.1 != self.payload {
            self.claims = Claims::parse(&self.header, &self.payload);
        }
        let theme = crate::theme::current();
        ui.horizontal_wrapped(|ui| {
            if let Some(alg) = &self.claims.alg {
                let none = alg.eq_ignore_ascii_case("none");
                ui.colored_label(
                    if none { theme.red } else { theme.txt },
                    format!("alg={alg}{}", if none { "  ⚠ alg=none" } else { "" }),
                );
            }
            if let Some(exp) = self.claims.exp {
                if exp < now() {
                    ui.colored_label(theme.red, "· EXPIRADO");
                } else {
                    ui.colored_label(theme.green, "· vigente");
                }
            }
            for (label, time) in &self.claims.times {
                ui.weak(format!("{label}: {time}"));
            }
        });
    }

    fn secret_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Secret HS256:");
            ui.add(
                egui::TextEdit::singleline(&mut self.secret)
                    .password(true)
                    .desired_width(260.0)
                    .hint_text("(opcional) para firmar o verificar"),
            );
            let ready = !self.token.trim().is_empty() && !self.secret.is_empty();
            if ui.add_enabled(ready, egui::Button::new("Verificar firma")).clicked() {
                self.verify();
            }
        });
    }
}

/// Decodifica base64url con la tolerancia de `base64.b64decode` de Python:
/// admite los dos alfabetos, ignora lo que no pertenezca a ellos y los bits
/// sobrantes. `None` si faltan caracteres.
fn b64url_decode(data: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let mut bits = 0u32;
    let mut have = 0;
    let mut pads = 0;
    let padding = (4 - data.chars().count() % 4) % 4;
    for b in data.bytes().chain(std::iter::repeat_n(b'=', padding)) {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                pads += 1;
                continue;
            }
            _ => continue,
        };
        pads = 0;
        bits = bits << 6 | u32::from(value);
        have = (have + 1) % 4;
        match have {
            2 => out.push((bits >> 4) as u8),
            3 => out.push((bits >> 2) as u8),
            0 => out.push(bits as u8),
            _ => {}
        }
    }
    (have == 0 || (have >= 2 && have + pads >= 4)).then_some(out)
}

fn b64url_encode(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

/// JSON como lo escribe `json.dumps`: lo que no es ASCII, como `\uXXXX`.
fn json_ascii(value: &Value, pretty: bool) -> String {
    let json = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    };
    let mut out = String::new();
    for c in json.unwrap_or_default().chars() {
        if c < '\x7f' {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// (header, payload, firma) sin verificar nada.
pub fn decode_jwt(token: &str) -> Option<(Value, Value, String)> {
    let [header, payload, signature] = token.split('.').collect::<Vec<_>>()[..] else {
        return None;
    };
    let json = |part| {
        serde_json::from_str(&String::from_utf8_lossy(&b64url_decode(part)?)).ok()
    };
    Some((json(header)?, json(payload)?, signature.to_string()))
}

fn signing_input(header: &Value, payload: &Value) -> String {
    let part = |v| b64url_encode(json_ascii(v, false).as_bytes());
    format!("{}.{}", part(header), part(payload))
}

/// Reensambla el token; la firma se conserva como texto (vacía para alg=none).
fn encode_jwt(header: &Value, payload: &Value, signature: &str) -> String {
    format!("{}.{signature}", signing_input(header, payload))
}

/// Firma HS256.
fn sign_jwt(header: &Value, payload: &Value, secret: &[u8]) -> String {
    let input = signing_input(header, payload);
    let signature = b64url_encode(&hmac_sha256(secret, input.as_bytes()));
    format!("{input}.{signature}")
}

/// Verifica una firma HS256 sobre los bytes del token; ignora la expiración.
fn verify_jwt(token: &str, secret: &[u8]) -> Result<(), String> {
    let (input, signature) = token.rsplit_once('.').ok_or("no es un JWT")?;
    let (header, _, _) = decode_jwt(token).ok_or("no es un JWT")?;
    if header["alg"] != "HS256" {
        return Err(format!(
            "solo se puede verificar HS256 (alg={})",
            text(&header["alg"])
        ));
    }
    let actual = b64url_decode(signature).ok_or("firma base64url inválida")?;
    if actual == hmac_sha256(secret, input.as_bytes()) {
        Ok(())
    } else {
        Err("no coincide con el secret".into())
    }
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    for b in k {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha256(&inner);
    let mut outer = Vec::with_capacity(96);
    for b in k {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
        0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
        0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
        0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
        0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
        0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7)
                ^ w[i - 15].rotate_right(18)
                ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17)
                ^ w[i - 2].rotate_right(19)
                ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Epoch (segundos) → "YYYY-MM-DD HH:MM:SS UTC", sin chrono.
fn format_epoch(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        y,
        m,
        d,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Algoritmo de Hinnant: días desde 1970-01-01 → (año, mes, día) gregoriano.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::super::webhook_site::testing::render;
    use super::*;

    #[test]
    fn b64url_roundtrip() {
        let data = b"hello?+/= world \x00\xff";
        assert_eq!(b64url_decode(&b64url_encode(data)).unwrap(), data);
    }

    #[test]
    fn b64url_decode_known_header() {
        let bytes = b64url_decode("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9").unwrap();
        assert_eq!(bytes, br#"{"alg":"HS256","typ":"JWT"}"#);
    }

    #[test]
    fn decode_jwt_ok() {
        let token = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.\
                     eyJzdWIiOiIxMjM0NTY3ODkwIn0.\
                     SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let (h, p, sig) = decode_jwt(token).unwrap();
        assert_eq!(h["alg"], "HS256");
        assert_eq!(p["sub"], "1234567890");
        assert_eq!(sig, "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c");
    }

    #[test]
    fn decode_jwt_invalid() {
        assert!(decode_jwt("abc").is_none());
        assert!(decode_jwt("a.b.c").is_none());
        assert!(decode_jwt("!!!.!!!.!!!").is_none());
    }

    #[test]
    fn encode_jwt_known_vector() {
        let header = json!({"alg": "HS256", "typ": "JWT"});
        let payload = json!({"sub": "1234567890"});
        let token = encode_jwt(&header, &payload, "firma");
        assert_eq!(
            token,
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.firma"
        );
    }

    #[test]
    fn encode_decode_roundtrip() {
        let header = json!({"alg": "none", "typ": "JWT"});
        let payload = json!({"a": 1, "b": [true, null], "c": "áé"});
        let token = encode_jwt(&header, &payload, "");
        let (h, p, sig) = decode_jwt(&token).unwrap();
        assert_eq!(h, header);
        assert_eq!(p, payload);
        assert_eq!(sig, "");
    }

    #[test]
    fn format_epoch_vectors() {
        assert_eq!(format_epoch(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_epoch(1_516_239_022), "2018-01-18 01:30:22 UTC");
        assert_eq!(format_epoch(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(format_epoch(-1), "1969-12-31 23:59:59 UTC");
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Mensaje de 56 bytes: borde del padding (2 bloques).
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn hmac_sha256_rfc4231() {
        // RFC 4231 test case 1: key = 0x0b x20, data = "Hi There".
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // Clave más larga que el bloque (64): se hashea primero.
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn hs256_sign_known_vector() {
        // Vector clásico de jwt.io: secret "your-256-bit-secret".
        let signing_input = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.\
                             eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ";
        let sig = b64url_encode(&hmac_sha256(
            b"your-256-bit-secret",
            signing_input.as_bytes(),
        ));
        assert_eq!(sig, "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c");
    }

    #[test]
    fn hs256_sign_and_verify() {
        let header = json!({"alg": "HS256", "typ": "JWT"});
        let payload = json!({"sub": "1234567890"});
        let token = sign_jwt(&header, &payload, b"secret");
        assert_eq!(token.split('.').count(), 3);
        assert!(verify_jwt(&token, b"secret").is_ok());
        assert!(verify_jwt(&token, b"otro-secret").is_err());
        // Token manipulado: firma ya no coincide.
        let forged_payload = b64url_encode(br#"{"sub":"admin"}"#);
        let mut parts: Vec<&str> = token.split('.').collect();
        parts[1] = &forged_payload;
        assert!(verify_jwt(&parts.join("."), b"secret").is_err());
    }

    /// Regresión: decodificar y recomponer sin editar cambiaba el token.
    #[test]
    fn round_trip_keeps_key_order_and_signature() {
        let header = b64url_encode(br#"{"typ":"JWT","alg":"HS256"}"#);
        let payload = b64url_encode(br#"{"z":1,"a":18446744073709551617,"m":1.50}"#);
        let mut jwt =
            Jwt { token: format!("{header}.{payload}.firma"), ..Jwt::default() };
        let original = jwt.token.clone();
        jwt.decode();
        jwt.encode();
        assert_eq!(jwt.token, original);
    }

    /// Valores tomados de `base64url_decode` de jwt_tool.py.
    #[test]
    fn decoding_is_as_lenient_as_python() {
        let decode =
            |s: &str| b64url_decode(s).map(|b| String::from_utf8_lossy(&b).into());
        assert_eq!(decode("Pz8/").as_deref(), Some("???"));
        assert_eq!(decode("Pz8_").as_deref(), Some("???"));
        // Bits sobrantes distintos de cero.
        assert_eq!(decode("YR").as_deref(), Some("a"));
        assert_eq!(decode("YQ==").as_deref(), Some("a"));
        assert_eq!(decode("/w").as_deref(), Some("\u{fffd}"));
        // El relleno intermedio no corta la lectura.
        assert_eq!(decode("YQ==YQ").as_deref(), Some("a\u{6}\u{10}"));
        assert_eq!(decode("Y Q"), None::<String>);
        assert_eq!(decode("Y"), None::<String>);
    }

    #[test]
    fn encoding_escapes_non_ascii_like_python() {
        let v = json!({"a": "ñ😀\u{7f}\n"});
        assert_eq!(json_ascii(&v, false), r#"{"a":"\u00f1\ud83d\ude00\u007f\n"}"#);
    }

    #[test]
    fn empty_header_and_payload_are_objects() {
        let mut jwt = Jwt::default();
        jwt.encode();
        assert_eq!(jwt.token, "e30.e30.");
    }

    #[test]
    fn claims_accept_decimal_and_text_dates() {
        let exp = |raw: &str| Claims::parse("{}", &format!(r#"{{"exp":{raw}}}"#)).exp;
        assert_eq!(exp("1516239022.5"), Some(1516239022.5));
        assert_eq!(exp("\"1516239022\""), Some(1516239022.0));
        assert_eq!(exp("null"), None);
        let c = Claims::parse(r#"{"alg":"NONE"}"#, r#"{"exp":"0"}"#);
        assert_eq!(c.alg.as_deref(), Some("NONE"));
        assert_eq!(c.times[0].1, "1970-01-01 00:00:00 UTC");
        assert_eq!(Claims::parse("{}", "").alg.as_deref(), Some("?"));
    }

    #[test]
    fn verify_rejects_other_algs() {
        let token = encode_jwt(&json!({"alg": "none"}), &json!({}), "");
        assert!(verify_jwt(&token, b"secret").is_err());
    }

    #[test]
    fn renders_recipe_output_and_jwt() {
        let mut tab = ChepyTab::new();
        let op = json!({"name": "x", "label": "Equis", "params": [
            {"name": "a", "default": "1"},
            {"name": "s", "type": "select", "default": "u", "options": ["u", "v"]},
        ]});
        let catalog = json!({"operations": {"Cat": [op]}});
        tab.catalog = serde_json::from_value(catalog).ok();
        tab.recipe.extend([0, 1].map(|_| RecipeOp::from_catalog(&op).unwrap()));
        tab.input = "línea\n".repeat(500);
        // Se muestra tal cual, sin reformatear el JSON.
        tab.output = Some(Ok(r#"{"b":1,"a":2}"#.into()));
        let text = render(&mut tab);
        assert!(
            text.contains(r#"{"b":1,"a":2}"#) && text.contains("2 pasos"),
            "{text}"
        );
        tab.sub = SubTab::Jwt;
        tab.jwt.header = r#"{"alg":"None"}"#.into();
        tab.jwt.payload = r#"{"exp":"1"}"#.into();
        let text = render(&mut tab);
        assert!(text.contains("alg=none") && text.contains("EXPIRADO"), "{text}");
    }

    #[test]
    fn recipe_ops_take_the_catalog_defaults() {
        let op = json!({"name": "xor", "params": [
            {"name": "key", "default": "k"}, {"name": "n", "default": 3}, {"name": "x"},
        ]});
        let op = RecipeOp::from_catalog(&op).unwrap();
        assert_eq!(op.label, "xor");
        assert_eq!(Value::Object(op.args), json!({"key": "k", "n": 3, "x": ""}));
    }
}
