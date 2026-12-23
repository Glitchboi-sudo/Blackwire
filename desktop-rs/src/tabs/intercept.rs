//! Tab Intercept: cola de requests y responses pausadas por el proxy, que se
//! editan como texto crudo y se reenvían o descartan (`widgets/intercept.py`).
//!
//! Un item solo sale de la cola cuando el backend confirma la acción: si falla,
//! el tráfico sigue pausado en el proxy y debe seguir a la vista.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{RichText, Sense};
use serde_json::{Map, Value};

use crate::bridge::fetch;
use crate::ctx::AppCtx;
use crate::i18n::{t, tf};
use crate::models::{InterceptStatus, WsMessage};
use crate::rawhttp::{
    format_request, format_response, headers_to_lines, lines_to_headers, parse_request,
    split_url,
};
use crate::widgets::{
    Axis, CodeEditor, Highlight, method_label, split, split_message, status_badge,
};

use super::Tab;

type Reply<T> = Receiver<Result<T, String>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Request,
    Response,
}

type Key = (Kind, String);

/// Request o response pausada, con lo que el usuario lleva editado.
#[derive(Debug, Clone)]
struct Item {
    key: Key,
    method: String,
    url: String,
    status: Option<i64>,
    time: String,
    original: String,
    draft: String,
    /// Forward o drop en curso.
    busy: bool,
}

impl Item {
    fn parse(kind: Kind, v: &Value) -> Option<Self> {
        let id = match &v["id"] {
            Value::String(s) if !s.is_empty() => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        let text = |key: &str| v[key].as_str().unwrap_or_default().to_string();
        let (method, url, body) = (text("method"), text("url"), text("body"));
        let status = v["status_code"].as_i64();
        let headers = headers_to_lines(&v["headers"]);
        let mut original = match kind {
            Kind::Request => format_request(&method, &url, &headers, &body),
            Kind::Response => format_response(status, &headers, &body),
        };
        if body.is_empty() {
            original.push_str("\n\n");
        }
        Some(Self {
            key: (kind, id),
            method,
            url,
            status,
            time: short_time(&text("timestamp")),
            draft: original.clone(),
            original,
            busy: false,
        })
    }

    /// Cambios para "Forward modified": solo los campos que se editaron.
    ///
    /// Lo que no se manda, el addon no lo toca. Así un body binario o truncado
    /// para mostrarlo, o unos headers repetidos, llegan intactos si solo se
    /// editó otra parte.
    fn changes(&self) -> Result<Option<Value>, &'static str> {
        if self.draft == self.original {
            return Ok(None);
        }
        let changes = match self.key.0 {
            Kind::Request => request_changes(&self.original, &self.draft)?,
            Kind::Response => response_changes(&self.original, &self.draft),
        };
        Ok((!changes.is_empty()).then_some(Value::Object(changes)))
    }
}

fn request_changes(old: &str, new: &str) -> Result<Map<String, Value>, &'static str> {
    let (old, new) = (parse_request(old), parse_request(new));
    if new.method.is_empty() || !new.url.contains("://") {
        return Err("The first line must be: METHOD URL (absolute)");
    }
    let mut out = Map::new();
    if new.method != old.method {
        out.insert("method".into(), new.method.into());
    }
    let moved = new.url != old.url;
    if moved {
        out.insert("url".into(), new.url.into());
    }
    // Al cambiar la URL mitmproxy reescribe `Host`: hay que mandar los headers
    // para que salga el que se ve en el editor.
    if moved || new.headers_raw != old.headers_raw {
        out.insert("headers".into(), lines_to_headers(&new.headers_raw).into());
    }
    if new.body != old.body {
        out.insert("body".into(), new.body.into());
    }
    Ok(out)
}

/// `(status, headers, body)` del texto de una response.
fn parse_response(raw: &str) -> (Option<i64>, &str, &str) {
    let (head, body) = split_message(raw).unwrap_or((raw, ""));
    let (first, headers) = head.split_once('\n').unwrap_or((head, ""));
    let status = first
        .split_whitespace()
        .find(|w| w.len() == 3 && w.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|w| w.parse().ok());
    (status, headers, body)
}

