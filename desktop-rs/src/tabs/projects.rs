//! Tab Projects: crear, activar, eliminar, exportar e importar proyectos, e
//! historial Git del proyecto activo.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;

use egui::RichText;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use crate::api::{ApiClient, ApiError, path_segment};
use crate::bridge::fetch;
use crate::ctx::{AppCtx, ProjectCommand, TabAction};
use crate::models::{GitCommit, ProjectMeta};
use crate::widgets::{Axis, split};

use super::Tab;
use super::collections::{Call, Notice, Rx, confirm, show_notice, take, take_done};

const LIST_WIDTH: f32 = 0.3;

static DATA_REVISION: AtomicU64 = AtomicU64::new(0);

/// Cambia cuando un import modifica los datos del proyecto activo: las tabs
/// que los tienen cargados deben releerlos.
pub(super) fn data_revision() -> u64 {
    DATA_REVISION.load(Ordering::Relaxed)
}

/// Operación en curso; decide el aviso y qué se recarga al terminar.
#[derive(Debug, Clone, PartialEq)]
enum Op {
    Create(String),
    Select(String),
    Delete(String),
    /// Import JSON sobre este proyecto.
    ImportJson(String),
    ImportNew,
    ImportBurp,
    Commit,
}

#[derive(Debug, Clone, PartialEq)]
enum Dialog {
    None,
    New {
        name: String,
        description: String,
    },
    Delete(String),
    /// Fichero ya elegido; falta saber si se combina o se reemplaza.
    ImportMode {
        name: String,
        file: PathBuf,
    },
    PasteBurp(String),
}

/// Origen del XML de Burp.
enum BurpSource {
    File(PathBuf),
    Text(String),
}

pub struct ProjectsTab {
    loaded: Option<Option<String>>,
    list_width: f32,

    projects: Vec<ProjectMeta>,
    projects_rx: Option<Rx<Vec<ProjectMeta>>>,
    selected: Option<String>,

    commits: Vec<GitCommit>,
    commits_rx: Option<Rx<Vec<GitCommit>>>,
    commits_error: Option<String>,
    commit_msg: String,

    op: Option<(Op, Option<Rx<Value>>)>,
    exports: Vec<((), Rx<String>)>,
    /// Orden del menú Archivo (`on_action` no tiene contexto).
    command: Option<ProjectCommand>,
    dialog: Dialog,
    /// XML pegado; se conserva si el import falla.
    burp_xml: String,
    notice: Notice,
}

impl ProjectsTab {
    pub fn new() -> Self {
        Self {
            loaded: None,
            list_width: LIST_WIDTH,
            projects: Vec::new(),
            projects_rx: None,
            selected: None,
            commits: Vec::new(),
            commits_rx: None,
            commits_error: None,
            commit_msg: String::new(),
            op: None,
            exports: Vec::new(),
            command: None,
            dialog: Dialog::None,
            burp_xml: String::new(),
            notice: None,
        }
    }

    // --- Red ---

