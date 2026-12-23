//! Tab Macros: secuencias de requests que ejecuta el backend.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use egui::RichText;
use serde_json::{Value, json};

use crate::api::ApiClient;
use crate::bridge::fetch;
use crate::ctx::{AppCtx, TabAction};
use crate::rawhttp;
use crate::widgets::{Axis, CodeEditor, split};

use super::collections::{
    Call, ListTable, Notice, Rx, confirm, method_edit, prompt, show_notice, take,
};
use super::projects::data_revision;
use super::{Tab, TabId};

const LIST_WIDTH: f32 = 0.26;
const STEPS_HEIGHT: f32 = 0.55;
/// Cuánto se espera al request pedido con "Añadir request actual".
const ADD_WAIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default, PartialEq)]
struct Step {
    method: String,
    url: String,
    /// Objeto JSON como texto, que es lo que espera el backend.
    headers: String,
    body: String,
}

impl Step {
    fn from_value(v: &Value) -> Self {
        let get = |key: &str| v[key].as_str().unwrap_or_default().to_string();
        Self {
            method: v["method"].as_str().unwrap_or("GET").to_string(),
            url: get("url"),
            headers: match &v["headers"] {
                Value::Object(map) => Value::Object(map.clone()).to_string(),
                _ => get("headers"),
            },
            body: get("body"),
        }
    }

    /// Unos headers vacíos hacen fallar el paso en el backend: van como `{}`.
    fn to_value(&self) -> Value {
        let headers = if self.headers.trim().is_empty() { "{}" } else { &self.headers };
        json!({
            "method": self.method.trim(),
            "url": self.url,
            "headers": headers,
            "body": self.body,
        })
    }

    fn validate(&self) -> Result<(), String> {
        if self.url.trim().is_empty() {
            return Err("La URL es obligatoria".into());
        }
        if self.headers.trim().is_empty() {
            return Ok(());
        }
        match serde_json::from_str::<Value>(&self.headers) {
            Ok(Value::Object(_)) => Ok(()),
            Ok(_) => Err("Los headers deben ser un objeto JSON".into()),
            Err(e) => Err(format!("Headers: JSON no válido ({e})")),
        }
    }
}

struct Macro {
    id: i64,
    name: String,
    steps: Vec<Step>,
}

impl Macro {
    fn from_value(v: &Value) -> Option<Self> {
        let steps = v["requests"].as_array();
        Some(Self {
            id: v["id"].as_i64()?,
            name: v["name"].as_str().unwrap_or_default().to_string(),
            steps: steps
                .map_or_else(Vec::new, |s| s.iter().map(Step::from_value).collect()),
        })
    }
}

/// Paso en edición; `at` es `None` si todavía no existe.
struct StepEdit {
    macro_id: i64,
    at: Option<usize>,
    step: Step,
    error: Option<String>,
}

enum Dialog {
    None,
    New(String),
    Rename(i64, String),
    Delete(i64, String),
}

enum Action {
    Add,
    AddCurrent,
    Edit,
    Move { down: bool },
    Remove,
    Run,
}

pub struct MacrosTab {
    loaded: Option<(Option<String>, u64)>,
    layout: (f32, f32),
    macros: Vec<Macro>,
    selected: Option<i64>,
    steps: ListTable,
    edit: Option<StepEdit>,
    dialog: Dialog,
    list_rx: Option<Rx<Vec<Value>>>,
    op_rx: Option<Rx<Value>>,
    run_rx: Option<Rx<Value>>,
    /// Resultado de la última ejecución y la macro a la que pertenece.
    output: Option<(i64, String)>,
    /// Macro que espera el request pedido a History.
    adding_to: Option<(i64, Instant)>,
    /// Request recibido, aún sin guardar (`on_action` no tiene contexto).
    incoming: Option<Step>,
    notice: Notice,
}

impl MacrosTab {
    pub fn new() -> Self {
        Self {
            loaded: None,
            layout: (LIST_WIDTH, STEPS_HEIGHT),
            macros: Vec::new(),
            selected: None,
            steps: ListTable::default(),
            edit: None,
            dialog: Dialog::None,
            list_rx: None,
            op_rx: None,
            run_rx: None,
            output: None,
            adding_to: None,
            incoming: None,
            notice: None,
        }
    }

