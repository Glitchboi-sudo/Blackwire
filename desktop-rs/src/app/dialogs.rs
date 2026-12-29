//! Diálogos modales de la shell: paleta, atajos, layouts, proxy y avisos.

use egui::{Key, Modifiers, RichText};

use super::proxy::{ProxyConfig, config_form};
use super::{BackendState, BlackwireApp};
use crate::bridge::UiCommand;
use crate::commands::{self, COMMANDS, Command};
use crate::i18n::{t, tf};

pub enum Dialog {
    About,
    ConfirmShutdown,
    Proxy(ProxyConfig),
    SaveLayout(String),
    LoadLayout,
    Palette { query: String, selected: usize },
    Shortcuts { capturing: Option<&'static str>, message: String },
    Text { title: &'static str, intro: &'static str, text: String },
}

impl Dialog {
    pub fn palette() -> Self {
        Self::Palette { query: String::new(), selected: 0 }
    }

    pub fn shortcuts() -> Self {
        Self::Shortcuts { capturing: None, message: String::new() }
    }

    /// Uno de cada, para la prueba de humo.
    pub fn samples() -> Vec<Self> {
        vec![
            Self::About,
            Self::ConfirmShutdown,
            Self::Proxy(ProxyConfig::default()),
            Self::SaveLayout(String::new()),
            Self::LoadLayout,
            Self::palette(),
            Self::shortcuts(),
            Self::Text { title: "t", intro: "i", text: "x".into() },
        ]
    }
}

/// Qué hacer tras dibujar el diálogo.
enum Outcome {
    Keep,
    Close,
    Run(&'static str),
    Shutdown,
    SaveProxy,
    SaveLayout,
    LoadLayout(String),
    DeleteLayout(String),
    /// Asigna la secuencia al comando ("" = sin atajo, None = de fábrica).
    Bind(&'static str, Option<String>),
}

/// Fila de botones aceptar/cancelar.
fn accept_row(ui: &mut egui::Ui, label: &str, ok: Outcome) -> Outcome {
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.button(label).clicked() {
            ok
        } else if ui.button(t("Cancel")).clicked() {
            Outcome::Close
        } else {
            Outcome::Keep
        }
    })
    .inner
}

impl BlackwireApp {
    pub(super) fn dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let capturing = matches!(&dialog, Dialog::Shortcuts { capturing: Some(_), .. });
        let modal = egui::Modal::new(egui::Id::new("shell_dialog"));
        let resp = modal.show(ctx, |ui| self.dialog_contents(ui, &mut dialog));
        let dismissed = !capturing && resp.should_close();
        let mut outcome = resp.inner;
        if matches!(outcome, Outcome::Keep) && dismissed {
            outcome = Outcome::Close;
        }
        match outcome {
            Outcome::Keep => self.dialog = Some(dialog),
            Outcome::Close => {}
            Outcome::Run(id) => self.run_command(id, ctx),
            Outcome::Shutdown => {
                let _ = self.bridge.cmd_tx.send(UiCommand::ShutdownBackend);
                self.state = BackendState::Stopped;
                self.notify(t("Backend shut down"));
            }
            Outcome::SaveProxy => {
                if let Dialog::Proxy(config) = dialog {
                    self.save_proxy_config(config);
                }
            }
            Outcome::SaveLayout => match dialog {
                Dialog::SaveLayout(name) if !name.trim().is_empty() => {
                    let name = name.trim().to_string();
                    self.settings
                        .layouts
                        .insert(name.clone(), self.tabs.history.layout);
                    self.save_settings();
                    self.notify(tf("Layout '{name}' saved", &[("name", &name)]));
                }
                other => self.dialog = Some(other),
            },
            Outcome::LoadLayout(name) => {
                if let Some(layout) = self.settings.layouts.get(&name) {
                    self.tabs.history.layout = layout.sanitized();
                    self.notify(tf("Layout '{name}' loaded", &[("name", &name)]));
                }
            }
            Outcome::DeleteLayout(name) => {
                self.settings.layouts.remove(&name);
                self.save_settings();
                self.dialog = Some(dialog);
            }
            Outcome::Bind(id, seq) => {
                self.bind(id, seq);
                self.dialog = Some(Dialog::shortcuts());
            }
        }
    }

