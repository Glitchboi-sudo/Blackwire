//! Tab Repeater: edición y reenvío manual de requests, en pestañas.
//!
//! Cada pestaña es independiente: tiene su texto, su respuesta, su historial de
//! envíos y sus propios receptores, así una respuesta o un guardado que llega
//! tarde nunca puede acabar en otra pestaña.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use egui::{Id, Key, Modifiers, Sense};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::bridge::fetch;
use crate::ctx::{AppCtx, TabAction};
use crate::models::{RepeaterTabData, SendRawResponse};
use crate::rawhttp::{
    format_request, format_response, headers_to_lines, host_header, lines_to_headers,
    parse_request, wire_body, wire_request,
};
use crate::widgets::{
    Axis, BodyView, CodeEditor, Highlight, split, split_message, status_badge,
};

use super::Tab;
use super::projects::data_revision;

const PLACEHOLDER: &str = "GET https://ejemplo.com/\nHost: ejemplo.com";
const TITLE_CHARS: usize = 28;
/// Separa la respuesta de lo que llegó después por la misma conexión.
const TRAILING: &str = "──── más datos en la misma conexión ────";

type Reply<T> = Receiver<Result<T, String>>;

/// Un envío ya respondido; se persiste con la pestaña guardada.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct HistoryEntry {
    method: String,
    url: String,
    headers: Value,
    body: Option<String>,
    response: Option<SendRawResponse>,
    /// Texto exacto, solo si los campos no bastan para reconstruirlo (headers
    /// repetidos, `GET /x HTTP/1.1` pegado…).
    #[serde(skip_serializing_if = "Option::is_none")]
    raw: Option<String>,
}

impl HistoryEntry {
    fn new(raw: String, response: SendRawResponse) -> Self {
        let r = parse_request(&raw);
        let mut entry = Self {
            method: r.method,
            url: r.url,
            headers: Value::Object(lines_to_headers(&r.headers_raw)),
            body: Some(r.body),
            response: Some(response),
            raw: None,
        };
        if entry.text() != raw {
            entry.raw = Some(raw);
        }
        entry
    }

    fn text(&self) -> String {
        self.raw.clone().unwrap_or_else(|| {
            let headers = headers_to_lines(&self.headers);
            let body = self.body.as_deref().unwrap_or_default();
            editable(&self.method, &self.url, &headers, body)
        })
    }
}

/// Request en vuelo: el texto que salió y su respuesta.
struct Sending {
    raw: String,
    rx: Reply<SendRawResponse>,
}

/// Guardado en vuelo: el texto que se guardó y la respuesta del backend.
struct Saving {
    raw: String,
    rx: Reply<Value>,
}

struct RequestTab {
    /// Identidad local, estable aunque la pestaña se mueva.
    uid: u64,
    /// Id en el backend (`None` = sin guardar).
    id: Option<i64>,
    /// `None` = título derivado del request.
    name: Option<String>,
    raw: String,
    saved_raw: Option<String>,
    follow_redirects: bool,
    update_length: bool,
    /// Enviar el texto byte a byte, sin cliente HTTP que lo corrija.
    raw_mode: bool,
    /// En modo crudo, los saltos de línea del body salen como CRLF.
    crlf: bool,

    sending: Option<Sending>,
    /// Request al que pertenece la respuesta visible.
    sent: Option<String>,
    response: Option<SendRawResponse>,
    response_text: String,
    view: BodyView,
    status: String,

    history: Vec<HistoryEntry>,
    index: usize,

    saving: Option<Saving>,
    save_again: bool,
    deleting: Option<Reply<Value>>,
}

impl RequestTab {
    fn new(uid: u64, raw: String) -> Self {
        Self {
            uid,
            id: None,
            name: None,
            raw,
            saved_raw: None,
            follow_redirects: false,
            update_length: true,
            raw_mode: false,
            crlf: false,
            sending: None,
            sent: None,
            response: None,
            response_text: String::new(),
            view: BodyView::new(),
            status: String::new(),
            history: Vec::new(),
            index: 0,
            saving: None,
            save_again: false,
            deleting: None,
        }
    }

    fn from_saved(uid: u64, data: &RepeaterTabData) -> Self {
        let headers = headers_to_lines(&data.headers);
        let body = data.body.as_deref().unwrap_or_default();
        let raw = editable(&data.method, &data.url, &headers, body);
        let mut tab = Self::new(uid, raw);
        tab.id = Some(data.id);
        tab.name = Some(data.name.clone()).filter(|n| !n.trim().is_empty());
        tab.saved_raw = Some(tab.raw.clone());
        tab.history = serde_json::from_value(data.history.clone()).unwrap_or_default();
        tab.index = tab.history.len().saturating_sub(1);
        let last = data.last_response.clone();
        tab.set_response(last.and_then(|v| serde_json::from_value(v).ok()));
        tab
    }

    fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| derived_title(&self.raw))
    }

    fn modified(&self) -> bool {
        self.saved_raw.as_ref().is_some_and(|saved| *saved != self.raw)
    }

    fn set_response(&mut self, response: Option<SendRawResponse>) {
        self.response_text = response.as_ref().map_or_else(String::new, |r| {
            let body = r.body.as_deref().unwrap_or_default();
            let text =
                format_response(r.status_code, &headers_to_lines(&r.headers), body);
            match &r.trailing {
                Some(extra) => format!("{text}\n\n{TRAILING}\n{extra}"),
                None => text,
            }
        });
        self.response = response;
    }

    fn send(&mut self, ctx: &AppCtx) {
        if self.sending.is_some() {
            return;
        }
        if self.update_length {
            self.raw = with_content_length(&self.raw, self.raw_mode && self.crlf);
        }
        let r = parse_request(&self.raw);
        if r.method.is_empty() || r.url.is_empty() {
            self.status = "La primera línea debe ser «MÉTODO URL»".into();
            return;
        }
        self.status.clear();
        let payload = if self.raw_mode {
            match wire_request(&self.raw, self.crlf) {
                Ok((url, raw)) => json!({"url": url, "raw": raw, "source": "repeater"}),
                Err(e) => {
                    self.status = e;
                    return;
                }
            }
        } else {
            json!({
            "method": r.method,
            "url": r.url,
            "headers": headers_payload(&r.headers_raw),
            "body": r.body,
            "follow_redirects": self.follow_redirects,
            "source": "repeater",
            })
        };
        let (tx, rx) = channel();
        self.sending = Some(Sending { raw: self.raw.clone(), rx });
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.post("/api/repeater/send-raw", &payload).await })
        });
    }

    fn follow(&mut self, ctx: &AppCtx) {
        let Some(response) = &self.response else { return };
        let sent = self.sent.as_deref().unwrap_or(&self.raw);
        if let Some(next) = redirect_request(sent, response) {
            self.raw = next;
            self.send(ctx);
        }
    }

    /// Recoge la respuesta del envío en curso. True si acaba de llegar.
    fn drain_send(&mut self) -> bool {
        let Some(sending) = &self.sending else { return false };
        let result = match sending.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("envío interrumpido".into()),
        };
        let Some(Sending { raw, .. }) = self.sending.take() else { return false };
        let response = result.unwrap_or_else(|error| SendRawResponse {
            error: Some(error),
            ..Default::default()
        });
        self.sent = Some(raw.clone());
        self.history.push(HistoryEntry::new(raw, response.clone()));
        self.index = self.history.len() - 1;
        self.set_response(Some(response));
        true
    }

    fn navigate(&mut self, index: usize) {
        let Some(entry) = self.history.get(index) else { return };
        self.raw = entry.text();
        self.sent = Some(self.raw.clone());
        let response = entry.response.clone();
        self.index = index;
        self.status.clear();
        self.set_response(response);
    }

    fn save_payload(&self) -> Value {
        let r = parse_request(&self.raw);
        json!({
            "name": self.title(),
            "method": r.method,
            "url": r.url,
            "headers": lines_to_headers(&r.headers_raw),
            "body": r.body,
            "last_response": self.response,
        })
    }

    /// Crea la pestaña en el backend o la actualiza si ya estaba guardada.
    fn save(&mut self, ctx: &AppCtx) {
        // Dos POST a la vez crearían dos pestañas: el segundo espera al primero.
        if self.saving.is_some() {
            self.save_again = true;
            return;
        }
        let mut payload = self.save_payload();
        let history = json!({ "history": self.history });
        let (tx, rx) = channel();
        self.saving = Some(Saving { raw: self.raw.clone(), rx });
        let id = self.id;
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move {
                if let Some(id) = id {
                    payload["history"] = history["history"].clone();
                    return api.put(&format!("/api/repeater/{id}"), &payload).await;
                }
                let mut created: Value = api.post("/api/repeater", &payload).await?;
                // El alta no acepta historial. Si esto falla la pestaña ya existe:
                // hay que devolver su id igualmente.
                let path = format!("/api/repeater/{}", created["id"]);
                if let Err(e) = api.put::<Value>(&path, &history).await {
                    created["history_error"] = e.to_string().into();
                }
                Ok(created)
            })
        });
    }

    fn drain_save(&mut self, ctx: &AppCtx) {
        let Some(saving) = &self.saving else { return };
        let result = match saving.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("guardado interrumpido".into()),
        };
        let Some(Saving { raw, .. }) = self.saving.take() else { return };
        match result {
            Ok(reply) => {
                if self.id.is_none() {
                    self.id = reply["id"].as_i64();
                    self.name = Some(self.title());
                }
                self.saved_raw = Some(raw);
                match reply["history_error"].as_str() {
                    Some(e) => ctx.notify(format!("No se guardó el historial: {e}")),
                    None => ctx.notify(format!("Pestaña guardada: {}", self.title())),
                }
            }
            Err(e) => {
                self.save_again = false;
                ctx.notify(format!("No se pudo guardar la pestaña: {e}"));
            }
        }
        if std::mem::take(&mut self.save_again) {
            self.save(ctx);
        }
    }

    fn delete(&mut self, ctx: &AppCtx) {
        let Some(id) = self.id.filter(|_| self.deleting.is_none()) else { return };
        let (tx, rx) = channel();
        self.deleting = Some(rx);
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.delete(&format!("/api/repeater/{id}")).await })
        });
    }

    /// True cuando el backend confirma el borrado; si falla, la pestaña sigue.
    fn drain_delete(&mut self, ctx: &AppCtx) -> bool {
        let Some(rx) = &self.deleting else { return false };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("borrado interrumpido".into()),
        };
        self.deleting = None;
        if let Err(e) = &result {
            ctx.notify(format!("No se pudo eliminar la pestaña: {e}"));
        }
        result.is_ok()
    }

    /// Reformatea solo el body JSON; el resto del texto no se toca.
    fn reformat(&mut self, pretty: bool) {
        let Some((_, body)) = split_message(&self.raw) else { return };
        if body.trim().is_empty() {
            return;
        }
        let head = self.raw.len() - body.len();
        let new = serde_json::from_str::<Value>(body).ok().and_then(|v| {
            let text = if pretty {
                serde_json::to_string_pretty(&v)
            } else {
                serde_json::to_string(&v)
            };
            text.ok()
        });
        match new {
            Some(new) => {
                self.raw.replace_range(head.., &new);
                self.status.clear();
            }
            None => self.status = "body no es JSON válido".into(),
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, autosave: &mut bool) {
        ui.horizontal_wrapped(|ui| {
            let busy = self.sending.is_some();
            let ready = !busy && !self.raw.trim().is_empty();
            let send = egui::Button::new(if busy { "Enviando…" } else { "▶ Enviar" });
            if ui.add_enabled(ready, send).on_hover_text("Ctrl+Enter").clicked() {
                self.send(ctx);
            }
            ui.add_enabled_ui(!self.raw_mode, |ui| {
                ui.checkbox(&mut self.follow_redirects, "Seguir redirects")
            });
            ui.checkbox(&mut self.update_length, "Actualizar Content-Length")
                .on_hover_text(
                    "Ajusta el header al tamaño del body al enviar. Desmárcalo para \
                     mandarlo tal como está escrito.",
                );
            ui.checkbox(&mut self.raw_mode, "HTTP crudo").on_hover_text(
                "Envía exactamente este texto por HTTP/1.1: sin añadir Host ni otras \
                 cabeceras, ni rechazar un Content-Length falso o una cabecera mal \
                 formada. Para request smuggling y parsers estrictos.",
            );
            if self.raw_mode {
                ui.checkbox(&mut self.crlf, "Body con CRLF").on_hover_text(
                    "Los saltos de línea del body salen como \\r\\n, como exigen los \
                     chunks y un segundo request dentro del body.",
                );
            }
            ui.separator();

            let total = self.history.len();
            let position = if total == 0 { 0 } else { self.index + 1 };
            let previous = ui.add_enabled(self.index > 0, egui::Button::new("◀"));
            if previous.on_hover_text("Envío anterior").clicked() {
                self.navigate(self.index - 1);
            }
            ui.label(format!("{position}/{total}"));
            let next = ui.add_enabled(position < total, egui::Button::new("▶"));
            if next.on_hover_text("Envío siguiente").clicked() {
                self.navigate(self.index + 1);
            }
            ui.separator();

            for (label, hint, pretty) in [
                ("Pretty", "Formatear el body JSON del request", true),
                ("Minify", "Compactar el body JSON del request", false),
            ] {
                if ui.button(label).on_hover_text(hint).clicked() {
                    self.reformat(pretty);
                }
            }
            ui.separator();

            let idle = self.saving.is_none();
            let save = ui.add_enabled(idle, egui::Button::new("Guardar"));
            if save.on_hover_text("Guardar la pestaña en el proyecto").clicked() {
                self.save(ctx);
            }
            ui.checkbox(autosave, "Autoguardar")
                .on_hover_text("Guardar la pestaña después de cada envío");
            if !self.status.is_empty() {
                ui.colored_label(crate::theme::current().orange, &self.status);
            }
        });
    }

    fn editor(&mut self, ui: &mut egui::Ui) {
        ui.strong("Request");
        let line = ui.text_style_height(&egui::TextStyle::Monospace);
        let rows = (ui.available_height() / line) as usize;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // El id distingue pestañas: cursor y deshacer no se comparten.
            ui.push_id(self.uid, |ui| {
                let resp = CodeEditor::new(&mut self.raw)
                    .highlight(Highlight::Http)
                    .desired_rows(rows.saturating_sub(1).max(4))
                    .show(ui);
                if self.raw.is_empty() {
                    ui.painter().text(
                        resp.rect.min + egui::vec2(4.0, 2.0),
                        egui::Align2::LEFT_TOP,
                        PLACEHOLDER,
                        egui::TextStyle::Monospace.resolve(ui.style()),
                        ui.visuals().weak_text_color(),
                    );
                }
            });
        });
    }

    fn response_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let done = self.response.as_ref().filter(|r| r.error.is_none());
        ui.horizontal(|ui| {
            ui.strong("Response");
            if self.sending.is_some() {
                ui.spinner();
                ui.weak("Enviando…");
            } else if let Some(r) = done {
                status_badge(ui, r.status_code);
                let ms = r.elapsed.unwrap_or_default() * 1000.0;
                ui.weak(format!("·  {ms:.0} ms  ·  {} B", r.size.unwrap_or_default()));
                if ui.small_button("Crear hallazgo…").clicked() {
                    let sent = parse_request(self.sent.as_deref().unwrap_or(&self.raw));
                    let headers = Value::Object(lines_to_headers(&sent.headers_raw));
                    ctx.send_action(TabAction::finding(
                        &sent.method,
                        &sent.url,
                        &headers,
                        Some(&sent.body),
                        r,
                        String::new(),
                    ));
                }
            }
        });
        let Some(response) = &self.response else {
            ui.weak("Envía el request para ver la respuesta");
            return;
        };
        if let Some(error) = &response.error {
            let red = crate::theme::current().red;
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.colored_label(red, format!("Error: {error}"));
            });
            return;
        }
        if let Some(note) = &response.note {
            ui.colored_label(crate::theme::current().orange, note);
        }
        redirect_chain(ui, response);
        let mut follow = false;
        let target = response.redirect_url.as_ref().filter(|_| response.is_redirect);
        if let Some(target) = target {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(crate::theme::current().orange, "↪ Redirect");
                follow = ui
                    .add_enabled(self.sending.is_none(), egui::Button::new("Follow →"))
                    .on_hover_text("Seguir este redirect")
                    .clicked();
                ui.monospace(target);
            });
        }
        match (&response.final_url, &self.sent) {
            (Some(url), _) => self.view.set_url(url),
            (None, Some(sent)) => self.view.set_url_from(sent),
            (None, None) => self.view.set_url(""),
        }
        self.view.show_message(ui, &self.response_text);
        if follow {
            self.follow(ctx);
        }
    }
}

