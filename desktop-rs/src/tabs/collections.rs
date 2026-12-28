//! Tab Collections: cadenas de requests con extracción de variables ({{var}})
//! entre pasos, y página Session (reglas de extracción por regex).
//!
//! También aloja los widgets que comparten las tabs de listas de reglas
//! (Scope, Bypass, Macros, Match & Replace, Projects, Intruder).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::RichText;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api::{ApiClient, ApiError};
use crate::bridge::{UiCommand, UiEvent, fetch};
use crate::ctx::{AppCtx, TabAction};
use crate::models::{CollectionItem, SessionRule};
use crate::rawhttp;
use crate::widgets::{Axis, BodyView, split};

use super::projects::data_revision;
use super::{Tab, TabId};

// --- Piezas compartidas ---

/// Mensaje de una tab; `true` si es un error.
pub(super) type Notice = Option<(String, bool)>;

/// Respuesta pendiente de una llamada al backend.
pub(super) type Rx<T> = Receiver<Result<T, String>>;

/// Llamada al backend lista para despachar.
pub(super) type Call = BoxFuture<'static, Result<Value, ApiError>>;

/// Saca el resultado de una llamada en curso, si ya llegó.
pub(super) fn take<T>(slot: &mut Option<Receiver<T>>) -> Option<T> {
    match slot.as_ref()?.try_recv() {
        Ok(v) => {
            *slot = None;
            Some(v)
        }
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => {
            *slot = None;
            None
        }
    }
}

/// Saca los resultados que hayan llegado de varias operaciones en curso.
pub(super) fn take_done<K, T>(ops: &mut Vec<(K, Receiver<T>)>) -> Vec<(K, T)> {
    let mut done = Vec::new();
    for (key, rx) in std::mem::take(ops) {
        match rx.try_recv() {
            Ok(v) => done.push((key, v)),
            Err(TryRecvError::Empty) => ops.push((key, rx)),
            Err(TryRecvError::Disconnected) => {}
        }
    }
    done
}

/// Muestra el mensaje de la tab, si hay, con un botón para cerrarlo.
pub(super) fn show_notice(ui: &mut egui::Ui, notice: &mut Notice) {
    let Some((text, is_error)) = notice else {
        // Mismo gasto de ids que al mostrarlo: si no, al aparecer el aviso los
        // campos de debajo cambiarían de id y perderían el foco.
        ui.skip_ahead_auto_ids(1);
        return;
    };
    let theme = crate::theme::current();
    let color = if *is_error { theme.red } else { theme.green };
    let row = ui.horizontal_wrapped(|ui| {
        let close = ui.small_button("×").on_hover_text("Cerrar").clicked();
        ui.colored_label(color, text.as_str());
        close
    });
    if row.inner {
        *notice = None;
    }
}

/// Método HTTP: campo libre con un menú de los habituales.
pub(super) fn method_edit(ui: &mut egui::Ui, method: &mut String) {
    ui.add(
        egui::TextEdit::singleline(method)
            .font(egui::TextStyle::Monospace)
            .desired_width(70.0),
    );
    ui.menu_button("▼", |ui| {
        for m in ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
            if ui.button(m).clicked() {
                *method = m.into();
                ui.close();
            }
        }
    });
}

/// Diálogo de confirmación: `Some(true)` al aceptar, `Some(false)` al cancelar.
pub(super) fn confirm(
    ctx: &egui::Context,
    title: &str,
    text: &str,
    ok: &str,
) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new(("confirm", title))).show(ctx, |ui| {
        ui.set_max_width(420.0);
        ui.heading(title);
        ui.label(text);
        ui.horizontal(|ui| {
            let ok = RichText::new(ok).color(crate::theme::current().red);
            if ui.button(ok).clicked() {
                answer = Some(true);
            }
            if ui.button("Cancelar").clicked() {
                answer = Some(false);
            }
        });
    });
    answer.or_else(|| modal.should_close().then_some(false))
}

/// Diálogo que pide un nombre. No acepta uno vacío.
pub(super) fn prompt(
    ctx: &egui::Context,
    title: &str,
    label: &str,
    text: &mut String,
) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new(("prompt", title))).show(ctx, |ui| {
        ui.set_width(340.0);
        ui.heading(title);
        ui.label(label);
        ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY))
            .request_focus();
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            let ready = !text.trim().is_empty();
            let ok = ui.add_enabled(ready, egui::Button::new("Aceptar")).clicked();
            if ok || (enter && ready) {
                answer = Some(true);
            }
            if ui.button("Cancelar").clicked() {
                answer = Some(false);
            }
        });
    });
    answer.or_else(|| modal.should_close().then_some(false))
}

/// Compara como números si ambos lo son; si no, como texto.
fn compare_cells(a: &str, b: &str) -> Ordering {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(a), Ok(b)) => a.total_cmp(&b),
        _ => a.to_lowercase().cmp(&b.to_lowercase()),
    }
}

/// Orden visual de las filas según la columna elegida.
fn row_order(rows: &[Vec<RichText>], sort: Option<(usize, bool)>) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    if let Some((col, ascending)) = sort {
        order.sort_by(|&a, &b| {
            let cmp = compare_cells(rows[a][col].text(), rows[b][col].text());
            if ascending { cmp } else { cmp.reverse() }
        });
    }
    order
}

/// Tabla de texto con selección y orden por cabecera. La selección es el
/// índice de la fila en los datos, no su posición en pantalla.
#[derive(Default)]
pub(super) struct ListTable {
    pub selected: Option<usize>,
    sort: Option<(usize, bool)>,
}

impl ListTable {
    /// Pinta la tabla; devuelve la fila con doble clic. Una columna de ancho 0
    /// ocupa el espacio restante.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        columns: &[(&str, f32)],
        rows: &[Vec<RichText>],
    ) -> Option<usize> {
        // Si las etiquetas fueran seleccionables se quedarían con el clic.
        ui.style_mut().interaction.selectable_labels = false;
        let order = row_order(rows, self.sort);
        let mut activated = None;
        let mut table = egui_extras::TableBuilder::new(ui)
            .id_salt(id)
            .striped(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .auto_shrink([false, false])
            .min_scrolled_height(0.0);
        for (_, width) in columns {
            table = table.column(if *width == 0.0 {
                egui_extras::Column::remainder().at_least(80.0).clip(true)
            } else {
                egui_extras::Column::initial(*width).at_least(36.0).resizable(true)
            });
        }
        table
            .header(20.0, |mut header| {
                for (i, (title, _)) in columns.iter().enumerate() {
                    header.col(|ui| self.sort_button(ui, i, title));
                }
            })
            .body(|body| {
                body.rows(20.0, rows.len(), |mut row| {
                    let index = order[row.index()];
                    row.set_selected(self.selected == Some(index));
                    for cell in &rows[index] {
                        row.col(|ui| {
                            ui.add(egui::Label::new(cell.clone()).truncate());
                        });
                    }
                    let resp = row.response();
                    if resp.clicked() {
                        self.selected = Some(index);
                    }
                    if resp.double_clicked() {
                        activated = Some(index);
                    }
                });
            });
        activated
    }

    fn sort_button(&mut self, ui: &mut egui::Ui, column: usize, title: &str) {
        let arrow = match self.sort {
            Some((c, asc)) if c == column => {
                if asc {
                    " ▲"
                } else {
                    " ▼"
                }
            }
            _ => "",
        };
        let text = RichText::new(format!("{title}{arrow}")).strong();
        if ui.add(egui::Button::new(text).frame(false)).clicked() {
            let ascending = !matches!(self.sort, Some((c, true)) if c == column);
            self.sort = Some((column, ascending));
        }
    }
}

/// "sí" / "no" para las columnas de las tablas.
pub(super) fn yes_no(v: bool) -> RichText {
    RichText::new(if v { "sí" } else { "no" })
}