    fn dialog_contents(&mut self, ui: &mut egui::Ui, dialog: &mut Dialog) -> Outcome {
        match dialog {
            Dialog::About => {
                ui.heading(t("About Blackwire"));
                ui.label("Blackwire — GUI (Rust · egui)");
                let version = env!("CARGO_PKG_VERSION");
                ui.label(format!("{} {version} \"Colima\"", t("Version")));
                ui.label(t("Proxy interceptor HTTP/HTTPS for security testing."));
                ui.label(format!("Backend: {}", crate::api::base_url()));
                close_row(ui)
            }
            Dialog::ConfirmShutdown => {
                ui.heading(t("Shut down backend"));
                ui.label(t(
                    "This stops the backend server. The app will no longer work \
                     until it is restarted. Continue?",
                ));
                accept_row(ui, t("Shut down backend"), Outcome::Shutdown)
            }
            Dialog::Proxy(config) => {
                ui.heading("Configuración del proxy");
                config_form(ui, config, &self.proxy.interfaces);
                accept_row(ui, "Guardar", Outcome::SaveProxy)
            }
            Dialog::SaveLayout(name) => {
                ui.heading(t("Save layout"));
                ui.label(t("Layout name:"));
                let edit = ui.text_edit_singleline(name);
                if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    return Outcome::SaveLayout;
                }
                edit.request_focus();
                accept_row(ui, t("Save layout"), Outcome::SaveLayout)
            }
            Dialog::LoadLayout => {
                ui.heading(t("Load layout"));
                let mut out = Outcome::Keep;
                for name in self.settings.layouts.keys() {
                    ui.horizontal(|ui| {
                        if ui.button(name).clicked() {
                            out = Outcome::LoadLayout(name.clone());
                        }
                        if ui.small_button("✕").clicked() {
                            out = Outcome::DeleteLayout(name.clone());
                        }
                    });
                }
                match out {
                    Outcome::Keep => close_row(ui),
                    out => out,
                }
            }
            Dialog::Palette { query, selected } => self.palette_ui(ui, query, selected),
            Dialog::Shortcuts { capturing, message } => {
                self.shortcuts_ui(ui, capturing, message)
            }
            Dialog::Text { title, intro, text } => {
                ui.heading(*title);
                ui.set_width(600.0);
                if !intro.is_empty() {
                    ui.label(*intro);
                }
                egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                    let mut buffer = text.as_str();
                    ui.add(
                        egui::TextEdit::multiline(&mut buffer)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY),
                    );
                });
                close_row(ui)
            }
        }
    }

    fn palette_ui(
        &self,
        ui: &mut egui::Ui,
        query: &mut String,
        selected: &mut usize,
    ) -> Outcome {
        ui.set_width(520.0);
        let needle = query.trim().to_lowercase();
        let found: Vec<&'static Command> = COMMANDS
            .iter()
            .filter(|c| commands::subsequence(&needle, &t(c.title).to_lowercase()))
            .collect();
        let (up, down, enter) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        let last = found.len().saturating_sub(1);
        if down {
            *selected += 1;
        }
        if up {
            *selected = selected.saturating_sub(1);
        }
        *selected = (*selected).min(last);

        let edit = ui.add(
            egui::TextEdit::singleline(query)
                .hint_text(t("Type a command…"))
                .desired_width(f32::INFINITY),
        );
        edit.request_focus();
        if edit.changed() {
            *selected = 0;
        }
        ui.separator();
        let mut out = Outcome::Keep;
        egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
            for (i, cmd) in found.iter().enumerate() {
                let keys = commands::shortcut(&self.settings.shortcuts, cmd);
                let button = egui::Button::selectable(i == *selected, t(cmd.title))
                    .shortcut_text(keys)
                    .min_size(egui::vec2(ui.available_width(), 0.0));
                let resp = ui.add(button);
                if i == *selected && (up || down) {
                    resp.scroll_to_me(None);
                }
                if resp.clicked() || (enter && i == *selected) {
                    out = Outcome::Run(cmd.id);
                }
            }
        });
        out
    }

    fn shortcuts_ui(
        &self,
        ui: &mut egui::Ui,
        capturing: &mut Option<&'static str>,
        message: &mut String,
    ) -> Outcome {
        ui.heading(t("Keyboard shortcuts"));
        ui.set_width(560.0);
        if let Some(id) = *capturing {
            if let Some(out) = capture(ui, id, capturing, message) {
                return out;
            }
        }
        let mut out = Outcome::Keep;
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            egui::Grid::new("shortcuts").num_columns(3).striped(true).show(ui, |ui| {
                for cmd in COMMANDS {
                    ui.label(t(cmd.title));
                    let keys = commands::shortcut(&self.settings.shortcuts, cmd);
                    let text = match (*capturing == Some(cmd.id), keys) {
                        (true, _) => RichText::new(t("Press a key combination…")).italics(),
                        (_, "") => RichText::new("—").weak(),
                        (_, keys) => RichText::new(keys).monospace(),
                    };
                    let button = egui::Button::new(text)
                        .min_size(egui::vec2(170.0, 0.0));
                    if ui.add(button).clicked() {
                        *capturing = Some(cmd.id);
                        message.clear();
                    }
                    ui.horizontal(|ui| {
                        if !keys.is_empty() && ui.small_button(t("Clear")).clicked() {
                            out = Outcome::Bind(cmd.id, Some(String::new()));
                        }
                        if self.settings.shortcuts.contains_key(cmd.id)
                            && ui.small_button(t("Reset")).clicked()
                        {
                            out = Outcome::Bind(cmd.id, None);
                        }
                    });
                    ui.end_row();
                }
            });
        });
        if !message.is_empty() {
            ui.colored_label(crate::theme::current().orange, message.as_str());
        }
        match out {
            Outcome::Keep => close_row(ui),
            out => out,
        }
    }

    /// Cambia el atajo de un comando; si otro lo tenía, se queda sin él.
    fn bind(&mut self, id: &'static str, seq: Option<String>) {
        let custom = &mut self.settings.shortcuts;
        let wanted = match &seq {
            Some(s) => s.clone(),
            None => commands::find(id).map_or("", |c| c.shortcut).to_string(),
        };
        let taken = commands::parse(&wanted)
            .and_then(|(m, k)| commands::matching(custom, m, k))
            .filter(|c| c.id != id);
        if let Some(other) = taken {
            custom.insert(other.id.into(), String::new());
        }
        match seq {
            Some(s) => custom.insert(id.into(), s),
            None => custom.remove(id),
        };
        if let Some(other) = taken {
            let name = t(other.title);
            self.notify(tf("Shortcut removed from: {name}", &[("name", name)]));
        }
        self.save_settings();
    }
}