fn redirect_chain(ui: &mut egui::Ui, response: &SendRawResponse) {
    if response.redirect_chain.is_empty() {
        return;
    }
    let title = format!("Cadena de redirects ({})", response.redirect_chain.len());
    egui::CollapsingHeader::new(title).default_open(true).show(ui, |ui| {
        for hop in &response.redirect_chain {
            let text = |key: &str| hop[key].as_str().unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                status_badge(ui, hop["status_code"].as_i64());
                ui.monospace(format!("{} → {}", text("url"), text("location")));
            });
        }
        if let Some(url) = &response.final_url {
            ui.horizontal_wrapped(|ui| {
                status_badge(ui, response.status_code);
                ui.monospace(url);
            });
        }
    });
}

enum Dialog {
    None,
    Rename { uid: u64, name: String },
    /// Cerrar una pestaña guardada: ¿borrarla también del proyecto?
    Close { uid: u64 },
}

/// Lo elegido en la tira de pestañas; se aplica al terminar de dibujarla.
enum Strip {
    New,
    Select(u64),
    Close(u64),
    Rename(u64),
    Move { from: usize, to: usize },
    Reopen(i64),
}

pub struct RepeaterTab {
    tabs: Vec<RequestTab>,
    active: u64,
    next_uid: u64,
    /// Pestañas de otros proyectos: sus ids no valen aquí, pero lo escrito en
    /// ellas no se pierde al volver.
    stash: HashMap<Option<String>, (Vec<RequestTab>, u64)>,
    project: Option<String>,

    /// Guardadas en el backend (las cerradas se pueden reabrir).
    saved: Vec<RepeaterTabData>,
    list_rx: Option<Reply<Vec<RepeaterTabData>>>,
    /// La lista pedida es la carga inicial: abrir cada guardada como pestaña.
    open_all: bool,
    data_revision: u64,

    dialog: Dialog,
    save_requested: bool,
    autosave: bool,
    scroll_to_active: bool,
    split: f32,
}

