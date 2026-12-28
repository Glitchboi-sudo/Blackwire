//! Tab Extensions: una tarjeta por extensión con su interruptor y su
//! configuración (ui_schema, formulario propio o aviso).
//!
//! La config de una extensión también la cambian otras tabs y el backend (token
//! de webhook.site, reglas de Match & Replace) y el PUT la reemplaza entera: por
//! eso aquí solo se anotan las claves tocadas y al guardar se aplican sobre la
//! config vigente, de un guardado en un guardado por extensión.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::api::{ApiClient, ApiError, path_segment};
use crate::ctx::{AppCtx, TabAction};
use crate::models::{ExtensionMeta, ExtensionsResponse};
use crate::widgets;

use super::Tab;
use super::webhook_site::{WebhookSiteTab, take};

const DEBOUNCE: Duration = Duration::from_millis(400);
const WEBHOOK_HEIGHT: f32 = 480.0;
const TEMPLATE: &str = include_str!("extension_template.py");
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

/// Nombre de extensión para un archivo: el backend ignora los que empiezan por `_`.
fn extension_name(stem: &str) -> String {
    let valid = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
    let name: String = stem.to_ascii_lowercase().chars().map(valid).collect();
    match name.trim_matches('_') {
        "" => "my_extension".into(),
        name => name.into(),
    }
}

/// Plantilla con el nombre de la extensión nueva.
fn template(name: &str) -> String {
    let title: Vec<String> = name
        .split('_')
        .filter(|w| !w.is_empty())
        .map(|w| w[..1].to_ascii_uppercase() + &w[1..])
        .collect();
    TEMPLATE.replace("my_extension", name).replace("My Extension", &title.join(" "))
}

/// Pregunta dónde guardar la extensión nueva y la crea; `None` si se cancela.
fn create_extension(folder: Option<&Path>) -> Option<Result<PathBuf, String>> {
    let mut dialog = rfd::FileDialog::new()
        .set_title("Nueva extensión")
        .add_filter("Python", &["py"])
        .set_file_name("my_extension.py");
    if let Some(folder) = folder {
        dialog = dialog.set_directory(folder);
    }
    let chosen = dialog.save_file()?;
    let name = extension_name(&chosen.file_stem()?.to_string_lossy());
    Some(write_extension(&chosen.with_file_name(format!("{name}.py")), &name))
}

fn write_extension(path: &Path, name: &str) -> Result<PathBuf, String> {
    use std::io::Write as _;
    // El nombre final puede no ser el que confirmó el diálogo: nunca se pisa nada.
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path);
    file.and_then(|mut f| f.write_all(template(name).as_bytes()))
        .map(|()| path.to_path_buf())
        .map_err(|e| format!("No se pudo crear {}: {e}", path.display()))
}

struct Extension {
    meta: ExtensionMeta,
    /// Claves cambiadas sin guardar.
    dirty: Patch,
    edited: Instant,
    saving: Option<(Patch, Rx<Value>)>,
    error: Option<String>,
}

