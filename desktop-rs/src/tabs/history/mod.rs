//! Tab History: historial HTTP con filtro HTTPQL, Site Map, visores Request y
//! Response lado a lado, y la sub-pestaña WebSocket.

pub mod builder;
pub mod sitemap;
pub mod websocket;

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::api::{ApiClient, ApiError};
use crate::bridge::fetch;
use crate::ctx::{AppCtx, TabAction};
use crate::httpql::Reading;
use crate::models::{
    FilterPreset, RequestDetail, RequestSummary, SearchResponse, WsMessage,
};
use crate::rawhttp;
use crate::settings::Layout;
use crate::widgets::{Axis, BodyView, Kind, method_label, split, status_badge};

use super::Tab;
use super::extensions::actions;
use super::findings::history_evidence;
use super::projects::data_revision;

const DEBOUNCE: Duration = Duration::from_millis(400);
/// Con tráfico continuo, como mucho una búsqueda cada tanto.
const LIVE_INTERVAL: Duration = Duration::from_millis(300);
/// LIMIT suficientemente alto para traer todo (la tabla está virtualizada).
const ALL: i64 = 100_000_000;
const PAGE_SIZES: &[(i64, &str)] = &[
    (100, "Últimas 100"),
    (300, "Últimas 300"),
    (500, "Últimas 500"),
    (1000, "Últimas 1000"),
    (5000, "Últimas 5000"),
    (ALL, "Todas"),
];

const BUILTIN_PRESETS: &[(&str, &str)] = &[
    ("Errors (4xx/5xx)", "resp.code.gte:400"),
    ("Server errors (5xx)", "resp.code.gte:500"),
    ("GET requests", "req.method.eq:\"GET\""),
    ("POST requests", "req.method.eq:\"POST\""),
    ("Successful (2xx)", "resp.code.gte:200 AND resp.code.lt:300"),
    ("Only proxy traffic", "req.source.eq:proxy"),
    ("Redirects (3xx)", "resp.code.gte:300 AND resp.code.lt:400"),
];

const FILTER_EXAMPLES: &[(&str, &str)] = &[
    ("invalid token", "ese texto, en cualquier parte"),
    ("Authorization: Bearer", "un header, como se ve en pantalla"),
    ("eyJ[\\w-]+\\.eyJ", "un regex: aquí, tokens JWT"),
    ("\"/login?id=7\"", "entre comillas: literal, nunca regex"),
    ("status:4xx", "también 404, 401,403 o 400-499"),
    ("method:post host:api", "varias condiciones a la vez"),
    ("status:200 password", "una condición y un texto"),
    ("path:/api OR ext:json", "una u otra"),
    ("size>100k NOT ext:js", "respuestas grandes que no sean JS"),
    ("source:repeater", "lo enviado por una herramienta (intruder, mcp…)"),
    ("tag:idor", "lo que etiquetaste (note: busca en las notas)"),
    ("resp:error", "solo en la respuesta (req: en la petición)"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubTab {
    Http,
    Ws,
}

/// Acciones que necesitan el request completo (se pide sin truncar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendAction {
    Repeater,
    Intruder,
    Cipher,
    CompareA,
    CompareB,
    Collection,
    Macro,
    CopyCurl,
    Sqlmap,
}

/// Acción del menú contextual de una fila.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    Send(SendAction),
    CopyUrl,
    Render,
    Replay,
    ToggleSave,
    Annotate,
    Finding,
    Authz,
    /// Posición en `actions::available()`.
    Addon(usize),
    Delete,
}

const ROW_MENU: &[(&str, RowAction)] = &[
    ("Enviar al Repeater", RowAction::Send(SendAction::Repeater)),
    ("Enviar al Intruder", RowAction::Send(SendAction::Intruder)),
    ("Añadir a Collection", RowAction::Send(SendAction::Collection)),
    ("Enviar body al Decoder", RowAction::Send(SendAction::Cipher)),
    ("Comparar: fijar A", RowAction::Send(SendAction::CompareA)),
    ("Comparar: fijar B", RowAction::Send(SendAction::CompareB)),
    ("Copiar URL", RowAction::CopyUrl),
    ("Copiar como cURL", RowAction::Send(SendAction::CopyCurl)),
    ("Descargar para SQLMap", RowAction::Send(SendAction::Sqlmap)),
    ("Render en navegador", RowAction::Render),
    ("Replay en navegador", RowAction::Replay),
];

/// Abre el diálogo de hallazgo con estos requests como pasos.
fn add_finding<'a>(ctx: &AppCtx, rows: impl IntoIterator<Item = &'a RequestSummary>) {
    let evidence: Vec<_> = rows.into_iter().map(history_evidence).collect();
    ctx.send_action(TabAction::AddFinding {
        title: String::new(),
        target: evidence.first().and_then(|e| e["url"].as_str()).unwrap_or_default().into(),
        evidence,
    });
}

/// Menú contextual de una fila del historial o del Site Map.
fn row_menu(ui: &mut egui::Ui, row: &RequestSummary) -> Option<RowAction> {
    let mut picked = None;
    let save = if row.saved { "★ Quitar de guardados" } else { "☆ Guardar" };
    let tail = [
        (save, RowAction::ToggleSave),
        ("Etiquetas y nota…", RowAction::Annotate),
        ("Crear hallazgo…", RowAction::Finding),
        ("Probar autorización", RowAction::Authz),
        ("Eliminar request", RowAction::Delete),
    ];
    for (label, action) in ROW_MENU.iter().chain(&tail) {
        if *action == RowAction::ToggleSave {
            ui.separator();
        }
        if ui.button(*label).clicked() {
            picked = Some(*action);
            ui.close();
        }
    }
    let addons = actions::available();
    if !addons.is_empty() {
        ui.separator();
        for (i, action) in addons.iter().enumerate() {
            let hint = format!("Addon: {}", action.title);
            if ui.button(&action.label).on_hover_text(hint).clicked() {
                picked = Some(RowAction::Addon(i));
                ui.close();
            }
        }
    }
    picked
}

/// Tamaños y truncado que añade `/api/v2/requests/{id}/detail`.
#[derive(Debug, Clone, serde::Deserialize, Default)]
#[serde(default)]
struct Truncation {
    body_truncated: bool,
    response_body_truncated: bool,
    body_size: i64,
    response_body_size: i64,
}

struct Detail {
    data: RequestDetail,
    trunc: Truncation,
    /// Mensajes completos ya formateados para los visores.
    request: String,
    response: String,
}

impl Detail {
    fn parse(v: Value) -> Result<Self, String> {
        let trunc = Truncation::deserialize(&v).map_err(|e| e.to_string())?;
        let data: RequestDetail =
            serde_json::from_value(v).map_err(|e| e.to_string())?;
        let headers = rawhttp::headers_to_lines(&data.headers);
        let body = data.body.as_deref().unwrap_or_default();
        let request = rawhttp::format_request(&data.method, &data.url, &headers, body);
        let response = response_text(&data);
        Ok(Self { data, trunc, request, response })
    }