    fn reload(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.list_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/session/macros").await })
        });
    }

    fn change<F>(&mut self, ctx: &AppCtx, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.op_rx = Some(rx);
        fetch(&ctx.cmd, tx, req);
    }

    /// Cada guardado reescribe la lista entera de pasos: hasta que termine y
    /// se recargue, otro cambio partiría de datos viejos.
    fn busy(&self) -> bool {
        self.op_rx.is_some() || self.list_rx.is_some()
    }

    fn find(&mut self, id: i64) -> Option<&mut Macro> {
        self.macros.iter_mut().find(|m| m.id == id)
    }

    fn current(&self) -> Option<&Macro> {
        self.macros.iter().find(|m| Some(m.id) == self.selected)
    }

    /// Guarda los pasos de una macro tal como están en memoria.
    fn save_steps(&mut self, ctx: &AppCtx, id: i64) {
        let Some(m) = self.find(id) else { return };
        let steps: Vec<Value> = m.steps.iter().map(Step::to_value).collect();
        let body = json!({ "requests": steps });
        self.change(ctx, move |api| {
            Box::pin(async move {
                api.put(&format!("/api/session/macros/{id}"), &body).await
            })
        });
    }

    fn select(&mut self, id: Option<i64>) {
        self.selected = id;
        self.steps.selected = None;
        self.edit = None;
    }

    fn drain(&mut self, ctx: &AppCtx) {
        if let Some(res) = take(&mut self.op_rx) {
            self.notice = res.err().map(|e| (e, true));
            self.reload(ctx);
        }
        match take(&mut self.list_rx) {
            Some(Ok(list)) => {
                self.macros = list.iter().filter_map(Macro::from_value).collect();
                if self.current().is_none() {
                    self.select(None);
                }
                let steps = self.current().map_or(0, |m| m.steps.len());
                self.steps.selected = self.steps.selected.filter(|i| *i < steps);
            }
            Some(Err(e)) => self.notice = Some((e, true)),
            None => {}
        }
        if let (Some(res), Some((_, output))) =
            (take(&mut self.run_rx), &mut self.output)
        {
            *output = match res {
                Ok(v) => run_summary(&v),
                Err(e) => format!("Error: {e}"),
            };
        }
        if self.incoming.is_some() && !self.busy() {
            self.add_incoming(ctx);
        }
    }

    fn add_incoming(&mut self, ctx: &AppCtx) {
        let asked = self.adding_to.take().filter(|(_, at)| at.elapsed() < ADD_WAIT);
        let target = asked.map(|(id, _)| id).or(self.selected);
        let Some(step) = self.incoming.take() else { return };
        match target.and_then(|id| self.find(id)) {
            Some(m) => {
                m.steps.push(step);
                let id = m.id;
                self.save_steps(ctx, id);
            }
            None => {
                let msg = "Selecciona una macro y un request (en Proxy) primero.";
                self.notice = Some((msg.into(), true));
            }
        }
    }

    /// Sustituye el paso editado, o lo añade si es nuevo.
    fn store_edit(&mut self) -> Option<i64> {
        let StepEdit { macro_id, at, step, .. } = self.edit.take()?;
        let m = self.find(macro_id)?;
        match at.and_then(|i| m.steps.get_mut(i)) {
            Some(slot) => *slot = step,
            None => m.steps.push(step),
        }
        Some(macro_id)
    }

    /// Mueve el paso seleccionado; devuelve si hubo cambio.
    fn move_step(&mut self, down: bool) -> bool {
        let (Some(id), Some(from)) = (self.selected, self.steps.selected) else {
            return false;
        };
        let to = if down { from + 1 } else { from.wrapping_sub(1) };
        let Some(m) = self.find(id) else { return false };
        if from >= m.steps.len() || to >= m.steps.len() {
            return false;
        }
        m.steps.swap(from, to);
        self.steps.selected = Some(to);
        true
    }

    fn run_action(&mut self, ctx: &AppCtx, action: Action) {
        let Some(id) = self.selected else { return };
        let at = self.steps.selected;
        match action {
            Action::Add => {
                let step = Step { method: "GET".into(), ..Default::default() };
                self.edit =
                    Some(StepEdit { macro_id: id, at: None, step, error: None });
            }
            Action::AddCurrent => {
                self.adding_to = Some((id, Instant::now()));
                ctx.send_action(TabAction::UseCurrentRequest(TabId::Macros));
            }
            Action::Edit => {
                let step = self.current().and_then(|m| m.steps.get(at?)).cloned();
                self.edit =
                    step.map(|step| StepEdit { macro_id: id, at, step, error: None });
            }
            Action::Move { down } => {
                if self.move_step(down) {
                    self.save_steps(ctx, id);
                }
            }
            Action::Remove => {
                let Some(m) = self.find(id) else { return };
                if let Some(i) = at.filter(|i| *i < m.steps.len()) {
                    m.steps.remove(i);
                    self.steps.selected = None;
                    self.save_steps(ctx, id);
                }
            }
            Action::Run => {
                let (tx, rx) = channel();
                self.run_rx = Some(rx);
                self.output = Some((id, "Ejecutando macro…".into()));
                fetch(&ctx.cmd, tx, move |api| {
                    Box::pin(async move {
                        api.post_empty(&format!("/api/session/macros/{id}/execute"))
                            .await
                    })
                });
            }
        }
    }

    // --- UI ---

    fn ui_list(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.strong("Macros");
        let idle = !self.busy();
        let current = self.current().map(|m| (m.id, m.name.clone()));
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(idle, egui::Button::new("Nueva")).clicked() {
                self.dialog = Dialog::New(String::new());
            }
            let can = idle && current.is_some();
            let rename = ui.add_enabled(can, egui::Button::new("Renombrar"));
            let delete = ui.add_enabled(can, egui::Button::new("Eliminar"));
            if let Some((id, name)) = current {
                if rename.clicked() {
                    self.dialog = Dialog::Rename(id, name);
                } else if delete.clicked() {
                    self.dialog = Dialog::Delete(id, name);
                }
            }
            if ui.button("↻").on_hover_text("Recargar").clicked() {
                self.reload(ctx);
            }
        });
        ui.separator();
        let mut picked = None;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            for m in &self.macros {
                let selected = self.selected == Some(m.id);
                let label = format!("{} ({})", m.name, m.steps.len());
                if ui.selectable_label(selected, label).clicked() && !selected {
                    picked = Some(m.id);
                }
            }
            if self.macros.is_empty() {
                ui.weak("Sin macros todavía. Crea una con \"Nueva\".");
            }
        });
        if picked.is_some() {
            self.select(picked);
        }
    }

    fn ui_steps(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let Some(m) = self.current() else { return };
        let rows: Vec<_> = m.steps.iter().enumerate().map(step_row).collect();
        let (idle, at) = (!self.busy() && self.edit.is_none(), self.steps.selected);
        let can = idle && at.is_some_and(|i| i < rows.len());
        let mut action = None;
        ui.strong(format!("Requests de la macro ({})", rows.len()));
        ui.horizontal_wrapped(|ui| {
            let mut button = |ui: &mut egui::Ui, on: bool, label: &str, a: Action| {
                let resp = ui.add_enabled(on, egui::Button::new(label));
                if resp.clicked() {
                    action = Some(a);
                }
                resp
            };
            let has_request = ctx.current_request.is_some();
            button(
                ui,
                idle && has_request,
                "Añadir request actual",
                Action::AddCurrent,
            )
            .on_hover_text(ctx.current_request.as_deref().unwrap_or_default())
            .on_disabled_hover_text("Selecciona un request en Proxy primero");
            button(ui, idle, "Añadir paso", Action::Add)
                .on_hover_text("Escribe un request desde cero");
            button(ui, can, "Editar", Action::Edit);
            button(ui, can, "Subir", Action::Move { down: false });
            button(ui, can, "Bajar", Action::Move { down: true });
            button(ui, can, "Quitar", Action::Remove);
            ui.separator();
            let ready = idle && self.run_rx.is_none() && !rows.is_empty();
            button(ui, ready, "▶ Ejecutar macro", Action::Run);
        });
        let columns = [("#", 40.0), ("Método", 80.0), ("URL", 0.0)];
        if self.steps.show(ui, "macro_steps", &columns, &rows).is_some() && idle {
            action = Some(Action::Edit);
        }
        if let Some(action) = action {
            self.run_action(ctx, action);
        }
    }

    fn ui_edit(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = !self.busy();
        let Some(edit) = &mut self.edit else { return };
        let (mut save, mut cancel) = (false, false);
        egui::ScrollArea::vertical().id_salt("macro_edit").show(ui, |ui| {
            ui.strong(if edit.at.is_some() {
                "Editar request"
            } else {
                "Nuevo request"
            });
            ui.horizontal(|ui| {
                method_edit(ui, &mut edit.step.method);
                ui.add(
                    egui::TextEdit::singleline(&mut edit.step.url)
                        .font(egui::TextStyle::Monospace)
                        .hint_text("https://…")
                        .desired_width(f32::INFINITY),
                );
            });
            ui.label("Headers (JSON)");
            CodeEditor::new(&mut edit.step.headers).desired_rows(3).show(ui);
            ui.label("Body");
            CodeEditor::new(&mut edit.step.body).desired_rows(4).show(ui);
            if let Some(e) = &edit.error {
                ui.colored_label(crate::theme::current().red, e);
            }
            ui.horizontal(|ui| {
                save =
                    ui.add_enabled(idle, egui::Button::new("Guardar paso")).clicked();
                cancel = ui.button("Cancelar").clicked();
            });
        });
        if save {
            edit.error = edit.step.validate().err();
            if edit.error.is_none() {
                if let Some(id) = self.store_edit() {
                    self.save_steps(ctx, id);
                }
            }
        } else if cancel {
            self.edit = None;
        }
    }

    fn ui_output(&mut self, ui: &mut egui::Ui) {
        ui.strong("Resultado");
        let output = self.output.as_ref().filter(|(id, _)| Some(*id) == self.selected);
        egui::ScrollArea::both().auto_shrink([false; 2]).show(ui, |ui| {
            if let Some((_, text)) = output {
                ui.monospace(text);
            }
        });
    }

    fn dialogs(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let answer = match &mut self.dialog {
            Dialog::None => return,
            Dialog::New(name) => prompt(egui_ctx, "Nueva macro", "Nombre:", name),
            Dialog::Rename(_, name) => {
                prompt(egui_ctx, "Renombrar macro", "Nuevo nombre:", name)
            }
            Dialog::Delete(_, name) => confirm(
                egui_ctx,
                "Eliminar macro",
                &format!(
                    "¿Eliminar la macro '{name}' y sus requests? No se puede deshacer."
                ),
                "Eliminar",
            ),
        };
        let Some(accepted) = answer else { return };
        let dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        if !accepted {
            return;
        }
        self.change(ctx, move |api| {
            Box::pin(async move {
                let path = |id: i64| format!("/api/session/macros/{id}");
                match dialog {
                    Dialog::None => Ok(Value::Null),
                    Dialog::New(name) => {
                        let body = json!({
                            "name": name.trim(), "description": "", "requests": [],
                        });
                        api.post("/api/session/macros", &body).await
                    }
                    Dialog::Rename(id, name) => {
                        api.put(&path(id), &json!({ "name": name.trim() })).await
                    }
                    Dialog::Delete(id, _) => api.delete(&path(id)).await,
                }
            })
        });
    }
}

