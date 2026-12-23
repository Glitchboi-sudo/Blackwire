//! Tab Webhook.site: URL de token, API key, requests capturadas por el servicio
//! y envío al Repeater. La tarjeta de Extensions muestra este mismo panel.

use std::cmp::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::api::{ApiClient, ApiError};
use crate::bridge::fetch;
use crate::ctx::{AppCtx, TabAction};
use crate::widgets::{
    Axis, BodyView, CodeEditor, Highlight, Kind, method_label, split,
};

use super::Tab;

const COLUMNS: &[&str] = &["Método", "URL", "IP", "Fecha"];
const FIELDS: &[&str] = &["method", "url", "ip", "created_at"];

/// Saca el resultado de una llamada en curso, si ya llegó.
pub(super) fn take<T>(slot: &mut Option<Receiver<T>>) -> Option<T> {
    let result = slot.as_ref()?.try_recv();
    if !matches!(result, Err(TryRecvError::Empty)) {
        *slot = None;
    }
    result.ok()
}

/// Orden de una tabla: columna y ascendente; `None` = orden de llegada.
pub(super) type Sort = Option<(usize, bool)>;

/// Cabecera que ordena al hacer clic (otro clic invierte el sentido).
pub(super) fn sort_header(
    row: &mut egui_extras::TableRow<'_, '_>,
    labels: &[&str],
    sort: &mut Sort,
) {
    for (i, label) in labels.iter().enumerate() {
        let arrow = match *sort {
            Some((c, asc)) if c == i => {
                if asc {
                    " ▲"
                } else {
                    " ▼"
                }
            }
            _ => "",
        };
        row.col(|ui| {
            let text = egui::RichText::new(format!("{label}{arrow}")).strong();
            if ui.add(egui::Button::new(text).frame(false)).clicked() {
                *sort = Some((i, *sort != Some((i, true))));
            }
        });
    }
}

/// Aplica el sentido elegido a una comparación ascendente.
pub(super) fn directed(ordering: Ordering, ascending: bool) -> Ordering {
    if ascending { ordering } else { ordering.reverse() }
}

/// Campo como texto; webhook.site manda `null` en varios.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Mapa como líneas `k: v`. webhook.site da los headers como listas: un header
/// repetido ocupa una línea por valor.
fn lines(map: &Value) -> String {
    let Some(map) = map.as_object() else { return text(map) };
    let mut out = Vec::new();
    for (k, v) in map {
        match v {
            Value::Array(items) => {
                out.extend(items.iter().map(|v| format!("{k}: {}", text(v))));
            }
            v => out.push(format!("{k}: {}", text(v))),
        }
    }
    out.join("\n")
}

