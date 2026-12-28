//! Tab Findings: hallazgos con severidad, textos y evidencia (copias de los
//! intercambios), exportables a Markdown y JSON.

use std::sync::mpsc::channel;

use egui::RichText;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::ApiClient;
use crate::bridge::fetch;
use crate::ctx::{AppCtx, TabAction};
use crate::rawhttp;
use crate::widgets::{Axis, BodyView, split};

use super::Tab;
use super::collections::{Call, ListTable, Notice, Rx, confirm, show_notice, take, take_done};
use super::projects::data_revision;

/// `(id del backend, etiqueta)`, de más a menos grave.
const SEVERITIES: [(&str, &str); 5] = [
    ("critical", "Crítica"),
    ("high", "Alta"),
    ("medium", "Media"),
    ("low", "Baja"),
    ("info", "Informativa"),
];
const STATUSES: [(&str, &str); 5] = [
    ("open", "Abierto"),
    ("confirmed", "Confirmado"),
    ("fixed", "Corregido"),
    ("accepted", "Riesgo aceptado"),
    ("false_positive", "Falso positivo"),
];

fn label(options: &[(&'static str, &'static str)], id: &str) -> &'static str {
    options.iter().find(|(k, _)| *k == id).map_or("?", |(_, label)| label)
}

fn severity_text(id: &str) -> RichText {
    let theme = crate::theme::current();
    let color = match id {
        "critical" | "high" => theme.red,
        "medium" => theme.orange,
        "low" => theme.accent,
        _ => theme.txt,
    };
    RichText::new(label(&SEVERITIES, id)).color(color)
}