impl RepeaterTab {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            next_uid: 1,
            stash: HashMap::new(),
            project: None,
            saved: Vec::new(),
            list_rx: None,
            open_all: false,
            data_revision: data_revision(),
            dialog: Dialog::None,
            save_requested: false,
            autosave: false,
            scroll_to_active: false,
            split: 0.5,
        }
    }

    fn uid(&mut self) -> u64 {
        self.next_uid += 1;
        self.next_uid - 1
    }

    fn open(&mut self, raw: String) {
        let uid = self.uid();
        self.tabs.push(RequestTab::new(uid, raw));
        self.activate(uid);
    }

    fn open_saved(&mut self, data: &RepeaterTabData) -> u64 {
        let uid = self.uid();
        self.tabs.push(RequestTab::from_saved(uid, data));
        uid
    }

    fn activate(&mut self, uid: u64) {
        self.active = uid;
        self.scroll_to_active = true;
    }

    fn tab(&mut self, uid: u64) -> Option<&mut RequestTab> {
        self.tabs.iter_mut().find(|t| t.uid == uid)
    }

    fn is_open(&self, id: i64) -> bool {
        self.tabs.iter().any(|t| t.id == Some(id))
    }

    /// Quita la pestaña; si era la activa pasa a su vecina.
    fn remove(&mut self, uid: u64) {
        let Some(at) = self.tabs.iter().position(|t| t.uid == uid) else { return };
        self.tabs.remove(at);
        if self.active == uid {
            let next = at.min(self.tabs.len().saturating_sub(1));
            self.active = self.tabs.get(next).map_or(0, |t| t.uid);
        }
    }

    fn load_list(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.list_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/repeater").await })
        });
    }

    fn switch_project(&mut self, ctx: &AppCtx) {
        let next = ctx.current_project.clone();
        let old = std::mem::replace(&mut self.project, next.clone());
        let tabs = std::mem::take(&mut self.tabs);
        if !tabs.is_empty() {
            self.stash.insert(old, (tabs, self.active));
        }
        (self.tabs, self.active) = self.stash.remove(&next).unwrap_or_default();
        self.saved.clear();
        self.dialog = Dialog::None;
        self.list_rx = None;
        self.open_all = next.is_some();
        if next.is_some() {
            self.load_list(ctx);
        }
    }

    fn drain_list(&mut self, ctx: &AppCtx) {
        let Some(rx) = &self.list_rx else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("carga interrumpida".into()),
        };
        self.list_rx = None;
        match result {
            Ok(list) => self.on_list(list),
            Err(e) => ctx.notify(format!("No se pudieron cargar las pestañas: {e}")),
        }
    }

    fn on_list(&mut self, list: Vec<RepeaterTabData>) {
        if std::mem::take(&mut self.open_all) {
            // Un import con reemplazo borra filas: esas pestañas quedan sin guardar.
            for tab in &mut self.tabs {
                if tab.id.is_some_and(|id| !list.iter().any(|d| d.id == id)) {
                    tab.id = None;
                }
            }
            let missing: Vec<_> =
                list.iter().filter(|d| !self.is_open(d.id)).cloned().collect();
            for data in &missing {
                self.open_saved(data);
            }
            if self.tab(self.active).is_none() {
                self.active = self.tabs.first().map_or(0, |t| t.uid);
            }
        }
        self.saved = list;
    }

    fn close(&mut self, uid: u64) {
        match self.tab(uid) {
            Some(tab) if tab.id.is_some() => self.dialog = Dialog::Close { uid },
            _ => self.remove(uid),
        }
    }

    fn strip(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let mut pick = None;
        ui.horizontal(|ui| {
            if ui.button("+").on_hover_text("Nueva pestaña").clicked() {
                pick = Some(Strip::New);
            }
            self.saved_menu(ui, &mut pick);
            egui::ScrollArea::horizontal().id_salt("repeater_tabs").show(ui, |ui| {
                ui.horizontal(|ui| self.strip_tabs(ui, &mut pick));
            });
        });
        match pick {
            None => {}
            Some(Strip::New) => self.open(String::new()),
            Some(Strip::Select(uid)) => self.active = uid,
            Some(Strip::Close(uid)) => self.close(uid),
            Some(Strip::Rename(uid)) => {
                let name = self.tab(uid).map(|t| t.title()).unwrap_or_default();
                self.dialog = Dialog::Rename { uid, name };
            }
            Some(Strip::Move { from, to }) => {
                let tab = self.tabs.remove(from);
                self.tabs.insert(to, tab);
            }
            Some(Strip::Reopen(id)) => {
                if let Some(data) = self.saved.iter().find(|d| d.id == id).cloned() {
                    let uid = self.open_saved(&data);
                    self.activate(uid);
                }
                self.load_list(ctx);
            }
        }
    }

    fn saved_menu(&self, ui: &mut egui::Ui, pick: &mut Option<Strip>) {
        let closed = || self.saved.iter().filter(|d| !self.is_open(d.id));
        if closed().next().is_none() {
            return;
        }
        ui.menu_button("Guardadas", |ui| {
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for data in closed() {
                    let button = ui.button(shorten(&data.name));
                    if button.on_hover_text(&data.url).clicked() {
                        *pick = Some(Strip::Reopen(data.id));
                        ui.close();
                    }
                }
            });
        })
        .response
        .on_hover_text("Reabrir pestañas guardadas que están cerradas");
    }

    fn strip_tabs(&mut self, ui: &mut egui::Ui, pick: &mut Option<Strip>) {
        let mut centers = Vec::with_capacity(self.tabs.len());
        let mut dragged = None;
        for (i, tab) in self.tabs.iter().enumerate() {
            let title = tab.title();
            let mark = if tab.modified() { " •" } else { "" };
            let active = tab.uid == self.active;
            let text = format!("{}{mark}", shorten(&title));
            let button = egui::Button::selectable(active, text).sense(Sense::hover());
            let rect = ui.add(button).rect;
            centers.push(rect.center().x);
            // Id propio y no el automático (que depende de la posición): el
            // arrastre debe seguir a la pestaña cuando cambia de sitio.
            let id = Id::new(("repeater_tab", tab.uid));
            let resp = ui.interact(rect, id, Sense::click_and_drag());
            let resp = resp.on_hover_text(title);
            if active && std::mem::take(&mut self.scroll_to_active) {
                resp.scroll_to_me(None);
            }
            if resp.clicked() || resp.drag_started() {
                *pick = Some(Strip::Select(tab.uid));
            }
            if resp.double_clicked() {
                *pick = Some(Strip::Rename(tab.uid));
            }
            if resp.middle_clicked() {
                *pick = Some(Strip::Close(tab.uid));
            }
            if resp.dragged() {
                dragged = resp.interact_pointer_pos().map(|p| (i, p.x));
            }
            resp.context_menu(|ui| {
                if ui.button("Renombrar…").clicked() {
                    *pick = Some(Strip::Rename(tab.uid));
                    ui.close();
                }
                if ui.button("Cerrar").clicked() {
                    *pick = Some(Strip::Close(tab.uid));
                    ui.close();
                }
            });
            let close = egui::Button::new("✕").small().frame(false);
            if ui.add(close).on_hover_text("Cerrar pestaña").clicked() {
                *pick = Some(Strip::Close(tab.uid));
            }
        }
        if let Some((from, x)) = dragged {
            let to = drag_target(from, &centers, x);
            if to != from {
                *pick = Some(Strip::Move { from, to });
            }
        }
    }

    fn dialogs(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        match std::mem::replace(&mut self.dialog, Dialog::None) {
            Dialog::None => {}
            Dialog::Rename { uid, name } => self.rename_dialog(ui, ctx, uid, name),
            Dialog::Close { uid } => self.close_dialog(ui, ctx, uid),
        }
    }

    fn rename_dialog(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &AppCtx,
        uid: u64,
        mut name: String,
    ) {
        let (mut accept, mut cancel) = (false, false);
        egui::Modal::new(Id::new("repeater_dialog")).show(ui.ctx(), |ui| {
            ui.heading("Renombrar pestaña");
            ui.text_edit_singleline(&mut name).request_focus();
            accept = ui.input(|i| i.key_pressed(Key::Enter));
            cancel = ui.input(|i| i.key_pressed(Key::Escape));
            ui.horizontal(|ui| {
                accept |= ui.button("Renombrar").clicked();
                cancel |= ui.button("Cancelar").clicked();
            });
        });
        if cancel {
            return;
        }
        if !accept || name.trim().is_empty() {
            self.dialog = Dialog::Rename { uid, name };
            return;
        }
        let name = name.trim().to_string();
        let Some(tab) = self.tab(uid) else { return };
        tab.name = Some(name.clone());
        if let Some(id) = tab.id {
            let payload = json!({ "name": name });
            fetch::<Value, _>(&ctx.cmd, channel().0, move |api| {
                let path = format!("/api/repeater/{id}");
                Box::pin(async move { api.put(&path, &payload).await })
            });
        }
    }

    fn close_dialog(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, uid: u64) {
        let Some(tab) = self.tab(uid) else { return };
        let (title, modified) = (tab.title(), tab.modified());
        let (mut delete, mut keep, mut cancel) = (false, false, false);
        egui::Modal::new(Id::new("repeater_dialog")).show(ui.ctx(), |ui| {
            ui.heading("Cerrar pestaña");
            ui.label(format!(
                "'{title}' está guardada. ¿Eliminarla también del proyecto?"
            ));
            if modified {
                ui.colored_label(
                    crate::theme::current().orange,
                    "Tiene cambios sin guardar que se perderán.",
                );
            }
            cancel = ui.input(|i| i.key_pressed(Key::Escape));
            ui.horizontal(|ui| {
                delete = ui.button("Sí, eliminar").clicked();
                keep = ui.button("No, solo cerrar").clicked();
                cancel |= ui.button("Cancelar").clicked();
            });
        });
        if delete {
            tab.delete(ctx);
        } else if keep {
            self.remove(uid);
            // Para poder reabrirla con lo que hay guardado de verdad.
            self.load_list(ctx);
        } else if !cancel {
            self.dialog = Dialog::Close { uid };
        }
    }
}