fn step_row((n, s): (usize, &Step)) -> Vec<RichText> {
    vec![
        RichText::new((n + 1).to_string()).weak(),
        RichText::new(&s.method)
            .color(crate::theme::method_color(&s.method))
            .monospace(),
        RichText::new(&s.url).monospace(),
    ]
}

/// Una línea por paso ejecutado.
fn run_summary(v: &Value) -> String {
    let results = v["results"].as_array().map(Vec::as_slice).unwrap_or_default();
    let lines: Vec<String> = results
        .iter()
        .enumerate()
        .map(|(i, r)| match r["status"].as_str() {
            Some("error") => {
                format!("[{}] ERROR: {}", i + 1, r["error"].as_str().unwrap_or("?"))
            }
            _ => format!("[{}] HTTP {}", i + 1, r["status_code"]),
        })
        .collect();
    if lines.is_empty() { "Sin resultados".into() } else { lines.join("\n") }
}

impl Tab for MacrosTab {
    fn tick(&mut self, ctx: &AppCtx) {
        let state = (ctx.current_project.clone(), data_revision());
        if self.loaded.as_ref() != Some(&state) {
            *self = Self { layout: self.layout, ..Self::new() };
            self.loaded = Some(state);
            if ctx.current_project.is_some() {
                self.reload(ctx);
            }
        }
        self.drain(ctx);
    }