    fn truncated(&self) -> bool {
        self.trunc.body_truncated || self.trunc.response_body_truncated
    }
}

use serde::Deserialize as _;

fn response_text(d: &RequestDetail) -> String {
    let headers =
        d.response_headers.as_ref().map(rawhttp::headers_to_lines).unwrap_or_default();
    let body = d.response_body.as_deref().unwrap_or_default();
    rawhttp::format_response(d.response_status, &headers, body)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Id,
    Method,
    Status,
    Url,
    Mime,
    Size,
    Duration,
    Source,
    Time,
}

const COLUMNS: &[(Column, &str)] = &[
    (Column::Id, "#"),
    (Column::Method, "Method"),
    (Column::Status, "Status"),
    (Column::Url, "URL"),
    (Column::Mime, "Tipo"),
    (Column::Size, "Tamaño"),
    (Column::Duration, "ms"),
    (Column::Source, "Origen"),
    (Column::Time, "Hora"),
];

fn sort_rows(rows: &mut [RequestSummary], column: Column, ascending: bool) {
    let cmp = |a: &RequestSummary, b: &RequestSummary| -> Ordering {
        match column {
            Column::Id => a.id.cmp(&b.id),
            Column::Method => a.method.cmp(&b.method),
            Column::Status => a.response_status.cmp(&b.response_status),
            Column::Url => a.url.to_lowercase().cmp(&b.url.to_lowercase()),
            Column::Mime => a.mime.cmp(&b.mime),
            Column::Size => a.response_size.cmp(&b.response_size),
            Column::Duration => a.duration_ms.cmp(&b.duration_ms),
            Column::Source => a.source.cmp(&b.source),
            Column::Time => a.timestamp.cmp(&b.timestamp),
        }
    };
    rows.sort_by(|a, b| if ascending { cmp(a, b) } else { cmp(b, a) });
}

/// Refresco pendiente del listado.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Refresh {
    None,
    /// Tráfico nuevo: solo interesa si se ve la primera página.
    Live,
    /// Pedido por el usuario o por un cambio en los datos.
    Forced,
}

enum Dialog {
    None,
    ConfirmClear,
    SavePreset { name: String, ast: Value },
    /// Etiquetas separadas por comas y nota de un request.
    Annotate { id: i64, tags: String, notes: String, focus: Option<Field> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Tags,
    Notes,
}

pub struct HistoryTab {
    sub: SubTab,
    show_sitemap: bool,
    ws: websocket::WsViewer,
    sitemap: sitemap::SiteMap,
    /// Tamaños de los paneles; la shell los guarda en los ajustes.
    pub layout: Layout,

    query: String,
    focus_filter: bool,
    /// Cómo se entendió el filtro.
    reading: Reading,
    saved_only: bool,
    scope_only: bool,
    page: i64,
    page_size: i64,
    rows: Vec<RequestSummary>,
    /// Sube cada vez que cambian `rows`.
    revision: u64,
    total: i64,
    total_pages: i64,
    error: Option<String>,
    search_rx: Option<Receiver<Result<SearchResponse, String>>>,
    /// Última búsqueda completa: el historial en vivo la repite solo para lo nuevo.
    applied: Option<Value>,
    /// La búsqueda en curso es una de esas.
    live: bool,
    /// Último id que ya cubre `rows`.
    last_id: i64,
    last_search: Instant,
    dirty_at: Option<Instant>,
    refresh: Refresh,
    loaded_project: Option<String>,
    data_revision: u64,
    sort: (Column, bool),

    presets: Vec<FilterPreset>,
    presets_rx: Option<Receiver<Result<Vec<FilterPreset>, String>>>,
    builder: builder::FilterBuilder,
    builder_open: bool,
    dialog: Dialog,

    selected_id: Option<i64>,
    /// Marcados para encadenarlos en un hallazgo. Sobreviven a filtros y páginas; el
    /// orden por id es el cronológico.
    marked: BTreeMap<i64, RequestSummary>,
    scroll_to_selected: bool,
    detail: Option<Detail>,
    detail_error: Option<String>,
    detail_rx: Option<Receiver<Result<Value, String>>>,
    req_view: BodyView,
    resp_view: BodyView,

    /// Acciones en curso, cada una con su respuesta: pueden solaparse.
    actions: Vec<(SendAction, Receiver<Result<RequestDetail, String>>)>,
    /// Tickets pedidos para abrir páginas en el navegador.
    tickets: Vec<Receiver<Result<Value, String>>>,
    /// Resultado de guardar/eliminar/limpiar y de los presets.
    changes: (Sender<Result<Value, String>>, Receiver<Result<Value, String>>),
}

impl HistoryTab {
    pub fn new() -> Self {
        Self {
            sub: SubTab::Http,
            show_sitemap: false,
            ws: websocket::WsViewer::new(),
            sitemap: sitemap::SiteMap::new(),
            layout: Layout::default(),
            query: String::new(),
            focus_filter: false,
            reading: Reading::Empty,
            saved_only: false,
            scope_only: false,
            page: 1,
            page_size: 1000,
            rows: Vec::new(),
            revision: 0,
            total: 0,
            total_pages: 1,
            error: None,
            search_rx: None,
            applied: None,
            live: false,
            last_id: 0,
            last_search: Instant::now(),
            dirty_at: None,
            refresh: Refresh::None,
            loaded_project: None,
            data_revision: data_revision(),
            sort: (Column::Id, false),
            presets: Vec::new(),
            presets_rx: None,
            builder: builder::FilterBuilder::new(),
            builder_open: false,
            dialog: Dialog::None,
            selected_id: None,
            marked: BTreeMap::new(),
            scroll_to_selected: false,
            detail: None,
            detail_error: None,
            detail_rx: None,
            req_view: BodyView::new(),
            resp_view: BodyView::new(),
            actions: Vec::new(),
            tickets: Vec::new(),
            changes: channel(),
        }
    }

    /// Cambia el sub-tab activo (lo usa la página Proxy: History/WebSocket).
    pub fn set_sub(&mut self, sub: SubTab) {
        self.sub = sub;
    }

    /// Pide recargar la página actual en cuanto se pueda.
    pub fn request_refresh(&mut self) {
        self.refresh = Refresh::Forced;
    }

    /// Lleva el foco al filtro HTTPQL (Ctrl+L).
    pub fn focus_filter(&mut self) {
        self.focus_filter = true;
    }

    /// "MÉTODO url" del request seleccionado.
    pub fn current_label(&self) -> Option<String> {
        let id = self.selected_id?;
        if let Some(d) = self.detail.as_ref().filter(|d| d.data.id == id) {
            return Some(format!("{} {}", d.data.method, d.data.url));
        }
        let row = self.rows.iter().find(|r| r.id == id)?;
        Some(format!("{} {}", row.method, row.url))
    }

