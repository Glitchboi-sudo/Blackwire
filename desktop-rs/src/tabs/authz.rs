//! Tab Authorization: repite requests capturados como otros usuarios y sin sesión
//! para encontrar controles de acceso rotos (IDOR/BOLA, funciones sin proteger).

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::channel;
use std::time::Duration;

use egui::RichText;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::ApiClient;
use crate::bridge::fetch;
use crate::ctx::{AppCtx, TabAction};
use crate::models::{RequestDetail, SearchResponse, WsMessage};
use crate::rawhttp;
use crate::widgets::{Axis, BodyView, split};

use super::Tab;
use super::collections::{Call, ListTable, Notice, Rx, show_notice, take, take_done};
use super::projects::data_revision;

const CONCURRENCY: usize = 3;
/// Requests del historial que se prueban de una vez.
const MAX_BATCH: i64 = 500;
/// Con la detección automática, tope de resultados que se conservan.
const MAX_ROWS: usize = 5000;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Identity {
    id: i64,
    name: String,
    headers: Value,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Attempt {
    identity: String,
    verdict: String,
    status: i64,
    size: i64,
    similarity: f64,
    request_id: Option<i64>,
    error: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Outcome {
    request_id: i64,
    method: String,
    url: String,
    status: Option<i64>,
    size: i64,
    skipped: Option<String>,
    results: Vec<Attempt>,
}

impl Outcome {
    fn has(&self, verdict: &str) -> bool {
        self.results.iter().any(|a| a.verdict == verdict)
    }
}

fn verdict_text(a: &Attempt) -> RichText {
    let theme = crate::theme::current();
    let (text, color) = match a.verdict.as_str() {
        "bypass" => ("⚠ Mismo contenido", theme.red),
        "review" => ("Revisar", theme.orange),
        "blocked" => ("Bloqueado", theme.green),
        _ => return RichText::new("Error").color(theme.red),
    };
    RichText::new(format!("{text} · {}", a.status)).color(color)
}

/// Lo que cambia entre dos requests equivalentes son los valores, no los nombres:
/// con uno basta para la detección automática.
fn shape(method: &str, url: &str) -> String {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let names: Vec<_> =
        query.split('&').map(|p| p.split('=').next().unwrap_or_default()).collect();
    format!("{method} {path}?{}", names.join("&"))
}

struct IdentityForm {
    id: Option<i64>,
    name: String,
    headers: String,
}

pub struct AuthzTab {
    loaded: Option<(Option<String>, u64)>,
    layout: (f32, f32),
    identities: Vec<Identity>,
    identities_rx: Option<Rx<Vec<Identity>>>,
    identity_table: ListTable,
    form: Option<IdentityForm>,
    ops: Vec<((), Rx<Value>)>,

    anonymous: bool,
    allow_unsafe: bool,
    auto: bool,
    only_open: bool,
    filter: String,
    search_rx: Option<Rx<SearchResponse>>,

    queue: VecDeque<i64>,
    running: Vec<((), Rx<Outcome>)>,
    /// Formas ya probadas por la detección automática.
    seen: HashSet<String>,
    rows: Vec<Outcome>,
    table: ListTable,

    /// Repetición visible y los dos mensajes `(id, texto)`.
    attempt: usize,
    messages: [Option<(i64, String)>; 2],
    detail_rx: [Option<(i64, Rx<RequestDetail>)>; 2],
    views: [BodyView; 2],
    notice: Notice,
}

impl AuthzTab {
    pub fn new() -> Self {
        Self {
            loaded: None,
            layout: (0.55, 0.5),
            identities: Vec::new(),
            identities_rx: None,
            identity_table: ListTable::default(),
            form: None,
            ops: Vec::new(),
            anonymous: true,
            allow_unsafe: false,
            auto: false,
            only_open: false,
            filter: String::new(),
            search_rx: None,
            queue: VecDeque::new(),
            running: Vec::new(),
            seen: HashSet::new(),
            rows: Vec::new(),
            table: ListTable::default(),
            attempt: 0,
            messages: [None, None],
            detail_rx: [None, None],
            views: [BodyView::new(), BodyView::new()],
            notice: None,
        }
    }

    fn error(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), true));
    }

    fn load_identities(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.identities_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/authz/identities").await })
        });
    }

    fn change<F>(&mut self, ctx: &AppCtx, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.ops.push(((), rx));
        fetch(&ctx.cmd, tx, req);
    }

    /// Hay con quién comparar.
    fn ready(&self) -> bool {
        self.anonymous || !self.identities.is_empty()
    }

    fn enqueue(&mut self, ids: impl IntoIterator<Item = i64>) {
        for id in ids {
            if !self.queue.contains(&id) {
                self.queue.push_back(id);
            }
        }
    }

    fn search(&mut self, ctx: &AppCtx) {
        let ast = match crate::httpql::parse(&self.filter) {
            Ok(ast) => ast,
            Err(e) => return self.error(format!("HTTPQL: {e}")),
        };
        let body = json!({
            "query": self.filter.trim(), "ast": ast, "page": 1, "page_size": MAX_BATCH,
            "saved_only": false, "in_scope_only": true,
        });
        let (tx, rx) = channel();
        self.search_rx = Some(rx);
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.post("/api/requests/search", &body).await })
        });
    }

    /// Un request por forma, del más antiguo al más reciente, y solo del proxy.
    fn on_search(&mut self, found: SearchResponse) {
        if let Some(e) = found.error {
            return self.error(e);
        }
        let mut shapes = HashSet::new();
        let mut ids: Vec<i64> = found
            .requests
            .iter()
            .filter(|r| r.source == "proxy" && r.request_type != "websocket")
            .filter(|r| r.response_status.is_some_and(|s| s < 400))
            .filter(|r| shapes.insert(shape(&r.method, &r.url)))
            .map(|r| r.id)
            .collect();
        ids.reverse();
        if ids.is_empty() {
            return self.error(
                "Ningún request del proxy, en scope y con respuesta correcta coincide",
            );
        }
        self.notice = Some((format!("{} requests en cola", ids.len()), false));
        self.enqueue(ids);
    }

    fn launch(&mut self, ctx: &AppCtx) {
        while self.running.len() < CONCURRENCY {
            let Some(id) = self.queue.pop_front() else { return };
            let body = json!({
                "request_id": id, "anonymous": self.anonymous,
                "allow_unsafe": self.allow_unsafe,
            });
            let (tx, rx) = channel();
            self.running.push(((), rx));
            fetch(&ctx.cmd, tx, move |api| {
                Box::pin(async move { api.post("/api/authz/test", &body).await })
            });
        }
    }

    fn drain(&mut self, ctx: &AppCtx) {
        for ((), res) in take_done(&mut self.ops) {
            match res {
                Ok(_) => self.notice = None,
                Err(e) => self.error(e),
            }
            self.load_identities(ctx);
        }
        match take(&mut self.identities_rx) {
            Some(Ok(list)) => self.identities = list,
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match take(&mut self.search_rx) {
            Some(Ok(found)) => self.on_search(found),
            Some(Err(e)) => self.error(e),
            None => {}
        }
        for ((), res) in take_done(&mut self.running) {
            match res {
                Ok(outcome) => self.on_outcome(outcome),
                Err(e) => {
                    // Un fallo del backend se repetiría con toda la cola.
                    self.queue.clear();
                    self.error(e);
                }
            }
        }
        self.launch(ctx);
        for side in 0..2 {
            let Some((id, rx)) = self.detail_rx[side].take() else { continue };
            let mut slot = Some(rx);
            let text = match take(&mut slot) {
                Some(Ok(d)) => message(&d),
                Some(Err(e)) => format!("Error: {e}"),
                None => {
                    self.detail_rx[side] = slot.map(|rx| (id, rx));
                    continue;
                }
            };
            self.messages[side] = Some((id, text));
        }
    }

    fn on_outcome(&mut self, outcome: Outcome) {
        // Repetir una prueba sustituye su fila.
        match self.rows.iter_mut().find(|r| r.request_id == outcome.request_id) {
            Some(row) => *row = outcome,
            None => self.rows.push(outcome),
        }
        if self.rows.len() > MAX_ROWS {
            self.rows.remove(0);
            self.table.selected = self.table.selected.and_then(|i| i.checked_sub(1));
        }
    }

    // --- UI ---

    fn ui_identities(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Identidades");
            if ui.button("Añadir").clicked() {
                self.form = Some(IdentityForm {
                    id: None,
                    name: String::new(),
                    headers: String::new(),
                });
            }
            let picked = self.identity_table.selected.and_then(|i| self.identities.get(i));
            let picked = picked.cloned();
            let can = picked.is_some() && self.ops.is_empty();
            let edit = ui.add_enabled(can, egui::Button::new("Editar")).clicked();
            let delete = ui.add_enabled(can, egui::Button::new("Eliminar")).clicked();
            let Some(i) = picked else { return };
            if edit {
                self.form = Some(IdentityForm {
                    id: Some(i.id),
                    name: i.name,
                    headers: rawhttp::headers_to_lines(&i.headers),
                });
            } else if delete {
                self.identity_table.selected = None;
                self.change(ctx, move |api| {
                    let path = format!("/api/authz/identities/{}", i.id);
                    Box::pin(async move { api.delete(&path).await })
                });
            }
        });
        if self.identities.is_empty() {
            ui.small(
                "Añade la sesión de otro usuario (su Cookie o Authorization). Cada \
                 request se repite con esas cabeceras en lugar de las originales.",
            );
            return;
        }
        let rows: Vec<Vec<RichText>> = self
            .identities
            .iter()
            .map(|i| {
                let names = i.headers.as_object().map(|m| {
                    m.keys().map(String::as_str).collect::<Vec<_>>().join(", ")
                });
                vec![RichText::new(&i.name), RichText::new(names.unwrap_or_default())]
            })
            .collect();
        ui.push_id("identities", |ui| {
            ui.set_max_height(90.0);
            let columns = [("Nombre", 160.0), ("Cabeceras", 0.0)];
            self.identity_table.show(ui, "authz_identities", &columns, &rows);
        });
    }

    fn ui_options(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.anonymous, "Probar sin sesión");
            ui.checkbox(&mut self.allow_unsafe, "Incluir POST/PUT/PATCH/DELETE")
                .on_hover_text(
                    "Repite también las peticiones que modifican datos: pueden crear, \
                     cambiar o borrar cosas en el objetivo.",
                );
            let auto = ui.checkbox(&mut self.auto, "Automático").on_hover_text(
                "Prueba solo el tráfico nuevo del proxy que esté en scope, una vez por \
                 ruta y parámetros.",
            );
            if auto.changed() && self.auto {
                self.seen.clear();
            }
        });
        ui.horizontal(|ui| {
            let ready = self.ready() && self.search_rx.is_none();
            let run = egui::Button::new("▶ Probar historial");
            let run = ui
                .add_enabled(ready, run)
                .on_hover_text("Requests del proxy en scope que cumplan el filtro")
                .on_disabled_hover_text("Añade una identidad o marca «sin sesión»");
            let edit = egui::TextEdit::singleline(&mut self.filter)
                .hint_text("Filtro del historial, p. ej. path:/api")
                .desired_width(260.0);
            let enter = ui.add(edit).lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if run.clicked() || (enter && ready) {
                self.search(ctx);
            }
            let pending = self.queue.len() + self.running.len();
            if pending > 0 {
                if ui.button("■ Detener").clicked() {
                    self.queue.clear();
                }
                ui.spinner();
                ui.weak(format!("{pending} en cola"));
            }
            ui.checkbox(&mut self.only_open, "Ocultar bloqueados");
            if ui.button("Limpiar").clicked() {
                self.rows.clear();
                self.seen.clear();
                self.table.selected = None;
            }
        });
    }

    fn ui_results(&mut self, ui: &mut egui::Ui) {
        if self.rows.is_empty() {
            ui.weak("Sin resultados");
            ui.small(
                "Navega con el usuario de más privilegios y prueba el historial, o usa \
                 clic derecho → «Probar autorización» en un request.",
            );
            return;
        }
        let shown: Vec<usize> = (0..self.rows.len())
            .filter(|&i| {
                let r = &self.rows[i];
                !self.only_open || ["bypass", "review", "error"].iter().any(|v| r.has(v))
            })
            .collect();
        // Una columna por identidad vista, en orden de aparición.
        let mut names: Vec<&str> = Vec::new();
        for a in shown.iter().flat_map(|&i| &self.rows[i].results) {
            if !names.contains(&a.identity.as_str()) {
                names.push(&a.identity);
            }
        }
        let title = |n: &&str| match *n {
            "anonymous" => "Sin sesión".to_string(),
            n => n.to_string(),
        };
        let titles: Vec<String> = names.iter().map(title).collect();
        let mut columns = vec![("#", 60.0), ("Método", 70.0), ("Original", 70.0)];
        columns.extend(titles.iter().map(|t| (t.as_str(), 160.0)));
        columns.push(("URL", 0.0));
        let rows: Vec<Vec<RichText>> = shown
            .iter()
            .map(|&i| {
                let r = &self.rows[i];
                let status = r.status.unwrap_or(0);
                let mut cells = vec![
                    RichText::new(r.request_id.to_string()).weak(),
                    RichText::new(&r.method)
                        .color(crate::theme::method_color(&r.method))
                        .monospace(),
                    RichText::new(status.to_string())
                        .color(crate::theme::status_color(status)),
                ];
                for name in &names {
                    let a = r.results.iter().find(|a| a.identity == *name);
                    let skipped = match r.skipped.as_deref() {
                        Some("unsafe method") => "omitido (modifica datos)",
                        Some(_) => "omitido (el original falló)",
                        None => "",
                    };
                    let empty = || RichText::new(skipped).weak();
                    cells.push(a.map_or_else(empty, verdict_text));
                }
                cells.push(RichText::new(&r.url).monospace());
                cells
            })
            .collect();
        let mut table = std::mem::take(&mut self.table);
        table.selected = table.selected.and_then(|s| shown.iter().position(|&i| i == s));
        table.show(ui, "authz_results", &columns, &rows);
        table.selected = table.selected.map(|s| shown[s]);
        self.table = table;
    }

    /// Pide el request que va en un lado, si aún no se tiene.
    fn want(&mut self, ctx: &AppCtx, side: usize, id: i64) {
        let have = self.messages[side].as_ref().map(|m| m.0) == Some(id)
            || self.detail_rx[side].as_ref().map(|d| d.0) == Some(id);
        if have {
            return;
        }
        let (tx, rx) = channel();
        self.messages[side] = None;
        self.detail_rx[side] = Some((id, rx));
        fetch(&ctx.cmd, tx, move |api| {
            let path = format!("/api/v2/requests/{id}/detail");
            Box::pin(async move { api.get(&path).await })
        });
    }

    fn ui_detail(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, frac: &mut f32) {
        let Some(row) = self.table.selected.and_then(|i| self.rows.get(i)).cloned() else {
            return;
        };
        if let Some(reason) = &row.skipped {
            ui.weak(match reason.as_str() {
                "unsafe method" => {
                    "Omitido: este método puede modificar datos. Marca «Incluir \
                     POST/PUT/PATCH/DELETE» para probarlo."
                }
                _ => "Omitido: la petición original no tuvo una respuesta correcta.",
            });
            return;
        }
        self.attempt = self.attempt.min(row.results.len().saturating_sub(1));
        let Some(a) = row.results.get(self.attempt).cloned() else { return };
        ui.horizontal_wrapped(|ui| {
            for (i, r) in row.results.iter().enumerate() {
                ui.selectable_value(&mut self.attempt, i, &r.identity);
            }
            ui.separator();
            if a.error.is_empty() {
                ui.label(verdict_text(&a));
                ui.weak(format!(
                    "{} → {} caracteres · parecido {:.0} %",
                    row.size,
                    a.size,
                    a.similarity * 100.0
                ));
            } else {
                ui.colored_label(crate::theme::current().red, &a.error);
            }
            if ui.button("Crear hallazgo…").clicked() {
                let mut evidence = vec![json!({
                    "request_id": row.request_id, "note": "Original request",
                    "method": row.method, "url": row.url,
                })];
                evidence.extend(a.request_id.map(|id| {
                    json!({
                        "request_id": id, "note": format!("Replayed as: {}", a.identity),
                        "method": row.method, "url": row.url,
                    })
                }));
                let path = rawhttp::split_url(&row.url).1;
                let path = path.split('?').next().unwrap_or_default();
                ctx.send_action(TabAction::AddFinding {
                    severity: "high".into(),
                    title: format!("Broken access control: {} {path}", row.method),
                    target: row.url.clone(),
                    evidence,
                });
            }
        });
        self.want(ctx, 0, row.request_id);
        if let Some(id) = a.request_id {
            self.want(ctx, 1, id);
        }
        let replay = a.request_id.is_some();
        let (views, messages) = (&mut self.views, &self.messages);
        let [original, other] = views;
        split(ui, "authz_msg", Axis::Horizontal, frac, 0.5, 150.0, |left, right| {
            let show = |ui: &mut egui::Ui, title: &str, view: &mut BodyView, m: usize| {
                ui.strong(title);
                match &messages[m] {
                    Some((_, text)) => view.show_message(ui, text),
                    None => {
                        ui.spinner();
                    }
                }
            };
            left.push_id("original", |ui| show(ui, "Original", original, 0));
            if replay {
                right.push_id("replay", |ui| show(ui, &a.identity, other, 1));
            }
        });
    }

    fn ui_form(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let Some(form) = &mut self.form else { return };
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::new("authz_identity")).show(egui_ctx, |ui| {
            ui.set_width(520.0);
            ui.heading("Identidad");
            ui.label("Nombre");
            ui.add(
                egui::TextEdit::singleline(&mut form.name)
                    .hint_text("usuario B")
                    .desired_width(f32::INFINITY),
            );
            ui.label("Cabeceras, una por línea");
            ui.add(
                egui::TextEdit::multiline(&mut form.headers)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("Cookie: session=…\nAuthorization: Bearer {{tokenB}}")
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            ui.small(
                "Las cookies, Authorization y tokens del request original se quitan \
                 siempre. Puedes usar variables de sesión.",
            );
            ui.horizontal(|ui| {
                let ready = !form.name.trim().is_empty()
                    && !rawhttp::lines_to_headers(&form.headers).is_empty();
                if ui.add_enabled(ready, egui::Button::new("Guardar")).clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancelar").clicked() {
                    answer = Some(false);
                }
            });
        });
        match answer.or_else(|| modal.should_close().then_some(false)) {
            Some(true) => {
                let body = json!({
                    "id": form.id, "name": form.name.trim(),
                    "headers": rawhttp::lines_to_headers(&form.headers),
                });
                self.form = None;
                self.change(ctx, move |api| {
                    Box::pin(async move { api.post("/api/authz/identities", &body).await })
                });
            }
            Some(false) => self.form = None,
            None => {}
        }
    }
}

