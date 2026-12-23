//! Constructor visual de HTTPQL (equivale a `filter_builder.py`): filas
//! campo/operador/valor con vista previa validada por el parser real.

use crate::httpql;

struct Row {
    /// `ns.campo`
    field: String,
    op: &'static str,
    value: String,
}

impl Row {
    fn new() -> Self {
        Self { field: "req.method".into(), op: "eq", value: String::new() }
    }

    fn clause(&self) -> Option<String> {
        let value = self.value.trim();
        (!value.is_empty())
            .then(|| format!("{}.{}:{}", self.field, self.op, quote(value)))
    }
}

pub struct FilterBuilder {
    rows: Vec<Row>,
    any: bool,
}

/// Deja el valor crudo si es una palabra HTTPQL; si no, lo entrecomilla.
/// (Los `:` obligan a entrecomillar: el tokenizer corta la palabra ahí.)
fn quote(value: &str) -> String {
    let bare = value.chars().all(|c| c.is_ascii_alphanumeric() || "_.%*?-/&+=@".contains(c))
        && !matches!(value.to_ascii_uppercase().as_str(), "AND" | "OR");
    if bare {
        return value.to_string();
    }
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

impl FilterBuilder {
    pub fn new() -> Self {
        Self { rows: vec![Row::new()], any: false }
    }

    fn query(&self) -> String {
        let clauses: Vec<String> = self.rows.iter().filter_map(Row::clause).collect();
        clauses.join(if self.any { " OR " } else { " AND " })
    }

    /// Dibuja la ventana. `Some(query)` al aceptar; `open` pasa a false al
    /// aceptar o cancelar.
    pub fn show(&mut self, ctx: &egui::Context, open: &mut bool) -> Option<String> {
        let mut accepted = None;
        let mut keep = *open;
        egui::Window::new("Constructor de filtro HTTPQL")
            .open(&mut keep)
            .collapsible(false)
            .default_width(480.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Combinar con:");
                    ui.selectable_value(&mut self.any, false, "AND");
                    ui.selectable_value(&mut self.any, true, "OR");
                    if ui.button("+ Condición").clicked() {
                        self.rows.push(Row::new());
                    }
                });
                ui.separator();
                let mut remove = None;
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for (i, row) in self.rows.iter_mut().enumerate() {
                        ui.push_id(i, |ui| {
                            ui.horizontal(|ui| {
                                row_ui(ui, row);
                                if ui
                                    .button("✕")
                                    .on_hover_text("Quitar condición")
                                    .clicked()
                                {
                                    remove = Some(i);
                                }
                            });
                        });
                    }
                });
                if let Some(i) = remove {
                    self.rows.remove(i);
                }
                ui.separator();
                let query = self.query();
                ui.label("Vista previa:");
                ui.monospace(if query.is_empty() { "—" } else { &query });
                let error = httpql::parse(&query).err();
                if let Some(e) = &error {
                    ui.colored_label(
                        crate::theme::current().red,
                        format!("HTTPQL: {e}"),
                    );
                }
                ui.horizontal(|ui| {
                    let ok = !query.is_empty() && error.is_none();
                    if ui.add_enabled(ok, egui::Button::new("Aplicar")).clicked() {
                        accepted = Some(query.clone());
                    }
                    if ui.button("Cancelar").clicked() {
                        *open = false;
                    }
                });
            });
        *open &= keep && accepted.is_none();
        accepted
    }
}

fn row_ui(ui: &mut egui::Ui, row: &mut Row) {
    egui::ComboBox::from_id_salt("field").selected_text(&row.field).width(110.0).show_ui(
        ui,
        |ui| {
            for name in httpql::field_names() {
                ui.selectable_value(&mut row.field, name.clone(), &name);
            }
        },
    );
    let field = row.field.split_once('.').map_or("", |(_, f)| f);
    let ops = httpql::operators(field);
    if !ops.contains(&row.op) {
        row.op = ops[0];
    }
    egui::ComboBox::from_id_salt("op").selected_text(row.op).width(70.0).show_ui(ui, |ui| {
        for op in ops {
            ui.selectable_value(&mut row.op, op, *op);
        }
    });
    ui.add(
        egui::TextEdit::singleline(&mut row.value).hint_text("valor").desired_width(200.0),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_queries_always_parse_back_to_the_value() {
        for value in ["GET", "a b", "say \"hi\"", r"\d+\.js", "http://x:80/", "and", "(x)"] {
            let mut b = FilterBuilder::new();
            b.rows[0].field = "req.path".into();
            b.rows[0].op = "regex";
            b.rows[0].value = value.into();
            let ast = httpql::parse(&b.query()).unwrap().unwrap();
            assert_eq!(ast["value"], value);
        }
    }

    #[test]
    fn empty_rows_are_skipped_and_join_is_respected() {
        let mut b = FilterBuilder::new();
        b.rows[0].value = "GET".into();
        b.rows.push(Row::new());
        b.rows.push(Row { field: "resp.code".into(), op: "gte", value: "400".into() });
        assert_eq!(b.query(), "req.method.eq:GET AND resp.code.gte:400");
        b.any = true;
        assert!(b.query().contains(" OR "));
    }
}