impl Extension {
    fn new(meta: ExtensionMeta) -> Self {
        Self {
            meta,
            dirty: Patch::new(),
            edited: Instant::now(),
            saving: None,
            error: None,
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

    fn list(&self, key: &str) -> Vec<Value> {
        self.meta.config[key].as_array().cloned().unwrap_or_default()
    }

    fn header_ui(&mut self, ui: &mut egui::Ui) {
        let mut toggled = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                let meta = &self.meta;
                let title =
                    if meta.title.is_empty() { &meta.name } else { &meta.title };
                ui.strong(title);
                let description = match meta.description.as_str() {
                    "" => "Sin descripción",
                    d => d,
                };
                ui.label(egui::RichText::new(description).weak().small());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let theme = crate::theme::current();
                let (action, state, color) = if self.meta.enabled {
                    ("Desactivar", "Activa", theme.green)
                } else {
                    ("Activar", "Inactiva", theme.txt3)
                };
                toggled = ui.button(action).clicked();
                ui.colored_label(color, state);
                if self.saving.is_some() {
                    ui.weak("Guardando…");
                }
            });
        });
        if toggled {
            self.set("enabled", json!(!self.meta.enabled));
        }
        let theme = crate::theme::current();
        if let Some(error) = &self.meta.error {
            ui.colored_label(theme.red, format!("No se puede cargar: {error}"));
        } else if self.meta.needs_restart {
            ui.colored_label(
                theme.orange,
                "El archivo cambió: detén e inicia el proxy para usar esta versión.",
            );
        }
        if let Some(error) = self.error.clone() {
            ui.horizontal_wrapped(|ui| {
                let color = crate::theme::current().red;
                ui.colored_label(color, format!("No se pudo guardar: {error}"));
                if ui.button("Reintentar").clicked() {
                    self.error = None;
                }
            });
        }
    }

    fn body_ui(&mut self, ui: &mut egui::Ui) {
        let schema = self.meta.ui_schema.as_ref();
        let fields = schema.and_then(|s| s["fields"].as_array()).cloned();
        if let Some(fields) = fields.filter(|f| !f.is_empty()) {
            let mut config = self.meta.config.as_object().cloned().unwrap_or_default();
            for key in widgets::schema_form(ui, &fields, &mut config) {
                let value = config[&key].clone();
                self.set(&key, value);
            }
            return;
        }
        let edited = match self.meta.name.as_str() {
            "headers_injector" => ("headers", headers_ui(ui, self.list("headers"))),
            "match_replace" => ("rules", rules_ui(ui, self.list("rules"))),
            _ => {
                ui.weak(if self.meta.custom_ui_file.is_some() {
                    "Esta extensión usa una interfaz web que la app nativa no incluye."
                } else {
                    "Sin opciones que configurar."
                });
                return;
            }
        };
        if let (key, Some(list)) = edited {
            self.set(key, Value::Array(list));
        }
    }
}

/// Campo de texto sobre `item[key]`; devuelve `true` si cambió.
fn text_field(
    ui: &mut egui::Ui,
    item: &mut Value,
    key: &str,
    hint: &str,
    width: f32,
) -> bool {
    let mut value = item[key].as_str().unwrap_or_default().to_string();
    let edit = egui::TextEdit::singleline(&mut value).hint_text(hint);
    let changed = ui.add(edit.desired_width(width)).changed();
    if changed {
        item[key] = json!(value);
    }
    changed
}

/// Interruptor sobre `item[key]`.
fn toggle_field(
    ui: &mut egui::Ui,
    item: &mut Value,
    key: &str,
    label: &str,
    hint: &str,
) -> bool {
    let mut on = item[key] == true;
    let text = egui::RichText::new(label).monospace();
    let changed = ui.toggle_value(&mut on, text).on_hover_text(hint).changed();
    if changed {
        item[key] = json!(on);
    }
    changed
}

/// Casilla "activo" (ausente = activo, como en el backend).
fn enabled_field(ui: &mut egui::Ui, item: &mut Value) -> bool {
    let mut on = item["enabled"].as_bool().unwrap_or(true);
    let changed = ui.checkbox(&mut on, "").changed();
    if changed {
        item["enabled"] = json!(on);
    }
    changed
}

fn choice_field(
    ui: &mut egui::Ui,
    item: &mut Value,
    key: &str,
    choices: &[(&str, &str)],
) -> bool {
    let current = item[key].as_str().unwrap_or(choices[0].0).to_string();
    let label = choices.iter().find(|c| c.0 == current).map_or("?", |c| c.1);
    let mut changed = false;
    egui::ComboBox::from_id_salt(key).selected_text(label).show_ui(ui, |ui| {
        for (value, label) in choices {
            if ui.selectable_label(current == *value, *label).clicked() {
                item[key] = json!(value);
                changed = true;
            }
        }
    });
    changed
}