fn combo(
    ui: &mut egui::Ui,
    id: &str,
    options: &[(&'static str, &'static str)],
    value: &mut String,
) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt(id).selected_text(label(options, value)).show_ui(
        ui,
        |ui| {
            for (key, text) in options {
                changed |= ui.selectable_value(value, key.to_string(), *text).changed();
            }
        },
    );
    changed
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Row {
    id: i64,
    title: String,
    severity: String,
    status: String,
    target: String,
    evidence_count: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Finding {
    id: i64,
    title: String,
    severity: String,
    status: String,
    target: String,
    cvss: String,
    cwe: String,
    description: String,
    steps: String,
    impact: String,
    remediation: String,
    evidence: Vec<Evidence>,
}

impl Finding {
    fn to_json(&self) -> Value {
        json!({
            "title": self.title, "severity": self.severity, "status": self.status,
            "target": self.target, "cvss": self.cvss, "cwe": self.cwe,
            "description": self.description, "steps": self.steps,
            "impact": self.impact, "remediation": self.remediation,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Evidence {
    id: i64,
    note: String,
    method: String,
    url: String,
    headers: Value,
    body: Option<String>,
    response_status: Option<i64>,
    response_headers: Value,
    response_body: Option<String>,
}

impl Evidence {
    fn texts(&self) -> (String, String) {
        let headers = rawhttp::headers_to_lines(&self.headers);
        let body = self.body.as_deref().unwrap_or_default();
        let request = rawhttp::format_request(&self.method, &self.url, &headers, body);
        let headers = rawhttp::headers_to_lines(&self.response_headers);
        let body = self.response_body.as_deref().unwrap_or_default();
        (request, rawhttp::format_response(self.response_status, &headers, body))
    }
}

/// Evidencia que llegó de otra tab, a la espera de destino.
struct Draft {
    /// `None` = hallazgo nuevo.
    into: Option<i64>,
    title: String,
    severity: String,
    target: String,
    evidence: Vec<Value>,
}

enum Op {
    /// Crear, o añadir evidencia: al terminar se abre ese hallazgo.
    Open(Option<i64>),
    Save,
    Evidence,
    Delete,
}

enum Dialog {
    None,
    Draft(Draft),
    Delete(i64, String),
}

pub struct FindingsTab {
    loaded: Option<(Option<String>, u64)>,
    layout: (f32, f32, f32),
    rows: Vec<Row>,
    rows_rx: Option<Rx<Vec<Row>>>,
    table: ListTable,
    current: Option<Finding>,
    current_rx: Option<Rx<Finding>>,
    dirty: bool,
    /// Evidencia visible, y sus textos ya formateados.
    evidence: usize,
    texts: Option<(i64, String, String)>,
    note: String,
    req_view: BodyView,
    resp_view: BodyView,
    redact: bool,
    ops: Vec<(Op, Rx<Value>)>,
    export_rx: Option<Rx<String>>,
    dialog: Dialog,
    notice: Notice,
}

impl FindingsTab {
    pub fn new() -> Self {
        Self {
            loaded: None,
            layout: (0.36, 0.5, 0.5),
            rows: Vec::new(),
            rows_rx: None,
            table: ListTable::default(),
            current: None,
            current_rx: None,
            dirty: false,
            evidence: 0,
            texts: None,
            note: String::new(),
            req_view: BodyView::new(),
            resp_view: BodyView::new(),
            redact: true,
            ops: Vec::new(),
            export_rx: None,
            dialog: Dialog::None,
            notice: None,
        }
    }

    fn error(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), true));
    }

    // --- Red ---

    fn load(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.rows_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/findings").await })
        });
    }

    fn open(&mut self, ctx: &AppCtx, id: i64) {
        let (tx, rx) = channel();
        self.current_rx = Some(rx);
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.get(&format!("/api/findings/{id}")).await })
        });
    }

    fn change<F>(&mut self, ctx: &AppCtx, op: Op, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.ops.push((op, rx));
        fetch(&ctx.cmd, tx, req);
    }

    fn save(&mut self, ctx: &AppCtx) {
        let Some(f) = &self.current else { return };
        let (id, body) = (f.id, f.to_json());
        self.dirty = false;
        self.change(ctx, Op::Save, move |api| {
            Box::pin(async move { api.put(&format!("/api/findings/{id}"), &body).await })
        });
    }

    fn drain(&mut self, ctx: &AppCtx) {
        for (op, res) in take_done(&mut self.ops) {
            self.on_op(ctx, op, res);
        }
        match take(&mut self.rows_rx) {
            Some(Ok(rows)) => {
                self.rows = rows;
                self.sync_selection();
            }
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match take(&mut self.current_rx) {
            Some(Ok(finding)) => {
                let same = self.current.as_ref().is_some_and(|c| c.id == finding.id);
                self.evidence = if same {
                    self.evidence.min(finding.evidence.len().saturating_sub(1))
                } else {
                    0
                };
                // Lo que se está escribiendo no se pisa al recargar la evidencia.
                match &mut self.current {
                    Some(c) if same && self.dirty => c.evidence = finding.evidence,
                    slot => {
                        *slot = Some(finding);
                        self.dirty = false;
                    }
                }
                self.texts = None;
                self.sync_selection();
            }
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match take(&mut self.export_rx) {
            Some(Ok(message)) => self.notice = Some((message, false)),
            Some(Err(e)) => self.error(format!("No se pudo exportar: {e}")),
            None => {}
        }
    }

    fn sync_selection(&mut self) {
        let id = self.current.as_ref().map(|c| c.id);
        self.table.selected = self.rows.iter().position(|r| Some(r.id) == id);
    }

    fn on_op(&mut self, ctx: &AppCtx, op: Op, res: Result<Value, String>) {
        let value = match res {
            Ok(value) => value,
            Err(e) => {
                self.dirty |= matches!(op, Op::Save);
                return self.error(e);
            }
        };
        self.notice = None;
        self.load(ctx);
        match op {
            Op::Open(existing) => {
                self.dirty = false;
                if let Some(id) = existing.or(value["id"].as_i64()) {
                    self.open(ctx, id);
                }
                self.notice = Some(("Evidencia guardada en el hallazgo".into(), false));
            }
            Op::Save => {}
            Op::Evidence => {
                if let Some(id) = self.current.as_ref().map(|c| c.id) {
                    self.open(ctx, id);
                }
            }
            Op::Delete => {
                self.current = None;
                self.dirty = false;
                self.texts = None;
            }
        }
    }

    fn export(&mut self, ctx: &AppCtx, json: bool) {
        let (format, name) = if json { ("json", "JSON") } else { ("md", "Markdown") };
        let project = ctx.current_project.as_deref().unwrap_or("blackwire");
        let dialog = rfd::FileDialog::new()
            .set_title("Exportar hallazgos")
            .add_filter(name, &[format])
            .set_file_name(format!("{project}-findings.{format}"));
        let Some(path) = dialog.save_file() else { return };
        let url = format!("/api/findings/export?format={format}&redact={}", self.redact);
        let (tx, rx) = channel();
        self.export_rx = Some(rx);
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move {
                let text = api.get_text(&url).await?;
                std::fs::write(&path, text)
                    .map_err(|e| crate::api::ApiError::Server(e.to_string()))?;
                Ok(format!("Exportado a {}", path.display()))
            })
        });
    }

    // --- UI ---

    fn ui_list(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Nuevo").clicked() {
                self.dialog = Dialog::Draft(Draft {
                    into: None,
                    title: String::new(),
                    severity: "medium".into(),
                    target: String::new(),
                    evidence: Vec::new(),
                });
            }
            let can = self.current.is_some() && self.ops.is_empty();
            if ui.add_enabled(can, egui::Button::new("Eliminar")).clicked() {
                if let Some(f) = &self.current {
                    self.dialog = Dialog::Delete(f.id, f.title.clone());
                }
            }
            if ui.button("↻").on_hover_text("Recargar").clicked() {
                self.load(ctx);
            }
            ui.separator();
            ui.add_enabled_ui(
                !self.rows.is_empty() && self.export_rx.is_none(),
                |ui| {
                    let mut pick = None;
                    ui.menu_button("Exportar", |ui| {
                        for (text, json) in [("Markdown…", false), ("JSON…", true)] {
                            if ui.button(text).clicked() {
                                pick = Some(json);
                                ui.close();
                            }
                        }
                    });
                    if let Some(json) = pick {
                        self.export(ctx, json);
                    }
                },
            );
            ui.checkbox(&mut self.redact, "Ocultar credenciales").on_hover_text(
                "Tacha Authorization, cookies, contraseñas y tokens reconocibles. \
                 Revisa el archivo antes de compartirlo: no detecta datos personales.",
            );
        });
        if self.rows.is_empty() {
            ui.weak("Sin hallazgos todavía");
            ui.small(
                "Clic derecho en un request del historial → «Crear hallazgo…». También \
                 desde Repeater, Intruder y Authorization.",
            );
            return;
        }
        let rows: Vec<Vec<RichText>> = self
            .rows
            .iter()
            .map(|r| {
                vec![
                    severity_text(&r.severity),
                    RichText::new(&r.title),
                    RichText::new(label(&STATUSES, &r.status)),
                    RichText::new(r.evidence_count.to_string()),
                ]
            })
            .collect();
        let columns =
            [("Severidad", 80.0), ("Hallazgo", 0.0), ("Estado", 90.0), ("Evid.", 45.0)];
        let before = self.table.selected;
        self.table.show(ui, "findings", &columns, &rows);
        if self.table.selected == before {
            return;
        }
        if let Some(row) = self.table.selected.and_then(|i| self.rows.get(i)) {
            let id = row.id;
            if self.dirty {
                self.save(ctx);
            }
            self.open(ctx, id);
        }
    }

    fn ui_editor(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = self.ops.is_empty();
        let Some(f) = &mut self.current else { return };
        let mut changed = false;
        let mut save = false;
        ui.horizontal(|ui| {
            let title = egui::TextEdit::singleline(&mut f.title)
                .hint_text("Título")
                .desired_width(ui.available_width() - 90.0);
            changed |= ui.add(title).changed();
            let ready = self.dirty && idle && !f.title.trim().is_empty();
            save = ui.add_enabled(ready, egui::Button::new("Guardar")).clicked();
        });
        egui::ScrollArea::vertical().id_salt("finding").auto_shrink([false; 2]).show(
            ui,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Severidad");
                    changed |= combo(ui, "f_sev", &SEVERITIES, &mut f.severity);
                    ui.label("Estado");
                    changed |= combo(ui, "f_status", &STATUSES, &mut f.status);
                    for (name, hint, width, text) in [
                        ("CWE", "CWE-639", 80.0, &mut f.cwe),
                        ("CVSS", "CVSS:3.1/AV:N/…", 230.0, &mut f.cvss),
                    ] {
                        ui.label(name);
                        let edit = egui::TextEdit::singleline(text)
                            .hint_text(hint)
                            .desired_width(width);
                        changed |= ui.add(edit).changed();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Objetivo");
                    let edit = egui::TextEdit::singleline(&mut f.target)
                        .hint_text("https://host/ruta")
                        .desired_width(f32::INFINITY);
                    changed |= ui.add(edit).changed();
                });
                for (name, text) in [
                    ("Descripción", &mut f.description),
                    ("Pasos para reproducir", &mut f.steps),
                    ("Impacto", &mut f.impact),
                    ("Remediación", &mut f.remediation),
                ] {
                    ui.label(name);
                    let edit = egui::TextEdit::multiline(text)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY);
                    changed |= ui.add(edit).changed();
                }
                ui.weak("Admite Markdown: se exporta tal cual.");
            },
        );
        self.dirty |= changed;
        if save {
            self.save(ctx);
        }
    }

    fn ui_evidence(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, frac: &mut f32) {
        let Some(f) = &self.current else { return };
        let (fid, total) = (f.id, f.evidence.len());
        let Some(e) = f.evidence.get(self.evidence).cloned() else {
            ui.weak("Sin evidencia: añádela desde el historial con clic derecho.");
            return;
        };
        if self.texts.as_ref().is_none_or(|(id, ..)| *id != e.id) {
            let (request, response) = e.texts();
            self.note = e.note.clone();
            self.texts = Some((e.id, request, response));
        }
        let path = format!("/api/findings/{fid}/evidence/{}", e.id);
        let mut go = None;
        ui.horizontal(|ui| {
            ui.strong(format!("Evidencia {}/{total}", self.evidence + 1));
            if ui.add_enabled(self.evidence > 0, egui::Button::new("◀")).clicked() {
                go = Some(self.evidence - 1);
            }
            let more = self.evidence + 1 < total;
            if ui.add_enabled(more, egui::Button::new("▶")).clicked() {
                go = Some(self.evidence + 1);
            }
            if ui.button("Al Repeater").clicked() {
                ctx.send_action(TabAction::SendToRepeater {
                    method: e.method.clone(),
                    url: e.url.clone(),
                    headers_raw: rawhttp::headers_to_lines(&e.headers),
                    body: e.body.clone().unwrap_or_default(),
                });
            }
            if ui.button("Quitar").clicked() {
                let path = path.clone();
                self.change(ctx, Op::Evidence, move |api| {
                    Box::pin(async move { api.delete(&path).await })
                });
            }
            let note = egui::TextEdit::singleline(&mut self.note)
                .hint_text("Qué demuestra esta evidencia")
                .desired_width(f32::INFINITY);
            if ui.add(note).lost_focus() && self.note != e.note {
                let body = json!({ "note": self.note });
                self.change(ctx, Op::Evidence, move |api| {
                    Box::pin(async move { api.put(&path, &body).await })
                });
            }
        });
        if let Some((_, request, response)) = &self.texts {
            let (req, resp) = (&mut self.req_view, &mut self.resp_view);
            resp.set_url(&e.url);
            split(ui, "f_msg", Axis::Horizontal, frac, 0.5, 150.0, |left, right| {
                left.push_id("request", |ui| req.show_message(ui, request));
                right.push_id("response", |ui| resp.show_message(ui, response));
            });
        }
        if let Some(index) = go {
            self.evidence = index;
        }
    }

    fn dialogs(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let answer = match &mut self.dialog {
            Dialog::None => return,
            Dialog::Draft(draft) => draft_dialog(egui_ctx, draft, &self.rows),
            Dialog::Delete(_, title) => confirm(
                egui_ctx,
                "Eliminar hallazgo",
                &format!("¿Eliminar '{title}' y su evidencia? No se puede deshacer."),
                "Eliminar",
            ),
        };
        let Some(accepted) = answer else { return };
        let dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        if !accepted {
            return;
        }
        match dialog {
            Dialog::None => {}
            Dialog::Delete(id, _) => self.change(ctx, Op::Delete, move |api| {
                Box::pin(async move { api.delete(&format!("/api/findings/{id}")).await })
            }),
            Dialog::Draft(draft) => self.accept(ctx, draft),
        }
    }

    fn accept(&mut self, ctx: &AppCtx, draft: Draft) {
        if self.dirty {
            self.save(ctx);
        }
        let Some(id) = draft.into else {
            let body = json!({
                "title": draft.title, "severity": draft.severity,
                "target": draft.target, "evidence": draft.evidence,
            });
            return self.change(ctx, Op::Open(None), move |api| {
                Box::pin(async move { api.post("/api/findings", &body).await })
            });
        };
        self.change(ctx, Op::Open(Some(id)), move |api| {
            Box::pin(async move {
                for item in &draft.evidence {
                    let path = format!("/api/findings/{id}/evidence");
                    api.post::<Value>(&path, item).await?;
                }
                Ok(Value::Null)
            })
        });
    }
}

