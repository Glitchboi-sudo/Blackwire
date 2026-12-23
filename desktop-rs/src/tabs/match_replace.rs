//! Tab Match & Replace: edita las reglas de la extensión `match_replace`, que
//! reescribe URL/headers/body dentro de mitmproxy.
//!
//! El PUT reemplaza la config entera: cada cambio se aplica sobre la config
//! recién leída, para no pisar lo que haya guardado otra vista (Extensions).

use std::sync::mpsc::channel;

use egui::RichText;
use serde_json::{Value, json};

use crate::api::{ApiClient, ApiError};
use crate::bridge::fetch;
use crate::ctx::AppCtx;

use super::Tab;
use super::collections::{ListTable, Notice, Rx, show_notice, take, yes_no};

const WHEN: [&str; 3] = ["request", "response", "both"];
const TARGET: [&str; 3] = ["url", "headers", "body"];

/// Cambio sobre la config. Las reglas no tienen id: se identifican por su
/// posición y su contenido.
#[derive(Debug, Clone)]
enum Edit {
    Enable(bool),
    Add(Value),
    Toggle(usize, Value),
    Delete(usize, Value),
}

/// Reglas de la config. Error si no se entienden: guardar las borraría.
fn rules_of(config: &Value) -> Result<Vec<Value>, String> {
    match &config["rules"] {
        Value::Null => Ok(Vec::new()),
        Value::Array(rules) => Ok(rules.clone()),
        _ => Err("la config guardada no tiene una lista de reglas".into()),
    }
}

/// Config con el cambio aplicado; conserva las claves que no conoce.
fn apply(config: &Value, edit: &Edit) -> Result<Value, String> {
    let mut rules = rules_of(config)?;
    let find = |rules: &[Value], index: usize, rule: &Value| {
        if rules.get(index) == Some(rule) {
            return Ok(index);
        }
        let found = rules.iter().position(|r| r == rule);
        found.ok_or("la regla cambió mientras tanto; vuelve a intentarlo")
    };
    let mut out = config.as_object().cloned().unwrap_or_default();
    match edit {
        Edit::Enable(on) => {
            out.insert("enabled".into(), json!(on));
        }
        Edit::Add(rule) => rules.push(rule.clone()),
        Edit::Toggle(index, rule) => {
            let at = find(&rules, *index, rule)?;
            let on = is_on(&rules[at]);
            rules[at]["enabled"] = json!(!on);
        }
        Edit::Delete(index, rule) => {
            let at = find(&rules, *index, rule)?;
            rules.remove(at);
        }
    }
    out.entry("enabled").or_insert(json!(false));
    out.insert("rules".into(), Value::Array(rules));
    Ok(Value::Object(out))
}

fn is_on(rule: &Value) -> bool {
    rule["enabled"].as_bool().unwrap_or(true)
}

/// Config de la extensión según el backend.
async fn read_config(api: &ApiClient) -> Result<Value, ApiError> {
    let v: Value = api.get("/api/extensions").await?;
    let found = v["extensions"]
        .as_array()
        .and_then(|list| list.iter().find(|e| e["name"] == "match_replace"));
    let ext = found.ok_or_else(|| {
        ApiError::Server("extensión no disponible en el backend".into())
    })?;
    Ok(ext["config"].clone())
}

struct Form {
    when: String,
    target: String,
    header: String,
    pattern: String,
    replace: String,
    regex: bool,
    ignore_case: bool,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            when: "request".into(),
            target: "url".into(),
            header: String::new(),
            pattern: String::new(),
            replace: String::new(),
            regex: false,
            ignore_case: false,
        }
    }
}

impl Form {
    /// Regla nueva. El patrón va tal cual: sus espacios son significativos.
    fn rule(&self) -> Result<Value, String> {
        if self.pattern.is_empty() {
            return Err("El patrón no puede estar vacío".into());
        }
        Ok(json!({
            "enabled": true,
            "when": self.when,
            "target": self.target,
            "pattern": self.pattern,
            "replace": self.replace,
            "regex": self.regex,
            "ignore_case": self.ignore_case,
            "header": self.header.trim(),
        }))
    }
}

pub struct MatchReplaceTab {
    loaded: Option<Option<String>>,
    /// Última config leída; `None` hasta que una carga termine bien.
    config: Option<Value>,
    rules: Vec<Value>,
    table: ListTable,
    form: Form,
    load_rx: Option<Rx<Value>>,
    /// Guardado en curso y si viene del formulario.
    save: Option<(bool, Option<Rx<Value>>)>,
    notice: Notice,
}

impl MatchReplaceTab {
    pub fn new() -> Self {
        Self {
            loaded: None,
            config: None,
            rules: Vec::new(),
            table: ListTable::default(),
            form: Form::default(),
            load_rx: None,
            save: None,
            notice: None,
        }
    }

