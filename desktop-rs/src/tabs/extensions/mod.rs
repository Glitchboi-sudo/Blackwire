//! Tab Extensions: los addons instalados, cada uno con su interruptor, su formulario y
//! su depuración, y el catálogo del que se instalan.
//!
//! La config de un addon también la pueden cambiar otros y el PUT la reemplaza entera:
//! por eso aquí solo se anotan las claves tocadas y al guardar se aplican sobre la
//! config vigente, de un guardado en un guardado por addon.

pub mod actions;
mod catalog;
mod debug;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::api::{ApiClient, ApiError, path_segment};
use crate::ctx::{AppCtx, TabAction};
use crate::models::{ExtensionMeta, ExtensionsResponse};
use crate::widgets;

use super::Tab;
use super::collections::{Notice, confirm, show_notice, take};
use actions::{AddonAction, Runs};
use catalog::Catalog;
use debug::Debug;

const DEBOUNCE: Duration = Duration::from_millis(400);
const TEMPLATE: &str = include_str!("../addon_template.py");
const GUIDE_URL: &str =
    "https://github.com/Glitchboi-sudo/Blackwire/wiki/07-Sistema-de-Extensiones";

type Patch = Map<String, Value>;
type Rx<T> = Receiver<Result<T, String>>;

/// Aplica `patch` sobre la config vigente del proyecto y la guarda.
async fn save_patch(
    api: ApiClient,
    project: String,
    name: String,
    patch: Patch,
) -> Result<Value, ApiError> {
    let current: Value = api.get("/api/projects/current").await?;
    if current["project"] != project.as_str() {
        return Err(ApiError::Server("el proyecto activo cambió; no se guardó".into()));
    }
    let config = merged(&current["config"]["extensions"][&name], &patch);
    api.put(&format!("/api/extensions/{}", path_segment(&name)), &config).await
}

fn merged(config: &Value, patch: &Patch) -> Value {
    let mut config = config.as_object().cloned().unwrap_or_default();
    config.extend(patch.clone());
    Value::Object(config)
}

/// Nombre de carpeta para un addon: el catálogo solo admite estos caracteres.
fn addon_id(name: &str) -> Option<String> {
    let valid = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
    let id: String = name.trim().to_ascii_lowercase().chars().map(valid).collect();
    let id = id.trim_matches('_');
    let ok = id.len() > 1 && id.starts_with(|c: char| c.is_ascii_lowercase());
    ok.then(|| id.chars().take(64).collect())
}

/// Crea un addon de ejemplo, con la misma forma que los del catálogo.
fn create_addon(folder: &Path, name: &str) -> Result<PathBuf, String> {
    let id = addon_id(name).ok_or("El nombre debe empezar por una letra")?;
    let dir = folder.join(&id);
    let manifest = json!({
        "id": id, "name": name.trim(), "version": "1.0.0",
        "description": "Describe aquí qué hace.", "author": "", "license": "GPL-3.0",
        "tags": [], "min_blackwire": env!("CARGO_PKG_VERSION"),
    });
    let manifest = serde_json::to_string_pretty(&manifest).unwrap_or_default();
    let write = || {
        if folder.join(format!("{id}.py")).exists() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        // Falla si ya existe: nunca se pisa nada.
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join("main.py"), TEMPLATE.replace("My Addon", name.trim()))?;
        std::fs::write(dir.join("README.md"), format!("# {}\n", name.trim()))?;
        // El último: sin él, el proxy aún no lo ve.
        std::fs::write(dir.join("addon.json"), manifest + "\n")
    };
    write().map(|()| dir.clone()).map_err(|e: std::io::Error| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!("Ya tienes un addon «{id}»"),
        _ => format!("No se pudo crear {}: {e}", dir.display()),
    })
}

struct Extension {
    meta: ExtensionMeta,
    /// Claves cambiadas sin guardar.
    dirty: Patch,
    edited: Instant,
    saving: Option<(Patch, Rx<Value>)>,
    error: Option<String>,
    debug: Option<Debug>,
}