fn draft_dialog(ctx: &egui::Context, draft: &mut Draft, rows: &[Row]) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new("finding_draft")).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.heading("Hallazgo");
        if !draft.evidence.is_empty() && !rows.is_empty() {
            let current = rows.iter().find(|r| Some(r.id) == draft.into);
            let text = current.map_or("Hallazgo nuevo", |r| r.title.as_str());
            egui::ComboBox::from_id_salt("f_into")
                .width(ui.available_width())
                .selected_text(text)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut draft.into, None, "Hallazgo nuevo");
                    for r in rows {
                        let text = format!("Añadir a: {}", r.title);
                        ui.selectable_value(&mut draft.into, Some(r.id), text);
                    }
                });
        }
        if draft.into.is_none() {
            ui.label("Título");
            let title = egui::TextEdit::singleline(&mut draft.title)
                .desired_width(f32::INFINITY);
            let title = ui.add(title);
            if ui.memory(|m| m.focused().is_none()) {
                title.request_focus();
            }
            ui.horizontal(|ui| {
                ui.label("Severidad");
                combo(ui, "f_new_sev", &SEVERITIES, &mut draft.severity);
            });
        }
        let ready = draft.into.is_some() || !draft.title.trim().is_empty();
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            let ok = ui.add_enabled(ready, egui::Button::new("Aceptar")).clicked();
            if ok || (enter && ready) {
                answer = Some(true);
            }
            if ui.button("Cancelar").clicked() {
                answer = Some(false);
            }
        });
    });
    answer.or_else(|| modal.should_close().then_some(false))
}