fn response_changes(old: &str, new: &str) -> Map<String, Value> {
    let (old, new) = (parse_response(old), parse_response(new));
    let mut out = Map::new();
    if let Some(status) = new.0.filter(|_| new.0 != old.0) {
        out.insert("status_code".into(), status.into());
    }
    if new.1 != old.1 {
        out.insert("headers".into(), lines_to_headers(new.1).into());
    }
    if new.2 != old.2 {
        out.insert("body".into(), new.2.into());
    }
    out
}

/// Listado de pendientes en vuelo de un tipo. Lo que llega por WebSocket
/// mientras tanto manda sobre la foto, que puede ser anterior.
struct Load {
    kind: Kind,
    rx: Reply<Vec<Value>>,
    added: HashSet<String>,
    removed: HashSet<String>,
}

/// Qué hacer cuando el backend responda.
enum Op {
    /// Forward o drop de un item.
    Item(Key),
    /// Acción en lote: recargar las colas.
    Bulk,
    ToggleRequests,
    ToggleResponses,
}

enum Action {
    ToggleRequests,
    ToggleResponses,
    Select(Key),
    Forward { modified: bool },
    Drop,
    Bulk(&'static str),
}

const BULK: [(&str, &str); 4] = [
    ("Forward all", "/api/intercept/forward-all"),
    ("Drop all", "/api/intercept/drop-all"),
    ("Forward responses", "/api/intercept_response/forward-all"),
    ("Drop responses", "/api/intercept_response/drop-all"),
];

pub struct InterceptTab {
    items: Vec<Item>,
    selected: Option<Key>,
    /// "Intercept its response" para el próximo forward de un request.
    catch_response: bool,

    enabled: bool,
    /// Último valor del sondeo de estado del proxy.
    polled: bool,
    /// El backend no expone este flag: solo se conoce por sus eventos.
    responses_enabled: bool,