/// Lo que se pulsó en una tarjeta y no puede resolver ella misma.
enum Click {
    Update,
    Remove,
    Folder,
}

impl Extension {
    fn new(meta: ExtensionMeta) -> Self {
        Self {
            meta,
            dirty: Patch::new(),
            edited: Instant::now(),
            saving: None,
            error: None,
            debug: None,
        }
    }

    fn set(&mut self, key: &str, value: Value) {
        if !self.meta.config.is_object() {
            self.meta.config = json!({});
        }
        if key == "enabled" {
            self.meta.enabled = value == true;
        }
        self.meta.config[key] = value.clone();
        self.dirty.insert(key.into(), value);
        self.edited = Instant::now();
        self.error = None;
    }

    /// Adopta lo que llega del backend sin perder lo que aún no se guardó.
    fn update(&mut self, meta: ExtensionMeta) {
        self.meta = meta;
        let mut local = self.saving.as_ref().map(|s| s.0.clone()).unwrap_or_default();
        local.extend(self.dirty.clone());
        self.meta.config = merged(&self.meta.config, &local);
        self.meta.enabled = self.meta.config["enabled"] == true;
    }

    fn on_saved(&mut self, patch: Patch, result: Result<Value, String>) {
        let Err(e) = result else { return };
        // Lo editado mientras tanto es más reciente que lo que falló.
        let newer = std::mem::replace(&mut self.dirty, patch);
        self.dirty.extend(newer);
        self.error = Some(e);
    }

    /// Recoge el guardado en curso y lanza el siguiente si toca.
    fn poll(&mut self, ctx: &AppCtx, project: &str) {
        if let Some((patch, rx)) = self.saving.take() {
            let mut slot = Some(rx);
            match take(&mut slot) {
                Some(result) => self.on_saved(patch, result),
                None => match slot {
                    Some(rx) => self.saving = Some((patch, rx)),
                    None => self.on_saved(patch, Err("guardado interrumpido".into())),
                },
            }
        }
        // Tras un error se espera a que el usuario edite o reintente.
        let ready = !self.dirty.is_empty() && self.edited.elapsed() >= DEBOUNCE;
        if !ready || self.saving.is_some() || self.error.is_some() {
            return;
        }
        let patch = std::mem::take(&mut self.dirty);
        let (tx, rx) = channel();
        let (project, name) = (project.to_string(), self.meta.name.clone());
        let body = patch.clone();
        crate::bridge::fetch(&ctx.cmd, tx, move |api| {
            Box::pin(save_patch(api, project, name, body))
        });
        self.saving = Some((patch, rx));
    }

    fn title(&self) -> &str {
        if self.meta.title.is_empty() { &self.meta.name } else { &self.meta.title }
    }