    /// Ejecuta una acción sobre el request seleccionado. False si no hay.
    pub fn send_current(&mut self, ctx: &AppCtx, action: SendAction) -> bool {
        let Some(id) = self.selected_id else { return false };
        self.start_action(ctx, id, action);
        true
    }

    fn reset(&mut self) {
        let keep = (std::mem::take(&mut self.query), self.page_size, self.layout);
        let sub = self.sub;
        *self = Self::new();
        (self.query, self.page_size, self.layout) = keep;
        self.sub = sub;
    }

    fn search(&mut self, ctx: &AppCtx) {
        self.reading = crate::httpql::reading(&self.query);
        let ast = match crate::httpql::parse(&self.query) {
            Ok(ast) => ast,
            // Como el original: con un filtro inválido se conservan las filas.
            Err(e) => {
                self.error = Some(format!("HTTPQL: {e}"));
                return;
            }
        };
        let body = json!({
            "query": self.query.trim(),
            "ast": ast,
            "page": self.page,
            "page_size": self.page_size,
            "saved_only": self.saved_only,
            "in_scope_only": self.scope_only,
        });
        self.dirty_at = None;
        self.live = false;
        self.applied = Some(body.clone());
        self.send_search(ctx, body);
    }

    /// Pide solo lo que llegó después de la última búsqueda, con su mismo filtro.
    fn search_live(&mut self, ctx: &AppCtx) {
        let Some(mut body) = self.applied.clone() else { return self.search(ctx) };
        body["after_id"] = json!(self.last_id);
        self.live = true;
        self.send_search(ctx, body);
    }