    /// Proyecto y conexión con los que se cargaron las colas.
    loaded: Option<(Option<String>, bool)>,
    loads: Vec<Load>,
    status_rx: Option<Reply<InterceptStatus>>,
    ops: Vec<(Op, Reply<Value>)>,
    split: f32,
}

impl InterceptTab {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            selected: None,
            catch_response: false,
            enabled: false,
            polled: false,
            responses_enabled: false,
            loaded: None,
            loads: Vec::new(),
            status_rx: None,
            ops: Vec::new(),
            split: 0.32,
        }
    }

    fn reload(&mut self, ctx: &AppCtx) {
        self.loads.clear();
        for (kind, path) in [
            (Kind::Request, "/api/intercept/pending"),
            (Kind::Response, "/api/intercept/pending_responses"),
        ] {
            let (tx, rx) = channel();
            fetch(&ctx.cmd, tx, move |api| {
                Box::pin(async move { api.get(path).await })
            });
            let (added, removed) = Default::default();
            self.loads.push(Load { kind, rx, added, removed });
        }
        let (tx, rx) = channel();
        self.status_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/intercept/status").await })
        });
    }

    fn count(&self, kind: Kind) -> usize {
        self.items.iter().filter(|i| i.key.0 == kind).count()
    }

    fn item(&mut self, key: &Key) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.key == *key)
    }

    fn add(&mut self, item: Item) {
        for load in self.loads.iter_mut().filter(|l| l.kind == item.key.0) {
            load.added.insert(item.key.1.clone());
        }
        if self.item(&item.key).is_none() {
            self.items.push(item);
        }
    }

    fn remove(&mut self, key: &Key) {
        for load in self.loads.iter_mut().filter(|l| l.kind == key.0) {
            load.added.remove(&key.1);
            load.removed.insert(key.1.clone());
        }
        self.items.retain(|i| i.key != *key);
        self.fix_selection();
    }

    fn clear(&mut self, kind: Kind) {
        let keys = self.items.iter().filter(|i| i.key.0 == kind).map(|i| i.key.clone());
        for key in keys.collect::<Vec<_>>() {
            self.remove(&key);
        }
    }

    fn fix_selection(&mut self) {
        if !self.items.iter().any(|i| Some(&i.key) == self.selected.as_ref()) {
            self.selected = None;
        }
    }

    /// Sustituye una cola por la del backend sin perder lo que se esté editando.
    fn merge(&mut self, load: &Load, list: &[Value]) {
        let kind = load.kind;
        let listed: Vec<Item> = list
            .iter()
            .filter_map(|v| Item::parse(kind, v))
            .filter(|i| !load.removed.contains(&i.key.1))
            .collect();
        self.items.retain(|i| {
            i.key.0 != kind
                || load.added.contains(&i.key.1)
                || listed.iter().any(|l| l.key == i.key)
        });
        for item in listed {
            if self.item(&item.key).is_none() {
                self.items.push(item);
            }
        }
        self.fix_selection();
    }

    fn drain_loads(&mut self, ctx: &AppCtx) {
        for load in std::mem::take(&mut self.loads) {
            match load.rx.try_recv() {
                Ok(Ok(list)) => self.merge(&load, &list),
                Ok(Err(e)) => ctx.notify(tf("Error: {msg}", &[("msg", &e)])),
                Err(TryRecvError::Empty) => self.loads.push(load),
                Err(TryRecvError::Disconnected) => {}
            }
        }
        if let Some(rx) = &self.status_rx {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                reply => {
                    if let Ok(Ok(status)) = reply {
                        self.enabled = status.enabled;
                    }
                    self.status_rx = None;
                }
            }
        }
    }

    fn drain_ops(&mut self, ctx: &AppCtx) {
        for (op, rx) in std::mem::take(&mut self.ops) {
            match rx.try_recv() {
                Ok(Ok(reply)) => self.on_done(ctx, op, &reply),
                Ok(Err(e)) => self.on_failed(ctx, op, &e),
                Err(TryRecvError::Empty) => self.ops.push((op, rx)),
                Err(TryRecvError::Disconnected) => self.on_failed(ctx, op, "?"),
            }
        }
    }

    fn on_done(&mut self, ctx: &AppCtx, op: Op, reply: &Value) {
        let enabled = reply["enabled"].as_bool();
        match op {
            Op::Item(key) => self.remove(&key),
            Op::Bulk => self.reload(ctx),
            Op::ToggleRequests => {
                self.enabled = enabled.unwrap_or(self.enabled);
                // Al desactivarlo el backend reenvía todo lo pendiente.
                self.reload(ctx);
            }
            Op::ToggleResponses => {
                self.responses_enabled = enabled.unwrap_or(self.responses_enabled);
            }
        }
    }

    fn on_failed(&mut self, ctx: &AppCtx, op: Op, error: &str) {
        ctx.notify(tf("Error: {msg}", &[("msg", error)]));
        if let Op::Item(key) = op {
            if let Some(item) = self.item(&key) {
                item.busy = false;
            }
            // Puede que ya no esté pendiente (404): que decida el backend.
            self.reload(ctx);
        }
    }

    fn post(&mut self, ctx: &AppCtx, op: Op, path: String, body: Option<Value>) {
        let (tx, rx) = channel();
        self.ops.push((op, rx));
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move {
                match body {
                    Some(body) => api.post(&path, &body).await,
                    None => api.post_empty(&path).await,
                }
            })
        });
    }

    fn apply(&mut self, action: Action, ctx: &AppCtx) {
        match action {
            Action::Select(key) => self.selected = Some(key),
            Action::ToggleRequests => {
                let path = "/api/intercept/toggle".into();
                self.post(ctx, Op::ToggleRequests, path, None);
            }
            Action::ToggleResponses => {
                let path = "/api/intercept/toggle_responses".into();
                self.post(ctx, Op::ToggleResponses, path, None);
            }
            Action::Bulk(path) => self.post(ctx, Op::Bulk, path.into(), None),
            Action::Forward { modified } => self.decide(ctx, "forward", modified),
            Action::Drop => self.decide(ctx, "drop", false),
        }
    }

    /// Forward o drop del item seleccionado.
    fn decide(&mut self, ctx: &AppCtx, verb: &str, modified: bool) {
        let Some(key) = self.selected.clone() else { return };
        let catch = self.catch_response && verb == "forward";
        let Some(item) = self.item(&key).filter(|i| !i.busy) else { return };
        let body = match if modified { item.changes() } else { Ok(None) } {
            Ok(body) => body,
            Err(e) => return ctx.notify(t(e)),
        };
        item.busy = true;
        let id = &key.1;
        let path = match key.0 {
            Kind::Request if catch => {
                format!("/api/intercept/{id}/{verb}?intercept_response=true")
            }
            Kind::Request => format!("/api/intercept/{id}/{verb}"),
            Kind::Response => format!("/api/intercept_response/{id}/{verb}"),
        };
        self.post(ctx, Op::Item(key), path, body);
    }

    fn toolbar(&self, ui: &mut egui::Ui) -> Option<Action> {
        let theme = crate::theme::current();
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            let toggle = |ui: &mut egui::Ui, on: bool, label: &'static str| {
                let state = if on { "ON" } else { "OFF" };
                let mark = if on { "●" } else { "○" };
                let text = format!("{mark} {}: {state}", t(label));
                let text = RichText::new(text).strong();
                let text = if on { text.color(theme.red) } else { text };
                ui.add(egui::Button::selectable(on, text))
            };
            if toggle(ui, self.enabled, "Intercept").clicked() {
                action = Some(Action::ToggleRequests);
            }
            if toggle(ui, self.responses_enabled, "Resp intercept")
                .on_hover_text(t(
                    "Intercept ALL in-scope responses (not only the marked ones)",
                ))
                .clicked()
            {
                action = Some(Action::ToggleResponses);
            }
            ui.menu_button(t("Bulk actions"), |ui| {
                for (i, (label, path)) in BULK.into_iter().enumerate() {
                    if i == 2 {
                        ui.separator();
                    }
                    if ui.button(t(label)).clicked() {
                        action = Some(Action::Bulk(path));
                        ui.close();
                    }
                }
            });
            let text = RichText::new(tf(
                "{req} req · {resp} resp pending",
                &[
                    ("req", &self.count(Kind::Request).to_string()),
                    ("resp", &self.count(Kind::Response).to_string()),
                ],
            ));
            ui.label(if self.items.is_empty() {
                text.weak()
            } else {
                text.color(theme.orange).strong()
            });
        });
        action
    }

    fn queue(&self, ui: &mut egui::Ui) -> Option<Action> {
        if self.items.is_empty() {
            ui.weak(t(if self.enabled {
                "Waiting for traffic… Requests will be paused here for editing."
            } else {
                "Turn Intercept on to pause and edit each request before it is sent."
            }));
            return None;
        }
        // Una etiqueta seleccionable se quedaría con el clic de la fila.
        ui.style_mut().interaction.selectable_labels = false;
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for kind in [Kind::Request, Kind::Response] {
                for item in self.items.iter().filter(|i| i.key.0 == kind) {
                    let selected = self.selected.as_ref() == Some(&item.key);
                    if queue_row(ui, item, selected).clicked() {
                        action = Some(Action::Select(item.key.clone()));
                    }
                }
            }
        });
        action
    }

    fn editor(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let selected = self.selected.clone();
        let item = self.items.iter_mut().find(|i| Some(&i.key) == selected.as_ref());
        let Some(item) = item else {
            if !self.items.is_empty() {
                ui.weak(t("Select an item from the queue"));
            }
            return None;
        };
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!item.busy, |ui| {
                if ui.button(t("Forward")).clicked() {
                    action = Some(Action::Forward { modified: false });
                }
                if ui
                    .button(t("Forward modified"))
                    .on_hover_text(t("Apply the edits before forwarding"))
                    .clicked()
                {
                    action = Some(Action::Forward { modified: true });
                }
                let red = crate::theme::current().red;
                if ui.button(RichText::new(t("Drop")).color(red)).clicked() {
                    action = Some(Action::Drop);
                }
            });
            // Solo tiene sentido sobre un request.
            let is_request = item.key.0 == Kind::Request;
            ui.add_enabled_ui(is_request, |ui| {
                ui.checkbox(&mut self.catch_response, t("Intercept its response"))
                    .on_hover_text(t(
                        "On forward, also pause the response so it can be edited",
                    ));
            });
            if item.busy {
                ui.spinner();
            }
        });
        let line = ui.text_style_height(&egui::TextStyle::Monospace);
        let rows = (ui.available_height() / line) as usize;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // El id distingue items: cursor y deshacer no se comparten.
            ui.push_id(&item.key, |ui| {
                CodeEditor::new(&mut item.draft)
                    .highlight(Highlight::Http)
                    .readonly(item.busy)
                    .desired_rows(rows.saturating_sub(1).max(4))
                    .show(ui);
            });
        });
        action
    }
}