impl Tab for RepeaterTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if self.project != ctx.current_project {
            self.switch_project(ctx);
        }
        let revision = data_revision();
        if self.data_revision != revision {
            self.data_revision = revision;
            self.open_all = true;
            self.load_list(ctx);
        }
        self.drain_list(ctx);
        let mut deleted = Vec::new();
        for tab in &mut self.tabs {
            tab.drain_save(ctx);
            if tab.drain_send() && self.autosave {
                tab.save(ctx);
            }
            if tab.drain_delete(ctx) {
                deleted.push(tab.uid);
            }
        }
        for uid in deleted {
            self.remove(uid);
            self.load_list(ctx);
        }
        if std::mem::take(&mut self.save_requested) {
            let active = self.active;
            match self.tab(active).filter(|t| !t.raw.trim().is_empty()) {
                Some(tab) => tab.save(ctx),
                None => ctx.notify("No hay ningún request que guardar"),
            }
        }
    }

    fn on_action(&mut self, action: &TabAction) {
        match action {
            TabAction::SendToRepeater { method, url, headers_raw, body } => {
                let headers = with_host(headers_raw, url);
                self.open(editable(method, url, &headers, body));
            }
            TabAction::SaveRepeater => self.save_requested = true,
            _ => {}
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        if self.tabs.is_empty() && self.list_rx.is_none() {
            self.open(String::new());
        }
        self.strip(ui, ctx);
        ui.separator();
        self.dialogs(ui, ctx);

        let busy = !matches!(self.dialog, Dialog::None);
        let Self { tabs, active, autosave, split: frac, .. } = self;
        let Some(tab) = tabs.iter_mut().find(|t| t.uid == *active) else {
            ui.spinner();
            return;
        };
        if !busy && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter)) {
            tab.send(ctx);
        }
        tab.toolbar(ui, ctx, autosave);
        ui.separator();
        split(ui, "repeater", Axis::Horizontal, frac, 0.5, 200.0, |left, right| {
            tab.editor(left);
            tab.response_ui(right, ctx);
        });
    }
}

/// Request para el editor. Sin body deja ya puesta la línea en blanco, para
/// poder escribirlo al final sin que se tome por un header.
fn editable(method: &str, url: &str, headers: &str, body: &str) -> String {
    let mut raw = format_request(method, url, headers, body);
    if body.is_empty() {
        raw.push_str("\n\n");
    }
    raw
}

/// "MÉTODO host" a partir de la primera línea.
fn derived_title(raw: &str) -> String {
    let request = parse_request(raw.lines().next().unwrap_or_default());
    let title = format!("{} {}", request.method, host_header(&request.url));
    match title.trim() {
        "" => "Repeater".into(),
        title => title.into(),
    }
}

fn shorten(title: &str) -> String {
    if title.chars().count() <= TITLE_CHARS {
        return title.to_string();
    }
    title.chars().take(TITLE_CHARS - 1).chain(['…']).collect()
}

/// Posición a la que debe pasar la pestaña `from` con el puntero en `x`: solo
/// cambia al cruzar el centro de otra (así no oscila con anchos distintos).
fn drag_target(from: usize, centers: &[f32], x: f32) -> usize {
    let before = centers[..from].iter().position(|c| x < *c);
    let after = centers[from + 1..].iter().rposition(|c| x > *c);
    before.or(after.map(|i| from + 1 + i)).unwrap_or(from)
}

fn header_name(line: &str) -> &str {
    line.split_once(':').map_or("", |(name, _)| name.trim())
}

fn is_header(line: &str, names: &[&str]) -> bool {
    names.iter().any(|n| header_name(line).eq_ignore_ascii_case(n))
}

/// Headers para `send-raw`: un objeto, o pares si hay nombres repetidos (el
/// backend los pasa a httpx, que acepta ambas formas).
fn headers_payload(raw: &str) -> Value {
    let map: Map<String, Value> = lines_to_headers(raw);
    let pairs: Vec<Value> = raw
        .lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| !k.trim().is_empty())
        .map(|(k, v)| json!([k.trim(), v.trim()]))
        .collect();
    if pairs.len() == map.len() { Value::Object(map) } else { Value::Array(pairs) }
}