    fn send_search(&mut self, ctx: &AppCtx, body: Value) {
        self.refresh = Refresh::None;
        self.last_search = Instant::now();
        let (tx, rx) = channel();
        self.search_rx = Some(rx);
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.post("/api/requests/search", &body).await })
        });
    }

    fn search_from_start(&mut self, ctx: &AppCtx) {
        self.page = 1;
        self.search(ctx);
    }

    fn load_presets(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.presets_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/filter-presets").await })
        });
    }

    fn select(&mut self, ctx: &AppCtx, id: i64) {
        self.selected_id = Some(id);
        self.detail = None;
        self.load_detail(ctx, format!("/api/v2/requests/{id}/detail"));
    }

    fn load_detail(&mut self, ctx: &AppCtx, path: String) {
        self.detail_error = None;
        let (tx, rx) = channel();
        // Reemplazar el receptor descarta la respuesta de la selección anterior.
        self.detail_rx = Some(rx);
        fetch(&ctx.cmd, tx, move |api| Box::pin(async move { api.get(&path).await }));
    }

    fn start_action(&mut self, ctx: &AppCtx, id: i64, action: SendAction) {
        let (tx, rx) = channel();
        self.actions.push((action, rx));
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.get(&format!("/api/requests/{id}/detail")).await })
        });
    }

    /// Lanza un cambio en el backend; al terminar se recarga el listado.
    fn change<F>(&self, ctx: &AppCtx, req: F)
    where
        F: FnOnce(ApiClient) -> BoxFuture<'static, Result<Value, ApiError>>
            + Send
            + 'static,
    {
        fetch(&ctx.cmd, self.changes.0.clone(), req);
    }

    fn row_action(
        &mut self,
        ui: &egui::Ui,
        ctx: &AppCtx,
        id: i64,
        action: RowAction,
    ) {
        match action {
            RowAction::Send(a) => self.start_action(ctx, id, a),
            RowAction::CopyUrl => {
                if let Some(r) = self.rows.iter().find(|r| r.id == id) {
                    ui.ctx().copy_text(r.url.clone());
                    ctx.notify("URL copiada al portapapeles");
                }
            }
            RowAction::Render | RowAction::Replay => {
                let what =
                    if action == RowAction::Render { "render" } else { "replay" };
                let body = json!({ "path": format!("/api/requests/{id}/{what}") });
                let (tx, rx) = channel();
                self.tickets.push(rx);
                // El navegador no tiene el token: entra con un ticket temporal.
                fetch(&ctx.cmd, tx, move |api| {
                    Box::pin(async move { api.post("/api/tickets", &body).await })
                });
            }
            RowAction::Annotate => self.annotate(id, Field::Tags),
            RowAction::Finding => {
                let row = self.rows.iter().find(|r| r.id == id);
                if let Some(row) = row {
                    add_finding(ctx, [row]);
                }
            }
            RowAction::Authz => ctx.send_action(TabAction::TestAuthorization(id)),
            RowAction::Addon(i) => {
                if let Some(action) = actions::available().into_iter().nth(i) {
                    ctx.send_action(TabAction::RunAddon { action, request: id });
                }
            }
            RowAction::ToggleSave => self.change(ctx, move |api| {
                Box::pin(async move {
                    api.put(&format!("/api/requests/{id}/save"), &json!({})).await
                })
            }),
            RowAction::Delete => {
                self.marked.remove(&id);
                if self.selected_id == Some(id) {
                    self.selected_id = None;
                    self.detail = None;
                }
                self.change(ctx, move |api| {
                    Box::pin(async move {
                        api.delete(&format!("/api/requests/{id}")).await
                    })
                });
            }
        }
    }

    fn annotate(&mut self, id: i64, field: Field) {
        if let Some(r) = self.rows.iter().find(|r| r.id == id) {
            self.dialog = Dialog::Annotate {
                id,
                tags: r.tags.join(", "),
                notes: r.notes.clone(),
                focus: Some(field),
            };
        }
    }

    fn drain(&mut self, ctx: &AppCtx) {
        self.tickets.retain(|rx| match rx.try_recv() {
            Ok(Ok(v)) => {
                let path = v["url"].as_str().unwrap_or_default();
                let url = format!("{}{path}", crate::api::base_url());
                ctx.send_action(TabAction::OpenUrl(url));
                false
            }
            Ok(Err(e)) => {
                ctx.notify(format!("Error: {e}"));
                false
            }
            Err(e) => e == std::sync::mpsc::TryRecvError::Empty,
        });
        if let Some(res) = take(&mut self.search_rx) {
            self.on_search(ctx, res);
        }
        match take(&mut self.presets_rx) {
            Some(Ok(presets)) => self.presets = presets,
            Some(Err(e)) => ctx.notify(format!("Presets: {e}")),
            None => {}
        }
        if let Some(res) = take(&mut self.detail_rx) {
            match res.and_then(Detail::parse) {
                Ok(d) => self.detail = Some(d),
                Err(e) => self.detail_error = Some(e),
            }
        }
        while let Ok(res) = self.changes.1.try_recv() {
            match res {
                Ok(_) => {
                    self.refresh = Refresh::Forced;
                    self.load_presets(ctx);
                }
                Err(e) => ctx.notify(format!("Error: {e}")),
            }
        }
        self.actions.retain(|(action, rx)| match rx.try_recv() {
            Ok(Ok(d)) => {
                exec_action(ctx, *action, &d);
                false
            }
            Ok(Err(e)) => {
                ctx.notify(format!("Error: {e}"));
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => false,
        });
    }

    fn on_search(&mut self, ctx: &AppCtx, res: Result<SearchResponse, String>) {
        let resp = match res {
            Ok(SearchResponse { error: Some(e), .. }) | Err(e) => {
                self.error = Some(e);
                return;
            }
            Ok(resp) => resp,
        };
        self.error = None;
        if self.live {
            return self.on_live(ctx, resp);
        }
        self.last_id = resp.last_id;
        self.total = resp.total;
        self.total_pages = resp.total_pages.max(1);
        self.page = resp.page.max(1);
        self.rows = resp.requests;
        sort_rows(&mut self.rows, self.sort.0, self.sort.1);
        self.revision += 1;
        self.keep_selection(ctx);
    }

    /// Añade lo nuevo a la primera página sin volver a cargarla.
    fn on_live(&mut self, ctx: &AppCtx, resp: SearchResponse) {
        // Más nuevas de las que caben, o un historial que se ha vaciado.
        if resp.total > self.page_size || resp.last_id < self.last_id {
            self.refresh = Refresh::Forced;
            return;
        }
        let since = self.last_id;
        self.last_id = resp.last_id;
        let known: HashSet<i64> = self.rows.iter().map(|r| r.id).collect();
        let new = resp.requests.into_iter();
        let new: Vec<_> =
            new.filter(|r| r.id > since && !known.contains(&r.id)).collect();
        if new.is_empty() {
            return;
        }
        // Una fila puede llegar tras leer `last_id`: no contarla dos veces.
        self.last_id = new.iter().map(|r| r.id).fold(self.last_id, i64::max);
        self.total += new.len() as i64;
        self.total_pages = (self.total.saturating_sub(1) / self.page_size + 1).max(1);
        self.rows.extend(new);
        let limit = usize::try_from(self.page_size).unwrap_or(usize::MAX);
        if self.rows.len() > limit {
            sort_rows(&mut self.rows, Column::Id, false);
            self.rows.truncate(limit);
        }
        sort_rows(&mut self.rows, self.sort.0, self.sort.1);
        self.revision += 1;
        self.keep_selection(ctx);
    }

    /// Conserva la selección si sigue en la lista; si no, la primera fila.
    fn keep_selection(&mut self, ctx: &AppCtx) {
        if !self.rows.iter().any(|r| Some(r.id) == self.selected_id) {
            if let Some(id) = self.rows.first().map(|r| r.id) {
                self.select(ctx, id);
            }
        }
    }

    fn ui_http(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.filter_bar(ui, ctx);
        let Layout { mut table, mut request } = self.layout;
        let default = Layout::default();
        split(ui, "table", Axis::Vertical, &mut table, default.table, 90.0, |top, bot| {
            self.list_ui(top, ctx);
            self.detail_ui(bot, ctx, &mut request);
        });
        self.layout = Layout { table, request }.sanitized();
        self.dialogs(ui, ctx);
    }

    fn list_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.show_sitemap, false, "Requests");
            ui.selectable_value(&mut self.show_sitemap, true, "Site Map");
            ui.separator();
            self.paging(ui, ctx);
            self.marked_bar(ui, ctx);
        });
        if self.show_sitemap {
            let event = self.sitemap.show(
                ui,
                ctx,
                &self.rows,
                self.revision,
                self.selected_id,
            );
            match event {
                Some(sitemap::Event::Select(id)) => self.select(ctx, id),
                Some(sitemap::Event::Action(id, a)) => self.row_action(ui, ctx, id, a),
                None => {}
            }
        } else {
            self.table(ui, ctx);
        }
    }

    fn marked_bar(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        if self.marked.is_empty() {
            return;
        }
        ui.separator();
        ui.strong(format!("{} marcados", self.marked.len()));
        let hint = "Encadenarlos, en orden, como evidencia de un hallazgo";
        if ui.button("Crear hallazgo…").on_hover_text(hint).clicked() {
            add_finding(ctx, self.marked.values());
        }
        if ui.button("Desmarcar").clicked() {
            self.marked.clear();
        }
    }

    /// Marca o desmarca una fila visible.
    fn toggle_mark(&mut self, id: i64) {
        if self.marked.remove(&id).is_none() {
            let row = self.rows.iter().find(|r| r.id == id);
            self.marked.extend(row.map(|r| (id, r.clone())));
        }
    }

    /// Marca las filas visibles entre la seleccionada y `id`.
    fn mark_range(&mut self, id: i64) {
        let at = |id| self.rows.iter().position(|r| r.id == id);
        let Some(to) = at(id) else { return };
        let from = self.selected_id.and_then(at).unwrap_or(to);
        let range = &self.rows[from.min(to)..=from.max(to)];
        self.marked.extend(range.iter().map(|r| (r.id, r.clone())));
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Filtro:");
            let hint = "Texto o regex…  o status:4xx method:post host:api";
            let width = (ui.available_width() - 520.0).max(220.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text(hint)
                    .desired_width(width)
                    .font(egui::TextStyle::Monospace),
            );
            if std::mem::take(&mut self.focus_filter) {
                resp.request_focus();
            }
            if resp.changed() {
                self.reading = crate::httpql::reading(&self.query);
                let parsed = crate::httpql::parse(&self.query);
                self.error = parsed.err().map(|e| format!("HTTPQL: {e}"));
                self.dirty_at = Some(Instant::now());
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                self.search_from_start(ctx);
            }
            if !self.query.is_empty()
                && ui.small_button("✕").on_hover_text("Quitar filtro").clicked()
            {
                self.query.clear();
                self.search_from_start(ctx);
            }
            self.examples_menu(ui, ctx);
            if ui
                .button("Constructor")
                .on_hover_text("Constructor visual de filtro HTTPQL")
                .clicked()
            {
                self.builder_open = true;
            }
            self.presets_menu(ui, ctx);
            for (on, label, hint) in [
                (&mut self.scope_only, "Scope", "Solo requests en scope"),
                (&mut self.saved_only, "★", "Solo guardados"),
            ] {
                if ui.toggle_value(on, label).on_hover_text(hint).clicked() {
                    self.page = 1;
                    self.refresh = Refresh::Forced;
                }
            }
            if ui
                .button("Limpiar")
                .on_hover_text("Vaciar el historial (conserva los guardados)")
                .clicked()
            {
                self.dialog = Dialog::ConfirmClear;
            }
            if ui.button("↻").on_hover_text("Recargar (F5)").clicked() {
                self.refresh = Refresh::Forced;
                self.load_presets(ctx);
            }
        });
        if let Some(e) = &self.error {
            let hint = "Para buscarlo como texto, escríbelo entre comillas dobles";
            ui.colored_label(crate::theme::current().red, e).on_hover_text(hint);
        } else if let Reading::Text { text, regex } = &self.reading {
            let kind = if *regex { "el regex" } else { "el texto" };
            let line = format!("Buscando {kind} «{text}» en URL, headers y body");
            ui.add(egui::Label::new(egui::RichText::new(line).weak()).truncate());
        }
    }

    /// Ejemplos del filtro; al pulsar uno, se aplica.
    fn examples_menu(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let mut apply = None;
        let menu = ui.menu_button("?", |ui| {
            ui.set_max_width(520.0);
            ui.label("Escribe lo que buscas, tal cual o como regex, o usa condiciones:");
            egui::Grid::new("filter_examples").num_columns(2).show(ui, |ui| {
                for (query, meaning) in FILTER_EXAMPLES {
                    let text = egui::RichText::new(*query).monospace();
                    if ui.button(text).clicked() {
                        apply = Some((*query).to_string());
                    }
                    ui.weak(*meaning);
                    ui.end_row();
                }
            });
            ui.weak("Campos: method host path query ext port tls status size req resp \
                 source tag note");
        });
        menu.response.on_hover_text("Ejemplos de filtros");
        if let Some(q) = apply {
            self.query = q;
            self.search_from_start(ctx);
        }
    }

    fn presets_menu(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let mut apply = None;
        let mut delete = None;
        let mut save = false;
        ui.menu_button("Presets", |ui| {
            save = ui.button("Guardar filtro actual…").clicked();
            ui.separator();
            for (name, query) in BUILTIN_PRESETS {
                if ui.button(*name).on_hover_text(*query).clicked() {
                    apply = Some((*query).to_string());
                }
            }
            if !self.presets.is_empty() {
                ui.separator();
            }
            for p in &self.presets {
                ui.menu_button(&p.name, |ui| {
                    if ui.button("Aplicar").on_hover_text(&p.query).clicked() {
                        apply = Some(p.query.clone());
                    }
                    if ui.button("Eliminar").clicked() {
                        delete = Some(p.id);
                    }
                });
            }
        });
        if let Some(q) = apply {
            self.query = q;
            self.search_from_start(ctx);
        }
        if let Some(id) = delete {
            self.change(ctx, move |api| {
                Box::pin(async move {
                    api.delete(&format!("/api/filter-presets/{id}")).await
                })
            });
        }
        if save {
            match crate::httpql::parse(&self.query) {
                Ok(Some(ast)) => {
                    self.dialog = Dialog::SavePreset { name: String::new(), ast };
                }
                Ok(None) => ctx.notify("El filtro está vacío; no hay nada que guardar"),
                Err(e) => ctx.notify(format!("HTTPQL no válido: {e}")),
            }
        }
    }

    fn paging(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let before = (self.page, self.page_size);
        let label = PAGE_SIZES
            .iter()
            .find(|(n, _)| *n == self.page_size)
            .map_or("", |(_, label)| label);
        egui::ComboBox::from_id_salt("history_page_size").selected_text(label).show_ui(
            ui,
            |ui| {
                for (size, label) in PAGE_SIZES {
                    ui.selectable_value(&mut self.page_size, *size, *label);
                }
            },
        );
        if self.page_size != before.1 {
            self.page = 1;
        }
        if self.total_pages > 1 {
            let last = self.total_pages;
            for (label, to, on) in [
                ("«", 1, self.page > 1),
                ("‹", self.page - 1, self.page > 1),
                ("›", self.page + 1, self.page < last),
                ("»", last, self.page < last),
            ] {
                if ui.add_enabled(on, egui::Button::new(label)).clicked() {
                    self.page = to;
                }
            }
            ui.weak(format!("Página {} de {last}", self.page));
        }
        ui.weak(format!("{} de {} requests", self.rows.len(), self.total));
        if (self.page, self.page_size) != before {
            self.search(ctx);
        }
    }

    /// Flechas y S/T/N cuando ningún campo tiene el foco.
    fn table_keys(&mut self, ui: &egui::Ui, ctx: &AppCtx) {
        let busy = ui.memory(|m| m.focused().is_some())
            || !matches!(self.dialog, Dialog::None);
        if self.rows.is_empty() || busy {
            return;
        }
        let (up, down) = ui.input(|i| {
            (i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown))
        });
        let letter = |key| ui.input(|i| i.modifiers.is_none() && i.key_pressed(key));
        if let Some(id) = self.selected_id {
            if letter(egui::Key::S) {
                self.row_action(ui, ctx, id, RowAction::ToggleSave);
            } else if letter(egui::Key::T) {
                self.annotate(id, Field::Tags);
            } else if letter(egui::Key::N) {
                self.annotate(id, Field::Notes);
            }
        }
        if up == down {
            return;
        }
        let at = self.rows.iter().position(|r| Some(r.id) == self.selected_id);
        let next = match at {
            None => 0,
            Some(i) if down => (i + 1).min(self.rows.len() - 1),
            Some(i) => i.saturating_sub(1),
        };
        if Some(next) != at {
            self.select(ctx, self.rows[next].id);
            self.scroll_to_selected = true;
        }
    }

    fn empty_message(&self, ui: &mut egui::Ui) {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            if self.search_rx.is_some() {
                ui.spinner();
            } else if !self.query.trim().is_empty() || self.scope_only || self.saved_only
            {
                ui.weak("Ningún request coincide con el filtro");
            } else {
                ui.weak("Aún no hay tráfico capturado");
                ui.small("Inicia el proxy y navega para ver las peticiones aquí.");
            }
        });
    }

    fn table(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.table_keys(ui, ctx);
        if self.rows.is_empty() {
            self.empty_message(ui);
            return;
        }
        // Si las etiquetas fueran seleccionables se quedarían con el clic.
        ui.style_mut().interaction.selectable_labels = false;
        let mut clicked = None;
        let mut toggled = None;
        let mut action = None;
        let mut sort = self.sort;
        let selected = self.selected_id;
        let (rows, marked) = (&self.rows, &self.marked);

        use egui_extras::Column as Col;
        let mut table = egui_extras::TableBuilder::new(ui)
            .id_salt("history_table")
            .striped(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Col::initial(84.0).at_least(60.0).resizable(true))
            .column(Col::initial(75.0).at_least(50.0).resizable(true))
            .column(Col::initial(60.0).at_least(45.0).resizable(true))
            .column(Col::remainder().at_least(150.0).clip(true))
            .column(Col::initial(90.0).at_least(40.0).resizable(true).clip(true))
            .column(Col::initial(70.0).at_least(40.0).resizable(true))
            .column(Col::initial(50.0).at_least(30.0).resizable(true))
            .column(Col::initial(70.0).at_least(40.0).resizable(true).clip(true))
            .column(Col::exact(75.0))
            .auto_shrink([false, false])
            .min_scrolled_height(0.0);
        if std::mem::take(&mut self.scroll_to_selected) {
            if let Some(i) = rows.iter().position(|r| Some(r.id) == selected) {
                table = table.scroll_to_row(i, None);
            }
        }
        table
            .header(20.0, |mut header| {
                for (column, label) in COLUMNS {
                    header.col(|ui| {
                        let arrow = match sort {
                            (c, asc) if c == *column => if asc { " ▲" } else { " ▼" },
                            _ => "",
                        };
                        let text = egui::RichText::new(format!("{label}{arrow}")).strong();
                        if ui.add(egui::Button::new(text).frame(false)).clicked() {
                            sort = match sort {
                                (c, asc) if c == *column => (c, !asc),
                                _ => (*column, *column != Column::Id),
                            };
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(18.0, rows.len(), |mut row| {
                    let r = &rows[row.index()];
                    row.set_selected(selected == Some(r.id));
                    row.col(|ui| {
                        let mut on = marked.contains_key(&r.id);
                        let hint = "Marcar para encadenar en un hallazgo (Ctrl+clic; \
                                    Mayús+clic marca un rango)";
                        if ui.checkbox(&mut on, "").on_hover_text(hint).clicked() {
                            toggled = Some(r.id);
                        }
                        let star = if r.saved { " ★" } else { "" };
                        let note = if r.notes.is_empty() { "" } else { " ✎" };
                        let label = ui.weak(format!("{}{star}{note}", r.id));
                        if !r.notes.is_empty() {
                            label.on_hover_text(&r.notes);
                        }
                    });
                    row.col(|ui| method_label(ui, &r.method));
                    row.col(|ui| status_badge(ui, r.response_status));
                    row.col(|ui| {
                        for tag in &r.tags {
                            let accent = crate::theme::current().accent;
                            ui.label(egui::RichText::new(tag).small().color(accent));
                        }
                        let text = egui::RichText::new(&r.url).monospace();
                        let text = if r.in_scope { text } else { text.weak() };
                        ui.add(egui::Label::new(text).truncate());
                    });
                    let mime = r.mime.as_deref().map(short_mime).unwrap_or_default();
                    let size = r.response_size.map(fmt_size).unwrap_or_default();
                    let ms = r.duration_ms.map(|n| n.to_string()).unwrap_or_default();
                    let time = fmt_time(&r.timestamp);
                    for text in [mime, &size, &ms, &r.source, &time] {
                        row.col(|ui| {
                            ui.weak(text);
                        });
                    }
                    let resp = row.response();
                    if resp.clicked() {
                        clicked = Some(r.id);
                    }
                    resp.context_menu(|ui| {
                        if let Some(a) = row_menu(ui, r) {
                            action = Some((r.id, a));
                        }
                    });
                });
            });

        if sort != self.sort {
            self.sort = sort;
            sort_rows(&mut self.rows, sort.0, sort.1);
            self.revision += 1;
        }
        if let Some(id) = toggled {
            self.toggle_mark(id);
        }
        if let Some(id) = clicked {
            let keys = ui.input(|i| i.modifiers);
            if keys.shift {
                return self.mark_range(id);
            } else if keys.command {
                return self.toggle_mark(id);
            }
            // Soltar el foco del filtro para que funcionen las flechas.
            ui.memory_mut(|m| m.stop_text_input());
            self.select(ctx, id);
        }
        if let Some((id, a)) = action {
            self.row_action(ui, ctx, id, a);
        }
    }

    fn detail_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, frac: &mut f32) {
        let Some(id) = self.selected_id else {
            ui.weak("Selecciona una petición para ver su detalle.");
            return;
        };
        if let Some(e) = &self.detail_error {
            ui.colored_label(crate::theme::current().red, e);
        }
        let Some(d) = &self.detail else {
            if self.detail_rx.is_some() {
                ui.spinner();
            }
            return;
        };
        if d.truncated() {
            let t = &d.trunc;
            let size = fmt_size(t.body_size.max(t.response_body_size));
            let mut load = false;
            ui.horizontal(|ui| {
                ui.colored_label(
                    crate::theme::current().orange,
                    "Contenido truncado para la vista previa.",
                );
                load = ui.button(format!("Cargar completo ({size})")).clicked();
            });
            if load {
                self.load_detail(ctx, format!("/api/requests/{id}/detail"));
                return;
            }
        }
        let mut picked = None;
        let default = Layout::default().request;
        split(ui, "request", Axis::Horizontal, frac, default, 160.0, |left, right| {
            left.strong("Request");
            self.req_view.show_with(left, &d.request, Kind::Message, |ui| {
                for (label, action) in [
                    ("Enviar a Repeater", SendAction::Repeater),
                    ("Enviar a Intruder", SendAction::Intruder),
                    ("Copiar como cURL", SendAction::CopyCurl),
                    ("Guardar para SQLMap…", SendAction::Sqlmap),
                ] {
                    if ui.button(label).clicked() {
                        picked = Some(action);
                        ui.close();
                    }
                }
            });
            right.strong("Response");
            self.resp_view.set_url(&d.data.url);
            self.resp_view.show_message(right, &d.response);
        });
        if let Some(action) = picked {
            self.start_action(ctx, id, action);
        }
    }

    fn dialogs(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        if self.builder_open {
            let mut open = true;
            if let Some(q) = self.builder.show(ui.ctx(), &mut open) {
                self.query = q;
                self.search_from_start(ctx);
            }
            self.builder_open = open;
        }
        let mut close = false;
        let mut accept = false;
        let title = match &self.dialog {
            Dialog::None => return,
            Dialog::ConfirmClear => "Limpiar historial",
            Dialog::SavePreset { .. } => "Guardar preset",
            Dialog::Annotate { .. } => "Etiquetas y nota",
        };
        egui::Modal::new(egui::Id::new("history_dialog")).show(ui.ctx(), |ui| {
            ui.heading(title);
            let ok = match &mut self.dialog {
                Dialog::SavePreset { name, .. } => {
                    ui.label("Nombre del preset:");
                    ui.text_edit_singleline(name).request_focus();
                    accept |= ui.input(|i| i.key_pressed(egui::Key::Enter));
                    "Guardar"
                }
                Dialog::Annotate { tags, notes, focus, .. } => {
                    ui.label("Etiquetas, separadas por comas:");
                    let tags = ui.text_edit_singleline(tags);
                    accept |= tags.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.label("Nota (Ctrl+Enter guarda):");
                    let notes = ui.text_edit_multiline(notes);
                    accept |= ui
                        .input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
                    match focus.take() {
                        Some(Field::Tags) => tags.request_focus(),
                        Some(Field::Notes) => notes.request_focus(),
                        None => {}
                    }
                    "Guardar"
                }
                _ => {
                    ui.label(
                        "¿Eliminar del historial todos los requests no guardados? \
                         Los guardados se conservan.",
                    );
                    "Limpiar"
                }
            };
            ui.horizontal(|ui| {
                accept |= ui.button(ok).clicked();
                close = ui.button("Cancelar").clicked()
                    || ui.input(|i| i.key_pressed(egui::Key::Escape));
            });
        });
        if accept {
            self.accept_dialog(ctx);
        } else if close {
            self.dialog = Dialog::None;
        }
    }

    fn accept_dialog(&mut self, ctx: &AppCtx) {
        match std::mem::replace(&mut self.dialog, Dialog::None) {
            Dialog::None => {}
            Dialog::ConfirmClear => {
                self.marked.clear();
                self.selected_id = None;
                self.detail = None;
                self.page = 1;
                self.change(ctx, |api| {
                    Box::pin(async move {
                        api.delete("/api/requests?keep_saved=true").await
                    })
                });
            }
            Dialog::Annotate { id, tags, notes, .. } => {
                let tags: Vec<&str> = tags.split(',').map(str::trim).collect();
                let body = json!({ "tags": tags, "notes": notes.trim() });
                self.change(ctx, move |api| {
                    Box::pin(async move {
                        api.put(&format!("/api/requests/{id}/annotate"), &body).await
                    })
                });
            }
            Dialog::SavePreset { name, ast } => {
                let name = name.trim().to_string();
                if name.is_empty() {
                    self.dialog = Dialog::SavePreset { name, ast };
                    return;
                }
                let body = json!({ "name": name, "query": self.query, "ast": ast });
                self.change(ctx, move |api| {
                    Box::pin(async move { api.post("/api/filter-presets", &body).await })
                });
            }
        }
    }
}

/// Saca el resultado de una llamada en curso, si ya llegó.
fn take<T>(slot: &mut Option<Receiver<T>>) -> Option<T> {
    match slot.as_ref()?.try_recv() {
        Ok(v) => {
            *slot = None;
            Some(v)
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => None,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            *slot = None;
            None
        }
    }
}

impl Tab for HistoryTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if ctx.current_project != self.loaded_project {
            self.reset();
            self.loaded_project = ctx.current_project.clone();
            if ctx.current_project.is_some() {
                self.search(ctx);
                self.load_presets(ctx);
            }
        }
        // Un import pudo traer presets; la tabla la refresca `request_history_refresh`.
        let revision = data_revision();
        if self.data_revision != revision {
            self.data_revision = revision;
            self.load_presets(ctx);
        }
        self.drain(ctx);
    }

    fn on_ws(&mut self, msg: &WsMessage) {
        if msg.kind != "new_request" {
            return;
        }
        // Los frames WebSocket llegan también como new_request.
        if msg.data["request_type"] == "websocket" {
            self.ws.on_live_frame(msg.data["url"].as_str().unwrap_or_default());
        } else {
            self.refresh = self.refresh.max(Refresh::Live);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        if self.sub == SubTab::Ws {
            self.ws.show(ui, ctx);
            return;
        }
        if let Some(t) = self.dirty_at {
            if t.elapsed() < DEBOUNCE {
                ui.ctx().request_repaint_after(DEBOUNCE - t.elapsed());
            } else {
                self.dirty_at = None;
                if self.error.is_none() {
                    self.search_from_start(ctx);
                }
            }
        }
        let live = self.refresh == Refresh::Live && self.page == 1;
        // Una búsqueda en vuelo cada vez: si no, con tráfico constante cada
        // evento descartaría la respuesta anterior y la tabla no avanzaría.
        if (live || self.refresh == Refresh::Forced) && self.search_rx.is_none() {
            let wait = LIVE_INTERVAL.saturating_sub(self.last_search.elapsed());
            if self.refresh == Refresh::Forced {
                self.search(ctx);
            } else if wait.is_zero() {
                self.search_live(ctx);
            } else {
                ui.ctx().request_repaint_after(wait);
            }
        }
        self.ui_http(ui, ctx);
    }
}

fn exec_action(ctx: &AppCtx, action: SendAction, d: &RequestDetail) {
    let method = d.method.clone();
    let url = d.url.clone();
    let headers_raw = rawhttp::headers_to_lines(&d.headers);
    let body = d.body.clone().unwrap_or_default();
    ctx.send_action(match action {
        SendAction::Repeater => {
            TabAction::SendToRepeater { method, url, headers_raw, body }
        }
        SendAction::Intruder => {
            TabAction::SendToIntruder { method, url, headers_raw, body }
        }
        SendAction::Collection => {
            TabAction::AddToCollection { method, url, headers_raw, body }
        }
        SendAction::Macro => TabAction::AddToMacro { method, url, headers_raw, body },
        SendAction::Cipher => TabAction::SendToCipher(body),
        SendAction::CopyCurl => TabAction::CopyText {
            text: rawhttp::to_curl(d),
            notice: "Comando cURL copiado al portapapeles".into(),
        },
        SendAction::Sqlmap => {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Guardar request para SQLMap")
                .set_file_name("request.txt")
                .save_file()
            else {
                return;
            };
            TabAction::Notify(match std::fs::write(&path, rawhttp::to_sqlmap(d)) {
                Ok(()) => format!("Request guardado: sqlmap -r {}", path.display()),
                Err(e) => format!("No se pudo guardar: {e}"),
            })
        }
        SendAction::CompareA | SendAction::CompareB => {
            let label = format!("{method} {url}");
            let request = rawhttp::format_request(&method, &url, &headers_raw, &body);
            let response =
                if d.response_status.is_some() { response_text(d) } else { String::new() };
            if action == SendAction::CompareA {
                TabAction::SetCompareA { label, request, response }
            } else {
                TabAction::SetCompareB { label, request, response }
            }
        }
    });
}

/// `json` en vez de `application/json`.
fn short_mime(mime: &str) -> &str {
    mime.split_once('/').map_or(mime, |(_, kind)| kind)
}

/// `HH:MM:SS` de una marca ISO.
fn fmt_time(ts: &str) -> String {
    ts.split_once('T').map_or(ts, |(_, t)| t).chars().take(8).collect()
}

fn fmt_size(n: i64) -> String {
    match n {
        ..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::UiCommand;

    #[test]
    fn detail_keeps_header_order_and_truncation() {
        let raw = r#"{"id": 3, "method": "GET", "url": "http://h/../a",
            "headers": {"Z": "1", "A": "2"}, "body": null, "response_status": 204,
            "response_headers": {}, "response_body": "", "body_truncated": false,
            "response_body_truncated": true, "response_body_size": 99}"#;
        let d = Detail::parse(serde_json::from_str(raw).unwrap()).unwrap();
        assert_eq!(d.request, "GET http://h/../a\nZ: 1\nA: 2");
        assert_eq!(d.response, "HTTP 204");
        assert!(d.truncated());
        assert_eq!(d.trunc.response_body_size, 99);
    }

    #[test]
    fn sorting_by_every_column() {
        let row = |id, method: &str, status| RequestSummary {
            id,
            method: method.into(),
            response_status: status,
            ..Default::default()
        };
        let mut rows = vec![row(9, "POST", Some(200)), row(10, "GET", None)];
        sort_rows(&mut rows, Column::Id, false);
        assert_eq!(rows[0].id, 10);
        sort_rows(&mut rows, Column::Status, false);
        assert_eq!(rows[0].id, 9);
        sort_rows(&mut rows, Column::Method, true);
        assert_eq!(rows[0].id, 10);
    }

    #[test]
    fn forced_refresh_wins_over_live() {
        let mut tab = HistoryTab::new();
        let msg = |kind: &str| {
            let raw = format!(
                r#"{{"type":"new_request","data":{{"request_type":"{kind}","url":"u"}}}}"#
            );
            WsMessage::parse(&raw).unwrap()
        };
        tab.on_ws(&msg("websocket"));
        assert!(tab.refresh == Refresh::None);
        tab.on_ws(&msg("http"));
        assert!(tab.refresh == Refresh::Live);
        tab.request_refresh();
        tab.on_ws(&msg("http"));
        assert!(tab.refresh == Refresh::Forced);
    }

    fn context() -> (AppCtx, tokio::sync::mpsc::UnboundedReceiver<UiCommand>) {
        let (cmd, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = AppCtx {
            cmd,
            proxy: None,
            ws_connected: true,
            sse_connected: true,
            current_request: None,
            current_project: Some("p".into()),
            refresh_projects: Default::default(),
            refresh_history: Default::default(),
            actions: Default::default(),
        };
        (ctx, rx)
    }

    fn found(ids: &[i64], total: i64, last_id: i64) -> SearchResponse {
        let row = |id: &i64| RequestSummary { id: *id, ..Default::default() };
        let requests = ids.iter().map(row).collect();
        SearchResponse { requests, total, last_id, page: 1, ..Default::default() }
    }

    fn ids(tab: &HistoryTab) -> Vec<i64> {
        tab.rows.iter().map(|r| r.id).collect()
    }

    #[test]
    fn marks_survive_the_filter_and_stay_in_order() {
        let (ctx, _rx) = context();
        let mut tab = HistoryTab::new();
        let marked = |tab: &HistoryTab| tab.marked.keys().copied().collect::<Vec<_>>();
        tab.on_search(&ctx, Ok(found(&[9, 8, 7, 6], 4, 9)));
        tab.selected_id = Some(9);
        tab.mark_range(7);
        tab.toggle_mark(8);
        assert_eq!(marked(&tab), [7, 9]);
        tab.on_search(&ctx, Ok(found(&[3, 2], 2, 9)));
        tab.toggle_mark(3);
        assert_eq!(marked(&tab), [3, 7, 9]);
        add_finding(&ctx, tab.marked.values());
        let actions = ctx.actions.lock().unwrap();
        let Some(TabAction::AddFinding { evidence, .. }) = actions.last() else {
            panic!("sin acción");
        };
        let ids: Vec<_> = evidence.iter().map(|e| e["request_id"].as_i64()).collect();
        assert_eq!(ids, [Some(3), Some(7), Some(9)]);
    }

    #[test]
    fn live_rows_are_added_without_reloading() {
        let (ctx, _rx) = context();
        let mut tab = HistoryTab::new();
        tab.page_size = 3;
        tab.on_search(&ctx, Ok(found(&[3, 2], 2, 3)));
        tab.selected_id = Some(2);
        tab.live = true;
        // La 3 se repite: entró mientras se hacía la búsqueda anterior.
        tab.on_search(&ctx, Ok(found(&[4, 3], 2, 4)));
        assert_eq!((ids(&tab), tab.total), (vec![4, 3, 2], 3));
        tab.on_search(&ctx, Ok(found(&[5], 1, 5)));
        assert_eq!((ids(&tab), tab.total, tab.total_pages), (vec![5, 4, 3], 4, 2));
        // La seleccionada salió de la página.
        assert_eq!(tab.selected_id, Some(5));
        // Sin coincidencias también avanza: no se vuelve a mirar lo mismo.
        tab.on_search(&ctx, Ok(found(&[], 0, 90)));
        assert_eq!((tab.last_id, tab.rows.len()), (90, 3));
        assert!(tab.refresh == Refresh::None);
    }

    #[test]
    fn a_burst_or_a_cleared_history_reloads_everything() {
        let (ctx, _rx) = context();
        for (total, last_id) in [(4, 50), (0, 0)] {
            let mut tab = HistoryTab::new();
            tab.page_size = 3;
            tab.on_search(&ctx, Ok(found(&[9], 1, 9)));
            tab.live = true;
            tab.on_search(&ctx, Ok(found(&[], total, last_id)));
            assert!(tab.refresh == Refresh::Forced);
        }
    }

    #[test]
    fn live_search_keeps_the_applied_filter() {
        let (ctx, _rx) = context();
        let mut tab = HistoryTab::new();
        tab.query = "status:200".into();
        tab.search(&ctx);
        let applied = tab.applied.clone();
        // A medio escribir: aún no se ha buscado.
        tab.query = "status:404".into();
        tab.search_live(&ctx);
        assert!(tab.live && tab.applied == applied);
        tab.search(&ctx);
        assert!(!tab.live && tab.applied != applied);
    }

    #[test]
    fn triage_keys_work_only_outside_text_fields() {
        let (ctx, _rx) = context();
        let egui = egui::Context::default();
        let mut tab = HistoryTab::new();
        tab.on_search(&ctx, Ok(found(&[7], 1, 7)));
        let press = |tab: &mut HistoryTab, key| {
            let event = egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let input = egui::RawInput { events: vec![event], ..Default::default() };
            egui.run_ui(input, |ui| tab.ui_http(ui, &ctx)).drop_without_applying_deltas();
        };
        press(&mut tab, egui::Key::N);
        assert!(matches!(tab.dialog, Dialog::Annotate { id: 7, .. }));
        press(&mut tab, egui::Key::Escape);
        assert!(matches!(tab.dialog, Dialog::None));
        tab.focus_filter = true;
        press(&mut tab, egui::Key::F1);
        press(&mut tab, egui::Key::T);
        assert!(matches!(tab.dialog, Dialog::None));
    }

    #[test]
    fn every_filter_example_is_valid() {
        for (query, _) in FILTER_EXAMPLES.iter().chain(BUILTIN_PRESETS) {
            assert!(crate::httpql::parse(query).unwrap().is_some(), "{query}");
        }
    }
}
