//! Catálogo de addons: buscar, leer el código, instalar y actualizar.

use std::sync::mpsc::channel;

use serde_json::Value;

use crate::api::path_segment;
use crate::ctx::{AppCtx, TabAction};
use crate::models::{CatalogAddon, CatalogResponse};
use crate::widgets::{CodeEditor, Highlight};

use super::super::collections::{Rx, take};

/// Archivos de un addon, para leerlos antes de instalarlo.
struct Code {
    addon: CatalogAddon,
    files: Vec<(String, String)>,
    shown: usize,
}

/// Lo que se pulsó en una tarjeta.
enum Click {
    Code,
    Install,
    Homepage,
}

#[derive(Default)]
pub struct Catalog {
    data: Option<CatalogResponse>,
    data_rx: Option<Rx<CatalogResponse>>,
    error: Option<String>,
    search: String,
    code: Option<Code>,
    code_rx: Option<(CatalogAddon, Option<Rx<Value>>)>,
}

impl Catalog {
    pub fn load(&mut self, ctx: &AppCtx, refresh: bool) {
        let (tx, rx) = channel();
        self.data_rx = Some(rx);
        let path = format!("/api/addons/catalog?refresh={refresh}");
        crate::bridge::fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.get(&path).await })
        });
    }

    /// Versión nueva de un addon instalado, si el catálogo ya se leyó.
    pub fn update_for(&self, addon: &str) -> Option<&str> {
        let list = &self.data.as_ref()?.addons;
        let found = list.iter().find(|a| a.id == addon && a.compatible)?;
        found.update.then_some(found.version.as_str())
    }

    pub fn updates(&self) -> usize {
        let list = self.data.iter().flat_map(|d| &d.addons);
        list.filter(|a| a.update && a.compatible).count()
    }

    pub fn tick(&mut self) {
        match take(&mut self.data_rx) {
            Some(Ok(data)) => {
                self.error = None;
                self.data = Some(data);
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        let Some((addon, rx)) = &mut self.code_rx else { return };
        match take(rx) {
            Some(Ok(v)) => {
                let text = |f: &Value, k: &str| f[k].as_str().unwrap_or_default().into();
                let files = v["files"].as_array().into_iter().flatten();
                self.code = Some(Code {
                    addon: addon.clone(),
                    files: files.map(|f| (text(f, "path"), text(f, "text"))).collect(),
                    shown: 0,
                });
                self.code_rx = None;
            }
            Some(Err(e)) => {
                self.error = Some(e);
                self.code_rx = None;
            }
            None if rx.is_none() => self.code_rx = None,
            None => {}
        }
    }

    fn read_code(&mut self, ctx: &AppCtx, addon: CatalogAddon) {
        let (tx, rx) = channel();
        let path = format!("/api/addons/catalog/{}", path_segment(&addon.id));
        crate::bridge::fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move { api.get(&path).await })
        });
        self.code_rx = Some((addon, Some(rx)));
    }

    /// Devuelve el addon que se pidió instalar o actualizar.
    pub fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, busy: bool) -> Option<String> {
        if self.data.is_none() && self.data_rx.is_none() && self.error.is_none() {
            self.load(ctx, false);
        }
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.search)
                .hint_text("Buscar por nombre, descripción o etiqueta")
                .desired_width(320.0);
            ui.add(edit);
            if ui.button("↻").on_hover_text("Volver a leer el catálogo").clicked() {
                self.load(ctx, true);
            }
            if self.data_rx.is_some() || self.code_rx.is_some() {
                ui.spinner();
            }
            if let Some(data) = &self.data {
                ui.weak(format!("{} addons", data.addons.len()))
                    .on_hover_text(&data.source);
            }
        });
        ui.weak(
            "Un addon es código que ve todo tu tráfico, credenciales incluidas. Lee el \
             código antes de instalarlo.",
        );
        if let Some(e) = &self.error {
            let red = crate::theme::current().red;
            ui.colored_label(red, format!("No se pudo leer el catálogo: {e}"));
        }
        ui.separator();
        let mut clicked = None;
        let query = self.search.trim().to_lowercase();
        let list = self.data.iter().flat_map(|d| &d.addons);
        let found: Vec<&CatalogAddon> = list.filter(|a| matches(a, &query)).collect();
        if found.is_empty() && self.data.is_some() {
            ui.weak("Ningún addon coincide.");
        }
        let area = egui::ScrollArea::vertical().id_salt("catalog");
        area.auto_shrink([false, false]).show(ui, |ui| {
            for addon in found {
                ui.push_id(&addon.id, |ui| {
                    if let Some(click) = card(ui, addon, busy) {
                        clicked = Some((click, addon.clone()));
                    }
                });
                ui.add_space(6.0);
            }
        });
        let mut install = self.code_window(ui.ctx(), busy);
        match clicked {
            Some((Click::Install, addon)) => install = Some(addon.id),
            Some((Click::Code, addon)) => self.read_code(ctx, addon),
            Some((Click::Homepage, addon)) => {
                let source = self.data.as_ref().map_or("", |d| d.source.as_str());
                let url = format!("{source}/tree/HEAD/addons/{}", addon.id);
                ctx.send_action(TabAction::OpenUrl(url));
            }
            None => {}
        }
        install
    }

    fn code_window(&mut self, ctx: &egui::Context, busy: bool) -> Option<String> {
        let code = self.code.as_mut()?;
        let (mut open, mut install) = (true, None);
        egui::Window::new(format!("{} {}", code.addon.name, code.addon.version))
            .id(egui::Id::new("addon_code"))
            .open(&mut open)
            .default_size([760.0, 560.0])
            .default_pos(ctx.content_rect().center() - egui::vec2(760.0, 560.0) / 2.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (i, (path, _)) in code.files.iter().enumerate() {
                        ui.selectable_value(&mut code.shown, i, path);
                    }
                    ui.separator();
                    if let Some(click) = install_button(ui, &code.addon, busy) {
                        install = matches!(click, Click::Install)
                            .then(|| code.addon.id.clone());
                    }
                });
                let Some((_, text)) = code.files.get_mut(code.shown) else { return };
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    CodeEditor::new(text)
                        .readonly(true)
                        .highlight(Highlight::None)
                        .show(ui);
                });
            });
        if !open || install.is_some() {
            self.code = None;
        }
        install
    }
}