fn message(d: &RequestDetail) -> String {
    let headers = d.response_headers.as_ref().map(rawhttp::headers_to_lines);
    let body = d.response_body.as_deref().unwrap_or_default();
    rawhttp::format_response(d.response_status, &headers.unwrap_or_default(), body)
}

impl Tab for AuthzTab {
    fn tick(&mut self, ctx: &AppCtx) {
        let state = (ctx.current_project.clone(), data_revision());
        if self.loaded.as_ref() != Some(&state) {
            // La detección automática no debe seguir en otro proyecto sin pedirlo.
            let layout = self.layout;
            let queue = std::mem::take(&mut self.queue);
            let first = self.loaded.is_none();
            *self = Self::new();
            self.layout = layout;
            if first {
                self.queue = queue;
            }
            self.loaded = Some(state);
            if ctx.current_project.is_some() {
                self.load_identities(ctx);
            }
        }
        self.drain(ctx);
    }

    fn on_ws(&mut self, msg: &WsMessage) {
        let d = &msg.data;
        let fits = self.auto
            && self.ready()
            && msg.kind == "new_request"
            && d["source"] == "proxy"
            && d["in_scope"] == true
            && d["request_type"] == "http";
        if !fits {
            return;
        }
        let text = |key: &str| d[key].as_str().unwrap_or_default();
        if self.seen.insert(shape(text("method"), text("url"))) {
            self.enqueue(d["id"].as_i64());
        }
    }