fn request_summary(req: &Value) -> String {
    format!(
        "{} {}\nIP: {}\nUser-Agent: {}\nFecha: {}",
        text(&req["method"]),
        text(&req["url"]),
        text(&req["ip"]),
        text(&req["user_agent"]),
        text(&req["created_at"]),
    )
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Op {
    CreateToken,
    SaveKey,
    Sync,
    Clear,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Request,
    Headers,
    Query,
    Body,
}

type Rx = Receiver<Result<Value, String>>;

pub struct WebhookSiteTab {
    token_url: String,
    token_id: String,
    api_key: String,
    /// Última API key leída del proyecto: distingue lo que escribe el usuario.
    stored_key: String,
    all_tokens: bool,
    search: String,
    requests: Vec<Value>,
    /// Índices de `requests` filtrados y ordenados.
    rows: Vec<usize>,
    sort: Sort,
    selected: Option<String>,
    page: Page,
    /// Texto de la página de detalle (menos Body).
    detail: String,
    body: BodyView,
    config_rx: Option<Rx>,
    list_rx: Option<Rx>,
    /// Operación en curso: solo una a la vez.
    busy: Option<Op>,
    op_rx: Option<Rx>,
    confirm_clear: bool,
    project: Option<String>,
    last_frame: u64,
    frac: f32,
}

impl WebhookSiteTab {
    pub fn new() -> Self {
        Self {
            token_url: String::new(),
            token_id: String::new(),
            api_key: String::new(),
            stored_key: String::new(),
            all_tokens: false,
            search: String::new(),
            requests: Vec::new(),
            rows: Vec::new(),
            sort: None,
            selected: None,
            page: Page::Request,
            detail: String::new(),
            body: BodyView::raw(),
            config_rx: None,
            list_rx: None,
            busy: None,
            op_rx: None,
            confirm_clear: false,
            project: None,
            last_frame: 0,
            frac: 0.55,
        }
    }

    fn call<F>(ctx: &AppCtx, req: F) -> Rx
    where
        F: FnOnce(ApiClient) -> BoxFuture<'static, Result<Value, ApiError>>
            + Send
            + 'static,
    {
        let (tx, rx) = channel();
        fetch(&ctx.cmd, tx, req);
        rx
    }

    fn load_config(&mut self, ctx: &AppCtx) {
        self.config_rx = Some(Self::call(ctx, |api| {
            Box::pin(async move { api.get("/api/extensions").await })
        }));
    }

    fn load_requests(&mut self, ctx: &AppCtx) {
        let all = self.all_tokens;
        self.list_rx = Some(Self::call(ctx, move |api| {
            let path = format!("/api/webhooksite/requests?limit=200&all_tokens={all}");
            Box::pin(async move { api.get(&path).await })
        }));
    }

    fn start(&mut self, ctx: &AppCtx, op: Op) {
        let key = json!({ "api_key": self.api_key.trim() });
        self.busy = Some(op);
        self.confirm_clear = false;
        self.op_rx = Some(Self::call(ctx, move |api| {
            Box::pin(async move {
                match op {
                    Op::CreateToken => api.post("/api/webhooksite/token", &key).await,
                    Op::SaveKey => api.post("/api/webhooksite/apikey", &key).await,
                    Op::Sync => {
                        let body = json!({ "limit": 50 });
                        api.post("/api/webhooksite/refresh", &body).await
                    }
                    Op::Clear => api.delete("/api/webhooksite/requests").await,
                }
            })
        }));
    }

    fn on_config(&mut self, extensions: &Value) {
        let list = extensions["extensions"].as_array();
        let ext = list.and_then(|l| l.iter().find(|e| e["name"] == "webhook_site"));
        let config = ext.map_or(&Value::Null, |e| &e["config"]);
        self.token_url = text(&config["token_url"]);
        self.token_id = text(&config["token_id"]);
        let key = text(&config["api_key"]);
        // No pisar una clave a medio escribir al volver a la tab.
        if self.api_key == self.stored_key {
            self.api_key = key.clone();
        }
        self.stored_key = key;
    }

    fn on_requests(&mut self, mut v: Value) {
        self.requests = match v["requests"].take() {
            Value::Array(list) => list,
            _ => Vec::new(),
        };
        self.refresh_rows();
        if self.current().is_none() {
            self.select(self.rows.first().copied());
        }
    }

    /// Mensaje para el usuario tras una operación correcta.
    fn on_op(&mut self, ctx: &AppCtx, op: Op, v: &Value) -> String {
        match op {
            Op::CreateToken => {
                let url = text(&v["token_url"]);
                if url.is_empty() {
                    return "respuesta inválida".into();
                }
                self.token_url = url;
                self.token_id = text(&v["token_id"]);
                self.load_config(ctx);
                self.load_requests(ctx);
                format!("token {} listo", self.token_id)
            }
            Op::SaveKey => {
                self.load_config(ctx);
                "API key guardada".into()
            }
            Op::Sync => {
                self.load_requests(ctx);
                format!("{} request(s) sincronizados", v["count"].as_i64().unwrap_or(0))
            }
            Op::Clear => {
                self.load_requests(ctx);
                format!("{} request(s) borrados", v["deleted"].as_i64().unwrap_or(0))
            }
        }
    }

    fn drain(&mut self, ctx: &AppCtx) {
        let say = |e: String| ctx.notify(format!("Webhook.site: {e}"));
        match take(&mut self.config_rx) {
            Some(Ok(v)) => self.on_config(&v),
            Some(Err(e)) => say(e),
            None => {}
        }
        match take(&mut self.list_rx) {
            Some(Ok(v)) => self.on_requests(v),
            Some(Err(e)) => say(e),
            None => {}
        }
        let done = take(&mut self.op_rx);
        if self.op_rx.is_some() {
            return;
        }
        let op = self.busy.take();
        match (op, done) {
            (Some(op), Some(Ok(v))) => say(self.on_op(ctx, op, &v)),
            (_, Some(Err(e))) => say(e),
            _ => {}
        }
    }

    fn refresh_rows(&mut self) {
        let needle = self.search.trim().to_lowercase();
        let hit = |r: &Value| {
            needle.is_empty()
                || FIELDS[..3]
                    .iter()
                    .any(|f| text(&r[f]).to_lowercase().contains(&needle))
        };
        self.rows =
            (0..self.requests.len()).filter(|&i| hit(&self.requests[i])).collect();
        if let Some((column, ascending)) = self.sort {
            let field = FIELDS[column];
            let requests = &self.requests;
            self.rows.sort_by(|&a, &b| {
                let (a, b) = (text(&requests[a][field]), text(&requests[b][field]));
                directed(a.cmp(&b), ascending)
            });
        }
    }

    fn current(&self) -> Option<&Value> {
        let id = self.selected.as_deref()?;
        self.requests.iter().find(|r| r["request_id"] == id)
    }

    fn select(&mut self, index: Option<usize>) {
        self.selected = index.map(|i| text(&self.requests[i]["request_id"]));
        self.refresh_detail();
    }

    fn refresh_detail(&mut self) {
        let Some(req) = self.current() else {
            self.detail.clear();
            return;
        };
        self.detail = match self.page {
            Page::Request => request_summary(req),
            Page::Headers => lines(&req["headers"]),
            Page::Query => lines(&req["query"]),
            Page::Body => text(&req["content"]),
        };
    }

    fn token_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = self.busy.is_none();
        ui.horizontal(|ui| {
            ui.label("URL:");
            ui.add(
                egui::TextEdit::singleline(&mut self.token_url.as_str())
                    .font(egui::TextStyle::Monospace)
                    .hint_text("(sin token — pulsa 'Crear URL')")
                    .desired_width((ui.available_width() - 180.0).max(120.0)),
            );
            let has_url = !self.token_url.is_empty();
            if ui.add_enabled(has_url, egui::Button::new("Copiar")).clicked() {
                ui.ctx().copy_text(self.token_url.clone());
                ctx.notify("Webhook.site: URL copiada al portapapeles");
            }
            let label =
                if self.token_id.is_empty() { "Crear URL" } else { "Regenerar" };
            let create = ui.add_enabled(idle, egui::Button::new(label)).on_hover_text(
                "Genera una URL nueva; las requests previas se conservan",
            );
            if create.clicked() {
                ctx.notify("Webhook.site: creando token…");
                self.start(ctx, Op::CreateToken);
            }
        });
        ui.horizontal(|ui| {
            ui.label("API key:");
            ui.add(
                egui::TextEdit::singleline(&mut self.api_key)
                    .password(true)
                    .hint_text("(opcional)")
                    .desired_width((ui.available_width() - 180.0).max(120.0)),
            );
            if ui.add_enabled(idle, egui::Button::new("Guardar API key")).clicked() {
                self.start(ctx, Op::SaveKey);
            }
        });
    }

    fn actions_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = self.busy.is_none();
        ui.horizontal_wrapped(|ui| {
            let sync = ui.add_enabled(idle, egui::Button::new("Sincronizar"));
            if sync.clicked() {
                ctx.notify("Webhook.site: sincronizando…");
                self.start(ctx, Op::Sync);
            }
            if ui.checkbox(&mut self.all_tokens, "Todos los tokens").changed() {
                self.load_requests(ctx);
            }
            let search = egui::TextEdit::singleline(&mut self.search)
                .hint_text("Buscar (url, método, ip)")
                .desired_width(180.0);
            if ui.add(search).changed() {
                self.refresh_rows();
            }
            ui.weak(format!("{} de {}", self.rows.len(), self.requests.len()));
            let current = self.current().is_some();
            if ui
                .add_enabled(current, egui::Button::new("Enviar al Repeater"))
                .clicked()
            {
                self.send_to_repeater(ctx);
            }
            let label =
                if self.confirm_clear { "¿Confirmar?" } else { "Limpiar historial" };
            let color = crate::theme::current().red;
            let clear = egui::Button::new(egui::RichText::new(label).color(color));
            let clear = ui.add_enabled(idle, clear);
            if clear.clicked() {
                if self.confirm_clear {
                    self.start(ctx, Op::Clear);
                } else {
                    self.confirm_clear = true;
                }
            } else if clear.clicked_elsewhere() {
                self.confirm_clear = false;
            }
            if !idle {
                ui.spinner();
            }
        });
    }

    fn send_to_repeater(&self, ctx: &AppCtx) {
        let Some(req) = self.current() else { return };
        let method = text(&req["method"]);
        ctx.send_action(TabAction::SendToRepeater {
            method: if method.is_empty() { "GET".into() } else { method },
            url: text(&req["url"]),
            headers_raw: lines(&req["headers"]),
            body: text(&req["content"]),
        });
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        use egui_extras::Column as Col;
        ui.style_mut().interaction.selectable_labels = false;
        let mut sort = self.sort;
        let mut clicked = None;
        egui_extras::TableBuilder::new(ui)
            .id_salt("wh_requests_table")
            .striped(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Col::initial(70.0).at_least(50.0).resizable(true))
            .column(Col::remainder().at_least(120.0).clip(true))
            .column(Col::initial(110.0).resizable(true).clip(true))
            .column(Col::initial(140.0).resizable(true).clip(true))
            .auto_shrink([false, false])
            .min_scrolled_height(0.0)
            .header(20.0, |mut row| sort_header(&mut row, COLUMNS, &mut sort))
            .body(|body| {
                body.rows(20.0, self.rows.len(), |mut row| {
                    let index = self.rows[row.index()];
                    let req = &self.requests[index];
                    row.set_selected(
                        self.selected.is_some()
                            && req["request_id"].as_str() == self.selected.as_deref(),
                    );
                    row.col(|ui| method_label(ui, &text(&req["method"])));
                    for field in &FIELDS[1..] {
                        row.col(|ui| {
                            let cell =
                                egui::RichText::new(text(&req[field])).monospace();
                            ui.add(egui::Label::new(cell).truncate());
                        });
                    }
                    if row.response().clicked() {
                        clicked = Some(index);
                    }
                });
            });
        if sort != self.sort {
            self.sort = sort;
            self.refresh_rows();
        }
        if clicked.is_some() {
            self.select(clicked);
        }
    }

    fn detail_ui(&mut self, ui: &mut egui::Ui) {
        let before = self.page;
        ui.horizontal(|ui| {
            for (page, label) in [
                (Page::Request, "Request"),
                (Page::Headers, "Headers"),
                (Page::Query, "Query"),
                (Page::Body, "Body"),
            ] {
                ui.selectable_value(&mut self.page, page, label);
            }
        });
        if self.page != before {
            self.refresh_detail();
        }
        if self.current().is_none() {
            ui.weak("Selecciona una request capturada");
            return;
        }
        if self.page == Page::Body {
            self.body.show_with(ui, &self.detail, Kind::Body, |_, _| {});
            return;
        }
        let highlight = match self.page {
            Page::Request => Highlight::None,
            _ => Highlight::Headers,
        };
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            CodeEditor::new(&mut self.detail)
                .readonly(true)
                .highlight(highlight)
                .show(ui);
        });
    }
}