fn queue_row(ui: &mut egui::Ui, item: &Item, selected: bool) -> egui::Response {
    let fill = if selected {
        ui.visuals().selection.bg_fill
    } else {
        ui.visuals().faint_bg_color
    };
    let (host, path) = split_url(&item.url);
    let frame = egui::Frame::group(ui.style()).fill(fill).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            match item.key.0 {
                Kind::Request => {
                    ui.weak("REQ");
                }
                Kind::Response => {
                    ui.weak("RESP");
                    status_badge(ui, item.status);
                }
            }
            method_label(ui, &item.method);
            ui.weak(&item.time);
            if item.draft != item.original {
                ui.colored_label(crate::theme::current().orange, "•");
            }
        });
        let url = RichText::new(format!("{host}{path}")).monospace().small();
        ui.add(egui::Label::new(url).truncate());
    });
    let id = egui::Id::new(("intercept_row", &item.key));
    ui.interact(frame.response.rect, id, Sense::click()).on_hover_text(&item.url)
}

impl Tab for InterceptTab {
    fn tick(&mut self, ctx: &AppCtx) {
        let now = (ctx.current_project.clone(), ctx.ws_connected);
        if self.loaded.as_ref() != Some(&now) {
            // Al perder la conexión no hay nada que pedir; al volver sí, porque
            // los eventos de ese rato no se reenvían.
            let lost = self
                .loaded
                .as_ref()
                .is_some_and(|(project, ws)| *project == now.0 && *ws && !now.1);
            self.loaded = Some(now);
            if !lost {
                self.reload(ctx);
            }
        }
        let polled = ctx.intercept_enabled();
        if polled != self.polled {
            self.polled = polled;
            self.enabled = polled;
        }
        self.drain_loads(ctx);
        self.drain_ops(ctx);
    }