    fn reload(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.projects_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/projects").await })
        });
        self.commits.clear();
        self.commits_error = None;
        if ctx.current_project.is_some() {
            self.reload_commits(ctx);
        }
    }

    fn reload_commits(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.commits_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/git/history").await })
        });
    }

    fn start<F>(&mut self, ctx: &AppCtx, op: Op, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.op = Some((op, Some(rx)));
        self.notice = None;
        fetch(&ctx.cmd, tx, req);
    }

    fn drain(&mut self, ctx: &AppCtx) {
        if let Some((op, rx)) = &mut self.op {
            let res = take(rx);
            if let Some(res) = res {
                let op = op.clone();
                self.op = None;
                self.on_op(ctx, op, res);
            } else if rx.is_none() {
                self.op = None;
            }
        }
        for (_, res) in take_done(&mut self.exports) {
            self.notice = Some(match res {
                Ok(path) => (format!("Exportado a {path}"), false),
                Err(e) => (format!("No se pudo exportar: {e}"), true),
            });
        }
        match take(&mut self.projects_rx) {
            Some(Ok(list)) => self.set_projects(list),
            Some(Err(e)) => {
                self.notice = Some((format!("Error al cargar proyectos: {e}"), true));
            }
            None => {}
        }
        match take(&mut self.commits_rx) {
            Some(Ok(list)) => self.commits = list,
            Some(Err(e)) => self.commits_error = Some(e),
            None => {}
        }
    }

    /// Conserva la selección si el proyecto sigue; si no, elige el activo.
    fn set_projects(&mut self, list: Vec<ProjectMeta>) {
        self.projects = list;
        if self.selected().is_none() {
            let active = self.projects.iter().find(|p| p.is_current);
            let default = active.or(self.projects.first());
            self.selected = default.map(|p| p.name.clone());
        }
    }

    fn selected(&self) -> Option<&ProjectMeta> {
        self.projects.iter().find(|p| Some(&p.name) == self.selected.as_ref())
    }

    fn on_op(&mut self, ctx: &AppCtx, op: Op, res: Result<Value, String>) {
        self.notice = Some(match &res {
            Ok(v) => (op_message(&op, v), false),
            Err(e) => (e.clone(), true),
        });
        let ok = res.is_ok();
        match op {
            Op::Commit => {
                if ok {
                    self.commit_msg.clear();
                    self.reload_commits(ctx);
                }
                return;
            }
            Op::ImportBurp if ok => {
                self.burp_xml.clear();
                active_data_changed(ctx);
            }
            Op::ImportJson(name)
                if ok && Some(&name) == ctx.current_project.as_ref() =>
            {
                active_data_changed(ctx);
            }
            Op::Create(name) if ok => self.selected = Some(name),
            _ => {}
        }
        ctx.request_projects_refresh();
        self.reload(ctx);
    }

    fn create(&mut self, ctx: &AppCtx, name: String, description: String) {
        self.start(ctx, Op::Create(name.clone()), move |api| {
            Box::pin(async move {
                let body = json!({ "name": name, "description": description });
                api.post::<Value>("/api/projects", &body).await.map_err(|e| {
                    ApiError::Server(format!("No se pudo crear '{name}': {e}"))
                })?;
                select(&api, &name).await.map_err(|e| {
                    ApiError::Server(format!("'{name}' creado, pero sin activar: {e}"))
                })
            })
        });
    }

    fn activate(&mut self, ctx: &AppCtx, name: String) {
        self.start(ctx, Op::Select(name.clone()), move |api| {
            Box::pin(async move { select(&api, &name).await })
        });
    }

    fn commit(&mut self, ctx: &AppCtx) {
        let body = json!({ "message": self.commit_msg.trim() });
        self.start(ctx, Op::Commit, move |api| {
            Box::pin(async move { api.post("/api/git/commit", &body).await })
        });
    }

    // --- Import / export ---

    fn export(&mut self, ctx: &AppCtx, name: &str, burp: bool) {
        let (ext, label, route) = if burp {
            ("xml", "Burp XML", "export-burp")
        } else {
            ("json", "JSON", "export")
        };
        let dialog = rfd::FileDialog::new()
            .set_title("Exportar proyecto")
            .add_filter(label, &[ext])
            .set_file_name(format!("blackwire-{name}.{ext}"));
        let Some(dest) = dialog.save_file() else { return };
        let path = format!("/api/projects/{}/{route}", path_segment(name));
        let (tx, rx) = channel();
        self.exports.push(((), rx));
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move {
                download(&api, &path, &dest).await?;
                Ok(dest.display().to_string())
            })
        });
    }

    fn import_json(&mut self, ctx: &AppCtx, name: String, file: PathBuf, clear: bool) {
        let segment = path_segment(&name);
        let path = format!("/api/projects/{segment}/import?clear_existing={clear}");
        self.start(ctx, Op::ImportJson(name), move |api| {
            Box::pin(async move {
                let data = read_export(file, false).await?;
                upload(&api, &path, "application/json", data).await
            })
        });
    }

    fn import_new(&mut self, ctx: &AppCtx) {
        let title = "Crear proyecto desde export JSON";
        let Some(file) = pick_file(title, "JSON", "json") else { return };
        self.start(ctx, Op::ImportNew, move |api| {
            Box::pin(async move {
                let data = read_export(file, true).await?;
                upload(&api, "/api/projects/import", "application/json", data).await
            })
        });
    }

    fn import_burp(&mut self, ctx: &AppCtx, name: String, source: BurpSource) {
        self.start(ctx, Op::ImportBurp, move |api| {
            Box::pin(async move {
                let xml = match source {
                    BurpSource::Text(xml) => xml,
                    BurpSource::File(file) => {
                        String::from_utf8_lossy(&read_file(file).await?).into_owned()
                    }
                };
                // El backend ignora el nombre de la URL e importa en el activo.
                let current: Value = api.get("/api/projects/current").await?;
                if current["project"] != name.as_str() {
                    let msg = format!("'{name}' ya no es el proyecto activo");
                    return Err(ApiError::Server(msg));
                }
                let path = format!("/api/projects/{}/import-burp", path_segment(&name));
                upload(&api, &path, "text/plain", xml.into_bytes()).await
            })
        });
    }

    /// Orden del menú Archivo, sobre el proyecto activo.
    fn run_command(&mut self, ctx: &AppCtx, command: ProjectCommand) {
        if command == ProjectCommand::New {
            self.dialog = new_dialog();
            return;
        }
        let Some(name) = ctx.current_project.clone() else {
            self.notice = Some(("No hay proyecto activo".into(), true));
            return;
        };
        match command {
            ProjectCommand::New => {}
            ProjectCommand::ExportJson => self.export(ctx, &name, false),
            ProjectCommand::ExportBurp => self.export(ctx, &name, true),
            ProjectCommand::ImportJson => self.ask_import_json(name),
            ProjectCommand::ImportBurp => self.ask_import_burp(ctx, name),
        }
    }

    fn ask_import_json(&mut self, name: String) {
        if let Some(file) = pick_file("Importar JSON", "JSON", "json") {
            self.dialog = Dialog::ImportMode { name, file };
        }
    }

    fn ask_import_burp(&mut self, ctx: &AppCtx, name: String) {
        if let Some(file) = pick_file("Importar Burp XML", "XML", "xml") {
            self.import_burp(ctx, name, BurpSource::File(file));
        }
    }

    // --- UI ---

    fn ui_list(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = self.op.is_none();
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(idle, egui::Button::new("Nuevo proyecto")).clicked() {
                self.dialog = new_dialog();
            }
            let from_file = egui::Button::new("Crear desde archivo…");
            if ui.add_enabled(idle, from_file).clicked() {
                self.import_new(ctx);
            }
        });
        ui.strong("Proyectos");
        let mut activate = None;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            for p in &self.projects {
                let mut text = RichText::new(&p.name);
                if p.is_current {
                    text = RichText::new(format!("✔ {}", p.name))
                        .strong()
                        .color(crate::theme::current().green);
                }
                let resp =
                    ui.selectable_label(Some(&p.name) == self.selected.as_ref(), text);
                if resp.clicked() {
                    self.selected = Some(p.name.clone());
                }
                if resp.double_clicked() && !p.is_current && idle {
                    activate = Some(p.name.clone());
                }
            }
        });
        if let Some(name) = activate {
            self.activate(ctx, name);
        }
    }

    fn ui_detail(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = self.op.is_none();
        match self.selected().cloned() {
            Some(p) => self.ui_project(ui, ctx, &p, idle),
            None if self.projects_rx.is_some() => {
                ui.spinner();
            }
            None => {
                ui.heading("Sin proyectos");
                ui.weak("Crea uno para empezar.");
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Recargar").clicked() {
                self.reload(ctx);
            }
            if !idle || !self.exports.is_empty() {
                ui.spinner();
            }
        });
        ui.separator();
        self.ui_git(ui, ctx, idle);
    }

    fn ui_project(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &AppCtx,
        p: &ProjectMeta,
        idle: bool,
    ) {
        let active = if p.is_current { " (ACTIVO)" } else { "" };
        ui.heading(format!("{}{active}", p.name));
        ui.weak(format!("Creado: {}", short_date(&p.created_at)));
        if p.description.is_empty() {
            ui.weak("Sin descripción");
        } else {
            ui.label(&p.description);
        }
        ui.add_space(6.0);
        let button = |ui: &mut egui::Ui, on: bool, label: &str| {
            ui.add_enabled(on, egui::Button::new(label))
        };
        if button(ui, idle && !p.is_current, "Activar proyecto").clicked() {
            self.activate(ctx, p.name.clone());
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Exportar JSON").clicked() {
                self.export(ctx, &p.name, false);
            }
            if ui.button("Exportar Burp XML").clicked() {
                self.export(ctx, &p.name, true);
            }
        });
        ui.horizontal_wrapped(|ui| {
            if button(ui, idle, "Importar JSON").clicked() {
                self.ask_import_json(p.name.clone());
            }
            let hint = "Activa el proyecto primero";
            let can = idle && p.is_current;
            let file = button(ui, can, "Importar Burp XML");
            if file.on_disabled_hover_text(hint).clicked() {
                self.ask_import_burp(ctx, p.name.clone());
            }
            let paste = button(ui, can, "Pegar Burp XML…");
            if paste.on_disabled_hover_text(hint).clicked() {
                self.dialog = Dialog::PasteBurp(p.name.clone());
            }
        });
        let red = crate::theme::current().red;
        let delete = egui::Button::new(RichText::new("Eliminar proyecto").color(red));
        if ui.add_enabled(idle, delete).clicked() {
            self.dialog = Dialog::Delete(p.name.clone());
        }
    }

    fn ui_git(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, idle: bool) {
        ui.strong("Git");
        if ctx.current_project.is_none() {
            ui.weak("Activa un proyecto para ver su historial de commits.");
            return;
        }
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.commit_msg)
                    .hint_text("Mensaje del commit")
                    .desired_width(320.0),
            );
            let ready = idle && !self.commit_msg.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new("Commit")).clicked() {
                self.commit(ctx);
            }
        });
        if let Some(e) = &self.commits_error {
            ui.colored_label(crate::theme::current().red, e);
        } else if self.commits.is_empty() && self.commits_rx.is_none() {
            ui.weak("Sin commits todavía.");
        }
        let scroll = egui::ScrollArea::vertical().id_salt("git_commits");
        scroll.auto_shrink([false; 2]).show(ui, |ui| {
            for c in &self.commits {
                ui.horizontal(|ui| {
                    let hash = RichText::new(short_hash(&c.hash));
                    ui.monospace(hash.color(crate::theme::current().purple));
                    ui.monospace(&c.message);
                    let when = format!("{} {}", short_date(&c.date), c.author);
                    ui.weak(RichText::new(when).small());
                });
            }
        });
    }

    fn dialogs(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let mut dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        let open = match &mut dialog {
            Dialog::None => return,
            Dialog::New { name, description } => {
                match new_project_dialog(egui_ctx, name, description) {
                    Some(true) => match check_name(name) {
                        Ok(name) => {
                            self.create(ctx, name, description.trim().to_string());
                            false
                        }
                        Err(e) => {
                            self.notice = Some((e, true));
                            true
                        }
                    },
                    answer => answer.is_none(),
                }
            }
            Dialog::Delete(name) => {
                let text = format!(
                    "¿Eliminar el proyecto '{name}' y TODOS sus datos? \
                     Esto no se puede deshacer."
                );
                let answer = confirm(egui_ctx, "Eliminar proyecto", &text, "Eliminar");
                if answer == Some(true) {
                    let path = format!("/api/projects/{}", path_segment(name));
                    self.start(ctx, Op::Delete(name.clone()), move |api| {
                        Box::pin(async move { api.delete(&path).await })
                    });
                }
                answer.is_none()
            }
            Dialog::ImportMode { name, file } => {
                match import_mode_dialog(egui_ctx, name) {
                    ImportChoice::Pending => true,
                    ImportChoice::Cancel => false,
                    ImportChoice::Import { clear } => {
                        self.import_json(ctx, name.clone(), file.clone(), clear);
                        false
                    }
                }
            }
            Dialog::PasteBurp(name) => {
                let answer = paste_dialog(egui_ctx, &mut self.burp_xml);
                if answer == Some(true) {
                    let source = BurpSource::Text(self.burp_xml.clone());
                    self.import_burp(ctx, name.clone(), source);
                }
                answer.is_none()
            }
        };
        if open {
            self.dialog = dialog;
        }
    }
}