/// Añade `Host` (con puerto) si el request de origen no lo traía.
fn with_host(headers: &str, url: &str) -> String {
    let host = host_header(url);
    if host.is_empty() || headers.lines().any(|l| is_header(l, &["host"])) {
        return headers.to_string();
    }
    format!("Host: {host}\n{headers}").trim_end().to_string()
}

/// Ajusta `Content-Length` al body sin tocar nada más del texto.
fn with_content_length(raw: &str, crlf: bool) -> String {
    let (head, body) = split_message(raw).unwrap_or((raw, ""));
    let length = wire_body(body, crlf).len();
    let mut lines: Vec<String> = head.split('\n').map(str::to_string).collect();
    if lines.iter().skip(1).any(|l| is_header(l, &["transfer-encoding"])) {
        return raw.to_string();
    }
    let mut found = false;
    for line in lines.iter_mut().skip(1) {
        if is_header(line, &["content-length"]) {
            found = true;
            let cr = if line.ends_with('\r') { "\r" } else { "" };
            let name = line.split(':').next().unwrap_or_default();
            *line = format!("{name}: {length}{cr}");
        }
    }
    if !found && !body.is_empty() {
        if head.contains("\r\n") {
            if let Some(last) = lines.last_mut() {
                last.push('\r');
            }
        }
        lines.push(format!("Content-Length: {length}"));
    }
    lines.join("\n") + &raw[head.len()..]
}