    fn on_action(&mut self, action: &TabAction) {
        let TabAction::AddToMacro { method, url, headers_raw, body } = action else {
            return;
        };
        let headers = Value::Object(rawhttp::lines_to_headers(headers_raw)).to_string();
        self.incoming = Some(Step {
            method: method.clone(),
            url: url.clone(),
            headers,
            body: body.clone(),
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        let (mut list, mut steps) = self.layout;
        split(
            ui,
            "macros",
            Axis::Horizontal,
            &mut list,
            LIST_WIDTH,
            150.0,
            |left, right| {
                self.ui_list(left, ctx);
                if self.current().is_none() {
                    right.weak("Elige o crea una macro a la izquierda");
                    return;
                }
                let height = STEPS_HEIGHT;
                split(
                    right,
                    "steps",
                    Axis::Vertical,
                    &mut steps,
                    height,
                    90.0,
                    |top, bottom| {
                        self.ui_steps(top, ctx);
                        if self.edit.is_some() {
                            self.ui_edit(bottom, ctx);
                        } else {
                            self.ui_output(bottom);
                        }
                    },
                );
            },
        );
        self.layout = (list, steps);
        self.dialogs(ui.ctx(), ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::collections::render;

    fn step(url: &str) -> Step {
        Step { method: "GET".into(), url: url.into(), ..Default::default() }
    }

    fn tab(urls: &[&str]) -> MacrosTab {
        let mut tab = MacrosTab::new();
        let steps = urls.iter().map(|u| step(u)).collect();
        tab.macros = vec![Macro { id: 5, name: "m".into(), steps }];
        tab.selected = Some(5);
        tab
    }

    fn urls(tab: &MacrosTab) -> Vec<&str> {
        tab.macros[0].steps.iter().map(|s| s.url.as_str()).collect()
    }

    #[test]
    fn blank_headers_are_sent_as_an_object() {
        assert_eq!(step("u").to_value()["headers"], "{}");
        let v = json!({"url": "u", "headers": {"Z": "1", "A": "2"}, "body": null});
        let s = Step::from_value(&v);
        assert_eq!(s.to_value()["headers"], r#"{"Z":"1","A":"2"}"#);
        assert_eq!((s.method.as_str(), s.body.as_str()), ("GET", ""));
    }

    #[test]
    fn invalid_steps_are_rejected() {
        assert!(step("").validate().is_err());
        assert!(step("u").validate().is_ok());
        for bad in ["{", "[]", "Host: x"] {
            assert!(Step { headers: bad.into(), ..step("u") }.validate().is_err());
        }
    }

    /// Antes entraba en pánico al subir tras "Añadir paso".
    #[test]
    fn moving_out_of_range_does_nothing() {
        let mut t = tab(&["a", "b"]);
        for selected in [None, Some(0), Some(2), Some(9)] {
            t.steps.selected = selected;
            assert!(!t.move_step(false));
        }
        t.steps.selected = Some(1);
        assert!(!t.move_step(true));
        assert!(t.move_step(false));
        assert_eq!((urls(&t), t.steps.selected), (vec!["b", "a"], Some(0)));
    }

    #[test]
    fn edit_goes_to_its_own_step() {
        let mut t = tab(&["a", "b"]);
        let edit = |at, url: &str| {
            Some(StepEdit { macro_id: 5, at, step: step(url), error: None })
        };
        t.edit = edit(Some(0), "x");
        t.steps.selected = Some(1);
        assert_eq!(t.store_edit(), Some(5));
        assert_eq!(urls(&t), ["x", "b"]);
        t.edit = edit(None, "n");
        t.store_edit();
        assert_eq!(urls(&t), ["x", "b", "n"]);
    }

    #[test]
    fn summary_lines() {
        let v = json!({"results": [
            {"status": "success", "status_code": 200},
            {"status": "error", "error": "boom"},
        ]});
        assert_eq!(run_summary(&v), "[1] HTTP 200\n[2] ERROR: boom");
        assert_eq!(run_summary(&json!({"results": []})), "Sin resultados");
    }

    #[test]
    fn renders_every_state() {
        let mut t = tab(&["a", "b"]);
        t.steps.selected = Some(1);
        t.output = Some((5, "[1] HTTP 200".into()));
        render(|ui, ctx| t.ui(ui, ctx));
        t.edit = Some(StepEdit {
            macro_id: 5,
            at: Some(1),
            step: step("b"),
            error: Some("e".into()),
        });
        render(|ui, ctx| t.ui(ui, ctx));
        for dialog in [
            Dialog::New(String::new()),
            Dialog::Rename(5, "m".into()),
            Dialog::Delete(5, "m".into()),
        ] {
            t.dialog = dialog;
            render(|ui, ctx| t.ui(ui, ctx));
        }
    }
}
