//! Página Scope (reglas include/exclude que marcan el tráfico en scope) y
//! página Proxy Bypass (hosts excluidos de la intercepción MITM, con presets).

use std::collections::BTreeMap;
use std::sync::mpsc::channel;

use egui::RichText;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiClient, path_segment};
use crate::bridge::fetch;
use crate::ctx::AppCtx;
use crate::models::{BypassRule, ScopeRule};

use super::Tab;
use super::collections::{
    Call, ListTable, Notice, Rx, show_notice, take, take_done, yes_no,
};

/// Respuesta `{"rules": [...]}` de scope y de bypass.
#[derive(Debug, Deserialize)]
struct Rules<T> {
    rules: Vec<T>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct BypassStatus {
    enabled_rules_count: i64,
    status: String,
}

#[derive(Debug, Clone, Deserialize)]
struct PresetRule {
    pattern: String,
}

#[derive(Debug, Deserialize)]
struct Presets {
    presets: BTreeMap<String, Vec<PresetRule>>,
}

/// Cambio en curso, para saber qué avisar y recargar al terminar.
#[derive(Debug, Clone, PartialEq)]
enum Op {
    /// Alta de una regla de scope con este patrón.
    AddScope(String),
    Scope,
    /// Alta o edición desde el formulario de bypass.
    SaveBypass {
        edited: bool,
    },
    Preset,
    Bypass,
}

#[derive(Default)]
struct BypassForm {
    pattern: String,
    description: String,
    regex: bool,
    editing: Option<i64>,
}

impl BypassForm {
    /// Cuerpo de la petición. Al editar no lleva `enabled`: se conserva.
    fn to_json(&self) -> Value {
        let mut body = json!({
            "pattern": self.pattern.trim(),
            "is_regex": self.regex,
            "description": self.description.trim(),
        });
        if self.editing.is_none() {
            body["enabled"] = json!(true);
        }
        body
    }
}

pub struct ScopeTab {
    bypass: bool,
    loaded: Option<Option<String>>,

    scope_rules: Vec<ScopeRule>,
    scope_rx: Option<Rx<Rules<ScopeRule>>>,
    scope_table: ListTable,
    new_pattern: String,
    new_type: String,

    bypass_rules: Vec<BypassRule>,
    bypass_rx: Option<Rx<Rules<BypassRule>>>,
    bypass_table: ListTable,
    status: Option<BypassStatus>,
    status_rx: Option<Rx<BypassStatus>>,
    presets: BTreeMap<String, Vec<PresetRule>>,
    presets_rx: Option<Rx<Presets>>,
    form: BypassForm,

    ops: Vec<(Op, Rx<Value>)>,
    notice: Notice,
}

impl ScopeTab {
    pub fn new() -> Self {
        Self {
            bypass: false,
            loaded: None,
            scope_rules: Vec::new(),
            scope_rx: None,
            scope_table: ListTable::default(),
            new_pattern: String::new(),
            new_type: "include".into(),
            bypass_rules: Vec::new(),
            bypass_rx: None,
            bypass_table: ListTable::default(),
            status: None,
            status_rx: None,
            presets: BTreeMap::new(),
            presets_rx: None,
            form: BypassForm::default(),
            ops: Vec::new(),
            notice: None,
        }
    }

    /// Página "Proxy Bypass" en vez de Scope; la fija la shell.
    pub fn set_bypass(&mut self, bypass: bool) {
        self.bypass = bypass;
    }

    fn load_scope(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.scope_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| Box::pin(async move { api.get("/api/scope").await }));
    }