/// Avisa a las demás tabs de que cambiaron los datos del proyecto activo.
fn active_data_changed(ctx: &AppCtx) {
    DATA_REVISION.fetch_add(1, Ordering::Relaxed);
    ctx.request_history_refresh();
}

/// Aviso de una operación terminada con éxito.
fn op_message(op: &Op, v: &Value) -> String {
    match op {
        Op::Create(name) => format!("Proyecto '{name}' creado"),
        Op::Select(name) => format!("Proyecto activo: {name}"),
        Op::Delete(name) => format!("Proyecto '{name}' eliminado"),
        Op::ImportJson(_) | Op::ImportNew => {
            let what = if *op == Op::ImportNew {
                "Proyecto importado desde archivo"
            } else {
                "Importado correctamente"
            };
            match v["stats"]["total_requests"].as_i64() {
                Some(n) if n > 0 => format!("{what} ({n} requests)"),
                _ => what.into(),
            }
        }
        Op::ImportBurp => {
            format!("Importados {}/{} requests", v["imported"], v["total"])
        }
        Op::Commit if v["status"] == "committed" => "Commit creado".into(),
        Op::Commit => "No hay cambios que guardar en Git".into(),
    }
}

/// Nombre de proyecto utilizable: el backend lo usa como carpeta sin validarlo.
fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("El nombre del proyecto es obligatorio".into());
    }
    let bad = |c: char| matches!(c, '/' | '\\') || c.is_control();
    if name.contains(bad) || matches!(name, "." | "..") {
        return Err(format!("Nombre de proyecto no válido: '{name}'"));
    }
    Ok(name.to_string())
}

