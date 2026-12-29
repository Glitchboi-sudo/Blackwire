//! Depuración de un addon: lo que hace en el proxy y prueba sobre un request.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::path_segment;
use crate::ctx::AppCtx;
use crate::widgets::diff_view;
use crate::widgets::diff_view::{Diff, diff_lines};

use super::super::collections::{Rx, take};

const REFRESH: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Line {
    ts: f64,
    level: String,
    text: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Activity {
    calls: u64,
    errors: u64,
    total_ms: f64,
    max_ms: f64,
    lines: Vec<Line>,
}

struct Tested {
    request_id: i64,
    diff: Option<Diff>,
    timings: String,
    logs: Vec<Line>,
    error: Option<String>,
}

impl Tested {
    fn parse(v: &Value) -> Self {
        let side = |key: &str| {
            let part = |name: &str| v[key][name].as_str().unwrap_or_default().to_string();
            format!("{}\n\n{}", part("request"), part("response"))
        };
        let timings: Vec<String> = v["timings"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(hook, ms)| format!("{hook} {ms} ms"))
            .collect();
        Self {
            request_id: v["request_id"].as_i64().unwrap_or_default(),
            diff: v["after"]
                .is_object()
                .then(|| diff_lines(&side("before"), &side("after"))),
            timings: timings.join(" · "),
            logs: serde_json::from_value(v["logs"].clone()).unwrap_or_default(),
            error: v["error"].as_str().map(Into::into),
        }
    }
}

pub struct Debug {
    addon: String,
    activity: Activity,
    activity_rx: Option<Rx<Activity>>,
    asked: Option<Instant>,
    request: String,
    tested: Option<Tested>,
    test_rx: Option<Rx<Value>>,
    error: Option<String>,
}

impl Debug {
    pub fn new(addon: &str) -> Self {
        Self {
            addon: addon.into(),
            activity: Activity::default(),
            activity_rx: None,
            asked: None,
            request: String::new(),
            tested: None,
            test_rx: None,
            error: None,
        }
    }

    fn path(&self, what: &str) -> String {
        format!("/api/addons/{}/{what}", path_segment(&self.addon))
    }

    fn poll(&mut self, ctx: &AppCtx) {
        match take(&mut self.activity_rx) {
            Some(Ok(activity)) => self.activity = activity,
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        match take(&mut self.test_rx) {
            Some(Ok(v)) => {
                self.error = None;
                self.tested = Some(Tested::parse(&v));
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        let due = self.asked.is_none_or(|at| at.elapsed() >= REFRESH);
        if due && self.activity_rx.is_none() {
            self.asked = Some(Instant::now());
            let (tx, rx) = channel();
            self.activity_rx = Some(rx);
            let path = self.path("debug");
            crate::bridge::fetch(&ctx.cmd, tx, move |api| {
                Box::pin(async move { api.get(&path).await })
            });
        }
    }

    fn test(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.test_rx = Some(rx);
        let path = self.path("test");
        let body = json!({ "request_id": self.request.trim().parse::<i64>().ok() });
        crate::bridge::fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.post(&path, &body).await })
        });
    }

    fn clear(&mut self, ctx: &AppCtx) {
        self.activity = Activity::default();
        // Una respuesta en camino traería lo que se acaba de borrar.
        self.activity_rx = None;
        self.asked = Some(Instant::now());
        let path = self.path("debug");
        crate::bridge::fetch::<Value, _>(&ctx.cmd, channel().0, move |api| {
            Box::pin(async move { api.delete(&path).await })
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.poll(ctx);
        ui.ctx().request_repaint_after(REFRESH);
        let theme = crate::theme::current();
        ui.horizontal_wrapped(|ui| {
            ui.strong("En el proxy");
            let a = &self.activity;
            ui.label(format!("{} ejecuciones", a.calls));
            let color = if a.errors > 0 { theme.red } else { theme.txt3 };
            ui.colored_label(color, format!("{} errores", a.errors));
            if a.calls > 0 {
                let mean = a.total_ms / a.calls as f64;
                ui.weak(format!("{mean:.1} ms de media, {:.1} máx.", a.max_ms));
            }
            if ui.small_button("Limpiar").clicked() {
                self.clear(ctx);
            }
        });
        if self.activity.lines.is_empty() {
            ui.weak(
                "Aquí se ve lo que el addon escribe con print() o logging, y sus errores.",
            );
        } else {
            lines_ui(ui, "activity", &self.activity.lines, 170.0);
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Probar con el request");
            let hint = "último";
            let edit = egui::TextEdit::singleline(&mut self.request).hint_text(hint);
            ui.add(edit.desired_width(70.0)).on_hover_text("El # del historial");
            let idle = self.test_rx.is_none();
            let button = ui.add_enabled(idle, egui::Button::new("Probar"));
            if button.on_hover_text("No envía nada: solo muestra qué cambiaría").clicked()
            {
                self.test(ctx);
            }
            if !idle {
                ui.spinner();
            }
        });
        if let Some(e) = &self.error {
            ui.colored_label(theme.red, e);
        }
        if let Some(tested) = &self.tested {
            tested_ui(ui, tested);
        }
    }
}

fn tested_ui(ui: &mut egui::Ui, tested: &Tested) {
    let theme = crate::theme::current();
    if let Some(error) = &tested.error {
        ui.colored_label(theme.red, egui::RichText::new(error).monospace());
    }
    lines_ui(ui, "tested", &tested.logs, 100.0);
    let Some(diff) = &tested.diff else { return };
    ui.weak(format!("Request {}   {}", tested.request_id, tested.timings));
    if diff.added + diff.removed == 0 {
        ui.label("No cambia nada en este request.");
        return;
    }
    ui.label(format!(
        "Antes | Después: {} líneas cambian",
        diff.added.max(diff.removed)
    ));
    let size = egui::vec2(ui.available_width(), 260.0);
    ui.allocate_ui(size, |ui| {
        ui.set_min_size(size);
        diff_view(ui, diff);
    });
}

fn lines_ui(ui: &mut egui::Ui, id: &str, lines: &[Line], height: f32) {
    let theme = crate::theme::current();
    let area = egui::ScrollArea::vertical().id_salt(id).max_height(height);
    area.auto_shrink([false, true]).stick_to_bottom(true).show(ui, |ui| {
        for line in lines {
            let color = match line.level.as_str() {
                "ERROR" | "CRITICAL" => theme.red,
                "WARNING" => theme.orange,
                _ => theme.txt,
            };
            let time = clock(line.ts);
            let text = egui::RichText::new(format!("{time}{}", line.text)).monospace();
            ui.label(text.color(color).small());
        }
    });
}

/// "14:03:07  " en hora local; vacío si no hay hora.
fn clock(ts: f64) -> String {
    if ts <= 0.0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp(ts as i64, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M:%S  ").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_shows_changes_and_failures() {
        let part = |b: &str| json!({"request": format!("GET /\n\n{b}"), "response": "HTTP 200"});
        let t = Tested::parse(&json!({
            "request_id": 4, "before": part("a"), "after": part("b"),
            "timings": {"on_request": 0.5}, "error": null,
            "logs": [{"level": "INFO", "text": "hola"}],
        }));
        let diff = t.diff.as_ref().unwrap();
        assert_eq!((diff.added, diff.removed, t.request_id), (1, 1, 4));
        assert_eq!((t.timings.as_str(), t.logs[0].text.as_str()), ("on_request 0.5 ms", "hola"));
        let failed = Tested::parse(&json!({"error": "boom", "logs": [], "timings": {}}));
        assert!(failed.diff.is_none() && failed.error.is_some());
    }
}
