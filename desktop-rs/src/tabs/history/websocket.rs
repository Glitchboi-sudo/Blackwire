//! Visor WebSocket (equivale a `websocket_viewer.py`): conexiones, frames en
//! vivo, contenido y reenvío de mensajes.

use std::sync::mpsc::{Receiver, channel};

use serde_json::{Value, json};

use super::{fmt_time, take};
use crate::bridge::fetch;
use crate::ctx::AppCtx;
use crate::models::{WsConnection, WsFrame};
use crate::widgets::{Axis, BodyView, Kind, split};

/// Unas cinco líneas; a partir de ahí el mensaje a reenviar se desplaza.
const RESEND_MAX_HEIGHT: f32 = 80.0;

type Rx<T> = Option<Receiver<Result<T, String>>>;

pub struct WsViewer {
    conns: Vec<WsConnection>,
    conns_rx: Rx<Vec<WsConnection>>,
    selected: Option<String>,
    frames: Vec<WsFrame>,
    frames_rx: Rx<Vec<WsFrame>>,
    error: Option<String>,
    frame_id: Option<i64>,
    /// Frames más recientes primero.
    newest_first: bool,
    content: BodyView,
    message: String,
    resend_rx: Rx<Value>,
    resend_status: String,
    /// Llegó tráfico (o nunca se cargó): recargar conexiones / frames.
    stale_conns: bool,
    stale_frames: bool,
    list_frac: f32,
    table_frac: f32,
}

impl WsViewer {
    pub fn new() -> Self {
        Self {
            conns: Vec::new(),
            conns_rx: None,
            selected: None,
            frames: Vec::new(),
            frames_rx: None,
            error: None,
            frame_id: None,
            newest_first: false,
            content: BodyView::new(),
            message: String::new(),
            resend_rx: None,
            resend_status: String::new(),
            stale_conns: true,
            stale_frames: false,
            list_frac: 0.34,
            table_frac: 0.5,
        }
    }

    /// Llegó un frame nuevo por `/ws`.
    pub fn on_live_frame(&mut self, url: &str) {
        self.stale_conns = true;
        self.stale_frames |= self.selected.as_deref() == Some(url);
    }

    fn select(&mut self, url: &str) {
        self.selected = Some(url.to_string());
        self.frames.clear();
        self.frames_rx = None;
        self.frame_id = None;
        self.resend_status.clear();
        self.stale_frames = true;
    }

    /// Recarga lo pendiente, con una sola petición de cada tipo en vuelo.
    fn load(&mut self, ctx: &AppCtx) {
        if self.stale_conns && self.conns_rx.is_none() {
            self.stale_conns = false;
            let (tx, rx) = channel();
            self.conns_rx = Some(rx);
            fetch(&ctx.cmd, tx, |api| {
                Box::pin(async move { api.get("/api/websocket/connections").await })
            });
        }
        let Some(url) = &self.selected else { return };
        if self.stale_frames && self.frames_rx.is_none() {
            self.stale_frames = false;
            let query: String =
                url::form_urlencoded::byte_serialize(url.as_bytes()).collect();
            let (tx, rx) = channel();
            self.frames_rx = Some(rx);
            fetch(&ctx.cmd, tx, move |api| {
                Box::pin(async move {
                    api.get(&format!("/api/websocket/frames?url={query}")).await
                })
            });
        }
    }

