//! Formulario generado desde el `ui_schema` de una extensión.
//!
//! Cada field es `{name, type, label, placeholder, default, min, max,
//! options: [{value,label} | texto], help, required}`; los valores viven en
//! `config`. Un valor ausente se muestra con su default, sin escribirlo.
//!
//! `type: "list"` es una tabla editable cuyas columnas son `fields`; `type: "note"`,
//! solo texto. `show_if: {campo: valor}` oculta un campo si otro no vale eso.

use serde_json::{Map, Value, json};

/// Pinta el formulario y devuelve los campos que cambió el usuario.
pub fn schema_form(
    ui: &mut egui::Ui,
    fields: &[Value],
    config: &mut Map<String, Value>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for field in fields {
        if !visible(field, fields, config) {
            continue;
        }
        if field["type"] == "note" {
            ui.weak(field["label"].as_str().unwrap_or_default());
            ui.add_space(4.0);
            continue;
        }
        let Some(name) = field["name"].as_str() else { continue };
        let label = field["label"].as_str().unwrap_or(name);
        let required = if field["required"] == true { " *" } else { "" };
        ui.label(format!("{label}{required}"));

        let current = config.get(name).cloned().unwrap_or_else(|| default_for(field));
        let edited = match field["type"].as_str().unwrap_or("text") {
            "number" => number_input(ui, field, &current),
            "checkbox" => checkbox_input(ui, &current),
            "select" => select_input(ui, field, &current),
            "list" => list_input(ui, field, &current),
            kind => text_input(ui, field, &current, kind),
        };
        if let Some(value) = edited {
            config.insert(name.to_string(), value);
            changed.push(name.to_string());
        }
        if let Some(help) = field["help"].as_str() {
            ui.label(egui::RichText::new(help).small().weak());
        }
        ui.add_space(4.0);
    }
    changed
}

fn value_of(field: &Value, config: &Map<String, Value>) -> Value {
    let name = field["name"].as_str().unwrap_or_default();
    config.get(name).cloned().unwrap_or_else(|| default_for(field))
}

fn visible(field: &Value, fields: &[Value], config: &Map<String, Value>) -> bool {
    let Some(wanted) = field["show_if"].as_object() else { return true };
    wanted.iter().all(|(name, value)| {
        let other = fields.iter().find(|f| f["name"] == name.as_str());
        other.is_some_and(|f| value_of(f, config) == *value)
    })
}

/// Lista de objetos: una fila por elemento, con sus campos seguidos.
fn list_input(ui: &mut egui::Ui, field: &Value, current: &Value) -> Option<Value> {
    let columns = field["fields"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut rows = current.as_array().cloned().unwrap_or_default();
    let (mut changed, mut remove, mut copy) = (false, None, None);
    for (i, row) in rows.iter_mut().enumerate() {
        ui.push_id((text(&field["name"]), i), |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut item = row.as_object().cloned().unwrap_or_default();
                for column in columns {
                    if !visible(column, columns, &item) {
                        continue;
                    }
                    if let Some(value) = cell(ui, column, &value_of(column, &item)) {
                        item.insert(text(&column["name"]), value);
                        changed = true;
                    }
                }
                *row = Value::Object(item);
                if ui.small_button("Duplicar").clicked() {
                    copy = Some(i);
                }
                if ui.small_button("✕").on_hover_text("Eliminar").clicked() {
                    remove = Some(i);
                }
            });
        });
    }
    if let Some(i) = remove {
        rows.remove(i);
    } else if let Some(i) = copy {
        rows.insert(i + 1, rows[i].clone());
    }
    changed |= remove.is_some() || copy.is_some();
    if ui.button(field["add"].as_str().unwrap_or("Añadir")).clicked() {
        let named = columns.iter().filter(|c| c["name"].is_string());
        let new = named.map(|c| (text(&c["name"]), default_for(c))).collect();
        rows.push(Value::Object(new));
        changed = true;
    }
    changed.then_some(Value::Array(rows))
}

