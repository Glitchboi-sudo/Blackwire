//! Barra de menús y barra de estado.

use super::{BackendState, BlackwireApp, DOCS_URL, Dialog};
use crate::commands;
use crate::ctx::{ProjectCommand, TabAction};
use crate::i18n::{LANGUAGES, menu, t, tf};
use crate::tabs::TabId;
use crate::theme::{DENSITIES, THEMES};

const NAVIGATE: [&str; 21] = [
    "go_projects",
    "go_scope",
    "go_bypass",
    "go_proxy",
    "go_intercept",
    "go_websocket",
    "go_console",
    "go_collections",
    "go_repeater",
    "go_intruder",
    "go_authz",
    "go_issues",
    "go_findings",
    "go_sensitive",
    "go_assets",
    "go_session",
    "go_session_macros",
    "go_match_replace",
    "go_webhook_site",
    "go_comparer",
    "go_decoder",
];

/// Lo elegido en un menú; se ejecuta al terminar de dibujarlo.
enum Pick {
    Command(&'static str),
    Project(ProjectCommand),
    SwitchProject(String),
    Open(TabId),
    Show(Dialog),
    ToggleProxy,
    ProxyConfig,
    Theme(usize),
    Density(&'static str),
    Language(&'static str),
}

fn item(ui: &mut egui::Ui, label: &str) -> bool {
    let clicked = ui.button(label).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

impl BlackwireApp {
    fn command_item(&self, ui: &mut egui::Ui, id: &'static str, out: &mut Option<Pick>) {
        let Some(cmd) = commands::find(id) else { return };
        let keys = commands::shortcut(&self.settings.shortcuts, cmd);
        if ui.add(egui::Button::new(t(cmd.title)).shortcut_text(keys)).clicked() {
            *out = Some(Pick::Command(id));
            ui.close();
        }
    }

    pub(super) fn menubar(&mut self, ui: &mut egui::Ui) {
        let mut pick = None;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.strong("Blackwire");
            ui.add_space(8.0);
            let ready = matches!(self.state, BackendState::Ready);
            ui.add_enabled_ui(ready, |ui| {
                ui.menu_button(menu("&File"), |ui| self.file_menu(ui, &mut pick));
                ui.menu_button(menu("&Tools"), |ui| self.tools_menu(ui, &mut pick));
            });
            ui.menu_button(menu("&View"), |ui| self.view_menu(ui, &mut pick));
            ui.menu_button(menu("&Help"), |ui| {
                if item(ui, t("About Blackwire")) {
                    pick = Some(Pick::Show(Dialog::About));
                }
                if item(ui, t("Documentation (Blackwire.wiki)")) {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(DOCS_URL));
                }
                if item(ui, t("Built-in guide")) {
                    pick = Some(Pick::Open(TabId::Wiki));
                }
                if item(ui, t("Keyboard shortcuts…")) {
                    pick = Some(Pick::Show(Dialog::shortcuts()));
                }
            });
        });
        if let Some(pick) = pick {
            self.on_pick(pick, ui.ctx());
        }
    }

    fn file_menu(&self, ui: &mut egui::Ui, out: &mut Option<Pick>) {
        self.command_item(ui, "refresh", out);
        ui.separator();
        if item(ui, t("New project…")) {
            *out = Some(Pick::Project(ProjectCommand::New));
        }
        ui.menu_button(t("Switch project"), |ui| {
            if self.projects.is_empty() {
                ui.weak(t("(no projects)"));
            }
            for p in &self.projects {
                let current = self.current_project.as_deref() == Some(&p.name);
                let button = egui::Button::selectable(current, &p.name);
                if ui.add_enabled(!current, button).clicked() {
                    *out = Some(Pick::SwitchProject(p.name.clone()));
                    ui.close();
                }
            }
        });
        ui.separator();
        ui.add_enabled_ui(self.current_project.is_some(), |ui| {
            for (label, cmd) in [
                ("Export project (JSON)…", ProjectCommand::ExportJson),
                ("Export project (Burp XML)…", ProjectCommand::ExportBurp),
                ("Import Burp XML…", ProjectCommand::ImportBurp),
                ("Import into project (JSON)…", ProjectCommand::ImportJson),
            ] {
                if item(ui, t(label)) {
                    *out = Some(Pick::Project(cmd));
                }
            }
        });
        ui.separator();
        if item(ui, t("Shut down backend")) {
            *out = Some(Pick::Show(Dialog::ConfirmShutdown));
        }
        self.command_item(ui, "quit", out);
    }

    fn tools_menu(&self, ui: &mut egui::Ui, out: &mut Option<Pick>) {
        ui.menu_button(t("Proxy"), |ui| {
            if item(ui, t("Start / Stop proxy")) {
                *out = Some(Pick::ToggleProxy);
            }
            if item(ui, t("Enable / Disable Intercept")) {
                *out = Some(Pick::Command("toggle_intercept"));
            }
            self.command_item(ui, "open_browser", out);
            if item(ui, t("Proxy settings…")) {
                *out = Some(Pick::ProxyConfig);
            }
        });
        let mut submenu = |ui: &mut egui::Ui, title, ids: &[&'static str]| {
            ui.menu_button(t(title), |ui| {
                for id in ids {
                    self.command_item(ui, id, out);
                }
            });
        };
        submenu(
            ui,
            "MCP (AI agents)",
            &["mcp_toggle", "mcp_copy_config", "mcp_activity"],
        );
        ui.separator();
        submenu(
            ui,
            "Send current request to",
            &["send_to_repeater", "send_to_intruder", "send_to_collection"],
        );
        ui.separator();
        for (label, id) in [
            ("Decoder", "go_decoder"),
            ("Comparer", "go_comparer"),
            ("Sensitive Discovery", "go_sensitive"),
        ] {
            if item(ui, t(label)) {
                *out = Some(Pick::Command(id));
            }
        }
        ui.separator();
        ui.menu_button(t("Navigate to"), |ui| {
            for id in NAVIGATE {
                self.command_item(ui, id, out);
            }
        });
    }

    fn view_menu(&self, ui: &mut egui::Ui, out: &mut Option<Pick>) {
        self.command_item(ui, "palette", out);
        ui.separator();
        ui.menu_button(t("Theme"), |ui| {
            self.command_item(ui, "next_theme", out);
            ui.separator();
            for (i, theme) in THEMES.iter().enumerate() {
                if ui.radio(i == self.theme_index, theme.name).clicked() {
                    *out = Some(Pick::Theme(i));
                    ui.close();
                }
            }
        });
        ui.menu_button(t("Density"), |ui| {
            for (key, label, _) in DENSITIES {
                if ui.radio(self.settings.density == *key, t(label)).clicked() {
                    *out = Some(Pick::Density(key));
                    ui.close();
                }
            }
        });
        ui.menu_button(t("Language"), |ui| {
            for (code, label) in LANGUAGES {
                if ui.radio(self.settings.language == *code, *label).clicked() {
                    *out = Some(Pick::Language(code));
                    ui.close();
                }
            }
        });
        ui.separator();
        for id in ["save_layout", "load_layout", "reset_layout"] {
            self.command_item(ui, id, out);
        }
    }

    fn on_pick(&mut self, pick: Pick, ctx: &egui::Context) {
        match pick {
            Pick::Command(id) => self.run_command(id, ctx),
            Pick::Project(cmd) => self.ctx().send_action(TabAction::Project(cmd)),
            Pick::SwitchProject(name) => self.select_project(name),
            Pick::Open(id) => self.go(id),
            Pick::Show(dialog) => self.dialog = Some(dialog),
            Pick::ToggleProxy => self.toggle_proxy(),
            Pick::ProxyConfig => self.open_proxy_config(),
            Pick::Theme(i) => self.pick_theme(i, ctx),
            Pick::Density(key) => {
                self.settings.density = key.into();
                self.apply_theme(ctx);
                let label = DENSITIES.iter().find(|d| d.0 == key).map_or("", |d| d.1);
                self.status = tf("Density: {name}", &[("name", t(label))]);
                self.save_settings();
            }
            Pick::Language(code) => {
                self.settings.language = code.into();
                crate::i18n::set_language(code);
                let label = LANGUAGES.iter().find(|l| l.0 == code).map_or("", |l| l.1);
                self.status = tf("Language: {name}", &[("name", label)]);
                self.save_settings();
            }
        }
    }

    /// Estado, proyecto, proxy, intercept, MCP y conexión en vivo.
    pub(super) fn statusbar(&mut self, ui: &mut egui::Ui) {
        let theme = crate::theme::current();
        let on_off = |on: bool| if on { theme.green } else { theme.red };
        let mcp = on_off(self.mcp_enabled == Some(true));
        let proxy = on_off(self.proxy_running());
        // Si en una fila no cabe todo, el proxy y el MCP pasan a una segunda.
        let id = egui::Id::new("statusbar_controls_width");
        let needed = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
        let two_rows = needed > ui.available_width();
        let right = egui::Layout::right_to_left(egui::Align::Center);
        let mut used = 0.0;
        ui.horizontal(|ui| {
            // De derecha a izquierda: los controles tienen sitio fijo y el
            // mensaje de estado ocupa (y recorta) lo que sobre.
            ui.with_layout(right, |ui| {
                used += group_width(ui, |ui| self.live_label(ui));
                if !two_rows {
                    used += group_width(ui, |ui| self.mcp_controls(ui, mcp));
                    used += group_width(ui, |ui| self.proxy_controls(ui, proxy));
                }
                used += group_width(ui, |ui| self.project_selector(ui));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let text = egui::RichText::new(&self.status).small().weak();
                    ui.add(egui::Label::new(text).truncate())
                        .on_hover_text(&self.status);
                });
            });
        });
        if two_rows {
            ui.horizontal(|ui| {
                ui.with_layout(right, |ui| {
                    used += group_width(ui, |ui| self.mcp_controls(ui, mcp));
                    used += group_width(ui, |ui| self.proxy_controls(ui, proxy));
                });
            });
        }
        if used != needed {
            ui.data_mut(|d| d.insert_temp(id, used));
            ui.ctx().request_repaint();
        }
    }

    fn live_label(&self, ui: &mut egui::Ui) {
        let theme = crate::theme::current();
        let (color, live) = if self.ws_connected {
            (theme.green, "live: connected")
        } else {
            (theme.orange, "live: reconnecting…")
        };
        ui.label(egui::RichText::new(t(live)).small());
        ui.colored_label(color, "●");
    }

    fn mcp_controls(&mut self, ui: &mut egui::Ui, color: egui::Color32) {
        if ui
            .small_button(t("Copy config"))
            .on_hover_text(t("Copy the MCP client config for Claude Desktop/Code"))
            .clicked()
        {
            self.copy_mcp_config(&ui.ctx().clone());
        }
        let on = self.mcp_enabled == Some(true);
        if ui.small_button(t(if on { "Disable" } else { "Enable" })).clicked() {
            self.toggle_mcp();
        }
        ui.label(t(match self.mcp_enabled {
            Some(true) => "MCP: on",
            Some(false) => "MCP: off",
            None => "MCP: —",
        }));
        ui.colored_label(color, "●");
    }

    fn proxy_controls(&mut self, ui: &mut egui::Ui, color: egui::Color32) {
        let has_project = self.current_project.is_some();
        ui.add_enabled_ui(has_project, |ui| {
            let intercept =
                self.proxy_status.as_ref().is_some_and(|p| p.intercept_enabled);
            let mut text = egui::RichText::new(if intercept {
                "Intercept ON"
            } else {
                "Intercept OFF"
            });
            if intercept {
                text = text.color(crate::theme::current().orange);
            }
            if ui.small_button(text).clicked() {
                self.toggle_intercept();
            }
            if ui
                .small_button("Navegador")
                .on_hover_text("Abrir Chromium apuntando al proxy y confiando en el CA")
                .clicked()
            {
                self.open_browser();
            }
            if ui.small_button("⚙").on_hover_text("Configuración del proxy").clicked() {
                self.open_proxy_config();
            }
            let running = self.proxy_running();
            if ui.small_button(if running { "■ Stop" } else { "▶ Start" }).clicked() {
                self.toggle_proxy();
            }
            ui.label(if running {
                let c = &self.proxy.config;
                format!("proxy: {}:{}", c.mode, c.port)
            } else {
                "proxy: detenido".into()
            });
            ui.colored_label(color, "●");
        });
    }

    fn project_selector(&mut self, ui: &mut egui::Ui) {
        let current = self.current_project.as_deref().unwrap_or("—");
        let label = tf("project: {name}", &[("name", current)]);
        let mut select = None;
        let font = egui::TextStyle::Button.resolve(ui.style());
        let text = ui.painter().layout_no_wrap(label.clone(), font, ui.visuals().text_color());
        let spacing = ui.spacing();
        let extra = spacing.icon_width
            + spacing.icon_spacing
            + 2.0 * spacing.button_padding.x
            + 4.0;
        let combo = egui::ComboBox::from_id_salt("project_selector")
            .selected_text(&label)
            .width((text.size().x + extra).clamp(150.0, 300.0))
            .truncate()
            .show_ui(ui, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                for p in &self.projects {
                    let on = self.current_project.as_deref() == Some(&p.name);
                    if ui.selectable_label(on, &p.name).clicked() && !on {
                        select = Some(p.name.clone());
                    }
                }
            });
        combo.response.on_hover_text(label);
        if let Some(name) = select {
            self.select_project(name);
        }
    }
}

/// Dibuja un grupo de la barra con su separador y devuelve lo que ocupa.
fn group_width(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) -> f32 {
    let before = ui.cursor().right();
    add(ui);
    ui.separator();
    before - ui.cursor().right()
}