fn pick_file(title: &str, label: &str, ext: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter(label, &[ext])
        .add_filter("Todos", &["*"])
        .pick_file()
}

async fn select(api: &ApiClient, name: &str) -> Result<Value, ApiError> {
    api.post_empty(&format!("/api/projects/{}/select", path_segment(name))).await
}

fn transport(e: impl std::fmt::Display) -> ApiError {
    ApiError::Transport(e.to_string())
}

/// Lee un fichero fuera de los hilos async.
async fn read_file(path: PathBuf) -> Result<Vec<u8>, ApiError> {
    let read = tokio::task::spawn_blocking(move || std::fs::read(path));
    let res = read.await.map_err(transport)?;
    res.map_err(|e| transport(format!("no se pudo leer el archivo: {e}")))
}

/// Lo que se comprueba de un export antes de subirlo, sin cargarlo entero.
#[derive(Deserialize)]
struct ExportHead {
    version: Option<IgnoredAny>,
    data: Option<IgnoredAny>,
    project_name: Option<String>,
}

fn check_export(bytes: &[u8], as_new: bool) -> Result<(), String> {
    let head: ExportHead =
        serde_json::from_slice(bytes).map_err(|e| format!("JSON no válido: {e}"))?;
    if head.version.is_none() || head.data.is_none() {
        return Err("formato de exportación no válido (faltan version/data)".into());
    }
    if as_new {
        let name = head.project_name.ok_or("el archivo no tiene project_name")?;
        check_name(&name)?;
    }
    Ok(())
}