// --- Datos ---

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct CollectionRow {
    id: i64,
    name: String,
    item_count: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct StepResponse {
    status_code: i64,
    headers: Value,
    body: String,
    elapsed: f64,
    size: i64,
    extracted_variables: Map<String, Value>,
}

/// Respuesta de un paso con el mensaje ya formateado para el visor.
struct StepResult {
    status: i64,
    elapsed: f64,
    size: i64,
    extracted: Map<String, Value>,
    message: String,
}

impl From<StepResponse> for StepResult {
    fn from(r: StepResponse) -> Self {
        let headers = rawhttp::headers_to_lines(&r.headers);
        Self {
            status: r.status_code,
            elapsed: r.elapsed,
            size: r.size,
            extracted: r.extracted_variables,
            message: rawhttp::format_response(Some(r.status_code), &headers, &r.body),
        }
    }
}

/// Request lista para añadirse como paso.
#[derive(Debug, Clone, PartialEq)]
struct NewItem {
    method: String,
    url: String,
    headers: Map<String, Value>,
    body: String,
}

impl NewItem {
    fn to_json(&self) -> Value {
        json!({
            "method": self.method,
            "url": self.url,
            "headers": self.headers,
            "body": Some(&self.body).filter(|b| !b.is_empty()),
            "var_extracts": [],
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Extract {
    name: String,
    source: String,
    path: String,
}

impl Extract {
    fn from_json(v: &Value) -> Self {
        let get = |key: &str| v[key].as_str().unwrap_or_default().to_string();
        let source = if v["source"] == "header" { "header" } else { "body" };
        Self { name: get("name"), source: source.into(), path: get("path") }
    }
}

/// Extracciones a guardar: sin las filas incompletas.
fn extracts_json(rows: &[Extract]) -> Vec<Value> {
    rows.iter()
        .map(|e| (e.name.trim(), &e.source, e.path.trim()))
        .filter(|(name, _, path)| !name.is_empty() && !path.is_empty())
        .map(|(name, src, path)| json!({"name": name, "source": src, "path": path}))
        .collect()
}

/// Posiciones nuevas `(id, posición)` para intercambiar los pasos `a` y `b`.
fn swapped_positions(items: &[CollectionItem], a: usize, b: usize) -> Vec<(i64, i64)> {
    let (x, y) = (&items[a], &items[b]);
    if x.position != y.position {
        return vec![(x.id, y.position), (y.id, x.position)];
    }
    // Posiciones repetidas (imports): intercambiarlas no movería nada.
    let mut ids: Vec<i64> = items.iter().map(|i| i.id).collect();
    ids.swap(a, b);
    ids.into_iter().zip(1..).collect()
}

/// Valor de una variable tal como lo inserta el backend.
fn var_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

/// Vista previa de los placeholders `{{var}}` (la sustitución real la hace el
/// backend).
fn substitute(text: &str, vars: &Map<String, Value>) -> String {
    vars.iter().fold(text.to_string(), |out, (k, v)| {
        out.replace(&format!("{{{{{k}}}}}"), &var_text(v))
    })
}

fn shorten(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s.to_string(),
    }
}

fn vars_text(vars: &Map<String, Value>) -> String {
    serde_json::to_string(vars).unwrap_or_default()
}

struct RuleForm {
    name: String,
    variable: String,
    when: String,
    target: String,
    header: String,
    regex: String,
    group: i64,
    enabled: bool,
}

impl Default for RuleForm {
    fn default() -> Self {
        Self {
            name: String::new(),
            variable: String::new(),
            when: "request".into(),
            target: "body".into(),
            header: String::new(),
            regex: String::new(),
            group: 1,
            enabled: true,
        }
    }
}

impl RuleForm {
    fn to_json(&self) -> Result<Value, String> {
        let (name, variable) = (self.name.trim(), self.variable.trim());
        if name.is_empty() || variable.is_empty() || self.regex.is_empty() {
            return Err("Nombre, regex y variable son obligatorios".into());
        }
        Ok(json!({
            "name": name,
            "variable": variable,
            "when": self.when,
            "target": self.target.trim(),
            "header": self.header.trim(),
            "regex": self.regex,
            "group": self.group,
            "enabled": self.enabled,
        }))
    }
}

// --- Ejecución ---

/// Paso en curso. Con `next` avanza la sesión; suelto no la toca.
struct Exec {
    item: i64,
    next: bool,
    rx: Option<Rx<StepResponse>>,
}

/// "Ejecutar todo": los resultados llegan de uno en uno. Soltar el receptor
/// detiene la cadena tras el paso en curso.
struct Chain {
    rx: Receiver<(i64, Result<StepResponse, String>)>,
    vars: Map<String, Value>,
    done: usize,
}

/// Ejecuta los pasos en orden acumulando variables; para en el primer error.
async fn run_chain(
    api: ApiClient,
    cid: i64,
    items: Vec<i64>,
    mut report: impl FnMut(i64, Result<StepResponse, String>) -> bool,
) {
    let mut vars = Map::new();
    for iid in items {
        let path = format!("/api/collections/{cid}/items/{iid}/execute");
        let res = api.post::<StepResponse>(&path, &json!({ "variables": vars })).await;
        if let Ok(r) = &res {
            vars.extend(r.extracted_variables.clone());
        }
        let failed = res.is_err();
        if !report(iid, res.map_err(|e| e.to_string())) || failed {
            return;
        }
    }
}

/// Cambio en el backend, para saber qué recargar al terminar.
enum Op {
    CreateCollection,
    Collections,
    /// Request añadida a esta colección.
    AddItem,
    Items,
    AddRule,
    Rules,
    /// Colección creada desde un archivo o un esquema.
    Import,
    Relogin,
    Variable,
}

enum Dialog {
    None,
    NewCollection(String),
    DeleteCollection(i64, String),
    EditStep { id: i64, method: String, url: String, body: String },
    ImportFile { path: PathBuf, base_url: String },
    ImportGraphql { url: String, headers: String },
}

/// Renovación automática de la sesión, tal como la guarda el backend.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
struct Relogin {
    enabled: bool,
    macro_id: Option<i64>,
    statuses: Vec<i64>,
    pattern: String,
}

impl Default for Relogin {
    fn default() -> Self {
        Self {
            enabled: false,
            macro_id: None,
            statuses: vec![401],
            pattern: String::new(),
        }
    }
}

/// Formulario de la renovación: los estados se editan como texto.
#[derive(Default)]
struct ReloginForm {
    enabled: bool,
    macro_id: Option<i64>,
    statuses: String,
    pattern: String,
}

impl From<Relogin> for ReloginForm {
    fn from(r: Relogin) -> Self {
        let statuses: Vec<_> = r.statuses.iter().map(i64::to_string).collect();
        Self {
            enabled: r.enabled,
            macro_id: r.macro_id,
            statuses: statuses.join(", "),
            pattern: r.pattern,
        }
    }
}

impl ReloginForm {
    fn to_json(&self) -> Result<Value, String> {
        let statuses = self
            .statuses
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<i64>().map_err(|_| format!("Estado no válido: {s}")))
            .collect::<Result<Vec<_>, _>>()?;
        if self.enabled && self.macro_id.is_none() {
            return Err("Elige la macro de login".into());
        }
        Ok(json!({
            "enabled": self.enabled, "macro_id": self.macro_id,
            "statuses": statuses, "pattern": self.pattern,
        }))
    }
}

/// Resumen de una importación.
fn import_message(v: &Value) -> String {
    let format = v["format"].as_str().unwrap_or_default();
    let mut out = format!("{format}: {} requests importados", v["items"]);
    if v["truncated"] == true {
        out.push_str(" (el resto se omitió)");
    }
    let names: Vec<_> = v["variables"].as_array().into_iter().flatten().collect();
    let names: Vec<_> = names.iter().filter_map(|n| n.as_str()).collect();
    if !names.is_empty() {
        let shown = names.iter().take(8).copied().collect::<Vec<_>>().join(", ");
        let more = if names.len() > 8 { "…" } else { "" };
        out.push_str(&format!(". Define en Session estas variables: {shown}{more}"));
    }
    out
}

#[derive(PartialEq, Clone, Copy)]
enum Page {
    Collections,
    Session,
}

/// Fracciones de los divisores.
#[derive(Clone, Copy)]
struct Layout {
    list: f32,
    steps: f32,
}

/// Refresco de los valores de sesión mientras se ven.
const LIVE_VARS_EVERY: Duration = Duration::from_secs(2);
const LAYOUT: Layout = Layout { list: 0.24, steps: 0.38 };
/// Cuánto se espera al request pedido con "Añadir request actual".
const ADD_WAIT: Duration = Duration::from_secs(60);

pub struct CollectionsTab {
    page: Page,
    loaded: Option<(Option<String>, u64)>,
    layout: Layout,

    colls: Vec<CollectionRow>,
    colls_rx: Option<Rx<Vec<CollectionRow>>>,
    selected: Option<i64>,

    items: Vec<CollectionItem>,
    items_rx: Option<Rx<Vec<CollectionItem>>>,
    steps: ListTable,

    /// Próximo paso de "Send Next"; igual a la cantidad de pasos al terminar.
    cursor: usize,
    vars: Map<String, Value>,
    results: HashMap<i64, Result<StepResult, String>>,
    exec: Option<Exec>,
    chain: Option<Chain>,
    /// Resumen de "Ejecutar todo"; se muestra hasta elegir un paso.
    log: Option<String>,
    resp_view: BodyView,

    extracts: Vec<Extract>,
    extracts_of: Option<i64>,
    extracts_dirty: bool,

    /// Request enviada desde otra tab, a la espera de elegir colección.
    staged: Option<NewItem>,
    /// Colección que espera el request pedido a History.
    adding_to: Option<(i64, Instant)>,

    rules: Vec<SessionRule>,
    rules_rx: Option<Rx<Vec<SessionRule>>>,
    rules_table: ListTable,
    /// Valores que las reglas han extraído hasta ahora.
    live_vars: Map<String, Value>,
    live_vars_rx: Option<Rx<Map<String, Value>>>,
    live_vars_at: Option<Instant>,
    form: RuleForm,
    relogin: ReloginForm,
    relogin_rx: Option<Rx<Relogin>>,
    /// Macros del proyecto `(id, nombre)`.
    macros: Vec<(i64, String)>,
    macros_rx: Option<Rx<Vec<Value>>>,
    /// Variable que se fija a mano.
    manual: (String, String),

    ops: Vec<(Op, Rx<Value>)>,
    dialog: Dialog,
    notice: Notice,
}

impl CollectionsTab {
    pub fn new() -> Self {
        Self {
            page: Page::Collections,
            loaded: None,
            layout: LAYOUT,
            colls: Vec::new(),
            colls_rx: None,
            selected: None,
            items: Vec::new(),
            items_rx: None,
            steps: ListTable::default(),
            cursor: 0,
            vars: Map::new(),
            results: HashMap::new(),
            exec: None,
            chain: None,
            log: None,
            resp_view: BodyView::new(),
            extracts: Vec::new(),
            extracts_of: None,
            extracts_dirty: false,
            staged: None,
            adding_to: None,
            rules: Vec::new(),
            rules_rx: None,
            rules_table: ListTable::default(),
            live_vars: Map::new(),
            live_vars_rx: None,
            live_vars_at: None,
            form: RuleForm::default(),
            relogin: ReloginForm::default(),
            relogin_rx: None,
            macros: Vec::new(),
            macros_rx: None,
            manual: Default::default(),
            ops: Vec::new(),
            dialog: Dialog::None,
            notice: None,
        }
    }

    /// Página "Session" (reglas) en vez de Collections; la fija la shell.
    pub fn set_session_mode(&mut self, session: bool) {
        if session && self.page != Page::Session {
            // Las macros se editan en otra página: se releen al entrar.
            self.macros.clear();
        }
        self.page = if session { Page::Session } else { Page::Collections };
    }

    fn error(&mut self, msg: impl Into<String>) {
        self.notice = Some((msg.into(), true));
    }

    // --- Red ---

    fn load_colls(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.colls_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/collections").await })
        });
    }

    fn load_items(&mut self, ctx: &AppCtx) {
        let Some(cid) = self.selected else { return };
        let (tx, rx) = channel();
        self.items_rx = Some(rx);
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(
                async move { api.get(&format!("/api/collections/{cid}/items")).await },
            )
        });
    }

    fn load_rules(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.rules_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/session/rules").await })
        });
    }

    fn load_relogin(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.relogin_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/session/relogin").await })
        });
    }

    fn load_macros(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.macros_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/session/macros").await })
        });
    }

    /// Refresca los valores mientras se ve la página Session.
    fn poll_live_vars(&mut self, ui: &egui::Ui, ctx: &AppCtx) {
        if let Some(Ok(vars)) = take(&mut self.live_vars_rx) {
            self.live_vars = vars;
        }
        ui.ctx().request_repaint_after(LIVE_VARS_EVERY);
        let due = self.live_vars_at.is_none_or(|t| t.elapsed() >= LIVE_VARS_EVERY);
        if !due || self.live_vars_rx.is_some() {
            return;
        }
        self.live_vars_at = Some(Instant::now());
        if self.macros.is_empty() && self.macros_rx.is_none() {
            self.load_macros(ctx);
        }
        let (tx, rx) = channel();
        self.live_vars_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/session/variables").await })
        });
    }

    fn change<F>(&mut self, ctx: &AppCtx, op: Op, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.ops.push((op, rx));
        fetch(&ctx.cmd, tx, req);
    }

    fn put_item(&mut self, ctx: &AppCtx, iid: i64, body: Value) {
        let Some(cid) = self.selected else { return };
        self.change(ctx, Op::Items, move |api| {
            Box::pin(async move {
                api.put(&format!("/api/collections/{cid}/items/{iid}"), &body).await
            })
        });
    }

    fn add_item(&mut self, ctx: &AppCtx, cid: i64, item: &NewItem) {
        let body = item.to_json();
        self.change(ctx, Op::AddItem, move |api| {
            Box::pin(async move {
                api.post(&format!("/api/collections/{cid}/items"), &body).await
            })
        });
    }

    fn move_step(&mut self, ctx: &AppCtx, down: bool) {
        let (Some(cid), Some(from)) = (self.selected, self.steps.selected) else {
            return;
        };
        let to = if down { from + 1 } else { from.wrapping_sub(1) };
        if from >= self.items.len() || to >= self.items.len() {
            return;
        }
        let positions = swapped_positions(&self.items, from, to);
        self.change(ctx, Op::Items, move |api| {
            Box::pin(async move {
                for (iid, position) in positions {
                    let path = format!("/api/collections/{cid}/items/{iid}");
                    let body = json!({ "position": position });
                    api.put::<Value>(&path, &body).await?;
                }
                Ok(Value::Null)
            })
        });
    }

    fn drain(&mut self, ctx: &AppCtx) {
        for (op, res) in take_done(&mut self.ops) {
            self.on_op(ctx, op, res);
        }
        match take(&mut self.colls_rx) {
            Some(Ok(list)) => {
                self.colls = list;
                if !self.colls.iter().any(|c| Some(c.id) == self.selected) {
                    self.clear_selection();
                }
            }
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match take(&mut self.items_rx) {
            Some(Ok(list)) => self.on_items(list),
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match take(&mut self.rules_rx) {
            Some(Ok(list)) => {
                let id = self.rules_table.selected.and_then(|i| self.rules.get(i));
                let id = id.map(|r| r.id);
                self.rules_table.selected = list.iter().position(|r| Some(r.id) == id);
                self.rules = list;
            }
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match take(&mut self.relogin_rx) {
            Some(Ok(settings)) => self.relogin = settings.into(),
            Some(Err(e)) => self.error(e),
            None => {}
        }
        if let Some(Ok(list)) = take(&mut self.macros_rx) {
            let entry = |m: &Value| {
                Some((m["id"].as_i64()?, m["name"].as_str().unwrap_or("?").to_string()))
            };
            self.macros = list.iter().filter_map(entry).collect();
        }
        self.drain_exec();
        self.drain_chain();
    }

    fn on_op(&mut self, ctx: &AppCtx, op: Op, res: Result<Value, String>) {
        match &res {
            Ok(_) => self.notice = None,
            Err(e) => self.error(e.clone()),
        }
        match op {
            Op::CreateCollection => {
                if let Some(id) = res.ok().and_then(|v| v["id"].as_i64()) {
                    self.select_collection(ctx, id);
                }
                self.load_colls(ctx);
            }
            Op::Collections => self.load_colls(ctx),
            Op::AddItem => {
                if res.is_ok() {
                    self.notice =
                        Some(("Request añadida a la colección".into(), false));
                }
                self.load_items(ctx);
                self.load_colls(ctx);
            }
            Op::Items => {
                self.load_items(ctx);
                self.load_colls(ctx);
            }
            Op::AddRule => {
                if res.is_ok() {
                    let RuleForm { when, target, group, .. } =
                        std::mem::take(&mut self.form);
                    self.form = RuleForm { when, target, group, ..RuleForm::default() };
                }
                self.load_rules(ctx);
            }
            Op::Rules => self.load_rules(ctx),
            Op::Import => {
                self.load_colls(ctx);
                let Ok(v) = res else { return };
                if let Some(id) = v["id"].as_i64() {
                    self.select_collection(ctx, id);
                }
                self.notice = Some((import_message(&v), false));
            }
            Op::Relogin => {
                if res.is_ok() {
                    self.notice = Some(("Sesión automática guardada".into(), false));
                    self.load_relogin(ctx);
                }
            }
            Op::Variable => {
                if res.is_ok() {
                    self.manual = Default::default();
                }
                self.live_vars_at = None;
            }
        }
    }

    fn on_items(&mut self, list: Vec<CollectionItem>) {
        let id = self.selected_item().map(|i| i.id);
        self.items = list;
        self.steps.selected = self.items.iter().position(|i| Some(i.id) == id);
        self.cursor = self.cursor.min(self.items.len());
        if !self.extracts_dirty {
            self.extracts_of = None;
        }
    }

    // --- Selección y ejecución ---

    fn selected_item(&self) -> Option<&CollectionItem> {
        self.items.get(self.steps.selected?)
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.items.clear();
        self.items_rx = None;
        self.steps.selected = None;
        self.extracts_of = None;
        self.extracts_dirty = false;
        self.reset_session();
    }

    fn select_collection(&mut self, ctx: &AppCtx, cid: i64) {
        self.clear_selection();
        self.selected = Some(cid);
        self.load_items(ctx);
    }

    fn reset_session(&mut self) {
        self.cursor = 0;
        self.vars.clear();
        self.results.clear();
        self.exec = None;
        self.chain = None;
        self.log = None;
    }

    /// Hay algo en curso que cambiaría si se tocan los pasos.
    fn busy(&self) -> bool {
        self.running() || !self.ops.is_empty() || self.items_rx.is_some()
    }

    fn running(&self) -> bool {
        self.exec.is_some() || self.chain.is_some()
    }

    fn execute(&mut self, ctx: &AppCtx, index: usize, next: bool) {
        let (Some(cid), Some(item)) = (self.selected, self.items.get(index)) else {
            return;
        };
        let iid = item.id;
        let vars = if next { self.vars.clone() } else { Map::new() };
        let (tx, rx) = channel();
        self.exec = Some(Exec { item: iid, next, rx: Some(rx) });
        self.steps.selected = Some(index);
        self.log = None;
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move {
                let path = format!("/api/collections/{cid}/items/{iid}/execute");
                api.post(&path, &json!({ "variables": vars })).await
            })
        });
    }

    fn send_next(&mut self, ctx: &AppCtx) {
        if self.cursor < self.items.len() {
            return self.execute(ctx, self.cursor, true);
        }
        self.notice =
            Some(("Fin de la cadena. Usa Reset para empezar de nuevo.".into(), false));
    }

    fn drain_exec(&mut self) {
        let Some(exec) = &mut self.exec else { return };
        let (item, next) = (exec.item, exec.next);
        let Some(res) = take(&mut exec.rx) else {
            if exec.rx.is_none() {
                self.exec = None;
            }
            return;
        };
        self.exec = None;
        if let (true, Ok(r)) = (next, &res) {
            self.vars.extend(r.extracted_variables.clone());
            self.cursor += 1;
        }
        self.results.insert(item, res.map(StepResult::from));
    }

    fn run_all(&mut self, ctx: &AppCtx) {
        let Some(cid) = self.selected else { return };
        let items: Vec<i64> = self.items.iter().map(|i| i.id).collect();
        let (tx, rx) = channel();
        self.chain = Some(Chain { rx, vars: Map::new(), done: 0 });
        self.log = Some("Ejecutando cadena…\n".into());
        let _ = ctx.cmd.send(UiCommand::Run(Box::new(move |api, sink| {
            Box::pin(async move {
                let wake = sink.clone();
                run_chain(api, cid, items, move |iid, res| {
                    let alive = tx.send((iid, res)).is_ok();
                    wake.send(UiEvent::Repaint);
                    alive
                })
                .await;
                // Ya sin emisor: la tab ve que la cadena terminó.
                sink.send(UiEvent::Repaint);
            })
        })));
    }

    fn drain_chain(&mut self) {
        while let Some(chain) = &mut self.chain {
            let (iid, res) = match chain.rx.try_recv() {
                Ok(step) => step,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    let vars = vars_text(&chain.vars);
                    if let Some(log) = &mut self.log {
                        log.push_str(&format!("\nVariables finales: {vars}"));
                    }
                    self.chain = None;
                    return;
                }
            };
            chain.done += 1;
            let n = chain.done;
            let item = self.items.iter().find(|i| i.id == iid);
            let label = item.map(|i| format!("{} {}", i.method, i.url));
            let label = label.unwrap_or_default();
            let line = match &res {
                Ok(r) => {
                    chain.vars.extend(r.extracted_variables.clone());
                    let vars = vars_text(&r.extracted_variables);
                    format!("[{n}] {label} -> HTTP {}  (vars: {vars})\n", r.status_code)
                }
                Err(e) => format!("[{n}] ERROR: {e}\n"),
            };
            if n == 1 {
                self.log = None;
            }
            self.log.get_or_insert_default().push_str(&line);
            self.results.insert(iid, res.map(StepResult::from));
        }
    }

    // --- UI: Collections ---

    fn ui_collections(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.ui_staged(ui, ctx);
        let Layout { mut list, mut steps } = self.layout;
        split(
            ui,
            "coll",
            Axis::Horizontal,
            &mut list,
            LAYOUT.list,
            150.0,
            |left, right| {
                self.ui_list(left, ctx);
                if self.selected.is_none() {
                    right.weak("Selecciona una colección para ver sus pasos");
                    return;
                }
                let ratio = LAYOUT.steps;
                split(
                    right,
                    "steps",
                    Axis::Vertical,
                    &mut steps,
                    ratio,
                    90.0,
                    |top, bottom| {
                        self.ui_steps(top, ctx);
                        self.ui_run(bottom, ctx);
                    },
                );
            },
        );
        self.layout = Layout { list, steps };
        self.dialogs(ui.ctx(), ctx);
    }

    /// Request que llegó de otra tab y espera a que se elija la colección.
    fn ui_staged(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let Some(item) = self.staged.clone() else { return };
        ui.horizontal(|ui| {
            let ready = self.selected.is_some() && !self.busy();
            let add = egui::Button::new("Añadir a la colección");
            if ui
                .add_enabled(ready, add)
                .on_disabled_hover_text("Selecciona una colección primero")
                .clicked()
            {
                if let Some(cid) = self.selected {
                    self.add_item(ctx, cid, &item);
                    self.staged = None;
                }
            }
            if ui.button("Descartar").clicked() {
                self.staged = None;
            }
            let label = format!("Request pendiente: {} {}", item.method, item.url);
            ui.add(egui::Label::new(label).truncate());
        });
        ui.separator();
    }

    fn ui_list(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.strong("Colecciones");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Nueva").clicked() {
                self.dialog = Dialog::NewCollection(String::new());
            }
            ui.menu_button("Importar", |ui| {
                if ui.button("OpenAPI o Postman…").clicked() {
                    ui.close();
                    let file = rfd::FileDialog::new()
                        .set_title("Importar API")
                        .add_filter("OpenAPI, Postman, GraphQL", &["json", "yaml", "yml"])
                        .pick_file();
                    if let Some(path) = file {
                        self.dialog =
                            Dialog::ImportFile { path, base_url: String::new() };
                    }
                }
                if ui.button("Esquema GraphQL…").clicked() {
                    ui.close();
                    self.dialog = Dialog::ImportGraphql {
                        url: String::new(),
                        headers: String::new(),
                    };
                }
            });
            let current = self.colls.iter().find(|c| Some(c.id) == self.selected);
            let delete = egui::Button::new("Eliminar");
            if ui.add_enabled(current.is_some(), delete).clicked() {
                if let Some(c) = current {
                    self.dialog = Dialog::DeleteCollection(c.id, c.name.clone());
                }
            }
            if ui.button("↻").on_hover_text("Recargar").clicked() {
                self.load_colls(ctx);
                self.load_items(ctx);
            }
        });
        ui.separator();
        let mut picked = None;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            if self.colls.is_empty() {
                ui.weak("Aún no hay colecciones");
                ui.small(
                    "Una colección encadena varias peticiones (p. ej. login → acción) \
                     y pasa variables entre ellas.",
                );
            }
            for c in &self.colls {
                let label = format!("{} ({})", c.name, c.item_count);
                let selected = self.selected == Some(c.id);
                if ui.selectable_label(selected, label).clicked() && !selected {
                    picked = Some(c.id);
                }
            }
        });
        if let Some(id) = picked {
            self.select_collection(ctx, id);
        }
    }

    fn step_rows(&self) -> Vec<Vec<RichText>> {
        let theme = crate::theme::current();
        let status = |id| match self.results.get(&id) {
            Some(Ok(r)) => RichText::new(r.status.to_string())
                .color(crate::theme::status_color(r.status)),
            Some(Err(_)) => RichText::new("ERR").color(theme.red),
            None => RichText::new(""),
        };
        self.items
            .iter()
            .enumerate()
            .map(|(n, i)| {
                vec![
                    RichText::new((n + 1).to_string()).weak(),
                    RichText::new(&i.method)
                        .color(crate::theme::method_color(&i.method))
                        .monospace(),
                    RichText::new(&i.name),
                    RichText::new(&i.url).monospace(),
                    status(i.id),
                ]
            })
            .collect()
    }

    fn ui_steps(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = !self.busy();
        let selected = idle && self.selected_item().is_some();
        let mut edit = false;
        ui.horizontal_wrapped(|ui| {
            ui.strong("Pasos");
            let can_add = idle && ctx.current_request.is_some();
            let hint = ctx.current_request.as_deref().unwrap_or_default();
            if ui
                .add_enabled(can_add, egui::Button::new("Añadir request actual"))
                .on_hover_text(hint)
                .on_disabled_hover_text("Selecciona un request en Proxy primero")
                .clicked()
            {
                self.adding_to = self.selected.map(|cid| (cid, Instant::now()));
                ctx.send_action(TabAction::UseCurrentRequest(TabId::Collections));
            }
            edit = ui.add_enabled(selected, egui::Button::new("Editar paso")).clicked();
            if ui.add_enabled(selected, egui::Button::new("Subir")).clicked() {
                self.move_step(ctx, false);
            }
            if ui.add_enabled(selected, egui::Button::new("Bajar")).clicked() {
                self.move_step(ctx, true);
            }
            if ui.add_enabled(selected, egui::Button::new("Quitar paso")).clicked() {
                self.delete_step(ctx);
            }
        });
        if self.items.is_empty() {
            ui.weak("Colección vacía");
            ui.small(
                "Añade el request seleccionado en Proxy, o usa clic derecho → \
                 \"Añadir a Collection\" en el historial.",
            );
            return;
        }
        let columns = [
            ("#", 40.0),
            ("Método", 80.0),
            ("Nombre", 160.0),
            ("URL", 0.0),
            ("Status", 60.0),
        ];
        let before = self.steps.selected;
        let rows = self.step_rows();
        edit |= self.steps.show(ui, "coll_steps", &columns, &rows).is_some() && idle;
        if self.steps.selected != before {
            self.extracts_dirty = false;
            if self.chain.is_none() {
                self.log = None;
            }
        }
        if let (true, Some(i)) = (edit, self.selected_item()) {
            self.dialog = Dialog::EditStep {
                id: i.id,
                method: i.method.clone(),
                url: i.url.clone(),
                body: i.body.clone().unwrap_or_default(),
            };
        }
    }

    fn delete_step(&mut self, ctx: &AppCtx) {
        let (Some(cid), Some(iid)) =
            (self.selected, self.selected_item().map(|i| i.id))
        else {
            return;
        };
        self.results.remove(&iid);
        self.change(ctx, Op::Items, move |api| {
            Box::pin(async move {
                api.delete(&format!("/api/collections/{cid}/items/{iid}")).await
            })
        });
    }

    fn ui_run(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            let ready = !self.busy() && !self.items.is_empty();
            let has_step = ready && self.selected_item().is_some();
            if ui.add_enabled(ready, egui::Button::new("▶ Send Next")).clicked() {
                self.send_next(ctx);
            }
            if ui
                .add_enabled(has_step, egui::Button::new("Ejecutar paso"))
                .on_hover_text("Ejecuta el paso seleccionado, sin variables de sesión")
                .clicked()
            {
                if let Some(i) = self.steps.selected {
                    self.execute(ctx, i, false);
                }
            }
            if ui
                .add_enabled(ready, egui::Button::new("Ejecutar todo"))
                .on_hover_text("Encadena todos los pasos con variables nuevas")
                .clicked()
            {
                self.run_all(ctx);
            }
            if ui.button("Reset").clicked() {
                self.reset_session();
                self.notice = Some((
                    "Sesión reiniciada. Send Next ejecuta el paso 1.".into(),
                    false,
                ));
            }
            let total = self.items.len();
            ui.weak(match total {
                0 => "Sin pasos".into(),
                _ => format!("Paso {}/{total}", (self.cursor + 1).min(total)),
            });
            if self.running() {
                ui.spinner();
            }
        });
        egui::CollapsingHeader::new(format!(
            "Variables de sesión ({})",
            self.vars.len()
        ))
        .id_salt("coll_vars")
        .show(ui, |ui| vars_grid(ui, "coll_vars_grid", &self.vars));
        self.ui_step_detail(ui, ctx);
        ui.separator();
        self.ui_output(ui);
    }

    /// Vista previa y extracciones del paso seleccionado.
    fn ui_step_detail(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let Some(item) = self.selected_item().cloned() else { return };
        if self.extracts_of != Some(item.id) {
            self.extracts = item.var_extracts.iter().map(Extract::from_json).collect();
            self.extracts_of = Some(item.id);
            self.extracts_dirty = false;
        }
        egui::CollapsingHeader::new("Vista previa del paso")
            .id_salt("coll_preview")
            .show(ui, |ui| {
                let url = substitute(&item.url, &self.vars);
                ui.monospace(format!("{} {url}", item.method));
                let headers = rawhttp::headers_to_lines(&item.headers);
                let body = item.body.as_deref().unwrap_or_default();
                for text in [headers.as_str(), body] {
                    if !text.is_empty() {
                        let text = shorten(&substitute(text, &self.vars), 600);
                        ui.monospace(RichText::new(text).small().weak());
                    }
                }
            });
        let title = format!("Extracciones de variables ({})", self.extracts.len());
        egui::CollapsingHeader::new(title)
            .id_salt("coll_extracts")
            .default_open(true)
            .show(ui, |ui| self.ui_extracts(ui, ctx, item.id));
    }

    fn ui_extracts(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, iid: i64) {
        let mut remove = None;
        let mut changed = false;
        egui::ScrollArea::vertical().id_salt("coll_ex").max_height(110.0).show(
            ui,
            |ui| {
                for (n, e) in self.extracts.iter_mut().enumerate() {
                    ui.push_id(n, |ui| {
                        ui.horizontal(|ui| {
                            let name = egui::TextEdit::singleline(&mut e.name)
                                .hint_text("Variable")
                                .desired_width(110.0);
                            changed |= ui.add(name).changed();
                            egui::ComboBox::from_id_salt("source")
                                .width(70.0)
                                .selected_text(&e.source)
                                .show_ui(ui, |ui| {
                                    for s in ["body", "header"] {
                                        changed |= ui
                                            .selectable_value(
                                                &mut e.source,
                                                s.into(),
                                                s,
                                            )
                                            .changed();
                                    }
                                });
                            let hint = if e.source == "header" {
                                "Nombre del header"
                            } else {
                                "$.ruta.al.valor"
                            };
                            let path = egui::TextEdit::singleline(&mut e.path)
                                .hint_text(hint)
                                .desired_width(220.0);
                            changed |= ui.add(path).changed();
                            if ui.small_button("Quitar").clicked() {
                                remove = Some(n);
                            }
                        });
                    });
                }
            },
        );
        if let Some(n) = remove {
            self.extracts.remove(n);
            changed = true;
        }
        self.extracts_dirty |= changed;
        ui.horizontal(|ui| {
            if ui.button("Añadir").clicked() {
                self.extracts
                    .push(Extract { source: "body".into(), ..Default::default() });
                self.extracts_dirty = true;
            }
            let save = egui::Button::new("Guardar extracciones");
            if ui.add_enabled(self.extracts_dirty && !self.busy(), save).clicked() {
                let extracts = extracts_json(&self.extracts);
                self.extracts_dirty = false;
                self.put_item(ctx, iid, json!({ "var_extracts": extracts }));
            }
            if self.extracts_dirty {
                ui.weak("Sin guardar");
            }
        });
    }

    fn ui_output(&mut self, ui: &mut egui::Ui) {
        if let Some(log) = &self.log {
            egui::ScrollArea::both().auto_shrink([false; 2]).show(ui, |ui| {
                ui.monospace(log);
            });
            return;
        }
        let Some((id, url)) = self.selected_item().map(|i| (i.id, i.url.clone())) else {
            ui.weak("Selecciona un paso o pulsa \"Send Next\"");
            return;
        };
        match self.results.get(&id) {
            None if self.exec.as_ref().is_some_and(|e| e.item == id) => {
                ui.weak("Ejecutando paso…");
            }
            None => {
                ui.weak("Este paso aún no se ha ejecutado");
            }
            Some(Err(e)) => {
                ui.colored_label(crate::theme::current().red, format!("Error: {e}"));
            }
            Some(Ok(r)) => {
                ui.weak(format!(
                    "HTTP {}  ·  {} B  ·  {:.0} ms",
                    r.status,
                    r.size,
                    r.elapsed * 1000.0
                ));
                if !r.extracted.is_empty() {
                    ui.strong("Variables extraídas");
                    vars_grid(ui, "coll_extracted", &r.extracted);
                }
                self.resp_view.set_url(&url);
                self.resp_view.show_message(ui, &r.message);
            }
        }
    }

    fn dialogs(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let answer = match &mut self.dialog {
            Dialog::None => return,
            Dialog::NewCollection(name) => {
                prompt(egui_ctx, "Nueva colección", "Nombre:", name)
            }
            Dialog::DeleteCollection(_, name) => confirm(
                egui_ctx,
                "Eliminar colección",
                &format!(
                    "¿Eliminar la colección '{name}' y todos sus pasos? \
                     No se puede deshacer."
                ),
                "Eliminar",
            ),
            Dialog::EditStep { method, url, body, .. } => {
                edit_step_dialog(egui_ctx, method, url, body)
            }
            Dialog::ImportFile { path, base_url } => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let text = "Si se deja vacío se usa el servidor que declare el archivo.";
                import_dialog(egui_ctx, &name, "Servidor (opcional)", text, base_url, None)
            }
            Dialog::ImportGraphql { url, headers } => {
                let text = "Envía al endpoint una consulta de introspección.";
                let headers = Some(headers);
                import_dialog(egui_ctx, "GraphQL", "Endpoint", text, url, headers)
            }
        };
        let Some(accepted) = answer else { return };
        let dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        if !accepted {
            return;
        }
        match dialog {
            Dialog::None => {}
            Dialog::NewCollection(name) => {
                let body = json!({ "name": name.trim(), "description": "" });
                self.change(ctx, Op::CreateCollection, move |api| {
                    Box::pin(async move { api.post("/api/collections", &body).await })
                });
            }
            Dialog::DeleteCollection(cid, _) => {
                if self.selected == Some(cid) {
                    self.clear_selection();
                }
                self.change(ctx, Op::Collections, move |api| {
                    Box::pin(async move {
                        api.delete(&format!("/api/collections/{cid}")).await
                    })
                });
            }
            Dialog::EditStep { id, method, url, body } => {
                let body = json!({ "method": method.trim(), "url": url, "body": body });
                self.put_item(ctx, id, body);
            }
            Dialog::ImportFile { path, base_url } => {
                self.change(ctx, Op::Import, move |api| {
                    Box::pin(async move {
                        let content = std::fs::read_to_string(&path).map_err(|e| {
                            ApiError::Server(format!("No se pudo leer el archivo: {e}"))
                        })?;
                        let body = json!({ "content": content, "base_url": base_url });
                        api.post("/api/collections/import", &body).await
                    })
                });
            }
            Dialog::ImportGraphql { url, headers } => {
                let headers = rawhttp::lines_to_headers(&headers);
                let body = json!({ "url": url.trim(), "headers": headers });
                self.change(ctx, Op::Import, move |api| {
                    Box::pin(async move {
                        api.post("/api/collections/import-graphql", &body).await
                    })
                });
            }
        }
    }

    // --- UI: Session ---

    fn ui_session(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.poll_live_vars(ui, ctx);
        ui.columns(2, |cols| {
            self.ui_rule_form(&mut cols[0], ctx);
            self.ui_relogin(&mut cols[1], ctx);
            cols[1].add_space(8.0);
            self.ui_variables(&mut cols[1], ctx);
        });
        ui.separator();
        let picked = self.rules_table.selected.and_then(|i| self.rules.get(i)).cloned();
        let idle = self.ops.is_empty() && self.rules_rx.is_none();
        let mut toggle = None;
        ui.horizontal_wrapped(|ui| {
            let can = idle && picked.is_some();
            if ui.add_enabled(can, egui::Button::new("Activar/Desactivar")).clicked() {
                toggle = picked.clone();
            }
            if ui.add_enabled(can, egui::Button::new("Eliminar")).clicked() {
                if let Some(r) = &picked {
                    let path = format!("/api/session/rules/{}", r.id);
                    self.change(ctx, Op::Rules, move |api| {
                        Box::pin(async move { api.delete(&path).await })
                    });
                }
            }
            if ui.button("Recargar").clicked() {
                self.load_rules(ctx);
            }
            ui.weak(format!("{} regla(s)", self.rules.len()));
        });
        let rows: Vec<_> = self
            .rules
            .iter()
            .map(|r| {
                let value = self.live_vars.get(&r.variable).map(var_text);
                let value = shorten(&value.unwrap_or_else(|| "—".into()), 60);
                let mut row = rule_row(r);
                row.push(RichText::new(value).monospace());
                row
            })
            .collect();
        let columns = [
            ("Nombre", 150.0),
            ("Cuándo", 80.0),
            ("Objetivo", 120.0),
            ("Regex", 0.0),
            ("Grupo", 60.0),
            ("Variable", 120.0),
            ("Activa", 60.0),
            ("Valor actual", 160.0),
        ];
        if let Some(i) = self.rules_table.show(ui, "session_rules", &columns, &rows) {
            toggle = self.rules.get(i).filter(|_| idle).cloned();
        }
        if let Some(r) = toggle {
            let path = format!("/api/session/rules/{}", r.id);
            let body = json!({ "enabled": !r.enabled });
            self.change(ctx, Op::Rules, move |api| {
                Box::pin(async move { api.put(&path, &body).await })
            });
        }
    }

    fn ui_relogin(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.strong("Sesión automática");
        ui.weak(
            "Si una respuesta indica que la sesión caducó, ejecuta la macro de login y \
             repite el request una vez. Solo actúa en requests que usen {{variables}}.",
        );
        let form = &mut self.relogin;
        egui::Grid::new("relogin").num_columns(2).show(ui, |ui| {
            ui.label("Activa");
            ui.checkbox(&mut form.enabled, "");
            ui.end_row();
            ui.label("Macro de login");
            let current = self.macros.iter().find(|(id, _)| Some(*id) == form.macro_id);
            let empty = if self.macros.is_empty() { "(crea una en Macros)" } else { "—" };
            egui::ComboBox::from_id_salt("relogin_macro")
                .width(200.0)
                .selected_text(current.map_or(empty, |(_, name)| name.as_str()))
                .show_ui(ui, |ui| {
                    for (id, name) in &self.macros {
                        ui.selectable_value(&mut form.macro_id, Some(*id), name);
                    }
                });
            ui.end_row();
            ui.label("Estados");
            let edit = egui::TextEdit::singleline(&mut form.statuses);
            ui.add(edit.hint_text("401, 403").desired_width(200.0));
            ui.end_row();
            ui.label("O si aparece");
            let edit = egui::TextEdit::singleline(&mut form.pattern);
            ui.add(edit.hint_text("regex: session expired").desired_width(200.0));
            ui.end_row();
        });
        if !ui.add_enabled(self.ops.is_empty(), egui::Button::new("Guardar")).clicked() {
            return;
        }
        match self.relogin.to_json() {
            Ok(body) => self.change(ctx, Op::Relogin, move |api| {
                Box::pin(async move { api.put("/api/session/relogin", &body).await })
            }),
            Err(e) => self.error(e),
        }
    }

    /// Variables con valor, y fijar una a mano.
    fn ui_variables(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.strong("Variables");
        let mut set = None;
        ui.horizontal(|ui| {
            let (name, value) = &mut self.manual;
            let edit = egui::TextEdit::singleline(name);
            ui.add(edit.hint_text("nombre").desired_width(100.0));
            let edit = egui::TextEdit::singleline(value);
            ui.add(edit.hint_text("valor").desired_width(200.0));
            let ready = !name.trim().is_empty() && self.ops.is_empty();
            if ui
                .add_enabled(ready, egui::Button::new("Fijar"))
                .on_hover_text("Se guarda en el proyecto; una regla puede cambiarla")
                .clicked()
            {
                set = Some((name.trim().to_string(), Value::from(value.as_str())));
            }
        });
        egui::ScrollArea::vertical().id_salt("live_vars").max_height(90.0).show(
            ui,
            |ui| {
                for (name, value) in &self.live_vars {
                    ui.horizontal(|ui| {
                        if ui.small_button("×").on_hover_text("Borrar").clicked() {
                            set = Some((name.clone(), Value::Null));
                        }
                        ui.monospace(format!("{{{{{name}}}}}"));
                        let value = shorten(&var_text(value), 60);
                        ui.monospace(RichText::new(value).weak());
                    });
                }
            },
        );
        if let Some((name, value)) = set {
            let body = json!({ name: value });
            self.change(ctx, Op::Variable, move |api| {
                Box::pin(async move { api.put("/api/session/variables", &body).await })
            });
        }
    }

    fn ui_rule_form(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.strong("Nueva regla de extracción");
        ui.weak("Se aplican al tráfico en scope y a lo que envían las herramientas. Usa el \
             valor como {{variable}} en Repeater, Intruder, Collections y Macros.");
        let field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
            ui.add(
                egui::TextEdit::singleline(text).hint_text(hint).desired_width(300.0),
            );
        };
        let form = &mut self.form;
        egui::Grid::new("rule_form").num_columns(2).show(ui, |ui| {
            ui.label("Nombre");
            field(ui, &mut form.name, "");
            ui.end_row();
            ui.label("Cuándo");
            egui::ComboBox::from_id_salt("rule_when")
                .selected_text(&form.when)
                .show_ui(ui, |ui| {
                    for w in ["request", "response", "both"] {
                        ui.selectable_value(&mut form.when, w.into(), w);
                    }
                });
            ui.end_row();
            ui.label("Objetivo");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut form.target).desired_width(120.0),
                );
                ui.menu_button("▼", |ui| {
                    for t in ["body", "url", "headers", "header"] {
                        if ui.button(t).clicked() {
                            form.target = t.into();
                            ui.close();
                        }
                    }
                });
            });
            ui.end_row();
            ui.label("Header");
            field(ui, &mut form.header, "(si objetivo=header)");
            ui.end_row();
            ui.label("Regex");
            field(ui, &mut form.regex, r#"token"\s*:\s*"([^"]+)""#);
            ui.end_row();
            ui.label("Grupo");
            ui.add(egui::DragValue::new(&mut form.group).range(0..=99));
            ui.end_row();
            ui.label("Variable");
            field(ui, &mut form.variable, "");
            ui.end_row();
            ui.label("Activa");
            ui.checkbox(&mut form.enabled, "");
            ui.end_row();
        });
        if !ui
            .add_enabled(self.ops.is_empty(), egui::Button::new("Añadir regla"))
            .clicked()
        {
            return;
        }
        match self.form.to_json() {
            Ok(body) => self.change(ctx, Op::AddRule, move |api| {
                Box::pin(async move { api.post("/api/session/rules", &body).await })
            }),
            Err(e) => self.error(e),
        }
    }
}