impl Tab for FindingsTab {
    fn tick(&mut self, ctx: &AppCtx) {
        let state = (ctx.current_project.clone(), data_revision());
        if self.loaded.as_ref() != Some(&state) {
            let keep = (self.layout, self.redact);
            // Lo enviado desde otra tab justo antes de la primera carga se conserva.
            let first = self.loaded.is_none();
            let dialog = std::mem::replace(&mut self.dialog, Dialog::None);
            *self = Self::new();
            (self.layout, self.redact) = keep;
            if first {
                self.dialog = dialog;
            }
            self.loaded = Some(state);
            if ctx.current_project.is_some() {
                self.load(ctx);
            }
        }
        self.drain(ctx);
    }

    fn on_action(&mut self, action: &TabAction) {
        let TabAction::AddFinding { title, target, evidence } = action else { return };
        self.dialog = Dialog::Draft(Draft {
            into: None,
            title: title.clone(),
            severity: "medium".into(),
            target: target.clone(),
            evidence: evidence.clone(),
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        let (mut list, mut editor, mut messages) = self.layout;
        split(ui, "findings", Axis::Horizontal, &mut list, 0.36, 240.0, |left, right| {
            self.ui_list(left, ctx);
            if self.current.is_none() {
                right.weak("Selecciona un hallazgo");
                return;
            }
            split(right, "f_ed", Axis::Vertical, &mut editor, 0.5, 120.0, |top, bottom| {
                self.ui_editor(top, ctx);
                self.ui_evidence(bottom, ctx, &mut messages);
            });
        });
        self.layout = (list, editor, messages);
        self.dialogs(ui.ctx(), ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::collections::render;

    fn finding(id: i64, evidence: usize) -> Finding {
        let item = |i| Evidence {
            id: i as i64,
            method: "GET".into(),
            url: "http://h/".into(),
            headers: json!({"A": ["1", "2"]}),
            response_status: Some(200),
            ..Default::default()
        };
        Finding {
            id,
            title: "x".into(),
            severity: "high".into(),
            evidence: (0..evidence).map(item).collect(),
            ..Default::default()
        }
    }

    fn receive(tab: &mut FindingsTab, f: Finding) {
        let (tx, rx) = channel();
        tx.send(Ok(f)).unwrap();
        tab.current_rx = Some(rx);
        render(|_, ctx| tab.drain(ctx));
    }

    /// Recargar tras tocar la evidencia no borra lo que se está escribiendo.
    #[test]
    fn unsaved_text_survives_an_evidence_change() {
        let mut tab = FindingsTab::new();
        receive(&mut tab, finding(1, 1));
        tab.current.as_mut().unwrap().description = "a medias".into();
        tab.dirty = true;
        receive(&mut tab, finding(1, 2));
        let current = tab.current.as_ref().unwrap();
        assert_eq!((current.description.as_str(), current.evidence.len()), ("a medias", 2));
        assert!(tab.dirty);
        receive(&mut tab, finding(2, 0));
        assert_eq!(tab.current.as_ref().unwrap().description, "");
    }

    #[test]
    fn evidence_texts_keep_repeated_headers() {
        let (request, response) = finding(1, 1).evidence[0].texts();
        assert_eq!(request, "GET http://h/\nA: 1\nA: 2");
        assert_eq!(response, "HTTP 200");
    }

    #[test]
    fn renders_every_state() {
        let mut tab = FindingsTab::new();
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.rows = vec![Row { id: 1, title: "x".into(), ..Default::default() }];
        for evidence in [0, 2] {
            receive(&mut tab, finding(1, evidence));
            render(|ui, ctx| tab.ui(ui, ctx));
        }
        tab.on_action(&TabAction::AddFinding {
            title: String::new(),
            target: String::new(),
            evidence: vec![json!({"request_id": 1})],
        });
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.dialog = Dialog::Delete(1, "x".into());
        render(|ui, ctx| tab.ui(ui, ctx));
    }
}