async fn read_export(path: PathBuf, as_new: bool) -> Result<Vec<u8>, ApiError> {
    let bytes = read_file(path).await?;
    let check = tokio::task::spawn_blocking(move || {
        check_export(&bytes, as_new).map(|()| bytes)
    });
    check.await.map_err(transport)?.map_err(ApiError::Decode)
}

/// POST de un fichero, sin el timeout de las llamadas normales: un import
/// grande tarda minutos.
async fn upload(
    api: &ApiClient,
    path: &str,
    content_type: &'static str,
    data: Vec<u8>,
) -> Result<Value, ApiError> {
    let resp = api
        .raw()
        .post(format!("{}{path}", api.base()))
        .header(reqwest::header::CONTENT_TYPE, content_type)
        .body(data)
        .send()
        .await
        .map_err(transport)?;
    let status = resp.status();
    let body = resp.text().await.map_err(transport)?;
    if !status.is_success() {
        return Err(ApiError::Server(error_detail(status.as_u16(), &body)));
    }
    let v: Value =
        serde_json::from_str(&body).map_err(|e| ApiError::Decode(e.to_string()))?;
    match v["error"].as_str() {
        Some(e) => Err(ApiError::Server(e.to_string())),
        None => Ok(v),
    }
}

/// Descarga a un fichero `.part` que se renombra al completarse, para no dejar
/// un export a medias con el nombre bueno.
async fn download(api: &ApiClient, path: &str, dest: &Path) -> Result<(), ApiError> {
    let url = format!("{}{path}", api.base());
    let mut resp = api.raw().get(url).send().await.map_err(transport)?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(ApiError::Server(error_detail(status.as_u16(), &body)));
    }
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let mut write = async || {
        use std::io::Write as _;
        let mut out = std::fs::File::create(&part).map_err(transport)?;
        while let Some(chunk) = resp.chunk().await.map_err(transport)? {
            out.write_all(&chunk).map_err(transport)?;
        }
        std::fs::rename(&part, dest).map_err(transport)
    };
    let res = write().await;
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