    fn on_ws(&mut self, msg: &WsMessage) {
        let id = |key: &str| msg.data[key].as_str().unwrap_or_default().to_string();
        match msg.kind.as_str() {
            "intercept_new" => {
                if let Some(item) = Item::parse(Kind::Request, &msg.data) {
                    self.add(item);
                }
            }
            "intercept_response_new" => {
                if let Some(item) = Item::parse(Kind::Response, &msg.data) {
                    self.add(item);
                }
            }
            "intercept_forwarded" | "intercept_dropped" => {
                self.remove(&(Kind::Request, id("request_id")));
            }
            "response_forwarded" | "response_dropped" => {
                self.remove(&(Kind::Response, id("id")));
            }
            "intercept_all_forwarded" | "intercept_all_dropped" => {
                self.clear(Kind::Request);
            }
            "intercept_all_responses_forwarded" | "intercept_all_responses_dropped" => {
                self.clear(Kind::Response);
            }
            "intercept_status" => {
                self.enabled = msg.data["enabled"].as_bool().unwrap_or(self.enabled);
            }
            "intercept_responses_toggled" => {
                self.responses_enabled =
                    msg.data["enabled"].as_bool().unwrap_or(self.responses_enabled);
            }
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let mut action = self.toolbar(ui);
        ui.separator();
        let mut frac = self.split;
        split(ui, "intercept", Axis::Horizontal, &mut frac, 0.32, 180.0, |left, right| {
            action = action.take().or(self.queue(left));
            action = action.take().or(self.editor(right));
        });
        self.split = frac;
        if let Some(action) = action {
            self.apply(action, ctx);
        }
    }
}

/// `HH:MM:SS` de una marca ISO.
fn short_time(ts: &str) -> String {
    ts.split_once(['T', ' ']).map_or(ts, |(_, time)| time).chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::UiCommand;
    use crate::ctx::TabAction;
    use crate::models::ProxyStatus;
    use serde_json::json;
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    type Commands = tokio::sync::mpsc::UnboundedReceiver<UiCommand>;

    fn context() -> (AppCtx, Commands) {
        let (cmd, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = AppCtx {
            cmd,
            proxy: None,
            ws_connected: true,
            sse_connected: true,
            current_request: None,
            current_project: Some("p".into()),
            refresh_projects: Arc::new(AtomicBool::new(false)),
            refresh_history: Arc::new(AtomicBool::new(false)),
            actions: Arc::new(Mutex::new(Vec::new())),
        };
        (ctx, rx)
    }

    fn sent(rx: &mut Commands) -> usize {
        std::iter::from_fn(|| rx.try_recv().ok()).count()
    }

    fn event(tab: &mut InterceptTab, raw: Value) {
        tab.on_ws(&WsMessage::parse(&raw.to_string()).unwrap());
    }

    fn request(id: &str) -> Value {
        json!({"id": id, "method": "POST", "url": "http://h/../a?b",
            "headers": {"Zeta": "1", "Alfa": "2"}, "body": "x\n\ny",
            "timestamp": "2026-10-04T13:45:07.123456"})
    }

    fn new_request(tab: &mut InterceptTab, id: &str) {
        event(tab, json!({"type": "intercept_new", "data": request(id)}));
    }

    fn req(id: &str) -> Key {
        (Kind::Request, id.into())
    }

    fn load(tab: &mut InterceptTab, kind: Kind) {
        tab.loads.clear();
        let (_, rx) = channel();
        let (added, removed) = Default::default();
        tab.loads.push(Load { kind, rx, added, removed });
    }

    /// Regresión: `WsMessage::parse` ya desenvuelve `data` y se buscaba otro
    /// `data` dentro, así que la response quedaba pausada sin aparecer.
    #[test]
    fn live_response_reaches_the_queue() {
        let mut tab = InterceptTab::new();
        event(&mut tab, json!({"type": "intercept_response_new", "data": {
            "id": "r1", "method": "GET", "url": "http://h/", "status_code": 404,
            "headers": {"B": "1", "A": "2"}, "body": "no"}}));
        assert_eq!(tab.count(Kind::Response), 1);
        assert_eq!(tab.items[0].draft, "HTTP 404\nB: 1\nA: 2\n\nno");
        event(&mut tab, json!({"type": "response_forwarded", "id": "r1"}));
        assert!(tab.items.is_empty());
    }

    #[test]
    fn request_text_is_exact_and_adds_no_host() {
        let mut tab = InterceptTab::new();
        new_request(&mut tab, "a");
        let item = &tab.items[0];
        assert_eq!(item.draft, "POST http://h/../a?b\nZeta: 1\nAlfa: 2\n\nx\n\ny");
        assert_eq!(item.time, "13:45:07");
    }

    /// Regresión: el item salía de la cola aunque el forward fallara.
    #[test]
    fn item_leaves_the_queue_only_on_success() {
        let (ctx, _rx) = context();
        let mut tab = InterceptTab::new();
        new_request(&mut tab, "a");
        tab.apply(Action::Select(req("a")), &ctx);
        tab.apply(Action::Forward { modified: false }, &ctx);
        assert!(tab.items[0].busy);
        tab.apply(Action::Drop, &ctx);
        assert_eq!(tab.ops.len(), 1, "una sola decisión por item");

        let reply = |tab: &mut InterceptTab, result| {
            let (tx, rx) = channel();
            tx.send(result).unwrap();
            tab.ops = vec![(Op::Item(req("a")), rx)];
            tab.drain_ops(&ctx);
        };
        reply(&mut tab, Err("sin conexión".into()));
        assert_eq!(tab.items.len(), 1);
        assert!(!tab.items[0].busy);
        let queue = ctx.actions.lock().unwrap();
        let TabAction::Notify(text) = &queue[0] else { panic!("sin aviso") };
        assert!(text.contains("sin conexión"));
        drop(queue);
        reply(&mut tab, Ok(Value::Null));
        assert!(tab.items.is_empty() && tab.selected.is_none());
    }

    #[test]
    fn reloads_when_the_connection_or_the_project_changes() {
        let (mut ctx, mut rx) = context();
        let mut tab = InterceptTab::new();
        tab.tick(&ctx);
        assert_eq!(sent(&mut rx), 3);
        tab.tick(&ctx);
        ctx.ws_connected = false;
        tab.tick(&ctx);
        assert_eq!(sent(&mut rx), 0);
        ctx.ws_connected = true;
        tab.tick(&ctx);
        assert_eq!(sent(&mut rx), 3);
        ctx.current_project = Some("q".into());
        tab.tick(&ctx);
        assert_eq!(sent(&mut rx), 3);
    }

    #[test]
    fn reload_respects_live_events_and_drafts() {
        let mut tab = InterceptTab::new();
        for id in ["edited", "stale", "gone"] {
            new_request(&mut tab, id);
        }
        tab.items[0].draft.push('!');
        load(&mut tab, Kind::Request);
        new_request(&mut tab, "live");
        event(&mut tab, json!({"type": "intercept_dropped", "request_id": "gone"}));
        let pending = tab.loads.remove(0);
        tab.merge(&pending, &[request("edited"), request("gone"), request("new")]);
        let ids: Vec<_> = tab.items.iter().map(|i| i.key.1.as_str()).collect();
        assert_eq!(ids, ["edited", "live", "new"]);
        assert!(tab.items[0].draft.ends_with('!'));
    }

    #[test]
    fn poll_updates_the_toggle_after_other_sources() {
        let (mut ctx, _rx) = context();
        let mut tab = InterceptTab::new();
        event(&mut tab, json!({"type": "intercept_status", "enabled": true}));
        assert!(tab.enabled);
        let status = |on| ProxyStatus { running: true, intercept_enabled: on };
        for on in [true, false] {
            ctx.proxy = Some(status(on));
            tab.tick(&ctx);
            assert_eq!(tab.enabled, on);
        }
    }

    #[test]
    fn only_edited_parts_are_sent() {
        let mut item = Item::parse(Kind::Request, &request("a")).unwrap();
        assert_eq!(item.changes(), Ok(None));
        let original = item.original.clone();
        let mut edit = |from: &str, to: &str| {
            item.draft = original.replacen(from, to, 1);
            item.changes().unwrap().unwrap().to_string()
        };
        assert_eq!(edit("x\n\ny", "z"), r#"{"body":"z"}"#);
        assert_eq!(edit("POST", "PUT"), r#"{"method":"PUT"}"#);
        assert_eq!(
            edit("Zeta: 1", "Zeta: 3"),
            r#"{"headers":{"Zeta":"3","Alfa":"2"}}"#
        );
        assert_eq!(edit("http://h", "http://z"),
            r#"{"url":"http://z/../a?b","headers":{"Zeta":"1","Alfa":"2"}}"#);
        item.draft = "POST".into();
        assert!(item.changes().is_err());
    }

    #[test]
    fn a_click_on_the_row_text_selects_it() {
        let (ctx, _rx) = context();
        let egui = egui::Context::default();
        let mut tab = InterceptTab::new();
        new_request(&mut tab, "a");
        let mut frame = |events| {
            let size = egui::vec2(1000.0, 600.0);
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let input =
                egui::RawInput { screen_rect: Some(rect), events, ..Default::default() };
            egui.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| tab.ui(ui, &ctx));
            })
            .drop_without_applying_deltas();
            tab.selected.clone()
        };
        frame(vec![]);
        frame(vec![]);
        let id = egui::Id::new(("intercept_row", &req("a")));
        let pos = egui.read_response(id).unwrap().rect.min + egui::vec2(20.0, 14.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(pos)]);
        frame(vec![button(true)]);
        assert_eq!(frame(vec![button(false)]), Some(req("a")));
    }

    #[test]
    fn response_edits() {
        let v =
            json!({"id": 5, "status_code": 200, "headers": {"A": "1"}, "body": "hi"});
        let mut item = Item::parse(Kind::Response, &v).unwrap();
        assert_eq!(item.key.1, "5");
        item.draft = "HTTP/1.1 503 Down\nA: 1\n\n".into();
        let changes = item.changes().unwrap().unwrap();
        assert_eq!(changes, json!({"status_code": 503, "body": ""}));
    }
}