    fn load_bypass(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.bypass_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/bypass/rules").await })
        });
        let (tx, rx) = channel();
        self.status_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/bypass/status").await })
        });
        if self.presets.is_empty() && self.presets_rx.is_none() {
            let (tx, rx) = channel();
            self.presets_rx = Some(rx);
            fetch(&ctx.cmd, tx, |api| {
                Box::pin(async move { api.get("/api/bypass/presets").await })
            });
        }
    }

    fn change<F>(&mut self, ctx: &AppCtx, op: Op, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.ops.push((op, rx));
        fetch(&ctx.cmd, tx, req);
    }

    fn drain(&mut self, ctx: &AppCtx) {
        for (op, res) in take_done(&mut self.ops) {
            let is_scope = matches!(op, Op::AddScope(_) | Op::Scope);
            if let Some(msg) = self.on_op(op, res) {
                ctx.notify(msg);
            }
            if is_scope {
                // El backend reclasifica el historial ya guardado.
                ctx.request_history_refresh();
                self.load_scope(ctx);
            } else {
                self.load_bypass(ctx);
            }
        }
        match take(&mut self.scope_rx) {
            Some(Ok(Rules { rules })) => {
                let id =
                    self.scope_table.selected.and_then(|i| self.scope_rules.get(i));
                let at = id.and_then(|o| rules.iter().position(|r| r.id == o.id));
                self.scope_table.selected = at;
                self.scope_rules = rules;
            }
            Some(Err(e)) => self.notice = Some((format!("Scope: {e}"), true)),
            None => {}
        }
        match take(&mut self.bypass_rx) {
            Some(Ok(Rules { rules })) => {
                let id =
                    self.bypass_table.selected.and_then(|i| self.bypass_rules.get(i));
                let at = id.and_then(|o| rules.iter().position(|r| r.id == o.id));
                self.bypass_table.selected = at;
                self.bypass_rules = rules;
            }
            Some(Err(e)) => self.notice = Some((format!("Bypass: {e}"), true)),
            None => {}
        }
        match take(&mut self.status_rx) {
            Some(Ok(status)) => self.status = Some(status),
            // Una regex no válida ya guardada también falla aquí.
            Some(Err(e)) => self.notice = Some((format!("Bypass: {e}"), true)),
            None => {}
        }
        match take(&mut self.presets_rx) {
            Some(Ok(p)) => self.presets = p.presets,
            Some(Err(e)) => self.notice = Some((format!("Presets: {e}"), true)),
            None => {}
        }
    }

    /// Aplica el resultado de un cambio. El formulario solo se limpia si el
    /// backend lo aceptó. Devuelve el aviso para el usuario.
    fn on_op(&mut self, op: Op, res: Result<Value, String>) -> Option<String> {
        let bypass = !matches!(op, Op::AddScope(_) | Op::Scope);
        let value = match res {
            Ok(v) => v,
            Err(e) => {
                let what = if bypass { "Bypass" } else { "Scope" };
                self.notice = Some((format!("{what}: {e}"), true));
                return None;
            }
        };
        self.notice = None;
        match op {
            Op::AddScope(pattern) => {
                if self.new_pattern.trim() == pattern {
                    self.new_pattern.clear();
                }
                None
            }
            Op::Scope | Op::Bypass => None,
            Op::SaveBypass { edited } => {
                self.form = BypassForm::default();
                let what = if edited { "actualizada" } else { "añadida" };
                Some(format!("Regla de bypass {what}"))
            }
            Op::Preset => {
                let added = value["added"].as_i64().unwrap_or(0);
                Some(format!("Preset aplicado ({added} reglas nuevas)"))
            }
        }
    }

    // --- Scope ---

    fn ui_scope(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let idle = self.ops.is_empty();
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 240.0).max(160.0);
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.new_pattern)
                    .hint_text("patrón (host o URL, admite * y regex)")
                    .desired_width(width),
            );
            egui::ComboBox::from_id_salt("scope_type")
                .width(80.0)
                .selected_text(&self.new_type)
                .show_ui(ui, |ui| {
                    for t in ["include", "exclude"] {
                        ui.selectable_value(&mut self.new_type, t.into(), t);
                    }
                });
            let enter =
                field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let click = ui.add_enabled(idle, egui::Button::new("Añadir")).clicked();
            let pattern = self.new_pattern.trim().to_string();
            if (click || (enter && idle)) && !pattern.is_empty() {
                let body = json!({
                    "pattern": pattern, "rule_type": self.new_type, "enabled": true,
                });
                self.change(ctx, Op::AddScope(pattern), move |api| {
                    Box::pin(async move { api.post("/api/scope/rules", &body).await })
                });
                field.request_focus();
            }
        });

        let selected = self.scope_table.selected.and_then(|i| self.scope_rules.get(i));
        let selected = selected.map(|r| r.id.clone());
        let mut toggle = None;
        ui.horizontal(|ui| {
            let can = idle && selected.is_some();
            if ui.add_enabled(can, egui::Button::new("Activar/Desactivar")).clicked() {
                toggle = selected.clone();
            }
            if ui.add_enabled(can, egui::Button::new("Eliminar")).clicked() {
                let path = scope_path(selected.as_deref().unwrap_or_default());
                self.change(ctx, Op::Scope, move |api| {
                    Box::pin(async move { api.delete(&path).await })
                });
            }
            if ui.button("Recargar").clicked() {
                self.load_scope(ctx);
            }
        });
        if self.scope_rules.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label("Sin reglas: todo el tráfico está en scope");
                ui.weak(
                    "Añade una regla include (p. ej. *.example.com) para enfocarte en \
                     un objetivo, o exclude para ignorar ruido.",
                );
            });
            return;
        }
        let rows: Vec<_> = self.scope_rules.iter().map(scope_row).collect();
        let columns = [("Patrón", 0.0), ("Tipo", 90.0), ("Activa", 70.0)];
        if let Some(i) = self.scope_table.show(ui, "scope_rules", &columns, &rows) {
            toggle = self.scope_rules.get(i).filter(|_| idle).map(|r| r.id.clone());
        }
        if let Some(id) = toggle {
            let path = scope_path(&id);
            self.change(ctx, Op::Scope, move |api| {
                Box::pin(async move { api.put(&path, &Value::Null).await })
            });
        }
    }

    // --- Bypass ---

    fn ui_bypass(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.label(
            "Hosts que se saltan la interceptación MITM (ej. sitios con cert pinning). \
             Se aplican al (re)arrancar el proxy.",
        );
        if let Some(s) = self.status.as_ref().filter(|s| s.status == "active") {
            let text = format!(
                "Activo: {} regla(s) • Reinicia el proxy para aplicar cambios",
                s.enabled_rules_count
            );
            ui.colored_label(crate::theme::current().green, text);
        }
        let idle = self.ops.is_empty();
        self.ui_bypass_form(ui, ctx, idle);
        self.ui_presets(ui, ctx, idle);
        ui.separator();

        let selected =
            self.bypass_table.selected.and_then(|i| self.bypass_rules.get(i));
        let selected = selected.cloned();
        let mut toggle = None;
        ui.horizontal(|ui| {
            let can = idle && selected.is_some();
            if ui.add_enabled(can, egui::Button::new("Activar/Desactivar")).clicked() {
                toggle = selected.as_ref().map(|r| r.id);
            }
            if ui.add_enabled(can, egui::Button::new("Editar")).clicked() {
                if let Some(r) = selected.clone() {
                    self.form = BypassForm {
                        pattern: r.pattern,
                        description: r.description,
                        regex: r.is_regex,
                        editing: Some(r.id),
                    };
                }
            }
            if ui.add_enabled(can, egui::Button::new("Eliminar")).clicked() {
                if let Some(id) = selected.as_ref().map(|r| r.id) {
                    if self.form.editing == Some(id) {
                        self.form = BypassForm::default();
                    }
                    self.change(ctx, Op::Bypass, move |api| {
                        Box::pin(async move {
                            api.delete(&format!("/api/bypass/rules/{id}")).await
                        })
                    });
                }
            }
            if ui.button("Recargar").clicked() {
                self.load_bypass(ctx);
            }
        });
        if self.bypass_rules.is_empty() {
            ui.weak("Sin reglas de bypass");
            return;
        }
        let rows: Vec<_> = self.bypass_rules.iter().map(bypass_row).collect();
        let columns = [
            ("Patrón", 0.0),
            ("Regex", 60.0),
            ("Descripción", 260.0),
            ("Activa", 70.0),
        ];
        if let Some(i) = self.bypass_table.show(ui, "bypass_rules", &columns, &rows) {
            toggle = self.bypass_rules.get(i).filter(|_| idle).map(|r| r.id);
        }
        if let Some(id) = toggle {
            self.change(ctx, Op::Bypass, move |api| {
                Box::pin(async move {
                    api.post_empty(&format!("/api/bypass/rules/toggle/{id}")).await
                })
            });
        }
    }

    fn ui_bypass_form(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, idle: bool) {
        let mut submit = false;
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.form.pattern)
                    .hint_text(r"patrón de host (ej. .*\.apple\.com)")
                    .font(egui::TextStyle::Monospace)
                    .desired_width(280.0),
            );
            ui.checkbox(&mut self.form.regex, "Regex");
            ui.add(
                egui::TextEdit::singleline(&mut self.form.description)
                    .hint_text("descripción (opcional)")
                    .desired_width(200.0),
            );
            let editing = self.form.editing.is_some();
            let label = if editing { "Actualizar" } else { "Añadir" };
            submit = ui.add_enabled(idle, egui::Button::new(label)).clicked();
            if editing && ui.button("Cancelar").clicked() {
                self.form = BypassForm::default();
            }
        });
        if !submit {
            return;
        }
        if self.form.pattern.trim().is_empty() {
            self.notice = Some(("El patrón no puede estar vacío".into(), true));
            return;
        }
        let body = self.form.to_json();
        let id = self.form.editing;
        self.change(ctx, Op::SaveBypass { edited: id.is_some() }, move |api| {
            Box::pin(async move {
                match id {
                    Some(id) => {
                        api.put(&format!("/api/bypass/rules/{id}"), &body).await
                    }
                    None => api.post("/api/bypass/rules", &body).await,
                }
            })
        });
    }

    fn ui_presets(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, idle: bool) {
        let mut apply = None;
        ui.horizontal_wrapped(|ui| {
            ui.label("Aplicar preset:");
            for (name, rules) in &self.presets {
                let label = format!("{} ({})", name.replace('_', " "), rules.len());
                let patterns: Vec<&str> =
                    rules.iter().take(8).map(|r| r.pattern.as_str()).collect();
                let more = if rules.len() > 8 { "\n…" } else { "" };
                let hint = format!("{}{more}", patterns.join("\n"));
                let button = ui.add_enabled(idle, egui::Button::new(label));
                if button.on_hover_text(hint).clicked() {
                    apply = Some(format!("/api/bypass/presets/{}", path_segment(name)));
                }
            }
        });
        if let Some(path) = apply {
            self.change(ctx, Op::Preset, move |api| {
                Box::pin(async move { api.post_empty(&path).await })
            });
        }
    }
}