/// Mensaje de error del backend (`detail` o `error`), o el código HTTP.
fn error_detail(status: u16, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    match (&v["detail"], &v["error"]) {
        (Value::String(s), _) | (Value::Null, Value::String(s)) => s.clone(),
        (Value::Null, _) => format!("HTTP {status}"),
        (detail, _) => detail.to_string(),
    }
}

fn short_date(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

fn short_hash(hash: &str) -> &str {
    hash.get(..8).unwrap_or(hash)
}

fn new_dialog() -> Dialog {
    Dialog::New { name: String::new(), description: String::new() }
}

/// Fila de botones Aceptar/Cancelar de un diálogo.
fn answer_buttons(ui: &mut egui::Ui, ok: &str, ready: bool) -> Option<bool> {
    let mut answer = None;
    ui.horizontal(|ui| {
        if ui.add_enabled(ready, egui::Button::new(ok)).clicked() {
            answer = Some(true);
        }
        if ui.button("Cancelar").clicked() {
            answer = Some(false);
        }
    });
    answer
}

fn new_project_dialog(
    ctx: &egui::Context,
    name: &mut String,
    description: &mut String,
) -> Option<bool> {
    let modal = egui::Modal::new(egui::Id::new("project_new")).show(ctx, |ui| {
        ui.set_width(340.0);
        ui.heading("Nuevo proyecto");
        for (label, text) in [("Nombre", name), ("Descripción", description)] {
            ui.label(label);
            let edit = egui::TextEdit::singleline(text).desired_width(f32::INFINITY);
            let field = ui.add(edit);
            if label == "Nombre" && ui.memory(|m| m.focused().is_none()) {
                field.request_focus();
            }
        }
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        answer_buttons(ui, "Crear", true).or(enter.then_some(true))
    });
    let closed = modal.should_close().then_some(false);
    modal.inner.or(closed)
}

enum ImportChoice {
    Pending,
    Cancel,
    Import { clear: bool },
}

fn import_mode_dialog(ctx: &egui::Context, name: &str) -> ImportChoice {
    let mut choice = ImportChoice::Pending;
    let modal = egui::Modal::new(egui::Id::new("project_import")).show(ctx, |ui| {
        ui.set_max_width(440.0);
        ui.heading("Importar JSON");
        ui.label(format!(
            "¿Combinar el archivo con los datos de '{name}' o reemplazarlos? \
             Reemplazar borra los datos actuales y no se puede deshacer."
        ));
        ui.horizontal(|ui| {
            if ui.button("Combinar").clicked() {
                choice = ImportChoice::Import { clear: false };
            }
            let replace =
                RichText::new("Reemplazar").color(crate::theme::current().red);
            if ui.button(replace).clicked() {
                choice = ImportChoice::Import { clear: true };
            }
            if ui.button("Cancelar").clicked() {
                choice = ImportChoice::Cancel;
            }
        });
    });
    if modal.should_close() && matches!(choice, ImportChoice::Pending) {
        return ImportChoice::Cancel;
    }
    choice
}

fn paste_dialog(ctx: &egui::Context, xml: &mut String) -> Option<bool> {
    egui::Modal::new(egui::Id::new("project_burp"))
        .show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading("Importar Burp XML");
            ui.weak("Pega el contenido del XML exportado desde Burp Suite:");
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(xml)
                        .font(egui::TextStyle::Monospace)
                        .desired_rows(12)
                        .desired_width(f32::INFINITY),
                );
            });
            answer_buttons(ui, "Importar", !xml.trim().is_empty())
        })
        .inner
}