/// Un campo dentro de una fila: compacto y con la etiqueta como ayuda.
fn cell(ui: &mut egui::Ui, column: &Value, current: &Value) -> Option<Value> {
    let label = column["label"].as_str().unwrap_or_default();
    let width = column["width"].as_f64().unwrap_or(180.0).clamp(40.0, 800.0) as f32;
    match column["type"].as_str().unwrap_or("text") {
        "number" => {
            ui.label(label);
            number_input(ui, column, current)
        }
        "checkbox" => {
            let mut on = current.as_bool().unwrap_or(false);
            ui.checkbox(&mut on, label).changed().then_some(Value::Bool(on))
        }
        "select" => select_input(ui, column, current),
        kind => {
            let mut value = text(current);
            let hint = column["placeholder"].as_str().unwrap_or(label);
            let edit = egui::TextEdit::singleline(&mut value)
                .password(kind == "password")
                .hint_text(hint)
                .desired_width(width);
            let resp = ui.add(edit);
            let resp = if label.is_empty() { resp } else { resp.on_hover_text(label) };
            resp.changed().then_some(Value::String(value))
        }
    }
}

fn default_for(field: &Value) -> Value {
    if let Some(default) = field.get("default") {
        return default.clone();
    }
    match field["type"].as_str().unwrap_or("text") {
        "number" => json!(0),
        "checkbox" => json!(false),
        "list" => json!([]),
        "select" => options(field).into_iter().next().map_or(Value::Null, |(v, _)| v),
        _ => json!(""),
    }
}

/// Opciones de un select como (valor, etiqueta).
fn options(field: &Value) -> Vec<(Value, String)> {
    let list = field["options"].as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .map(|opt| {
            let value = opt.get("value").unwrap_or(opt).clone();
            let label =
                opt["label"].as_str().map_or_else(|| text(&value), str::to_string);
            (value, label)
        })
        .collect()
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Los enteros se guardan como enteros (500, no 500.0).
fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 { json!(n as i64) } else { json!(n) }
}

fn text_input(
    ui: &mut egui::Ui,
    field: &Value,
    current: &Value,
    kind: &str,
) -> Option<Value> {
    let mut value = text(current);
    let edit = if kind == "textarea" {
        egui::TextEdit::multiline(&mut value).desired_rows(3)
    } else {
        egui::TextEdit::singleline(&mut value).password(kind == "password")
    };
    let hint = field["placeholder"].as_str().unwrap_or_default();
    let resp = ui.add(edit.hint_text(hint).desired_width(f32::INFINITY));
    resp.changed().then_some(Value::String(value))
}

fn number_input(ui: &mut egui::Ui, field: &Value, current: &Value) -> Option<Value> {
    let mut value = current
        .as_f64()
        .or_else(|| current.as_str()?.trim().parse().ok())
        .unwrap_or(0.0);
    let min = field["min"].as_f64().unwrap_or(f64::MIN);
    let max = field["max"].as_f64().unwrap_or(f64::MAX);
    let drag = egui::DragValue::new(&mut value).range(min..=max);
    ui.add(drag).changed().then(|| number(value))
}

fn checkbox_input(ui: &mut egui::Ui, current: &Value) -> Option<Value> {
    let mut on = current.as_bool().unwrap_or(false);
    ui.checkbox(&mut on, "").changed().then_some(Value::Bool(on))
}

fn select_input(ui: &mut egui::Ui, field: &Value, current: &Value) -> Option<Value> {
    let options = options(field);
    let label = options
        .iter()
        .find(|(value, _)| value == current)
        .map_or_else(|| text(current), |(_, label)| label.clone());
    let mut picked = None;
    let salt = ("schema_select", text(&field["name"]));
    egui::ComboBox::from_id_salt(salt).selected_text(label).show_ui(ui, |ui| {
        for (value, label) in options {
            if ui.selectable_label(value == *current, label).clicked() {
                picked = Some(value);
            }
        }
    });
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regresión: las opciones de texto plano se guardaban como null.
    #[test]
    fn select_accepts_objects_and_plain_strings() {
        let field =
            json!({"type": "select", "options": ["a", {"value": 2, "label": "B"}]});
        let expected = vec![(json!("a"), "a".to_string()), (json!(2), "B".to_string())];
        assert_eq!(options(&field), expected);
        assert_eq!(default_for(&field), json!("a"));
    }

    #[test]
    fn fields_can_depend_on_another() {
        let fields = [
            json!({"name": "to", "type": "select", "options": ["all", "one"]}),
            json!({"name": "host", "show_if": {"to": "one"}}),
        ];
        let shown = |config: Value| {
            visible(&fields[1], &fields, config.as_object().unwrap())
        };
        assert!(!shown(json!({})), "cuenta el valor por defecto");
        assert!(shown(json!({"to": "one"})));
        assert_eq!(default_for(&json!({"name": "l", "type": "list"})), json!([]));
    }

    #[test]
    fn integers_stay_integers() {
        assert_eq!(number(500.0).to_string(), "500");
        assert_eq!(number(0.5).to_string(), "0.5");
    }
}