/// Lee la siguiente pulsación para el comando `id`. Escape cancela.
fn capture(
    ui: &egui::Ui,
    id: &'static str,
    capturing: &mut Option<&'static str>,
    message: &mut String,
) -> Option<Outcome> {
    let hit = ui.input_mut(|i| {
        let mut hit = None;
        let mut held = i.modifiers;
        commands::take_pressed(&mut i.events, &mut held, |m, k| {
            hit = hit.or(Some((m, k)));
            true
        });
        hit
    });
    let (mods, key) = hit?;
    if key == Key::Escape {
        *capturing = None;
        return Some(Outcome::Keep);
    }
    if commands::bindable(mods, key) {
        return Some(Outcome::Bind(id, Some(commands::format(mods, key))));
    }
    *message = t("Use Ctrl or Alt with a key, or a function key").into();
    None
}

fn close_row(ui: &mut egui::Ui) -> Outcome {
    ui.add_space(8.0);
    if ui.button(t("Close")).clicked() { Outcome::Close } else { Outcome::Keep }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn rebinding_takes_the_shortcut_from_its_owner() {
        let ctx = egui::Context::default();
        let mut app = BlackwireApp::build(&ctx, Settings::default());
        app.bind("go_intruder", Some("Ctrl+I".into()));
        let owner = |app: &BlackwireApp| {
            let (m, k) = commands::parse("Ctrl+I").unwrap();
            commands::matching(&app.settings.shortcuts, m, k).map(|c| c.id)
        };
        assert_eq!(owner(&app), Some("go_intruder"));
        // Restablecer el dueño original se lo devuelve.
        app.bind("toggle_intercept", None);
        assert_eq!(owner(&app), Some("toggle_intercept"));
        assert_eq!(app.settings.shortcuts["go_intruder"], "");
    }
}