/// Pide la URL (y las cabeceras, si las hay) de una importación.
fn import_dialog(
    ctx: &egui::Context,
    title: &str,
    label: &str,
    text: &str,
    url: &mut String,
    headers: Option<&mut String>,
) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new("coll_import")).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.heading(format!("Importar {title}"));
        ui.label(label);
        ui.add(
            egui::TextEdit::singleline(url)
                .hint_text("https://api.example.com")
                .desired_width(f32::INFINITY),
        );
        ui.small(text);
        let required = headers.is_some();
        if let Some(headers) = headers {
            ui.label("Cabeceras, una por línea (opcional)");
            ui.add(
                egui::TextEdit::multiline(headers)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("Authorization: Bearer {{token}}")
                    .desired_rows(3)
                    .desired_width(f32::INFINITY),
            );
        }
        ui.horizontal(|ui| {
            let ready = url.contains("://") || (url.trim().is_empty() && !required);
            if ui.add_enabled(ready, egui::Button::new("Importar")).clicked() {
                answer = Some(true);
            }
            if ui.button("Cancelar").clicked() {
                answer = Some(false);
            }
        });
    });
    answer.or_else(|| modal.should_close().then_some(false))
}

fn rule_row(r: &SessionRule) -> Vec<RichText> {
    let target = match r.header.as_deref() {
        Some(h) if !h.is_empty() => format!("{} ({h})", r.target),
        _ => r.target.clone(),
    };
    vec![
        RichText::new(&r.name),
        RichText::new(&r.when),
        RichText::new(target),
        RichText::new(&r.regex).monospace(),
        RichText::new(r.group.to_string()),
        RichText::new(&r.variable).monospace(),
        yes_no(r.enabled),
    ]
}