/// `(esquema, host, puerto)` para comparar orígenes.
fn origin(url: &str) -> (String, String, String) {
    let scheme = url.split_once("://").map_or("", |(s, _)| s).to_ascii_lowercase();
    let netloc = host_header(url).to_ascii_lowercase();
    let port = netloc
        .rsplit_once(':')
        .filter(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    match port {
        Some((host, port)) => (scheme, host.to_string(), port.to_string()),
        None => {
            let port = if scheme == "http" { "80" } else { "443" };
            (scheme, netloc, port.into())
        }
    }
}

/// Resuelve `Location` contra la URL enviada. Solo las rutas relativas pasan
/// por el crate `url`: las demás se conservan tal cual, sin normalizar.
fn resolve_url(base: &str, location: &str) -> String {
    let has_scheme = location.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    if has_scheme {
        return location.to_string();
    }
    let scheme = base.split_once("://").map_or("https", |(s, _)| s);
    if location.starts_with("//") {
        return format!("{scheme}:{location}");
    }
    if location.starts_with('/') {
        return format!("{scheme}://{}{location}", host_header(base));
    }
    url::Url::parse(base)
        .and_then(|b| b.join(location))
        .map_or_else(|_| location.to_string(), |u| u.to_string())
}

/// Request que sigue un redirect, con las reglas de los navegadores: 307/308
/// repiten método y body; las credenciales no viajan a otro origen.
fn redirect_request(sent: &str, response: &SendRawResponse) -> Option<String> {
    let location = response.redirect_url.as_deref()?;
    let request = parse_request(sent);
    // Tras una cadena seguida automáticamente, la base es la última URL.
    let base = response
        .final_url
        .as_deref()
        .filter(|_| !response.redirect_chain.is_empty())
        .unwrap_or(&request.url);
    let url = resolve_url(base, location);

    let method = request.method.as_str();
    let to_get = match response.status_code {
        Some(302 | 303) => !method.eq_ignore_ascii_case("HEAD"),
        Some(301) => method.eq_ignore_ascii_case("POST"),
        _ => false,
    };
    let to_get = to_get && !method.eq_ignore_ascii_case("GET");
    let (method, body) =
        if to_get { ("GET", "") } else { (method, request.body.as_str()) };

    let (from, to) = (origin(&request.url), origin(&url));
    let upgrade = from.1 == to.1
        && (from.0.as_str(), from.2.as_str()) == ("http", "80")
        && (to.0.as_str(), to.2.as_str()) == ("https", "443");
    let mut dropped = Vec::new();
    if body.is_empty() {
        dropped.extend(["content-length", "transfer-encoding"]);
        dropped.extend(["content-type", "content-encoding"]);
    }
    if from != to {
        dropped.push("host");
        if !upgrade {
            dropped.extend(["cookie", "authorization", "proxy-authorization"]);
        }
    }
    let headers: Vec<&str> =
        request.headers_raw.lines().filter(|l| !is_header(l, &dropped)).collect();
    let headers = headers.join("\n");
    let headers = if from == to { headers } else { with_host(&headers, &url) };
    Some(editable(method, &url, &headers, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::UiCommand;
    use egui::Event;
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex, atomic::AtomicBool};

    type Commands = tokio::sync::mpsc::UnboundedReceiver<UiCommand>;

    fn context(project: &str) -> (AppCtx, Commands) {
        let (cmd, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = AppCtx {
            cmd,
            proxy: None,
            ws_connected: true,
            sse_connected: true,
            current_request: None,
            current_project: Some(project.into()),
            refresh_projects: Arc::new(AtomicBool::new(false)),
            refresh_history: Arc::new(AtomicBool::new(false)),
            actions: Arc::new(Mutex::new(Vec::new())),
        };
        (ctx, rx)
    }

    fn incoming(url: &str) -> TabAction {
        TabAction::SendToRepeater {
            method: "GET".into(),
            url: url.into(),
            headers_raw: "Accept: */*".into(),
            body: String::new(),
        }
    }

    fn response(status: i64) -> SendRawResponse {
        SendRawResponse { status_code: Some(status), ..Default::default() }
    }

    fn redirect(status: i64, to: &str) -> SendRawResponse {
        SendRawResponse {
            is_redirect: true,
            redirect_url: Some(to.into()),
            ..response(status)
        }
    }

    fn saved(id: i64, name: &str) -> RepeaterTabData {
        RepeaterTabData {
            id,
            name: name.into(),
            method: "GET".into(),
            url: format!("http://h/{id}"),
            headers: json!({"Zeta": "1", "Alfa": "2"}),
            ..Default::default()
        }
    }

    fn start_send(tab: &mut RequestTab) -> Sender<Result<SendRawResponse, String>> {
        let (tx, rx) = channel();
        tab.sending = Some(Sending { raw: tab.raw.clone(), rx });
        tx
    }

    /// Regresión: la respuesta de A se guardaba en la pestaña que estuviera
    /// seleccionada al llegar.
    #[test]
    fn late_response_stays_in_its_own_tab() {
        let (ctx, _rx) = context("p");
        let mut rep = RepeaterTab::new();
        rep.tick(&ctx);
        rep.on_list(vec![saved(7, "A"), saved(8, "B")]);
        let (a, b) = (rep.tabs[0].uid, rep.tabs[1].uid);
        let tx = start_send(rep.tab(a).unwrap());
        rep.active = b;
        rep.on_action(&incoming("http://c/"));
        tx.send(Ok(response(201))).unwrap();
        rep.tick(&ctx);
        assert_eq!(rep.tab(a).unwrap().response_text, "HTTP 201");
        assert_eq!(rep.tab(a).unwrap().history[0].url, "http://h/7");
        for other in rep.tabs.iter().filter(|t| t.uid != a) {
            assert!(other.response.is_none() && other.history.is_empty());
        }
    }

    #[test]
    fn sending_to_repeater_opens_a_new_tab() {
        let mut rep = RepeaterTab::new();
        rep.on_action(&incoming("http://a:81/x"));
        rep.tabs[0].raw.push_str("editado");
        rep.on_action(&incoming("http://b/"));
        assert_eq!(rep.tabs.len(), 2);
        assert!(rep.tabs[0].raw.ends_with("editado"));
        assert_eq!(rep.active, rep.tabs[1].uid);
        assert_eq!(rep.tabs[0].title(), "GET a:81");
    }

    #[test]
    fn a_project_change_never_leaks_saved_ids() {
        let (ctx, _rx) = context("p");
        let mut rep = RepeaterTab::new();
        rep.tick(&ctx);
        rep.on_list(vec![saved(7, "A")]);
        rep.tabs[0].raw = "GET http://editado/".into();
        let (other, _rx2) = context("q");
        rep.tick(&other);
        assert!(rep.tabs.is_empty());
        rep.on_list(vec![saved(7, "otra")]);
        assert_eq!(rep.tabs[0].title(), "otra");
        rep.tick(&ctx);
        rep.on_list(vec![saved(7, "A")]);
        assert_eq!(rep.tabs.len(), 1);
        assert_eq!(rep.tabs[0].raw, "GET http://editado/");
    }

    /// Un import que reemplaza borra filas: la pestaña sigue, pero sin id, para
    /// que guardar cree una nueva en vez de actualizar una inexistente.
    #[test]
    fn an_import_that_replaces_unlinks_missing_tabs() {
        let (ctx, _rx) = context("p");
        let mut rep = RepeaterTab::new();
        rep.tick(&ctx);
        rep.on_list(vec![saved(7, "A")]);
        rep.open_all = true;
        rep.on_list(vec![saved(8, "B")]);
        let ids: Vec<_> = rep.tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, [None, Some(8)]);
    }

    #[test]
    fn save_creates_once_and_then_updates() {
        let (ctx, _rx) = context("p");
        let mut tab = RequestTab::new(1, "GET http://h/\nA: 1".into());
        tab.save(&ctx);
        tab.save(&ctx);
        assert!(tab.save_again, "el segundo guardado debe esperar al primero");
        let (tx, rx) = channel();
        tab.saving = Some(Saving { raw: tab.raw.clone(), rx });
        tab.save_again = false;
        tab.raw.push_str("\nB: 2");
        tx.send(Ok(json!({"status": "created", "id": 42}))).unwrap();
        tab.drain_save(&ctx);
        assert_eq!(tab.id, Some(42));
        assert!(tab.modified(), "lo editado durante el guardado sigue pendiente");
    }

    /// Un frame de 1000x600 con los eventos dados.
    fn frame(
        egui: &egui::Context,
        rep: &mut RepeaterTab,
        ctx: &AppCtx,
        ev: Vec<Event>,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 600.0),
            )),
            events: ev,
            ..Default::default()
        };
        egui.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| rep.ui(ui, ctx));
        })
        .drop_without_applying_deltas();
    }

    fn button(pos: egui::Pos2, pressed: bool) -> Event {
        let button = egui::PointerButton::Primary;
        Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }
    }

    #[test]
    fn tabs_are_selected_and_moved_with_the_mouse() {
        let (ctx, _rx) = context("p");
        let egui = egui::Context::default();
        let mut rep = RepeaterTab::new();
        for host in ["a", "b", "c"] {
            rep.on_action(&incoming(&format!("http://{host}/")));
        }
        let first = rep.tabs[0].uid;
        for _ in 0..3 {
            frame(&egui, &mut rep, &ctx, vec![]);
        }
        let center = |uid: u64| {
            let id = Id::new(("repeater_tab", uid));
            egui.read_response(id).expect("pestaña dibujada").rect.center()
        };
        let (from, to) = (center(first), center(rep.tabs[2].uid));
        frame(&egui, &mut rep, &ctx, vec![Event::PointerMoved(from)]);
        frame(&egui, &mut rep, &ctx, vec![button(from, true)]);
        frame(&egui, &mut rep, &ctx, vec![button(from, false)]);
        assert_eq!(rep.active, first, "un clic selecciona");

        frame(&egui, &mut rep, &ctx, vec![button(from, true)]);
        let to = to + egui::vec2(20.0, 0.0);
        for x in [from.lerp(to, 0.5), to, to] {
            frame(&egui, &mut rep, &ctx, vec![Event::PointerMoved(x)]);
        }
        frame(&egui, &mut rep, &ctx, vec![button(to, false)]);
        let order: Vec<_> = rep.tabs.iter().map(RequestTab::title).collect();
        assert_eq!(order, ["GET b", "GET c", "GET a"]);
    }

    #[test]
    fn failed_delete_keeps_the_tab() {
        let (ctx, _rx) = context("p");
        let mut rep = RepeaterTab::new();
        rep.tick(&ctx);
        rep.on_list(vec![saved(7, "A")]);
        let uid = rep.tabs[0].uid;
        rep.close(uid);
        assert!(matches!(rep.dialog, Dialog::Close { .. }), "debe preguntar");
        for (reply, left) in [(Err("x".to_string()), 1), (Ok(Value::Null), 0)] {
            let (tx, rx) = channel();
            rep.tabs[0].deleting = Some(rx);
            tx.send(reply).unwrap();
            rep.tick(&ctx);
            assert_eq!(rep.tabs.len(), left);
        }
    }

    #[test]
    fn history_is_uncapped_and_never_truncated() {
        let mut tab = RequestTab::new(1, "GET http://h/\n\n".into());
        for i in 0..60 {
            if i == 30 {
                tab.navigate(0);
            }
            let tx = start_send(&mut tab);
            tx.send(Ok(response(200 + i))).unwrap();
            assert!(tab.drain_send());
        }
        assert_eq!(tab.history.len(), 60);
        assert_eq!(tab.index, 59);
        tab.navigate(3);
        assert_eq!(tab.response_text, "HTTP 203");
    }

    #[test]
    fn saved_tab_round_trip_keeps_header_order() {
        let mut data = saved(3, "n");
        data.body = Some("x\r\n\r\ny".into());
        let tab = RequestTab::from_saved(1, &data);
        assert_eq!(tab.raw, "GET http://h/3\nZeta: 1\nAlfa: 2\n\nx\r\n\r\ny");
        let payload = tab.save_payload();
        assert_eq!(payload["headers"].to_string(), r#"{"Zeta":"1","Alfa":"2"}"#);
        assert_eq!(payload["body"], "x\r\n\r\ny");
        assert!(!tab.modified());
    }

    #[test]
    fn history_entry_reads_the_stored_shape() {
        let entry: HistoryEntry = serde_json::from_value(json!({
            "method": "POST", "url": "https://a.com", "headers": {"Host": "a.com"},
            "body": "x=1", "response": {"status_code": 200, "headers": {}, "body": "ok"}
        }))
        .unwrap();
        assert_eq!(entry.text(), "POST https://a.com\nHost: a.com\n\nx=1");
        assert_eq!(entry.response.and_then(|r| r.status_code), Some(200));
    }

    #[test]
    fn history_entry_keeps_text_that_fields_cannot_express() {
        let plain = "GET http://h/\nA: 1\n\n";
        assert!(HistoryEntry::new(plain.into(), response(200)).raw.is_none());
        let repeated = "GET http://h/\nA: 1\nA: 2\n\n";
        assert_eq!(HistoryEntry::new(repeated.into(), response(200)).text(), repeated);
    }

    #[test]
    fn repeated_headers_are_sent_as_pairs() {
        assert_eq!(headers_payload("B: 1\nA: x:y"), json!({"B": "1", "A": "x:y"}));
        assert_eq!(headers_payload("A: 1\nA: 2"), json!([["A", "1"], ["A", "2"]]));
    }

    #[test]
    fn content_length_is_the_only_thing_updated() {
        let update = |raw: &str| with_content_length(raw, false);
        // En modo crudo cuentan los \r que se añadirán.
        assert_eq!(
            with_content_length("P u\nContent-Length: 0\n\na\nb\r\nc", true),
            "P u\nContent-Length: 7\n\na\nb\r\nc"
        );
        assert_eq!(update("P u\nB: 1\n\nñ"), "P u\nB: 1\nContent-Length: 2\n\nñ");
        assert_eq!(update("P u\ncontent-length: 9\nB: 1\n\nab"),
            "P u\ncontent-length: 2\nB: 1\n\nab");
        assert_eq!(update("P u\r\nB: 1\r\n\r\nab"),
            "P u\r\nB: 1\r\nContent-Length: 2\r\n\r\nab");
        assert_eq!(update("P u\nContent-Length: 9"), "P u\nContent-Length: 0");
        assert_eq!(update("GET u\nA: 1\n\n"), "GET u\nA: 1\n\n");
        let chunked = "P u\nTransfer-Encoding: chunked\n\n0";
        assert_eq!(update(chunked), chunked);
    }

    const POST: &str = "POST http://a.com/dir/p\nHost: a.com\nCookie: c=1\n\
                        Authorization: x\nContent-Type: t\nContent-Length: 2\n\nab";

    #[test]
    fn follow_drops_body_headers_and_keeps_same_origin_credentials() {
        assert_eq!(
            redirect_request(POST, &redirect(302, "/n/../%2e%2e")).unwrap(),
            "GET http://a.com/n/../%2e%2e\nHost: a.com\nCookie: c=1\n\
             Authorization: x\n\n"
        );
    }

    #[test]
    fn follow_strips_credentials_across_origins() {
        assert_eq!(
            redirect_request(POST, &redirect(303, "https://b.com:8443/")).unwrap(),
            "GET https://b.com:8443/\nHost: b.com:8443\n\n"
        );
        // Subir a https en el mismo host no es salir del sitio.
        let next = redirect_request(POST, &redirect(301, "https://a.com/")).unwrap();
        assert!(next.contains("Cookie: c=1") && next.contains("Host: a.com"));
    }

    #[test]
    fn follow_307_repeats_method_and_body() {
        let next = redirect_request(POST, &redirect(307, "../login")).unwrap();
        assert!(next.starts_with("POST http://a.com/login\n"), "{next}");
        assert!(next.ends_with("Content-Length: 2\n\nab"), "{next}");
        assert!(redirect_request(POST, &response(304)).is_none());
    }

    #[test]
    fn locations_are_resolved_without_normalising() {
        let resolve = |to| resolve_url("https://u:p@a.com:1/d/p?q", to);
        assert_eq!(resolve("https://b/x/../y"), "https://b/x/../y");
        assert_eq!(resolve("//b/x"), "https://b/x");
        assert_eq!(resolve("/r?u=http://z"), "https://a.com:1/r?u=http://z");
        assert_eq!(resolve_url("no url", "x"), "x");
    }

    #[test]
    fn origins_use_default_ports() {
        assert_eq!(origin("HTTPS://A.com/x"), origin("https://a.com:443"));
        assert_ne!(origin("http://a.com"), origin("https://a.com"));
        assert_eq!(origin("http://[::1]/").2, "80");
    }

    #[test]
    fn host_is_added_with_port_only_when_missing() {
        assert_eq!(with_host("A: 1", "http://h:81/x"), "Host: h:81\nA: 1");
        assert_eq!(with_host("host: z", "http://h"), "host: z");
        assert_eq!(with_host("", "http://h"), "Host: h");
    }

    #[test]
    fn dragging_moves_only_past_a_center() {
        let centers = [10.0, 50.0, 90.0];
        assert_eq!(drag_target(0, &centers, 49.0), 0);
        assert_eq!(drag_target(0, &centers, 51.0), 1);
        assert_eq!(drag_target(0, &centers, 500.0), 2);
        assert_eq!(drag_target(2, &centers, 5.0), 0);
        assert_eq!(drag_target(1, &centers, 30.0), 1);
    }

    #[test]
    fn reformat_touches_only_the_body() {
        let mut tab = RequestTab::new(1, "P u\nX:raro\n\n{\"b\": 1, \"a\": 2}".into());
        tab.reformat(false);
        assert_eq!(tab.raw, "P u\nX:raro\n\n{\"b\":1,\"a\":2}");
        tab.raw = "P u\n\nno json".into();
        tab.reformat(true);
        assert_eq!(tab.raw, "P u\n\nno json");
        assert_eq!(tab.status, "body no es JSON válido");
    }
}