/// Editor de headers_injector; devuelve la lista nueva si cambió.
fn headers_ui(ui: &mut egui::Ui, mut headers: Vec<Value>) -> Option<Vec<Value>> {
    let mut changed = false;
    let mut remove = None;
    ui.horizontal(|ui| {
        ui.strong("Headers personalizados");
        if ui.button("+ Agregar header").clicked() {
            headers.push(json!({"name": "", "value": "", "enabled": true}));
            changed = true;
        }
    });
    if headers.is_empty() {
        ui.weak("Sin headers configurados. Usa \"+ Agregar header\" para crear uno.");
    }
    for (i, header) in headers.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            ui.horizontal(|ui| {
                changed |= enabled_field(ui, header);
                let hint = "Header (ej. X-Custom-Header)";
                changed |= text_field(ui, header, "name", hint, 200.0);
                changed |= text_field(ui, header, "value", "Valor", 200.0);
                if ui.small_button("✕").on_hover_text("Eliminar").clicked() {
                    remove = Some(i);
                }
            });
        });
    }
    if let Some(i) = remove {
        headers.remove(i);
        changed = true;
    }
    if !headers.is_empty() {
        let active = headers.iter().filter(|h| h["enabled"] != false).count();
        ui.weak(format!("{active} de {} headers activos", headers.len()));
    }
    changed.then_some(headers)
}

/// Editor de match_replace; devuelve las reglas nuevas si cambiaron.
fn rules_ui(ui: &mut egui::Ui, mut rules: Vec<Value>) -> Option<Vec<Value>> {
    let mut changed = false;
    let mut remove = None;
    let mut duplicate = None;
    ui.horizontal(|ui| {
        ui.strong(format!("Reglas ({})", rules.len()));
        if ui.button("+ Agregar regla").clicked() {
            rules.push(json!({
                "enabled": true, "when": "request", "target": "url",
                "pattern": "", "replace": "", "regex": false,
                "ignore_case": false, "header": "",
            }));
            changed = true;
        }
    });
    if rules.is_empty() {
        ui.weak("Sin reglas. Usa \"+ Agregar regla\" para crear una.");
    }
    for (i, rule) in rules.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    changed |= rule_scope_ui(ui, i, rule);
                    if ui.small_button("⧉").on_hover_text("Duplicar").clicked() {
                        duplicate = Some(i);
                    }
                    if ui.small_button("✕").on_hover_text("Eliminar").clicked() {
                        remove = Some(i);
                    }
                });
                ui.horizontal(|ui| changed |= rule_text_ui(ui, rule));
            });
        });
    }
    if let Some(i) = remove {
        rules.remove(i);
    } else if let Some(i) = duplicate {
        rules.insert(i + 1, rules[i].clone());
    }
    changed |= remove.is_some() || duplicate.is_some();
    changed.then_some(rules)
}

fn rule_scope_ui(ui: &mut egui::Ui, index: usize, rule: &mut Value) -> bool {
    let theme = crate::theme::current();
    let mut changed = enabled_field(ui, rule);
    let color = match rule["when"].as_str() {
        _ if rule["enabled"] == false => theme.txt3,
        Some("response") => theme.green,
        Some("both") => theme.orange,
        _ => theme.accent,
    };
    ui.colored_label(color, format!("#{}", index + 1));
    changed |= choice_field(
        ui,
        rule,
        "when",
        &[("request", "Petición"), ("response", "Respuesta"), ("both", "Ambas")],
    );
    let targets = [("url", "URL"), ("headers", "Header"), ("body", "Body")];
    changed |= choice_field(ui, rule, "target", &targets);
    if rule["target"] == "headers" {
        changed |= text_field(ui, rule, "header", "Header (vacío = todos)", 150.0);
    }
    changed
}

