//! Acciones de los addons en el menú del historial, y ventana con su resultado.

use std::sync::Mutex;
use std::sync::mpsc::channel;

use serde_json::{Value, json};

use crate::api::path_segment;
use crate::ctx::{AppCtx, TabAction};
use crate::rawhttp;
use crate::widgets::{CodeEditor, Highlight};

use super::super::collections::{Rx, take_done};

#[derive(Debug, Clone, PartialEq)]
pub struct AddonAction {
    pub addon: String,
    /// Título del addon.
    pub title: String,
    pub id: String,
    pub label: String,
}

/// Las de los addons activos en el proyecto: el historial las lee al abrir su menú.
static ACTIONS: Mutex<Vec<AddonAction>> = Mutex::new(Vec::new());

pub fn available() -> Vec<AddonAction> {
    ACTIONS.lock().map(|a| a.clone()).unwrap_or_default()
}

pub(super) fn publish(actions: Vec<AddonAction>) {
    if let Ok(mut current) = ACTIONS.lock() {
        *current = actions;
    }
}

struct Output {
    title: String,
    text: String,
    error: bool,
}

/// Ejecuciones pedidas desde el historial.
#[derive(Default)]
pub struct Runs {
    queued: Vec<(AddonAction, i64)>,
    running: Vec<(AddonAction, Rx<Value>)>,
    output: Option<Output>,
}

impl Runs {
    pub fn queue(&mut self, action: AddonAction, request: i64) {
        self.queued.push((action, request));
    }

    pub fn tick(&mut self, ctx: &AppCtx) {
        for (action, request) in std::mem::take(&mut self.queued) {
            let (tx, rx) = channel();
            let path = format!("/api/addons/{}/action", path_segment(&action.addon));
            let body = json!({ "action": action.id, "request_id": request });
            crate::bridge::fetch(&ctx.cmd, tx, move |api| {
                Box::pin(async move { api.post(&path, &body).await })
            });
            self.running.push((action, rx));
        }
        for (action, result) in take_done(&mut self.running) {
            self.finish(ctx, &action, result);
        }
    }

    fn finish(
        &mut self,
        ctx: &AppCtx,
        action: &AddonAction,
        result: Result<Value, String>,
    ) {
        let show = |title: &str, text: String, error: bool| {
            let title = if title.is_empty() { &action.label } else { title };
            let title = format!("{}: {title}", action.title);
            Some(Output { title, text, error })
        };
        let value = match result {
            Ok(value) => value,
            Err(e) => return self.output = show("", e, true),
        };
        if let Some(error) = value["error"].as_str() {
            return self.output = show("", error.into(), true);
        }
        let result = &value["result"];
        let request = &result["request"];
        if request.is_object() {
            let text = |key: &str| request[key].as_str().unwrap_or_default().to_string();
            ctx.send_action(TabAction::SendToRepeater {
                method: text("method"),
                url: text("url"),
                headers_raw: rawhttp::headers_to_lines(&request["headers"]),
                body: text("body"),
            });
            return;
        }
        let text = result["text"].as_str().unwrap_or_default();
        let title = result["title"].as_str().unwrap_or_default();
        if text.is_empty() {
            ctx.notify(format!("{}: terminado", action.title));
        } else {
            self.output = show(title, text.into(), false);
        }
    }

    /// Ventana del resultado: se ve desde cualquier página.
    pub fn overlay(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let Some(output) = &mut self.output else { return };
        let mut open = true;
        egui::Window::new(output.title.as_str())
            .id(egui::Id::new("addon_output"))
            .open(&mut open)
            .default_size([680.0, 460.0])
            .default_pos(egui_ctx.content_rect().center() - egui::vec2(680.0, 460.0) / 2.0)
            .show(egui_ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Copiar").clicked() {
                        ctx.send_action(TabAction::CopyText {
                            text: output.text.clone(),
                            notice: "Copiado al portapapeles".into(),
                        });
                    }
                    if !output.error && ui.button("Guardar…").clicked() {
                        save(ctx, &output.text);
                    }
                    if output.error {
                        let red = crate::theme::current().red;
                        ui.colored_label(red, "El addon falló");
                    }
                });
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    CodeEditor::new(&mut output.text)
                        .readonly(true)
                        .highlight(Highlight::None)
                        .show(ui);
                });
            });
        if !open {
            self.output = None;
        }
    }
}

fn save(ctx: &AppCtx, text: &str) {
    let Some(path) = rfd::FileDialog::new().set_title("Guardar resultado").save_file()
    else {
        return;
    };
    ctx.notify(match std::fs::write(&path, text) {
        Ok(()) => format!("Guardado en {}", path.display()),
        Err(e) => format!("No se pudo guardar: {e}"),
    });
}

#[cfg(test)]
mod tests {
    use super::super::super::webhook_site::testing::app;
    use super::*;

    #[test]
    fn results_go_to_a_window_or_to_the_repeater() {
        let ctx = app(Some("p"));
        let action = AddonAction {
            addon: "a".into(),
            title: "A".into(),
            id: "x".into(),
            label: "Hacer".into(),
        };
        let mut runs = Runs::default();
        let mut finish = |v| {
            runs.output = None;
            runs.finish(&ctx, &action, v);
            runs.output.as_ref().map(|o| (o.title.clone(), o.text.clone(), o.error))
        };
        let text = finish(Ok(json!({"error": null, "result": {"text": "t"}})));
        assert_eq!(text, Some(("A: Hacer".into(), "t".into(), false)));
        let failed = finish(Ok(json!({"error": "ValueError"})));
        assert_eq!(failed, Some(("A: Hacer".into(), "ValueError".into(), true)));
        let sent = finish(Ok(json!({"error": null, "result": {"request": {
            "method": "GET", "url": "http://h/", "headers": {"A": ["1", "2"]}, "body": "",
        }}})));
        assert_eq!(sent, None);
        let queue = ctx.actions.lock().unwrap();
        let Some(TabAction::SendToRepeater { headers_raw, .. }) = queue.last() else {
            panic!("no llegó al Repeater");
        };
        assert_eq!(headers_raw, "A: 1\nA: 2");
    }
}