    fn header_ui(&mut self, ui: &mut egui::Ui, update: Option<&str>) -> Option<Click> {
        let (mut toggled, mut click) = (false, None);
        let theme = crate::theme::current();
        ui.horizontal(|ui| {
            ui.strong(self.title());
            if !self.meta.version.is_empty() {
                ui.weak(&self.meta.version).on_hover_text(&self.meta.author);
            }
            let (origin, hint) = match self.meta.local.as_str() {
                "catalog" => ("", ""),
                "modified" => ("modificado", "Lo instalaste del catálogo y lo cambiaste"),
                _ => ("propio", "No viene del catálogo"),
            };
            if !origin.is_empty() {
                ui.label(egui::RichText::new(origin).small().color(theme.orange))
                    .on_hover_text(hint);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (action, state, color) = if self.meta.enabled {
                    ("Desactivar", "Activo", theme.green)
                } else {
                    ("Activar", "Inactivo", theme.txt3)
                };
                ui.menu_button("⋯", |ui| {
                    for (label, action) in [
                        ("Abrir carpeta", Click::Folder),
                        ("Desinstalar…", Click::Remove),
                    ] {
                        if ui.button(label).clicked() {
                            click = Some(action);
                            ui.close();
                        }
                    }
                });
                toggled = ui.button(action).clicked();
                let mut open = self.debug.is_some();
                if ui.toggle_value(&mut open, "Depurar").clicked() {
                    self.debug = open.then(|| Debug::new(&self.meta.name));
                }
                if let Some(version) = update {
                    let text = format!("Actualizar a {version}");
                    if ui.button(egui::RichText::new(text).color(theme.accent)).clicked() {
                        click = Some(Click::Update);
                    }
                }
                ui.colored_label(color, state);
                if self.saving.is_some() {
                    ui.weak("Guardando…");
                }
            });
        });
        if !self.meta.description.is_empty() {
            ui.label(egui::RichText::new(&self.meta.description).weak().small());
        }
        if toggled {
            self.set("enabled", json!(!self.meta.enabled));
        }
        if let Some(error) = &self.meta.error {
            ui.colored_label(theme.red, format!("No se puede cargar: {error}"));
        }
        if self.meta.replaceable {
            ui.colored_label(
                theme.orange,
                "Es la copia de una versión anterior: instálala desde el catálogo para \
                 actualizarla y ver sus opciones. Su configuración se conserva.",
            );
        }
        if let Some(error) = self.error.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(theme.red, format!("No se pudo guardar: {error}"));
                if ui.button("Reintentar").clicked() {
                    self.error = None;
                }
            });
        }
        click
    }

    fn body_ui(&mut self, ui: &mut egui::Ui) {
        let schema = self.meta.ui_schema.as_ref();
        let fields = schema.and_then(|s| s["fields"].as_array()).cloned();
        let Some(fields) = fields.filter(|f| !f.is_empty()) else { return };
        ui.separator();
        let mut config = self.meta.config.as_object().cloned().unwrap_or_default();
        for key in widgets::schema_form(ui, &fields, &mut config) {
            let value = config[&key].clone();
            self.set(&key, value);
        }
    }

    fn actions(&self) -> impl Iterator<Item = AddonAction> + '_ {
        let list = self.meta.actions.iter().filter(|_| self.meta.enabled);
        list.filter_map(|a| {
            let id = a["id"].as_str()?;
            Some(AddonAction {
                addon: self.meta.name.clone(),
                title: self.title().into(),
                id: id.into(),
                label: a["label"].as_str().unwrap_or(id).into(),
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Installed,
    Catalog,
}

enum Dialog {
    None,
    New(String),
    /// id, título y si hay código del usuario.
    Remove(String, String, bool),
}

pub struct ExtensionsTab {
    list: Vec<Extension>,
    list_rx: Option<Rx<ExtensionsResponse>>,
    loaded: bool,
    error: Option<String>,
    project: Option<String>,
    last_frame: u64,
    /// Carpeta de addons en este equipo, si se conoce.
    folder: Option<PathBuf>,
    view: View,
    catalog: Catalog,
    /// Instalar o desinstalar, y el mensaje para cuando termine.
    change: Option<(String, Option<Rx<Value>>)>,
    runs: Runs,
    dialog: Dialog,
    notice: Notice,
}

impl ExtensionsTab {
    pub fn new() -> Self {
        Self {
            list: Vec::new(),
            list_rx: None,
            loaded: false,
            error: None,
            project: None,
            last_frame: 0,
            folder: None,
            view: View::Installed,
            catalog: Catalog::default(),
            change: None,
            runs: Runs::default(),
            dialog: Dialog::None,
            notice: None,
        }
    }

    fn load(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.list_rx = Some(rx);
        crate::bridge::fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/extensions").await })
        });
    }

    fn on_list(&mut self, metas: Vec<ExtensionMeta>) {
        let mut old = std::mem::take(&mut self.list);
        for meta in metas {
            let ext = match old.iter().position(|e| e.meta.name == meta.name) {
                Some(i) => {
                    let mut ext = old.swap_remove(i);
                    ext.update(meta);
                    ext
                }
                None => Extension::new(meta),
            };
            self.list.push(ext);
        }
    }

    fn change_project(&mut self, ctx: &AppCtx) {
        if self.list.iter().any(|e| !e.dirty.is_empty()) {
            ctx.notify(
                "Extensions: quedaron cambios sin guardar del proyecto anterior",
            );
        }
        self.list.clear();
        self.loaded = false;
        self.error = None;
        self.project = ctx.current_project.clone();
        // Aunque no se abra esta página: el historial muestra las acciones.
        if self.project.is_some() {
            self.load(ctx);
        }
    }

    fn change<F>(&mut self, ctx: &AppCtx, done: String, req: F)
    where
        F: FnOnce(ApiClient) -> super::collections::Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.change = Some((done, Some(rx)));
        crate::bridge::fetch(&ctx.cmd, tx, req);
    }

    fn install(&mut self, ctx: &AppCtx, id: &str) {
        let path = format!("/api/addons/{}/install", path_segment(id));
        self.change(ctx, format!("«{id}» instalado"), move |api| {
            Box::pin(async move { api.post_empty(&path).await })
        });
    }

    fn uninstall(&mut self, ctx: &AppCtx, id: &str) {
        let path = format!("/api/addons/{}", path_segment(id));
        self.change(ctx, format!("«{id}» desinstalado"), move |api| {
            Box::pin(async move { api.delete(&path).await })
        });
    }

    fn poll_change(&mut self, ctx: &AppCtx) {
        let Some((done, rx)) = &mut self.change else { return };
        let result = match take(rx) {
            Some(result) => result,
            None if rx.is_none() => Err("operación interrumpida".into()),
            None => return,
        };
        self.notice = Some(match result {
            Ok(v) => match v["kept"].as_str() {
                Some(kept) => {
                    (format!("{done}. Tu versión anterior quedó en {kept}"), false)
                }
                None if v["status"] == "installed" => {
                    (format!("{done}: actívalo en Instalados"), false)
                }
                None => (done.clone(), false),
            },
            Err(e) => (e, true),
        });
        self.change = None;
        self.load(ctx);
        self.catalog.load(ctx, false);
    }

    fn open_folder(&mut self, folder: &Path) {
        if let Err(e) = crate::runtime::open_folder(folder) {
            self.notice = Some((format!("No se pudo abrir la carpeta: {e}"), true));
        }
    }

    fn actions_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            let updates = self.catalog.updates();
            let catalog = match updates {
                0 => "Catálogo".into(),
                n => format!("Catálogo ({n} por actualizar)"),
            };
            let installed = format!("Instalados ({})", self.list.len());
            ui.selectable_value(&mut self.view, View::Installed, installed);
            ui.selectable_value(&mut self.view, View::Catalog, catalog);
            ui.separator();
            let create = ui.add_enabled(self.folder.is_some(), egui::Button::new("Nuevo…"));
            let create = create
                .on_hover_text("Crea un addon de ejemplo que ya funciona, para editarlo")
                .on_disabled_hover_text("La carpeta de addons no está en este equipo");
            if create.clicked() {
                self.dialog = Dialog::New(String::new());
            }
            if let Some(folder) = self.folder.clone() {
                let open = ui.button("Abrir carpeta");
                if open.on_hover_text(folder.display().to_string()).clicked() {
                    self.open_folder(&folder);
                }
            }
            if ui.button("Guía").on_hover_text(GUIDE_URL).clicked() {
                ctx.send_action(TabAction::OpenUrl(GUIDE_URL.into()));
            }
            if self.change.is_some() {
                ui.spinner();
            }
        });
        show_notice(ui, &mut self.notice);
    }

    fn installed_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.weak(
            "Actúan en lo que pasa por el proxy, no en lo que envían Repeater, Intruder y \
             las demás herramientas. Las opciones se guardan solas, por proyecto.",
        );
        if self.loaded && self.list.is_empty() {
            ui.label("No hay addons instalados. Elige uno del catálogo o crea el tuyo.");
        }
        let mut click = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (i, ext) in self.list.iter_mut().enumerate() {
                ui.push_id(ext.meta.name.clone(), |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let update = self.catalog.update_for(&ext.meta.id);
                        if let Some(action) = ext.header_ui(ui, update) {
                            click = Some((i, action));
                        }
                        ext.body_ui(ui);
                        if let Some(debug) = &mut ext.debug {
                            ui.separator();
                            debug.ui(ui, ctx);
                        }
                    });
                });
                ui.add_space(8.0);
            }
        });
        let Some((i, action)) = click else { return };
        let ext = &self.list[i];
        let (id, title) = (ext.meta.id.clone(), ext.title().to_string());
        match action {
            Click::Update => self.install(ctx, &id),
            Click::Remove => {
                let own = ext.meta.local != "catalog";
                self.dialog = Dialog::Remove(id, title, own);
            }
            Click::Folder => {
                if let Some(folder) = self.folder.clone() {
                    let own = folder.join(&id);
                    self.open_folder(if own.is_dir() { &own } else { &folder });
                }
            }
        }
    }

    fn dialogs(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let answer = match &mut self.dialog {
            Dialog::None => return,
            Dialog::New(name) => new_dialog(egui_ctx, name),
            Dialog::Remove(_, title, own) => confirm(
                egui_ctx,
                "Desinstalar addon",
                &if *own {
                    format!("«{title}» tiene código tuyo: se moverá a .trash, dentro de la \
                             carpeta de addons.")
                } else {
                    format!("¿Desinstalar «{title}»? Su configuración se conserva.")
                },
                "Desinstalar",
            ),
        };
        let Some(accepted) = answer else { return };
        let dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        match dialog {
            Dialog::New(name) if accepted => {
                let Some(folder) = self.folder.clone() else { return };
                self.notice = Some(match create_addon(&folder, &name) {
                    Ok(dir) => {
                        self.view = View::Installed;
                        self.load(ctx);
                        self.open_folder(&dir);
                        let shown = dir.display();
                        (format!("Creado en {shown}. Edita main.py y actívalo."), false)
                    }
                    Err(e) => (e, true),
                });
            }
            Dialog::Remove(id, ..) if accepted => self.uninstall(ctx, &id),
            _ => {}
        }
    }

    /// Ventanas que se ven desde cualquier página.
    pub fn overlay(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        self.runs.overlay(egui_ctx, ctx);
    }
}