    fn reload(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.load_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| Box::pin(async move { read_config(&api).await }));
    }

    fn save(&mut self, ctx: &AppCtx, edit: Edit) {
        let (tx, rx) = channel();
        self.save = Some((matches!(edit, Edit::Add(_)), Some(rx)));
        fetch(&ctx.cmd, tx, move |api| {
            Box::pin(async move {
                let current = read_config(&api).await?;
                let config = apply(&current, &edit).map_err(ApiError::Server)?;
                api.put::<Value>("/api/extensions/match_replace", &config).await?;
                Ok(config)
            })
        });
    }

    fn set_config(&mut self, config: Value) -> Result<(), String> {
        let rules = rules_of(&config)?;
        if rules.len() != self.rules.len() {
            self.table.selected = None;
        }
        self.rules = rules;
        self.config = Some(config);
        Ok(())
    }

    fn drain(&mut self, ctx: &AppCtx) {
        if let Some(res) = take(&mut self.load_rx) {
            self.notice = match res.and_then(|config| self.set_config(config)) {
                Ok(()) => None,
                Err(e) => Some((format!("Match & Replace: {e}"), true)),
            };
        }
        let Some((from_form, rx)) = &mut self.save else { return };
        let from_form = *from_form;
        let res = take(rx);
        if rx.is_none() {
            self.save = None;
        }
        match res {
            Some(Ok(config)) => {
                self.notice = None;
                // Ya pasó por `rules_of` al aplicar el cambio.
                let _ = self.set_config(config);
                if from_form {
                    self.form.pattern.clear();
                    self.form.replace.clear();
                }
                let n = self.rules.len();
                ctx.notify(format!("Match & Replace: {n} regla(s) guardadas"));
            }
            Some(Err(e)) => {
                self.reload(ctx);
                self.notice = Some((format!("Match & Replace: {e}"), true));
            }
            None => {}
        }
    }

    fn ui_form(&mut self, ui: &mut egui::Ui) -> Option<Edit> {
        ui.strong("Nueva regla");
        let form = &mut self.form;
        let combo = |ui: &mut egui::Ui, id: &str, value: &mut String, all: &[&str]| {
            egui::ComboBox::from_id_salt(id).selected_text(value.clone()).show_ui(
                ui,
                |ui| {
                    for v in all {
                        ui.selectable_value(value, (*v).to_string(), *v);
                    }
                },
            );
        };
        egui::Grid::new("mr_form").num_columns(2).show(ui, |ui| {
            ui.label("Cuándo");
            combo(ui, "mr_when", &mut form.when, &WHEN);
            ui.end_row();
            ui.label("Objetivo");
            combo(ui, "mr_target", &mut form.target, &TARGET);
            ui.end_row();
            for (label, text, hint) in [
                ("Header", &mut form.header, "(si objetivo=headers; vacío = todos)"),
                ("Patrón", &mut form.pattern, "texto o regex a buscar"),
                ("Reemplazo", &mut form.replace, "reemplazo"),
            ] {
                ui.label(label);
                let edit = egui::TextEdit::singleline(text)
                    .font(egui::TextStyle::Monospace)
                    .hint_text(hint)
                    .desired_width(380.0);
                ui.add_enabled(label != "Header" || form.target == "headers", edit);
                ui.end_row();
            }
        });
        let mut add = false;
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut form.regex, "Regex");
            ui.checkbox(&mut form.ignore_case, "Ignorar mayúsculas (solo regex)");
            add = ui.button("Añadir regla").clicked();
        });
        if !add {
            return None;
        }
        match form.rule() {
            Ok(rule) => Some(Edit::Add(rule)),
            Err(e) => {
                self.notice = Some((e, true));
                None
            }
        }
    }

    fn ui_rules(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &AppCtx,
        idle: bool,
    ) -> Option<Edit> {
        let mut edit = None;
        let picked = self.table.selected.and_then(|i| Some((i, self.rules.get(i)?)));
        ui.horizontal(|ui| {
            let can = idle && picked.is_some();
            let toggle = ui.add_enabled(can, egui::Button::new("Activar/Desactivar"));
            let delete = ui.add_enabled(can, egui::Button::new("Eliminar"));
            if let Some((i, rule)) = picked {
                if toggle.clicked() {
                    edit = Some(Edit::Toggle(i, rule.clone()));
                } else if delete.clicked() {
                    edit = Some(Edit::Delete(i, rule.clone()));
                }
            }
        });
        let columns = [
            ("Activa", 60.0),
            ("Cuándo", 85.0),
            ("Objetivo", 80.0),
            ("Patrón", 0.0),
            ("Reemplazo", 0.0),
            ("Regex", 60.0),
            ("Header", 110.0),
        ];
        ui.horizontal(|ui| {
            if ui.button("Recargar").clicked() {
                self.reload(ctx);
            }
            ui.weak(format!("{} regla(s)", self.rules.len()));
        });
        let rows: Vec<_> = self.rules.iter().map(rule_row).collect();
        if let Some(i) = self.table.show(ui, "mr_rules", &columns, &rows) {
            if let Some(rule) = self.rules.get(i).filter(|_| idle) {
                edit = Some(Edit::Toggle(i, rule.clone()));
            }
        }
        edit
    }
}