    fn on_action(&mut self, action: &TabAction) {
        if let TabAction::TestAuthorization(id) = action {
            if self.ready() {
                self.enqueue([*id]);
            } else {
                self.error("Añade una identidad o marca «Probar sin sesión»");
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        self.ui_identities(ui, ctx);
        ui.separator();
        self.ui_options(ui, ctx);
        ui.separator();
        let (mut table, mut messages) = self.layout;
        if self.table.selected.is_some() {
            split(ui, "authz", Axis::Vertical, &mut table, 0.55, 90.0, |top, bottom| {
                self.ui_results(top);
                self.ui_detail(bottom, ctx, &mut messages);
            });
        } else {
            self.ui_results(ui);
        }
        self.layout = (table, messages);
        self.ui_form(ui.ctx(), ctx);
        if !self.running.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::RequestSummary;
    use crate::tabs::collections::render;

    fn seen(source: &str, in_scope: bool, id: i64, url: &str) -> WsMessage {
        WsMessage {
            kind: "new_request".into(),
            data: json!({"id": id, "method": "GET", "url": url, "source": source,
                         "in_scope": in_scope, "request_type": "http"}),
        }
    }

    #[test]
    fn automatic_mode_only_takes_new_proxy_traffic_in_scope() {
        let mut tab = AuthzTab::new();
        tab.on_ws(&seen("proxy", true, 1, "http://h/a"));
        assert!(tab.queue.is_empty(), "apagado por defecto");
        tab.auto = true;
        tab.on_ws(&seen("proxy", true, 2, "http://h/a?x=1&y=2"));
        tab.on_ws(&seen("proxy", true, 3, "http://h/a?x=9&y=8"));
        tab.on_ws(&seen("proxy", false, 4, "http://h/b"));
        // Sus propias repeticiones no se vuelven a probar.
        tab.on_ws(&seen("authz", true, 5, "http://h/c"));
        tab.on_ws(&seen("proxy", true, 6, "http://h/a?z=1"));
        assert_eq!(tab.queue, [2, 6]);
    }

    #[test]
    fn history_batch_skips_failures_repeats_and_tools() {
        let row = |id, url: &str, status, source: &str| RequestSummary {
            id,
            method: "GET".into(),
            url: url.into(),
            response_status: status,
            source: source.into(),
            ..Default::default()
        };
        let mut tab = AuthzTab::new();
        tab.on_search(SearchResponse {
            requests: vec![
                row(9, "http://h/a?i=2", Some(200), "proxy"),
                row(8, "http://h/a?i=1", Some(200), "proxy"),
                row(7, "http://h/b", Some(500), "proxy"),
                row(6, "http://h/c", Some(200), "repeater"),
                row(5, "http://h/d", Some(204), "proxy"),
            ],
            ..Default::default()
        });
        assert_eq!(tab.queue, [5, 9]);
        tab.on_search(SearchResponse::default());
        assert!(tab.notice.is_some_and(|n| n.1));
    }

    fn outcome(id: i64, verdict: &str) -> Outcome {
        let attempt = |identity: &str| Attempt {
            identity: identity.into(),
            verdict: verdict.into(),
            status: 200,
            request_id: Some(id + 1),
            ..Default::default()
        };
        Outcome {
            request_id: id,
            results: vec![attempt("bob"), attempt("anonymous")],
            ..Default::default()
        }
    }

    #[test]
    fn repeating_a_test_replaces_its_row() {
        let mut tab = AuthzTab::new();
        tab.on_outcome(outcome(1, "bypass"));
        tab.on_outcome(outcome(1, "blocked"));
        assert_eq!(tab.rows.len(), 1);
        assert!(tab.rows[0].has("blocked"));
    }

    #[test]
    fn renders_every_state() {
        let mut tab = AuthzTab::new();
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.identities = vec![Identity {
            id: 1,
            name: "bob".into(),
            headers: json!({"Cookie": "x"}),
        }];
        tab.rows = ["bypass", "review", "blocked", "error"]
            .iter()
            .enumerate()
            .map(|(i, v)| outcome(i as i64 * 10, v))
            .collect();
        tab.rows.push(Outcome { skipped: Some("unsafe method".into()), ..outcome(90, "") });
        for selected in [None, Some(0), Some(4)] {
            tab.table.selected = selected;
            render(|ui, ctx| tab.ui(ui, ctx));
        }
        // Una fila oculta deja de estar seleccionada.
        tab.only_open = true;
        tab.table.selected = Some(2);
        render(|ui, ctx| tab.ui(ui, ctx));
        assert_eq!(tab.table.selected, None);
        tab.form =
            Some(IdentityForm { id: None, name: String::new(), headers: String::new() });
        render(|ui, ctx| tab.ui(ui, ctx));
    }
}