fn rule_text_ui(ui: &mut egui::Ui, rule: &mut Value) -> bool {
    let width = ((ui.available_width() - 130.0) / 2.0).max(80.0);
    let hint = if rule["regex"] == true { "(regex)" } else { "texto a buscar" };
    let mut changed = text_field(ui, rule, "pattern", hint, width);
    ui.weak("→");
    changed |= text_field(ui, rule, "replace", "reemplazo", width);
    changed |= toggle_field(ui, rule, "regex", ".*", "Expresión regular");
    changed |= toggle_field(ui, rule, "ignore_case", "Aa", "Ignorar mayúsculas");
    changed
}

pub struct ExtensionsTab {
    list: Vec<Extension>,
    list_rx: Option<Rx<ExtensionsResponse>>,
    loaded: bool,
    error: Option<String>,
    project: Option<String>,
    webhook: WebhookSiteTab,
    last_frame: u64,
    /// Carpeta de extensiones en este equipo, si se conoce.
    folder: Option<PathBuf>,
    /// `(mensaje, es_error)`.
    notice: Option<(String, bool)>,
}

impl ExtensionsTab {
    pub fn new() -> Self {
        Self {
            list: Vec::new(),
            list_rx: None,
            loaded: false,
            error: None,
            project: None,
            webhook: WebhookSiteTab::new(),
            last_frame: 0,
            folder: None,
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
            // El escáner de sensibles tiene su propia tab.
            if meta.name == "sensitive" {
                continue;
            }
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
        let webhook = std::mem::replace(&mut self.webhook, WebhookSiteTab::new());
        *self = Self { webhook, project: ctx.current_project.clone(), ..Self::new() };
    }

    fn actions_ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            let create = ui
                .button("Nueva extensión…")
                .on_hover_text("Crea un archivo de ejemplo que ya funciona, para editarlo");
            if create.clicked() {
                match create_extension(self.folder.as_deref()) {
                    Some(Ok(path)) => {
                        self.notice = Some((self.created(&path), false));
                        self.load(ctx);
                    }
                    Some(Err(e)) => self.notice = Some((e, true)),
                    None => {}
                }
            }
            if let Some(folder) = &self.folder {
                let open = ui.button("Abrir carpeta");
                if open.on_hover_text(folder.display().to_string()).clicked() {
                    if let Err(e) = crate::runtime::open_folder(folder) {
                        self.notice =
                            Some((format!("No se pudo abrir la carpeta: {e}"), true));
                    }
                }
            }
            if ui.button("Guía").on_hover_text(GUIDE_URL).clicked() {
                ctx.send_action(TabAction::OpenUrl(GUIDE_URL.into()));
            }
        });
        if let Some((text, error)) = &self.notice {
            let theme = crate::theme::current();
            ui.colored_label(if *error { theme.red } else { theme.green }, text);
        }
    }

    fn created(&self, path: &Path) -> String {
        let shown = path.display();
        match &self.folder {
            Some(folder) if path.parent() == Some(folder) => format!(
                "Creada {shown}. Edítala, inicia (o reinicia) el proxy y actívala aquí."
            ),
            _ => format!(
                "Creada {shown}. Para que aparezca, el archivo debe estar en la carpeta de \
                 extensiones del backend."
            ),
        }
    }

    fn cards(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        for ext in &mut self.list {
            ui.push_id(ext.meta.name.clone(), |ui| {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ext.header_ui(ui);
                    let webhook = ext.meta.name == "webhook_site";
                    if webhook && !ext.meta.enabled {
                        return;
                    }
                    ui.separator();
                    if webhook {
                        let size = egui::vec2(ui.available_width(), WEBHOOK_HEIGHT);
                        let layout = egui::Layout::top_down(egui::Align::Min);
                        ui.allocate_ui_with_layout(size, layout, |ui| {
                            self.webhook.ui(ui, ctx);
                        });
                    } else {
                        ext.body_ui(ui);
                    }
                });
            });
            ui.add_space(10.0);
        }
    }
}

