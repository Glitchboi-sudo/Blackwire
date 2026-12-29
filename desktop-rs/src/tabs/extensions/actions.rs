//! Acciones de los addons: dónde se ofrecen, sus tareas y sus resultados.
//!
//! Una acción corre en el backend como una tarea, que aquí se consulta hasta que
//! termina. Su resultado es un texto, un request para el Repeater o un programa de este
//! equipo, que nunca se ejecuta sin que el usuario vea el comando y lo acepte.

use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::api::path_segment;
use crate::ctx::{AppCtx, TabAction};
use crate::models::ExtensionMeta;
use crate::rawhttp;
use crate::widgets::{CodeEditor, Highlight};

use super::super::collections::{Rx, take, take_done};
use super::program::{Event, Plan, Program};

const POLL: Duration = Duration::from_millis(300);
/// Una tarea más rápida no llega a mostrarse en marcha.
const SHOW_AFTER: Duration = Duration::from_millis(700);

/// Sobre qué actúa una acción.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Request,
    Requests,
    Finding,
    Project,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AddonAction {
    pub addon: String,
    /// Título del addon.
    pub title: String,
    pub id: String,
    pub label: String,
    pub scope: Scope,
    /// Fila de la configuración, si la acción se repite por cada una (`each`).
    pub item: Value,
}

/// Lo elegido por el usuario.
#[derive(Debug, Clone, PartialEq)]
pub enum Subject {
    Requests(Vec<i64>),
    Finding(i64),
    Project,
}

/// Acciones de un addon con su configuración vigente.
pub(super) fn declared(meta: &ExtensionMeta) -> Vec<AddonAction> {
    let title = if meta.title.is_empty() { &meta.name } else { &meta.title };
    let mut out = Vec::new();
    for action in &meta.actions {
        let Some(id) = action["id"].as_str() else { continue };
        let label = action["label"].as_str().unwrap_or(id);
        let new = |label: String, item: Value| AddonAction {
            addon: meta.name.clone(),
            title: title.clone(),
            id: id.into(),
            label,
            scope: match action["scope"].as_str() {
                Some("requests") => Scope::Requests,
                Some("finding") => Scope::Finding,
                Some("project") => Scope::Project,
                _ => Scope::Request,
            },
            item,
        };
        let Some(each) = action["each"].as_str() else {
            out.push(new(label.into(), Value::Null));
            continue;
        };
        for row in meta.config[each].as_array().into_iter().flatten() {
            let name = row["name"].as_str().unwrap_or_default().trim();
            if !name.is_empty() && row["enabled"] != false {
                out.push(new(label.replace("{name}", name), row.clone()));
            }
        }
    }
    out
}

/// Las de los addons activos en el proyecto: las demás páginas las leen al abrir su menú.
static ACTIONS: Mutex<Vec<AddonAction>> = Mutex::new(Vec::new());

fn available(scopes: &[Scope]) -> Vec<AddonAction> {
    let list = ACTIONS.lock().map(|a| a.clone()).unwrap_or_default();
    list.into_iter().filter(|a| scopes.contains(&a.scope)).collect()
}

pub(super) fn publish(actions: Vec<AddonAction>) {
    if let Ok(mut current) = ACTIONS.lock() {
        *current = actions;
    }
}

/// Submenú "Addons" para `subject`; no pinta nada si ninguno ofrece acciones.
pub fn menu(ui: &mut egui::Ui, ctx: &AppCtx, scopes: &[Scope], subject: &Subject) {
    let list = available(scopes);
    if list.is_empty() {
        return;
    }
    ui.menu_button("Addons", |ui| {
        let pick = |ui: &mut egui::Ui, action: &AddonAction| {
            let button = ui.button(&action.label);
            if button.on_hover_text(&action.title).clicked() {
                run(ctx, action.clone(), subject.clone());
                ui.close();
            }
        };
        // Varias acciones de un addon van en su submenú: así cabe en la pantalla.
        for group in list.chunk_by(|a, b| a.addon == b.addon) {
            match group {
                [action] => pick(ui, action),
                [first, ..] => {
                    ui.menu_button(&first.title, |ui| {
                        group.iter().for_each(|action| pick(ui, action));
                    });
                }
                [] => {}
            }
        }
    });
}

pub fn run(ctx: &AppCtx, action: AddonAction, subject: Subject) {
    ctx.send_action(TabAction::RunAddon { action, subject });
}

struct Output {
    id: u64,
    title: String,
    text: String,
    error: bool,
    /// Nombre que se propone al guardar.
    file: String,
}