fn matches(addon: &CatalogAddon, query: &str) -> bool {
    let fields = [&addon.id, &addon.name, &addon.description, &addon.author];
    query.split_whitespace().all(|word| {
        fields.into_iter().chain(&addon.tags).any(|f| f.to_lowercase().contains(word))
    })
}

fn install_button(ui: &mut egui::Ui, addon: &CatalogAddon, busy: bool) -> Option<Click> {
    let theme = crate::theme::current();
    if !addon.compatible {
        let text = format!("Necesita Blackwire {}", addon.min_blackwire);
        ui.colored_label(theme.orange, text);
        return None;
    }
    let label = match (&addon.installed, addon.update) {
        (Some(_), true) => format!("Actualizar a {}", addon.version),
        (Some(_), false) => {
            ui.colored_label(theme.green, "Instalado");
            return None;
        }
        (None, _) if addon.present => {
            let hint = "Tienes un addon propio con ese nombre";
            ui.weak("Nombre en uso").on_hover_text(hint);
            return None;
        }
        (None, _) => "Instalar".into(),
    };
    let clicked = ui.add_enabled(!busy, egui::Button::new(label)).clicked();
    clicked.then_some(Click::Install)
}

fn card(ui: &mut egui::Ui, addon: &CatalogAddon, busy: bool) -> Option<Click> {
    let mut click = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.strong(&addon.name);
            ui.weak(format!("{} · {}", addon.version, addon.author));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                click = install_button(ui, addon, busy);
                if ui.button("Ver código").clicked() {
                    click = Some(Click::Code);
                }
                if ui.button("Página").on_hover_text("Abrir en el navegador").clicked() {
                    click = Some(Click::Homepage);
                }
            });
        });
        ui.label(&addon.description);
        ui.horizontal_wrapped(|ui| {
            for tag in &addon.tags {
                let accent = crate::theme::current().accent;
                ui.label(egui::RichText::new(tag).small().color(accent));
            }
            ui.label(egui::RichText::new(abilities(&addon.hooks)).small().weak());
        });
    });
    click
}

/// Qué puede hacer, según las funciones que define.
fn abilities(hooks: &[String]) -> String {
    let known = [
        ("on_request", "actúa en los requests"),
        ("on_response", "actúa en las respuestas"),
        ("on_websocket_message", "actúa en WebSocket"),
        ("on_send", "actúa en Repeater, Intruder y Collections"),
        ("on_action", "añade acciones"),
    ];
    let has = known.iter().filter(|(hook, _)| hooks.iter().any(|h| h == hook));
    has.map(|(_, text)| *text).collect::<Vec<_>>().join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_looks_for_every_word_anywhere() {
        let addon = CatalogAddon {
            id: "hmac_signer".into(),
            name: "Firma HMAC".into(),
            tags: vec!["Criptografía".into()],
            ..Default::default()
        };
        for (query, expected) in
            [("", true), ("firma cripto", true), ("HMAC", true), ("firma jwt", false)]
        {
            assert_eq!(matches(&addon, &query.to_lowercase()), expected, "{query}");
        }
    }
}