impl Tab for ProjectsTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if self.loaded.as_ref() != Some(&ctx.current_project) {
            self.loaded = Some(ctx.current_project.clone());
            self.reload(ctx);
        }
        self.drain(ctx);
        if self.op.is_none() {
            if let Some(command) = self.command.take() {
                self.run_command(ctx, command);
            }
        }
    }

    fn on_action(&mut self, action: &TabAction) {
        if let TabAction::Project(command) = action {
            self.command = Some(*command);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        let mut width = self.list_width;
        split(
            ui,
            "projects",
            Axis::Horizontal,
            &mut width,
            LIST_WIDTH,
            180.0,
            |left, right| {
                self.ui_list(left, ctx);
                self.ui_detail(right, ctx);
            },
        );
        self.list_width = width;
        self.dialogs(ui.ctx(), ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::collections::render;

    fn project(name: &str, is_current: bool) -> ProjectMeta {
        ProjectMeta { name: name.into(), is_current, ..Default::default() }
    }

    #[test]
    fn dates_and_hashes_are_shortened() {
        assert_eq!(short_date("2026-10-05T12:34:56"), "2026-10-05");
        assert_eq!(short_date("corto"), "corto");
        assert_eq!(short_hash("abcdef1234567890"), "abcdef12");
        assert_eq!(short_hash("abc"), "abc");
    }

    #[test]
    fn project_names_cannot_escape_the_folder() {
        assert_eq!(check_name(" cliente á "), Ok("cliente á".into()));
        for bad in ["", "  ", "..", ".", "a/b", "../x", "a\\b", "a\nb"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn export_files_are_checked_before_uploading() {
        let ok =
            br#"{"version": "1.1", "project_name": "p", "data": {"requests": []}}"#;
        assert!(check_export(ok, true).is_ok());
        assert!(check_export(br#"{"version": "1", "data": {}}"#, false).is_ok());
        assert!(check_export(br#"{"version": "1", "data": {}}"#, true).is_err());
        assert!(check_export(br#"{"version": "1"}"#, false).is_err());
        assert!(check_export(b"no", false).is_err());
        let escape = br#"{"version": "1", "data": {}, "project_name": "../x"}"#;
        assert!(check_export(escape, true).is_err());
    }

    #[test]
    fn messages() {
        let stats = json!({"stats": {"total_requests": 42}});
        let import = Op::ImportJson("p".into());
        assert_eq!(
            op_message(&import, &stats),
            "Importado correctamente (42 requests)"
        );
        assert_eq!(op_message(&import, &json!({})), "Importado correctamente");
        let burp = json!({"imported": 3, "total": 4});
        assert_eq!(op_message(&Op::ImportBurp, &burp), "Importados 3/4 requests");
    }

    #[test]
    fn backend_errors_are_readable() {
        assert_eq!(error_detail(400, r#"{"detail":"Select first"}"#), "Select first");
        assert_eq!(error_detail(500, r#"{"error":"boom"}"#), "boom");
        assert_eq!(error_detail(502, "<html>"), "HTTP 502");
    }

    #[test]
    fn selection_survives_reloads() {
        let mut tab = ProjectsTab::new();
        tab.set_projects(vec![project("a", false), project("b", true)]);
        assert_eq!(tab.selected.as_deref(), Some("b"));
        tab.selected = Some("a".into());
        tab.set_projects(vec![project("b", true), project("a", false)]);
        assert_eq!(tab.selected.as_deref(), Some("a"));
        tab.set_projects(vec![project("b", true)]);
        assert_eq!(tab.selected.as_deref(), Some("b"));
    }

    #[test]
    fn renders_every_state() {
        let mut tab = ProjectsTab::new();
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.set_projects(vec![project("a", false), project("b", true)]);
        tab.commits = vec![GitCommit::default(), GitCommit::default()];
        render(|ui, ctx| tab.ui(ui, ctx));
        let name = String::from("a");
        for dialog in [
            new_dialog(),
            Dialog::Delete(name.clone()),
            Dialog::ImportMode { name: name.clone(), file: PathBuf::new() },
            Dialog::PasteBurp(name),
        ] {
            tab.dialog = dialog;
            render(|ui, ctx| tab.ui(ui, ctx));
        }
    }
}