fn rule_row(r: &Value) -> Vec<RichText> {
    let text = |key: &str, default: &str| {
        RichText::new(r[key].as_str().unwrap_or(default)).monospace()
    };
    let header = if r["target"] == "headers" { "header" } else { "" };
    vec![
        yes_no(is_on(r)),
        text("when", "request"),
        text("target", "url"),
        text("pattern", ""),
        text("replace", ""),
        yes_no(r["regex"].as_bool().unwrap_or(false)),
        text(header, ""),
    ]
}

impl Tab for MatchReplaceTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if self.loaded.as_ref() != Some(&ctx.current_project) {
            *self = Self::new();
            self.loaded = Some(ctx.current_project.clone());
            if ctx.current_project.is_some() {
                self.reload(ctx);
            }
        }
        self.drain(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        let Some(config) = &self.config else {
            // Sin haber leído la config no se puede editar nada.
            if self.load_rx.is_some() {
                ui.spinner();
            } else if ui.button("Recargar").clicked() {
                self.reload(ctx);
            }
            return;
        };
        let idle = self.save.is_none();
        let mut edit = None;
        let mut on = config["enabled"].as_bool().unwrap_or(false);
        let check = egui::Checkbox::new(&mut on, "Match & Replace activo");
        if ui.add_enabled(idle, check).changed() {
            edit = Some(Edit::Enable(on));
        }
        ui.separator();
        edit = ui.add_enabled_ui(idle, |ui| self.ui_form(ui)).inner.or(edit);
        ui.separator();
        edit = self.ui_rules(ui, ctx, idle).or(edit);
        if let Some(edit) = edit {
            self.save(ctx, edit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::collections::render;

    fn config() -> Value {
        json!({"extra": 1, "enabled": true, "rules": [
            {"pattern": "a", "header": null, "nuevo": 7},
            {"pattern": "b", "enabled": false},
        ]})
    }

    #[test]
    fn edits_keep_unknown_keys_and_other_rules() {
        let c = config();
        let first = c["rules"][0].clone();
        let out = apply(&c, &Edit::Toggle(0, first.clone())).unwrap();
        assert_eq!(out["extra"], 1);
        assert_eq!(out["rules"][0]["enabled"], false);
        assert_eq!(out["rules"][0]["nuevo"], 7);
        assert_eq!(out["rules"][1], c["rules"][1]);
        let out = apply(&c, &Edit::Delete(0, first)).unwrap();
        assert_eq!(out["rules"], json!([{"pattern": "b", "enabled": false}]));
        let out = apply(&c, &Edit::Enable(false)).unwrap();
        assert_eq!((&out["enabled"], &out["rules"]), (&json!(false), &c["rules"]));
    }

    /// La lista cambió desde que se dibujó: se busca la regla, no la posición.
    #[test]
    fn edits_find_the_rule_that_moved() {
        let c = config();
        let second = c["rules"][1].clone();
        let out = apply(&c, &Edit::Delete(0, second)).unwrap();
        assert_eq!(out["rules"][0]["pattern"], "a");
        assert!(apply(&c, &Edit::Delete(0, json!({"pattern": "z"}))).is_err());
    }

    #[test]
    fn unreadable_rules_are_never_overwritten() {
        let broken = json!({"rules": "x"});
        assert!(apply(&broken, &Edit::Add(json!({}))).is_err());
        let out = apply(&Value::Null, &Edit::Add(json!({"pattern": "a"}))).unwrap();
        assert_eq!(out, json!({"enabled": false, "rules": [{"pattern": "a"}]}));
    }

    #[test]
    fn pattern_spaces_are_kept() {
        let mut form = Form::default();
        assert!(form.rule().is_err());
        form.pattern = " a ".into();
        assert_eq!(form.rule().unwrap()["pattern"], " a ");
    }

    #[test]
    fn renders_every_state() {
        let mut tab = MatchReplaceTab::new();
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.set_config(config()).unwrap();
        tab.table.selected = Some(1);
        render(|ui, ctx| tab.ui(ui, ctx));
    }
}