/// Una acción en marcha en el backend.
struct Job {
    action: AddonAction,
    subject: Subject,
    /// `None` hasta que el backend la acepta.
    id: Option<String>,
    rx: Option<Rx<Value>>,
    asked: Instant,
    started: Instant,
    view: Value,
    stopping: bool,
}

/// Lo que pidieron las demás páginas, y sus ventanas.
#[derive(Default)]
pub struct Runs {
    queued: Vec<(AddonAction, Subject, Value)>,
    jobs: Vec<Job>,
    recover: Vec<((), Rx<Vec<Value>>)>,
    outputs: Vec<Output>,
    next: u64,
    /// Programa que espera confirmación.
    plan: Option<(Plan, AddonAction, Subject)>,
    programs: Vec<(Program, AddonAction, Subject)>,
}

fn name_of(action: &AddonAction, title: &str) -> String {
    let title = if title.is_empty() { &action.label } else { title };
    if title == action.title { title.into() } else { format!("{}: {title}", action.title) }
}

impl Runs {
    pub fn queue(&mut self, action: AddonAction, subject: Subject) {
        self.queued.push((action, subject, Value::Null));
    }

    /// Recupera las tareas que siguen en marcha, al abrir la app.
    pub fn recover(&mut self, ctx: &AppCtx) {
        if !self.jobs.is_empty() {
            return;
        }
        let (tx, rx) = channel();
        self.recover = vec![((), rx)];
        crate::bridge::fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/addon-jobs").await })
        });
    }

    pub fn busy(&self, action: &AddonAction) -> bool {
        self.jobs.iter().any(|j| j.action.addon == action.addon && j.action.id == action.id)
    }

    fn start(&mut self, ctx: &AppCtx, action: AddonAction, subject: Subject, output: Value) {
        let (tx, rx) = channel();
        let path = format!("/api/addons/{}/action", path_segment(&action.addon));
        let mut body = json!({ "action": action.id, "item": action.item, "output": output });
        match &subject {
            Subject::Requests(ids) => {
                body["request_id"] = json!(ids.first());
                body["request_ids"] = json!(ids);
            }
            Subject::Finding(id) => body["finding_id"] = json!(id),
            Subject::Project => {}
        }
        crate::bridge::fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.post(&path, &body).await })
        });
        self.jobs.push(Job {
            action,
            subject,
            id: None,
            rx: Some(rx),
            asked: Instant::now(),
            started: Instant::now(),
            view: Value::Null,
            stopping: false,
        });
    }

    pub fn tick(&mut self, ctx: &AppCtx) {
        for (action, subject, output) in std::mem::take(&mut self.queued) {
            self.start(ctx, action, subject, output);
        }
        for ((), found) in take_done(&mut self.recover) {
            for view in found.unwrap_or_default() {
                self.adopt(view);
            }
        }
        for mut job in std::mem::take(&mut self.jobs) {
            match take(&mut job.rx) {
                Some(Ok(view)) => {
                    job.id = view["id"].as_str().map(Into::into);
                    job.view = view;
                    if job.view["state"] != "running" {
                        self.finish(ctx, job);
                        continue;
                    }
                }
                // Sin id, no llegó a empezar; con él, la tarea ya no existe.
                Some(Err(e)) => {
                    self.show(&job.action, "", e, true, "");
                    continue;
                }
                None => {}
            }
            if job.rx.is_none() && job.asked.elapsed() >= POLL {
                job.ask(ctx, false);
            }
            self.jobs.push(job);
        }
        let mut ended = Vec::new();
        self.programs.retain_mut(|(program, action, subject)| {
            let Some(Event::Ended { output, ok }) = program.poll() else { return true };
            if !ok || !program.wants_import() {
                return true; // la ventana sigue abierta con su salida
            }
            ended.push((action.clone(), subject.clone(), output));
            false
        });
        for (action, subject, output) in ended {
            self.start(ctx, action, subject, json!(output));
        }
    }

    /// Una tarea que ya estaba en marcha cuando se abrió la app.
    fn adopt(&mut self, view: Value) {
        let text = |key: &str| view[key].as_str().unwrap_or_default().to_string();
        self.jobs.push(Job {
            action: AddonAction {
                addon: text("addon"),
                title: text("title"),
                id: text("label"),
                label: text("label"),
                scope: Scope::Project,
                item: Value::Null,
            },
            subject: Subject::Project,
            id: Some(text("id")),
            rx: None,
            asked: Instant::now(),
            started: Instant::now(),
            view,
            stopping: false,
        });
    }

    fn show(
        &mut self,
        action: &AddonAction,
        title: &str,
        text: String,
        error: bool,
        file: &str,
    ) {
        self.next += 1;
        self.outputs.push(Output {
            id: self.next,
            title: name_of(action, title),
            text,
            error,
            file: file.into(),
        });
    }

    fn finish(&mut self, ctx: &AppCtx, job: Job) {
        let Job { action, subject, view, .. } = job;
        if view["state"] == "cancelled" {
            return ctx.notify(format!("{}: detenido", action.title));
        }
        if let Some(error) = view["error"].as_str() {
            return self.show(&action, "", error.into(), true, "");
        }
        let result = &view["result"];
        let title = result["title"].as_str().unwrap_or_default();
        let request = &result["request"];
        if request.is_object() {
            let text = |key: &str| request[key].as_str().unwrap_or_default().to_string();
            return ctx.send_action(TabAction::SendToRepeater {
                method: text("method"),
                url: text("url"),
                headers_raw: rawhttp::headers_to_lines(&request["headers"]),
                body: text("body"),
            });
        }
        if result["run"].is_object() {
            let plan = Plan::parse(name_of(&action, title), &result["run"]);
            self.plan = Some((plan, action, subject));
            return;
        }
        let text = result["text"].as_str().unwrap_or_default();
        if text.is_empty() {
            ctx.notify(format!("{}: terminado", action.title));
        } else {
            let file = result["file"].as_str().unwrap_or_default().to_string();
            self.show(&action, title, text.into(), false, &file);
        }
    }

    /// Ventanas que se ven desde cualquier página.
    pub fn overlay(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx, proxy: &str) {
        self.outputs.retain_mut(|output| output.window(egui_ctx, ctx));
        self.plan_window(egui_ctx, ctx, proxy);
        self.programs.retain_mut(|(program, ..)| program.window(egui_ctx, ctx));
        self.jobs_window(egui_ctx, ctx);
    }

    fn plan_window(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx, proxy: &str) {
        let Some((plan, ..)) = &mut self.plan else { return };
        plan.set_proxy(proxy);
        let running = ctx.proxy.as_ref().is_some_and(|p| p.running);
        let Some(accepted) = plan.confirm(egui_ctx, running) else { return };
        let Some((plan, action, subject)) = self.plan.take() else { return };
        if accepted {
            self.next += 1;
            self.programs.push((Program::start(self.next, plan), action, subject));
        }
    }

    fn jobs_window(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        if self.jobs.is_empty() {
            return;
        }
        egui_ctx.request_repaint_after(POLL);
        if self.jobs.iter().all(|j| j.started.elapsed() < SHOW_AFTER) {
            return;
        }
        egui::Window::new("Addons en marcha")
            .id(egui::Id::new("addon_jobs"))
            .anchor(egui::Align2::RIGHT_BOTTOM, [-14.0, -40.0])
            .resizable(false)
            .default_width(380.0)
            .show(egui_ctx, |ui| {
                for (i, job) in self.jobs.iter_mut().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    ui.push_id(i, |ui| job.ui(ui, ctx));
                }
            });
    }
}