impl Tab for WebhookSiteTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if ctx.current_project != self.project {
            // Nada del proyecto anterior (tampoco su API key) debe sobrevivir.
            *self = Self {
                project: ctx.current_project.clone(),
                sort: self.sort,
                frac: self.frac,
                ..Self::new()
            };
        }
        self.drain(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        // Al (re)aparecer se relee: el token también se cambia en Extensions.
        let frame = ui.ctx().cumulative_frame_nr();
        let shown = self.last_frame == 0 || frame > self.last_frame + 1;
        self.last_frame = frame.max(1);
        if shown && self.project.is_some() && self.busy.is_none() {
            self.load_config(ctx);
            self.load_requests(ctx);
        }
        self.token_ui(ui, ctx);
        ui.separator();
        self.actions_ui(ui, ctx);
        ui.add_space(4.0);
        let mut frac = self.frac;
        split(
            ui,
            "webhook",
            Axis::Horizontal,
            &mut frac,
            0.55,
            200.0,
            |left, right| {
                self.table(left);
                self.detail_ui(right);
            },
        );
        self.frac = frac;
    }
}

/// Utilidades de los tests de las tabs.
#[cfg(test)]
pub(super) mod testing {
    use super::*;

    /// Contexto sin backend: las llamadas se quedan sin respuesta.
    pub fn app(project: Option<&str>) -> AppCtx {
        AppCtx {
            cmd: tokio::sync::mpsc::unbounded_channel().0,
            proxy: None,
            ws_connected: false,
            sse_connected: false,
            current_request: None,
            current_project: project.map(Into::into),
            refresh_projects: Default::default(),
            refresh_history: Default::default(),
            actions: Default::default(),
        }
    }