fn vars_grid(ui: &mut egui::Ui, id: &str, vars: &Map<String, Value>) {
    egui::Grid::new(id).num_columns(2).show(ui, |ui| {
        for (k, v) in vars {
            ui.monospace(RichText::new(format!("{{{{{k}}}}}")).small());
            ui.monospace(RichText::new(shorten(&var_text(v), 100)).small().weak());
            ui.end_row();
        }
    });
}

fn edit_step_dialog(
    ctx: &egui::Context,
    method: &mut String,
    url: &mut String,
    body: &mut String,
) -> Option<bool> {
    let mut answer = None;
    egui::Modal::new(egui::Id::new("coll_edit_step")).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.heading("Editar paso");
        ui.horizontal(|ui| {
            ui.label("Método");
            method_edit(ui, method);
        });
        ui.label("URL");
        let mono = egui::TextStyle::Monospace;
        ui.add(
            egui::TextEdit::singleline(url)
                .font(mono.clone())
                .desired_width(f32::INFINITY),
        );
        ui.label("Body");
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(body)
                    .font(mono)
                    .desired_rows(8)
                    .desired_width(f32::INFINITY),
            );
        });
        ui.horizontal(|ui| {
            if ui.button("Aceptar").clicked() {
                answer = Some(true);
            }
            if ui.button("Cancelar").clicked() {
                answer = Some(false);
            }
        });
    });
    answer
}