impl Job {
    /// Pregunta cómo va, o pide que pare.
    fn ask(&mut self, ctx: &AppCtx, stop: bool) {
        let Some(id) = &self.id else { return };
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.asked = Instant::now();
        let path = format!("/api/addon-jobs/{}", path_segment(id));
        crate::bridge::fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move {
                if stop { api.delete(&path).await } else { api.get(&path).await }
            })
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.set_width(380.0);
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(name_of(&self.action, "")).truncate());
        });
        let progress = self.view["progress"].clone();
        let done = progress["done"].as_f64().unwrap_or_default();
        let total = progress["total"].as_f64().unwrap_or_default();
        let text = progress["text"].as_str().unwrap_or_default();
        let mut stop = false;
        ui.horizontal(|ui| {
            let button = egui::Button::new("Detener");
            if ui.add_enabled(self.id.is_some() && !self.stopping, button).clicked() {
                stop = true;
            }
            if total > 0.0 {
                let bar = egui::ProgressBar::new((done / total) as f32);
                ui.add(bar.text(format!("{done} de {total}  {text}")));
            } else {
                ui.spinner();
                ui.add(egui::Label::new(egui::RichText::new(text).weak()).truncate());
            }
        });
        if stop {
            self.stopping = true;
            self.ask(ctx, true);
        }
        let logs = self.view["logs"].as_array().map(Vec::as_slice).unwrap_or_default();
        if logs.is_empty() {
            return;
        }
        ui.collapsing(format!("Registro ({})", logs.len()), |ui| {
            let area = egui::ScrollArea::vertical().max_height(180.0).stick_to_bottom(true);
            area.show(ui, |ui| {
                for line in logs {
                    let text = line["text"].as_str().unwrap_or_default();
                    ui.label(egui::RichText::new(text).monospace().small());
                }
            });
        });
    }
}