    fn collect(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(list) => list.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }

    /// Pinta la tab unos frames y devuelve el texto visible. Falla si dos
    /// widgets comparten id (egui lo avisa pintando un mensaje).
    pub fn render(tab: &mut dyn Tab) -> String {
        let ctx = egui::Context::default();
        let app = app(None);
        let mut text = String::new();
        for _ in 0..4 {
            let size = egui::vec2(1200.0, 900.0);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| tab.ui(ui, &app));
            });
            text.clear();
            out.shapes.iter().for_each(|s| collect(&s.shape, &mut text));
            out.drop_without_applying_deltas();
        }
        assert!(!text.contains("use of widget ID"), "ids repetidos:\n{text}");
        text
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{app, render};
    use super::*;

    fn config(key: Value) -> Value {
        json!({"extensions": [{"name": "webhook_site", "config": {
            "token_id": "t", "token_url": "http://w/t", "api_key": key,
        }}]})
    }

    fn list(ids: &[&str]) -> Value {
        let items: Vec<Value> = ids
            .iter()
            .map(
                |id| json!({"request_id": id, "method": null, "url": format!("u{id}")}),
            )
            .collect();
        json!({ "requests": items })
    }

    #[test]
    fn stored_key_does_not_overwrite_typing() {
        let mut tab = WebhookSiteTab::new();
        tab.on_config(&config(json!("uno")));
        assert_eq!(tab.api_key, "uno");
        tab.on_config(&config(json!("dos")));
        assert_eq!(tab.api_key, "dos");
        tab.api_key = "a medias".into();
        tab.on_config(&config(Value::Null));
        assert_eq!((tab.api_key.as_str(), tab.stored_key.as_str()), ("a medias", ""));
    }

    /// Regresión: la API key del proyecto A se guardaba en el B.
    #[test]
    fn project_change_forgets_the_key() {
        let mut ctx = app(Some("a"));
        let mut tab = WebhookSiteTab::new();
        tab.tick(&ctx);
        tab.on_config(&config(json!("secreta")));
        ctx.current_project = Some("b".into());
        tab.tick(&ctx);
        assert!(tab.api_key.is_empty() && tab.token_url.is_empty());
    }

    #[test]
    fn selection_follows_the_request_not_the_row() {
        let mut tab = WebhookSiteTab::new();
        tab.on_requests(list(&["1", "2"]));
        assert_eq!(tab.selected.as_deref(), Some("1"));
        tab.on_requests(list(&["3", "1", "2"]));
        assert_eq!(tab.current().unwrap()["url"], "u1");
        tab.on_requests(list(&["9"]));
        assert_eq!(tab.selected.as_deref(), Some("9"));
        tab.on_requests(list(&[]));
        assert!(tab.selected.is_none() && tab.detail.is_empty());
    }

    #[test]
    fn renders_every_detail_page() {
        let mut tab = WebhookSiteTab::new();
        tab.on_config(&config(json!("k")));
        tab.on_requests(json!({"requests": [{
            "request_id": "1", "method": "POST", "url": "http://w/t", "ip": null,
            "headers": {"host": ["w"]}, "query": {"q": "v"}, "content": "cuerpo",
        }]}));
        for (page, expected) in [
            (Page::Request, "User-Agent:"),
            (Page::Headers, "host: w"),
            (Page::Query, "q: v"),
            (Page::Body, "cuerpo"),
        ] {
            tab.page = page;
            tab.refresh_detail();
            assert!(render(&mut tab).contains(expected), "{expected}");
        }
    }

    #[test]
    fn sorts_and_filters() {
        let mut tab = WebhookSiteTab::new();
        tab.on_requests(list(&["1", "3", "2"]));
        tab.sort = Some((1, false));
        tab.refresh_rows();
        assert_eq!(tab.rows, [1, 2, 0]);
        tab.search = "U3".into();
        tab.refresh_rows();
        assert_eq!(tab.rows, [1]);
    }

    #[test]
    fn header_lists_become_lines() {
        let h = json!({"host": ["w.site"], "x": ["1", "2"], "n": 3, "s": "v"});
        assert_eq!(lines(&h), "host: w.site\nx: 1\nx: 2\nn: 3\ns: v");
        assert_eq!(lines(&Value::Null), "");
    }
}