impl Tab for ExtensionsTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if ctx.current_project != self.project {
            self.change_project(ctx);
        }
        self.webhook.tick(ctx);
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
        ui.label(
            "Programas en Python que leen o modifican lo que pasa por el proxy. Actívalas \
             y ajusta sus opciones: se guardan solas y se aplican al siguiente request. No \
             afectan a lo que envían Repeater, Intruder y las demás herramientas.",
        );
        self.actions_ui(ui, ctx);
        if let Some(e) = &self.error {
            ui.colored_label(crate::theme::current().red, e);
        }
        ui.separator();
        if self.project.is_none() {
            ui.weak("Selecciona un proyecto para administrar extensiones.");
        } else if self.loaded && self.list.is_empty() {
            ui.weak("No hay extensiones instaladas.");
        }
        if self.list.iter().any(|e| !e.dirty.is_empty()) {
            ui.ctx().request_repaint_after(DEBOUNCE);
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| self.cards(ui, ctx));
    }
}

#[cfg(test)]
mod tests {
    use super::super::webhook_site::testing::render;
    use super::*;

    fn meta(config: Value) -> ExtensionMeta {
        let name = "webhook_site".to_string();
        let enabled = config["enabled"] == true;
        ExtensionMeta { name, enabled, config, ..Default::default() }
    }

    #[test]
    fn new_extension_takes_its_name_from_the_file() {
        for (stem, name) in [
            ("Mi Filtro-2", "mi_filtro_2"),
            ("_oculta", "oculta"),
            ("ñ", "my_extension"),
            ("ok", "ok"),
        ] {
            assert_eq!(extension_name(stem), name);
        }
        let code = template("mi_filtro");
        assert_eq!(code.matches("\"mi_filtro\"").count(), 2, "META y clase");
        assert!(code.contains("\"title\": \"Mi Filtro\""));
        assert!(!code.contains("my_extension"));
    }

    #[test]
    fn creating_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.py");
        write_extension(&path, "a").unwrap();
        std::fs::write(&path, "mía").unwrap();
        assert!(write_extension(&path, "a").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mía");
    }

    /// La configuración se ve antes de activar, y los problemas también.
    #[test]
    fn inactive_cards_show_their_settings_and_problems() {
        let schema = json!({"fields": [{"name": "a", "label": "Espera", "type": "text"}]});
        let off = ExtensionMeta {
            name: "a".into(),
            ui_schema: Some(schema),
            needs_restart: true,
            ..Default::default()
        };
        let broken = ExtensionMeta {
            name: "b".into(),
            error: Some("SyntaxError".into()),
            ..Default::default()
        };
        let mut tab = ExtensionsTab::new();
        tab.on_list(vec![off, broken]);
        let text = render(&mut tab);
        for expected in ["Inactiva", "Activar", "Espera", "inicia el proxy", "SyntaxError"] {
            assert!(text.contains(expected), "{expected}:\n{text}");
        }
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
    fn renders_every_kind_of_card() {
        let ext = |name: &str, config: Value, schema: Option<Value>| ExtensionMeta {
            name: name.into(),
            enabled: true,
            config,
            ui_schema: schema,
            ..Default::default()
        };
        let rule = json!({"target": "headers", "pattern": "p"});
        let header = json!({"name": "X-A", "value": "1"});
        let schema = json!({"fields": [
            {"name": "delay_ms", "label": "Espera", "type": "number", "default": 500},
            {"name": "apply_to", "type": "select", "options": ["todo"]},
        ]});
        let mut tab = ExtensionsTab::new();
        tab.on_list(vec![
            ext("headers_injector", json!({"headers": [header, header]}), None),
            ext("match_replace", json!({"rules": [rule, rule]}), None),
            ext("rate_limiter", json!({}), Some(schema)),
            ext("webhook_site", json!({}), None),
            ext("sensitive", json!({}), None),
        ]);
        let text = render(&mut tab);
        for expected in ["2 de 2 headers", "Reglas (2)", "500", "Crear URL"] {
            assert!(text.contains(expected), "{expected}:\n{text}");
        }
        // Mostrar un valor por defecto no es editarlo.
        assert!(tab.list.iter().all(|e| e.dirty.is_empty()));
        assert_eq!(tab.list.len(), 4);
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