impl Output {
    /// Pinta la ventana; `false` si se cerró.
    fn window(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) -> bool {
        let mut open = true;
        egui::Window::new(self.title.as_str())
            .id(egui::Id::new(("addon_output", self.id)))
            .open(&mut open)
            .default_size([680.0, 460.0])
            .default_pos(egui_ctx.content_rect().center() - egui::vec2(680.0, 460.0) / 2.0)
            .show(egui_ctx, |ui| {
                text_tools(ui, ctx, &self.text, &self.file, |ui| {
                    if self.error {
                        let red = crate::theme::current().red;
                        ui.colored_label(red, "El addon falló");
                    }
                });
                text_area(ui, &mut self.text);
            });
        open
    }
}

/// Copiar y guardar, más lo que añada `extra`.
pub(super) fn text_tools(
    ui: &mut egui::Ui,
    ctx: &AppCtx,
    text: &str,
    file: &str,
    extra: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        if ui.button("Copiar").clicked() {
            ctx.send_action(TabAction::CopyText {
                text: text.into(),
                notice: "Copiado al portapapeles".into(),
            });
        }
        if ui.button("Guardar…").clicked() {
            save(ctx, text, file);
        }
        extra(ui);
    });
}

pub(super) fn text_area(ui: &mut egui::Ui, text: &mut String) {
    egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
        CodeEditor::new(text).readonly(true).highlight(Highlight::None).show(ui);
    });
}

fn save(ctx: &AppCtx, text: &str, file: &str) {
    let mut dialog = rfd::FileDialog::new().set_title("Guardar resultado");
    if !file.is_empty() {
        dialog = dialog.set_file_name(file);
    }
    let Some(path) = dialog.save_file() else { return };
    ctx.notify(match std::fs::write(&path, text) {
        Ok(()) => format!("Guardado en {}", path.display()),
        Err(e) => format!("No se pudo guardar: {e}"),
    });
}

#[cfg(test)]
mod tests {
    use super::super::super::webhook_site::testing::app;
    use super::*;

    fn action() -> AddonAction {
        AddonAction {
            addon: "a".into(),
            title: "A".into(),
            id: "x".into(),
            label: "Hacer".into(),
            scope: Scope::Request,
            item: Value::Null,
        }
    }

    #[test]
    fn an_action_can_be_repeated_for_each_row() {
        let meta = ExtensionMeta {
            name: "a".into(),
            actions: vec![
                json!({"id": "x", "label": "Mandar a {name}", "each": "tools"}),
                json!({"id": "y", "label": "Y", "scope": "project"}),
                json!({"label": "sin id"}),
            ],
            config: json!({"tools": [{"name": "uno"}, {"name": " "},
                                     {"name": "dos", "enabled": false}]}),
            ..Default::default()
        };
        let found: Vec<_> =
            declared(&meta).into_iter().map(|a| (a.label, a.scope)).collect();
        let expected = [("Mandar a uno".into(), Scope::Request), ("Y".into(), Scope::Project)];
        assert_eq!(found, expected);
    }

    #[test]
    fn results_go_where_they_belong() {
        let ctx = app(Some("p"));
        let mut runs = Runs::default();
        let mut finish = |view: Value| {
            runs.outputs.clear();
            runs.adopt(view);
            let mut job = runs.jobs.pop().unwrap();
            job.action = action();
            runs.finish(&ctx, job);
            let shown = runs.outputs.first();
            (shown.map(|o| (o.title.clone(), o.text.clone(), o.error)), runs.plan.is_some())
        };
        let text = |t: &str, e| (Some(("A: Hacer".to_string(), t.to_string(), e)), false);
        assert_eq!(finish(json!({"state": "done", "result": {"text": "t"}})), text("t", false));
        assert_eq!(finish(json!({"state": "failed", "error": "e"})), text("e", true));
        assert_eq!(finish(json!({"state": "cancelled"})), (None, false));
        assert_eq!(
            finish(json!({"state": "done", "result": {"request": {
                "method": "GET", "url": "http://h/", "headers": {"A": ["1", "2"]}, "body": "",
            }}})),
            (None, false)
        );
        let run = json!({"command": ["ls"], "files": {}, "then": ""});
        assert!(finish(json!({"state": "done", "result": {"run": run}})).1, "se pregunta");
        assert!(runs.programs.is_empty(), "y no se ejecuta sin permiso");
        let queue = ctx.actions.lock().unwrap();
        let sent = queue.iter().find_map(|a| match a {
            TabAction::SendToRepeater { headers_raw, .. } => Some(headers_raw.as_str()),
            _ => None,
        });
        assert_eq!(sent, Some("A: 1\nA: 2"));
    }
}