fn new_dialog(ctx: &egui::Context, name: &mut String) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new("addon_new")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.heading("Nuevo addon");
        let edit = egui::TextEdit::singleline(name)
            .hint_text("Nombre")
            .desired_width(f32::INFINITY);
        ui.add(edit).request_focus();
        let id = addon_id(name);
        ui.weak(match &id {
            Some(id) => format!("Carpeta: {id}"),
            None => "Debe empezar por una letra".into(),
        });
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        ui.horizontal(|ui| {
            let ok = ui.add_enabled(id.is_some(), egui::Button::new("Crear")).clicked();
            if ok || (enter && id.is_some()) {
                answer = Some(true);
            }
            if ui.button("Cancelar").clicked() {
                answer = Some(false);
            }
        });
    });
    answer.or_else(|| modal.should_close().then_some(false))
}

impl Tab for ExtensionsTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if ctx.current_project != self.project {
            self.change_project(ctx);
        }
        self.catalog.tick();
        self.runs.tick(ctx);
        self.poll_change(ctx);
        match take(&mut self.list_rx) {
            Some(Ok(r)) => {
                self.loaded = true;
                self.error = None;
                self.folder = crate::runtime::extensions_dir(&r.folder);
                self.on_list(r.extensions);
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        // También con la tab oculta: salir no debe perder lo escrito.
        if let Some(project) = &self.project {
            for ext in &mut self.list {
                ext.poll(ctx, project);
            }
        }
        actions::publish(self.list.iter().flat_map(Extension::actions).collect());
    }

    fn on_action(&mut self, action: &TabAction) {
        if let TabAction::RunAddon { action, request } = action {
            self.runs.queue(action.clone(), *request);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let frame = ui.ctx().cumulative_frame_nr();
        let shown = self.last_frame == 0 || frame > self.last_frame + 1;
        self.last_frame = frame.max(1);
        ui.horizontal(|ui| {
            ui.heading("Extensions");
            // Al reaparecer se relee: otras tabs también cambian estas configs.
            let reload = ui.button("↻ Recargar").clicked();
            if (reload || shown) && self.project.is_some() {
                self.load(ctx);
            }
        });
        self.actions_ui(ui, ctx);
        if let Some(e) = &self.error {
            ui.colored_label(crate::theme::current().red, e);
        }
        ui.separator();
        if self.list.iter().any(|e| !e.dirty.is_empty()) {
            ui.ctx().request_repaint_after(DEBOUNCE);
        }
        match self.view {
            View::Installed if self.project.is_none() => {
                ui.weak("Selecciona un proyecto para administrar los addons.");
            }
            View::Installed => self.installed_ui(ui, ctx),
            View::Catalog => {
                let install = self.catalog.ui(ui, ctx, self.change.is_some());
                if let Some(id) = install {
                    self.install(ctx, &id);
                }
            }
        }
        self.dialogs(ui.ctx(), ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::super::webhook_site::testing::render;
    use super::*;

    fn meta(config: Value) -> ExtensionMeta {
        let name = "a".to_string();
        let enabled = config["enabled"] == true;
        ExtensionMeta { name, enabled, config, ..Default::default() }
    }

    #[test]
    fn a_new_addon_has_the_shape_of_the_catalog() {
        for (name, id) in [
            ("Mi Filtro-2", Some("mi_filtro_2")),
            (" _oculta ", Some("oculta")),
            ("2fa", None),
            ("ñ", None),
        ] {
            assert_eq!(addon_id(name).as_deref(), id, "{name}");
        }
        let root = tempfile::tempdir().unwrap();
        let dir = create_addon(root.path(), "Mi Filtro").unwrap();
        let text = std::fs::read_to_string(dir.join("addon.json")).unwrap();
        let manifest: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((&manifest["id"], &manifest["name"]), (&json!("mi_filtro"), &json!("Mi Filtro")));
        std::fs::write(dir.join("main.py"), "mío").unwrap();
        assert!(create_addon(root.path(), "mi filtro").is_err(), "no se pisa");
        assert_eq!(std::fs::read_to_string(dir.join("main.py")).unwrap(), "mío");
        std::fs::write(root.path().join("otro.py"), "").unwrap();
        assert!(create_addon(root.path(), "otro").is_err());
    }

    /// La configuración se ve antes de activar, y los problemas también.
    #[test]
    fn inactive_cards_show_their_settings_and_problems() {
        let schema = json!({"fields": [{"name": "a", "label": "Espera", "type": "text"}]});
        let off = ExtensionMeta {
            name: "a".into(),
            version: "1.2.3".into(),
            local: "modified".into(),
            ui_schema: Some(schema),
            replaceable: true,
            ..Default::default()
        };
        let broken = ExtensionMeta {
            name: "b".into(),
            error: Some("SyntaxError".into()),
            ..Default::default()
        };
        let mut tab = ExtensionsTab::new();
        tab.project = Some("p".into());
        tab.on_list(vec![off, broken]);
        tab.list[1].debug = Some(Debug::new("b"));
        let text = render(&mut tab);
        for expected in ["Inactivo", "Activar", "Espera", "1.2.3", "modificado", "catálogo para",
            "SyntaxError", "Probar con el request"]
        {
            assert!(text.contains(expected), "{expected}:\n{text}");
        }
    }

    #[test]
    fn only_active_addons_add_actions() {
        let meta = |enabled| ExtensionMeta {
            name: "a".into(),
            title: "A".into(),
            enabled,
            actions: vec![json!({"id": "x", "label": "Hacer"}), json!({"label": "sin id"})],
            ..Default::default()
        };
        assert_eq!(Extension::new(meta(false)).actions().count(), 0);
        let on = Extension::new(meta(true));
        let labels: Vec<_> = on.actions().map(|a| (a.title, a.label)).collect();
        assert_eq!(labels, [("A".to_string(), "Hacer".to_string())]);
    }

    /// Regresión: alternar la extensión devolvía el token y la clave antiguos.
    #[test]
    fn saving_only_touches_the_changed_keys() {
        let mut ext =
            Extension::new(meta(json!({"enabled": false, "token_id": "viejo"})));
        ext.set("enabled", json!(true));
        assert!(ext.meta.enabled);
        let live = json!({"enabled": false, "token_id": "nuevo", "api_key": "k"});
        assert_eq!(
            merged(&live, &ext.dirty),
            json!({"enabled": true, "token_id": "nuevo", "api_key": "k"})
        );
        assert_eq!(merged(&Value::Null, &ext.dirty), json!({"enabled": true}));
    }

    #[test]
    fn renders_every_kind_of_field() {
        let schema = json!({"fields": [
            {"type": "note", "label": "Una nota"},
            {"name": "delay_ms", "label": "Espera", "type": "number", "default": 500},
            {"name": "apply_to", "type": "select", "options": ["todo"]},
            {"name": "headers", "label": "Cabeceras", "type": "list", "add": "Otra", "fields": [
                {"name": "enabled", "type": "checkbox", "default": true},
                {"name": "name", "type": "text", "placeholder": "X-A"},
                {"name": "n", "type": "number", "label": "Veces"},
            ]},
            {"name": "oculto", "label": "Oculto", "show_if": {"delay_ms": 1}},
        ]});
        let mut tab = ExtensionsTab::new();
        tab.project = Some("p".into());
        tab.on_list(vec![ExtensionMeta {
            name: "a".into(),
            config: json!({"headers": [{"name": "X-1"}, {"name": "X-2"}]}),
            ui_schema: Some(schema),
            ..Default::default()
        }]);
        let text = render(&mut tab);
        for expected in ["Una nota", "500", "X-1", "X-2", "Veces", "Otra"] {
            assert!(text.contains(expected), "{expected}:\n{text}");
        }
        assert!(!text.contains("Oculto"));
        // Mostrar un valor por defecto no es editarlo.
        assert!(tab.list.iter().all(|e| e.dirty.is_empty()));
    }

    #[test]
    fn renders_the_catalog_and_dialogs() {
        let mut tab = ExtensionsTab::new();
        tab.view = View::Catalog;
        assert!(render(&mut tab).contains("Lee el código"));
        for dialog in
            [Dialog::New("a".into()), Dialog::Remove("a".into(), "A".into(), true)]
        {
            tab.dialog = dialog;
            render(&mut tab);
        }
    }

    #[test]
    fn reload_keeps_unsaved_edits() {
        let mut ext = Extension::new(meta(json!({"enabled": true, "a": 1, "b": 1})));
        let (_tx, rx) = channel();
        ext.set("a", json!(2));
        ext.saving = Some((std::mem::take(&mut ext.dirty), rx));
        ext.set("b", json!(2));
        ext.update(meta(json!({"enabled": true, "a": 1, "b": 1, "c": 9})));
        assert_eq!(ext.meta.config, json!({"enabled": true, "a": 2, "b": 2, "c": 9}));
    }

    #[test]
    fn failed_save_is_kept_and_newer_edits_win() {
        let mut ext = Extension::new(meta(json!({})));
        ext.set("a", json!("nuevo"));
        let patch = json!({"a": "viejo", "b": 1}).as_object().unwrap().clone();
        ext.on_saved(patch, Err("HTTP 500".into()));
        assert_eq!(ext.dirty["a"], "nuevo");
        assert_eq!(ext.dirty["b"], 1);
        assert_eq!(ext.error.as_deref(), Some("HTTP 500"));
    }
}