impl Tab for CollectionsTab {
    fn tick(&mut self, ctx: &AppCtx) {
        let state = (ctx.current_project.clone(), data_revision());
        if self.loaded.as_ref() != Some(&state) {
            let keep = (self.page, self.layout, self.staged.take());
            *self = Self::new();
            (self.page, self.layout, self.staged) = keep;
            self.loaded = Some(state);
            if ctx.current_project.is_some() {
                self.load_colls(ctx);
                self.load_rules(ctx);
                self.load_relogin(ctx);
            }
        }
        // `on_action` no tiene contexto: el request pedido se añade aquí.
        if let (Some((cid, _)), Some(item)) = (self.adding_to, &self.staged) {
            let item = item.clone();
            self.add_item(ctx, cid, &item);
            self.adding_to = None;
            self.staged = None;
        }
        self.drain(ctx);
    }

    fn on_action(&mut self, action: &TabAction) {
        let TabAction::AddToCollection { method, url, headers_raw, body } = action
        else {
            return;
        };
        self.adding_to = self.adding_to.filter(|(_, at)| at.elapsed() < ADD_WAIT);
        self.staged = Some(NewItem {
            method: method.clone(),
            url: url.clone(),
            headers: rawhttp::lines_to_headers(headers_raw),
            body: body.clone(),
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        match self.page {
            Page::Collections => self.ui_collections(ui, ctx),
            Page::Session => self.ui_session(ui, ctx),
        }
    }
}

/// Dibuja una tab sin ventana ni backend. Falla si dos widgets comparten id,
/// que egui señala pintando un aviso.
#[cfg(test)]
pub(super) fn render(draw: impl FnMut(&mut egui::Ui, &AppCtx)) {
    use egui::Shape;

    fn texts(shape: &Shape, out: &mut Vec<String>) {
        match shape {
            Shape::Text(t) => out.push(t.galley.text().to_string()),
            Shape::Vec(list) => list.iter().for_each(|s| texts(s, out)),
            _ => {}
        }
    }

    let ctx = AppCtx {
        cmd: tokio::sync::mpsc::unbounded_channel().0,
        proxy: None,
        ws_connected: false,
        sse_connected: false,
        current_request: Some("GET http://h/".into()),
        current_project: Some("p".into()),
        refresh_projects: Default::default(),
        refresh_history: Default::default(),
        actions: Default::default(),
    };
    let egui_ctx = egui::Context::default();
    let size = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
    let mut draw = draw;
    for _ in 0..3 {
        let input = egui::RawInput { screen_rect: Some(size), ..Default::default() };
        let mut out = egui_ctx.run_ui(input, |ui| draw(ui, &ctx));
        let shapes = std::mem::take(&mut out.shapes);
        out.drop_without_applying_deltas();
        let mut found = Vec::new();
        shapes.iter().for_each(|s| texts(&s.shape, &mut found));
        let clash = found.iter().find(|t| t.contains("use of "));
        assert!(clash.is_none(), "{clash:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn item(id: i64, position: i64) -> CollectionItem {
        CollectionItem { id, position, ..Default::default() }
    }

    fn with_items(n: i64) -> CollectionsTab {
        let mut tab = CollectionsTab::new();
        tab.selected = Some(1);
        tab.items = (1..=n).map(|i| item(i, i)).collect();
        tab
    }

    /// Simula la respuesta de un paso lanzado con "Send Next".
    fn reply(tab: &mut CollectionsTab, next: bool, res: Result<StepResponse, String>) {
        let index = if next { tab.cursor } else { tab.steps.selected.unwrap() };
        let (tx, rx) = channel();
        tx.send(res).unwrap();
        tab.steps.selected = Some(index);
        tab.exec = Some(Exec { item: tab.items[index].id, next, rx: Some(rx) });
        tab.drain_exec();
        assert!(tab.exec.is_none());
    }

    fn ok(extracted: Value) -> Result<StepResponse, String> {
        let extracted_variables = vars(extracted);
        Ok(StepResponse { status_code: 200, extracted_variables, ..Default::default() })
    }

    #[test]
    fn relogin_form_round_trip() {
        let settings = Relogin {
            enabled: true,
            macro_id: Some(3),
            statuses: vec![401, 419],
            pattern: "x".into(),
        };
        let mut form = ReloginForm::from(settings.clone());
        let saved: Relogin = serde_json::from_value(form.to_json().unwrap()).unwrap();
        assert_eq!(saved, settings);
        form.statuses = "401 y".into();
        assert!(form.to_json().is_err());
        form = ReloginForm { enabled: true, ..Default::default() };
        assert!(form.to_json().is_err(), "falta la macro");
    }

    #[test]
    fn import_summary_names_the_missing_variables() {
        let v = json!({"format": "OpenAPI", "items": 3, "truncated": false,
                       "variables": ["id", "token"]});
        let text = import_message(&v);
        assert!(text.starts_with("OpenAPI: 3 requests"), "{text}");
        assert!(text.ends_with("variables: id, token"), "{text}");
    }

    #[test]
    fn substitute_like_the_backend() {
        let v = vars(json!({"t": "abc", "id": 42, "ok": true}));
        assert_eq!(substitute("{{t}}/{{id}}/{{ok}}/{{no}}", &v), "abc/42/True/{{no}}");
    }

    #[test]
    fn send_next_advances_and_stops_at_the_end() {
        let mut tab = with_items(2);
        reply(&mut tab, true, ok(json!({"a": 1})));
        // La respuesta visible es la del paso ejecutado, no la del siguiente.
        assert_eq!((tab.cursor, tab.steps.selected), (1, Some(0)));
        reply(&mut tab, true, Err("x".into()));
        assert_eq!(tab.cursor, 1);
        reply(&mut tab, true, ok(json!({"b": 2})));
        assert_eq!(tab.cursor, 2);
        assert_eq!(vars_text(&tab.vars), r#"{"a":1,"b":2}"#);
    }

    #[test]
    fn single_step_leaves_the_session_alone() {
        let mut tab = with_items(2);
        tab.steps.selected = Some(1);
        reply(&mut tab, false, ok(json!({"a": 1})));
        assert_eq!(tab.cursor, 0);
        assert!(tab.vars.is_empty());
        assert!(tab.results.contains_key(&2));
    }

    #[test]
    fn chain_log_and_final_variables() {
        let mut tab = with_items(2);
        let (tx, rx) = channel();
        tab.chain = Some(Chain { rx, vars: Map::new(), done: 0 });
        tab.log = Some("Ejecutando cadena…\n".into());
        tx.send((1, ok(json!({"a": 1})))).unwrap();
        tx.send((2, Err("boom".into()))).unwrap();
        drop(tx);
        tab.drain_chain();
        assert!(tab.chain.is_none());
        let log = tab.log.unwrap();
        assert!(log.starts_with("[1]") && log.contains("-> HTTP 200"), "{log}");
        assert!(log.contains("[2] ERROR: boom"), "{log}");
        assert!(log.ends_with(r#"Variables finales: {"a":1}"#), "{log}");
    }

    #[test]
    fn swapping_steps() {
        let items = [item(7, 1), item(8, 2)];
        assert_eq!(swapped_positions(&items, 0, 1), [(7, 2), (8, 1)]);
        let repeated = [item(7, 1), item(8, 1), item(9, 1)];
        assert_eq!(swapped_positions(&repeated, 1, 2), [(7, 1), (9, 2), (8, 3)]);
    }

    #[test]
    fn selection_follows_the_item_after_reload() {
        let mut tab = with_items(3);
        tab.steps.selected = Some(2);
        tab.cursor = 3;
        tab.on_items(vec![item(3, 1), item(1, 2)]);
        assert_eq!((tab.steps.selected, tab.cursor), (Some(0), 2));
    }

    #[test]
    fn action_is_staged_with_header_order() {
        let mut tab = CollectionsTab::new();
        tab.on_action(&TabAction::AddToCollection {
            method: "GET".into(),
            url: "http://h/../a".into(),
            headers_raw: "Z: 1\nA: 2".into(),
            body: String::new(),
        });
        let json = tab.staged.unwrap().to_json();
        assert_eq!(json["headers"].to_string(), r#"{"Z":"1","A":"2"}"#);
        assert_eq!(
            (&json["url"], &json["body"]),
            (&json!("http://h/../a"), &Value::Null)
        );
    }

    #[test]
    fn incomplete_extracts_are_skipped() {
        let row = |name: &str, path: &str| Extract {
            name: name.into(),
            source: "header".into(),
            path: path.into(),
        };
        let rows = [row(" t ", "Set-Cookie"), row("", "x"), row("y", " ")];
        let want = json!([{"name": "t", "source": "header", "path": "Set-Cookie"}]);
        assert_eq!(Value::from(extracts_json(&rows)), want);
    }

    #[test]
    fn rule_form_validation_keeps_the_regex_as_typed() {
        let mut form = RuleForm::default();
        assert!(form.to_json().is_err());
        form.name = " n ".into();
        form.variable = "v".into();
        form.regex = " a ".into();
        let v = form.to_json().unwrap();
        assert_eq!((&v["name"], &v["regex"]), (&json!("n"), &json!(" a ")));
        assert_eq!((&v["when"], &v["target"]), (&json!("request"), &json!("body")));
    }

    #[test]
    fn table_sorts_numbers_as_numbers() {
        let rows: Vec<_> = ["10", "9", "x"].map(|c| vec![RichText::new(c)]).into();
        assert_eq!(row_order(&rows, None), [0, 1, 2]);
        assert_eq!(row_order(&rows, Some((0, true)))[..2], [1, 0]);
        assert_eq!(row_order(&rows, Some((0, false)))[0], 2);
    }

    #[test]
    fn renders_every_state() {
        let mut tab = with_items(3);
        tab.colls = vec![CollectionRow { id: 1, name: "c".into(), item_count: 3 }];
        tab.items[1].var_extracts = vec![json!({"name": "a"}), json!({"name": "b"})];
        tab.staged = Some(NewItem {
            method: "GET".into(),
            url: "u".into(),
            headers: Map::new(),
            body: String::new(),
        });
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.steps.selected = Some(1);
        reply(&mut tab, false, ok(json!({"a": 1})));
        tab.vars = vars(json!({"x": "1", "y": "2"}));
        render(|ui, ctx| tab.ui(ui, ctx));
        let (method, url, body) = ("GET".into(), "u".into(), "b".into());
        for dialog in [
            Dialog::NewCollection("c".into()),
            Dialog::DeleteCollection(1, "c".into()),
            Dialog::EditStep { id: 1, method, url, body },
            Dialog::ImportFile { path: "a.json".into(), base_url: String::new() },
            Dialog::ImportGraphql { url: String::new(), headers: String::new() },
        ] {
            tab.dialog = dialog;
            render(|ui, ctx| tab.ui(ui, ctx));
        }
        tab.rules = vec![SessionRule::default(), SessionRule::default()];
        tab.live_vars = vars(json!({"x": "1", "y": "2"}));
        tab.macros = vec![(1, "a".into()), (2, "a".into())];
        tab.set_session_mode(true);
        render(|ui, ctx| tab.ui(ui, ctx));
    }

    #[test]
    #[should_panic(expected = "use of ")]
    fn render_detects_id_clashes() {
        render(|ui, _| {
            for _ in 0..2 {
                egui::ScrollArea::vertical().id_salt("x").show(ui, |ui| ui.label("a"));
            }
        });
    }

    /// Que aparezca un aviso no puede quitar el foco al campo que se edita.
    #[test]
    fn notice_does_not_shift_widget_ids() {
        let id_after = |mut notice: Notice| {
            let mut id = None;
            render(|ui, _| {
                show_notice(ui, &mut notice);
                id = Some(ui.text_edit_singleline(&mut String::new()).id);
            });
            id
        };
        assert_eq!(id_after(None), id_after(Some(("e".into(), true))));
    }
}