fn scope_path(id: &str) -> String {
    format!("/api/scope/rules/{}", path_segment(id))
}

fn scope_row(r: &ScopeRule) -> Vec<RichText> {
    let theme = crate::theme::current();
    let color = if r.rule_type == "include" { theme.green } else { theme.red };
    let pattern = RichText::new(&r.pattern).monospace();
    vec![
        if r.enabled { pattern } else { pattern.weak() },
        RichText::new(&r.rule_type).color(color),
        yes_no(r.enabled),
    ]
}

fn bypass_row(r: &BypassRule) -> Vec<RichText> {
    let pattern = RichText::new(&r.pattern).monospace();
    vec![
        if r.enabled { pattern } else { pattern.weak() },
        yes_no(r.is_regex),
        RichText::new(&r.description),
        yes_no(r.enabled),
    ]
}

impl Tab for ScopeTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if self.loaded.as_ref() != Some(&ctx.current_project) {
            *self = Self { bypass: self.bypass, ..Self::new() };
            self.loaded = Some(ctx.current_project.clone());
            if ctx.current_project.is_some() {
                self.load_scope(ctx);
                self.load_bypass(ctx);
            }
        }
        self.drain(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        if self.bypass {
            self.ui_bypass(ui, ctx);
        } else {
            self.ui_scope(ui, ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::collections::render;

    #[test]
    fn rejected_bypass_rule_keeps_the_form() {
        let mut tab = ScopeTab::new();
        tab.form.pattern = "(".into();
        let op = Op::SaveBypass { edited: false };
        assert!(tab.on_op(op.clone(), Err("Invalid regex".into())).is_none());
        assert_eq!(tab.form.pattern, "(");
        assert_eq!(tab.notice, Some(("Bypass: Invalid regex".into(), true)));
        let msg = tab.on_op(op, Ok(Value::Null));
        assert_eq!(msg.as_deref(), Some("Regla de bypass añadida"));
        assert!(tab.form.pattern.is_empty() && tab.notice.is_none());
    }

    #[test]
    fn editing_does_not_touch_enabled() {
        let mut form = BypassForm { pattern: " a ".into(), ..Default::default() };
        assert_eq!(form.to_json()["enabled"], true);
        form.editing = Some(3);
        assert!(form.to_json().get("enabled").is_none());
        assert_eq!(form.to_json()["pattern"], "a");
    }

    #[test]
    fn scope_field_clears_only_what_was_saved() {
        let mut tab = ScopeTab::new();
        tab.new_pattern = "b.com".into();
        tab.on_op(Op::AddScope("a.com".into()), Ok(Value::Null));
        assert_eq!(tab.new_pattern, "b.com");
        tab.on_op(Op::AddScope("b.com".into()), Err("x".into()));
        assert_eq!(tab.new_pattern, "b.com");
        tab.on_op(Op::AddScope("b.com".into()), Ok(Value::Null));
        assert!(tab.new_pattern.is_empty());
    }

    #[test]
    fn preset_reports_added_rules() {
        let mut tab = ScopeTab::new();
        let msg = tab.on_op(Op::Preset, Ok(json!({"added": 4}))).unwrap();
        assert_eq!(msg, "Preset aplicado (4 reglas nuevas)");
    }

    #[test]
    fn renders_every_state() {
        let mut tab = ScopeTab::new();
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.scope_rules = vec![ScopeRule::default(), ScopeRule::default()];
        tab.scope_table.selected = Some(1);
        tab.notice = Some(("e".into(), true));
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.set_bypass(true);
        tab.bypass_rules = vec![BypassRule::default(), BypassRule::default()];
        tab.form.editing = Some(1);
        let rules = vec![PresetRule { pattern: "x".into() }];
        tab.presets = [("cdn".to_string(), rules)].into();
        tab.status =
            Some(BypassStatus { enabled_rules_count: 1, status: "active".into() });
        render(|ui, ctx| tab.ui(ui, ctx));
    }
}