    fn drain(&mut self) {
        match take(&mut self.conns_rx) {
            Some(Ok(conns)) => {
                self.conns = conns;
                self.error = None;
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        match take(&mut self.frames_rx) {
            Some(Ok(frames)) => self.frames = frames,
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        if let Some(res) = take(&mut self.resend_rx) {
            self.resend_status = resend_text(res);
        }
    }

    fn resend(&mut self, ctx: &AppCtx) {
        let Some(url) = &self.selected else { return };
        let body = json!({ "url": url, "message": self.message });
        let (tx, rx) = channel();
        self.resend_rx = Some(rx);
        self.resend_status = "Enviando…".into();
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.post("/api/websocket/resend", &body).await })
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.drain();
        self.load(ctx);
        ui.horizontal(|ui| {
            if ui.button("Recargar conexiones").clicked() {
                self.stale_conns = true;
                self.stale_frames = true;
            }
            if let Some(e) = &self.error {
                ui.colored_label(crate::theme::current().red, e);
            }
        });
        self.resend_bar(ui, ctx);
        ui.separator();
        let (mut list, mut table) = (self.list_frac, self.table_frac);
        split(ui, "ws", Axis::Horizontal, &mut list, 0.34, 160.0, |left, right| {
            self.connections_ui(left);
            split(right, "frames", Axis::Vertical, &mut table, 0.5, 80.0, |top, bot| {
                self.frames_ui(top);
                let frame = self.frames.iter().find(|f| Some(f.id) == self.frame_id);
                match frame {
                    Some(f) => {
                        self.content.show_with(bot, &f.content, Kind::Body, |_, _| {});
                    }
                    None => {
                        bot.weak("Selecciona un frame para ver su contenido");
                    }
                }
            });
        });
        (self.list_frac, self.table_frac) = (list, table);
    }

    fn resend_bar(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_top(|ui| {
            ui.label("Reenviar:");
            let width = (ui.available_width() * 0.6).max(160.0);
            // Un frame puede traer kilobytes: con altura libre taparía la lista.
            let edit = egui::ScrollArea::vertical()
                .id_salt("ws_resend")
                .max_width(width)
                .max_height(RESEND_MAX_HEIGHT)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.message)
                            .desired_rows(1)
                            .desired_width(width)
                            .hint_text("mensaje a enviar a la conexión… (Ctrl+Enter)")
                            .font(egui::TextStyle::Monospace),
                    )
                })
                .inner;
            let send_key = edit.has_focus()
                && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
            let ready = self.selected.is_some()
                && !self.message.is_empty()
                && self.resend_rx.is_none();
            let clicked = ui.add_enabled(ready, egui::Button::new("Enviar")).clicked();
            if clicked || (send_key && ready) {
                self.resend(ctx);
            }
            let status = egui::Label::new(&self.resend_status).truncate();
            ui.add(status).on_hover_text(&self.resend_status);
        });
    }

    fn connections_ui(&mut self, ui: &mut egui::Ui) {
        ui.weak(format!("Conexiones ({})", self.conns.len()));
        let mut clicked = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if self.conns.is_empty() {
                ui.weak("Sin conexiones WebSocket");
                ui.small("Con el proxy activo, abre un sitio que use WebSockets.");
            }
            for c in &self.conns {
                let on = self.selected.as_deref() == Some(c.url.as_str());
                let text = format!("{}  ({})", c.url, c.frame_count);
                let resp = ui.add(egui::Button::selectable(on, text).truncate());
                if resp.on_hover_text(&c.url).clicked() {
                    clicked = Some(c.url.clone());
                }
            }
        });
        if let Some(url) = clicked {
            self.select(&url);
        }
    }

    fn frames_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.weak(format!("Frames ({})", self.frames.len()));
            ui.checkbox(&mut self.newest_first, "Recientes primero");
        });
        let theme = crate::theme::current();
        let n = self.frames.len();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|i| self.frames[*i].id);
        if self.newest_first {
            order.reverse();
        }
        ui.style_mut().interaction.selectable_labels = false;
        let mut clicked = None;
        use egui_extras::Column as Col;
        egui_extras::TableBuilder::new(ui)
            .id_salt("ws_frames")
            .striped(true)
            .sense(egui::Sense::click())
            .column(Col::initial(60.0).resizable(true))
            .column(Col::initial(60.0))
            .column(Col::initial(75.0))
            .column(Col::remainder().clip(true))
            .auto_shrink([false, false])
            .min_scrolled_height(0.0)
            .header(18.0, |mut header| {
                for label in ["#", "Dirección", "Hora", "Contenido"] {
                    header.col(|ui| {
                        ui.strong(label);
                    });
                }
            })
            .body(|body| {
                body.rows(18.0, n, |mut row| {
                    let f = &self.frames[order[row.index()]];
                    row.set_selected(self.frame_id == Some(f.id));
                    row.col(|ui| {
                        ui.weak(f.id.to_string());
                    });
                    row.col(|ui| {
                        if f.direction == "up" {
                            ui.colored_label(theme.green, "↑ UP");
                        } else {
                            ui.colored_label(theme.accent, "↓ DOWN");
                        }
                    });
                    row.col(|ui| {
                        ui.weak(fmt_time(&f.timestamp));
                    });
                    row.col(|ui| {
                        let preview: String = f.content.chars().take(200).collect();
                        ui.add(egui::Label::new(preview).truncate());
                    });
                    if row.response().clicked() {
                        clicked = Some(f.id);
                    }
                });
            });
        if let Some(id) = clicked {
            self.frame_id = Some(id);
            let frame = self.frames.iter().find(|f| f.id == id);
            self.message = frame.map(|f| f.content.clone()).unwrap_or_default();
        }
    }
}

fn resend_text(res: Result<Value, String>) -> String {
    let v = match res {
        Ok(v) => v,
        Err(e) => return format!("Error: {e}"),
    };
    let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty());
    if let Some(e) = text("error") {
        return format!("Error: {e}");
    }
    if let Some(r) = text("response") {
        return format!("Respuesta: {r}");
    }
    text("note").or(text("status")).unwrap_or("ok").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_frames_only_reload_the_open_connection() {
        let mut v = WsViewer::new();
        v.select("wss://a");
        v.stale_conns = false;
        v.stale_frames = false;
        v.on_live_frame("wss://b");
        assert!(v.stale_conns && !v.stale_frames);
        v.on_live_frame("wss://a");
        assert!(v.stale_frames);
    }

    #[test]
    fn a_huge_frame_does_not_push_the_lists_off_screen() {
        let mut v = WsViewer::new();
        v.message = "{\"clave\":\"valor\"},".repeat(2000);
        let (cmd, _rx) = tokio::sync::mpsc::unbounded_channel();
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
        let egui = egui::Context::default();
        let mut height = 0.0;
        for _ in 0..3 {
            egui.run_ui(egui::RawInput::default(), |ui| {
                height = ui.scope(|ui| v.resend_bar(ui, &ctx)).response.rect.height();
            })
            .drop_without_applying_deltas();
        }
        assert!(height <= RESEND_MAX_HEIGHT + 10.0, "altura {height}");
    }

    #[test]
    fn resend_result_text() {
        assert_eq!(resend_text(Err("x".into())), "Error: x");
        assert_eq!(resend_text(Ok(json!({"error": "no"}))), "Error: no");
        let ok = json!({"status": "sent", "response": "pong"});
        assert_eq!(resend_text(Ok(ok)), "Respuesta: pong");
        assert_eq!(resend_text(Ok(json!({"status": "sent"}))), "sent");
    }
}
