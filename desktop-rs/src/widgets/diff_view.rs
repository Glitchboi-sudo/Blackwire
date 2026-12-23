//! Diff por líneas alineado en dos columnas (equivale a `diff.py` más la tabla
//! del Comparer).

use std::time::Duration;

use egui::{RichText, Sense, vec2};
use similar::{ChangeTag, TextDiff};

/// Pasado este tiempo `similar` da un diff correcto pero no mínimo.
const TIMEOUT: Duration = Duration::from_secs(3);
/// Las líneas enormes (JSON minificado) se recortan solo al pintarlas.
const CELL_CHARS: usize = 1000;
const HOVER_CHARS: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Equal,
    Added,
    Removed,
}

/// Fila alineada; cada lado lleva su número de línea (desde 1) y su texto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    pub kind: LineKind,
    pub a: Option<(usize, String)>,
    pub b: Option<(usize, String)>,
}

#[derive(Debug, Default)]
pub struct Diff {
    pub rows: Vec<DiffRow>,
    pub added: usize,
    pub removed: usize,
}

/// Alinea dos textos por líneas. Corta en `\n` y descarta el separador, así una
/// última línea sin salto es igual a la misma línea con él.
pub fn diff_lines(a: &str, b: &str) -> Diff {
    let old: Vec<&str> = a.split('\n').collect();
    let new: Vec<&str> = b.split('\n').collect();
    let text = TextDiff::configure().timeout(TIMEOUT).diff_slices(&old, &new);
    let mut diff = Diff::default();
    for change in text.iter_all_changes() {
        let side =
            |index: Option<usize>| index.map(|i| (i + 1, change.value().to_string()));
        let kind = match change.tag() {
            ChangeTag::Equal => LineKind::Equal,
            ChangeTag::Insert => LineKind::Added,
            ChangeTag::Delete => LineKind::Removed,
        };
        diff.added += usize::from(kind == LineKind::Added);
        diff.removed += usize::from(kind == LineKind::Removed);
        diff.rows.push(DiffRow {
            kind,
            a: side(change.old_index()),
            b: side(change.new_index()),
        });
    }
    diff
}

fn clip(text: &str, max: usize) -> &str {
    text.char_indices().nth(max).map_or(text, |(i, _)| &text[..i])
}

/// Tabla A | B: a la izquierda se marcan las líneas eliminadas y a la derecha
/// las añadidas. Solo se pintan las filas visibles.
pub fn diff_view(ui: &mut egui::Ui, diff: &Diff) {
    let theme = crate::theme::current();
    let half = ((ui.available_width() - 20.0) / 2.0).max(60.0);
    let digits = diff.rows.len().to_string().len();
    let height = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
    ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(
        ui,
        height,
        diff.rows.len(),
        |ui, range| {
            for row in &diff.rows[range] {
                let removed = row.kind == LineKind::Removed;
                let added = row.kind == LineKind::Added;
                ui.horizontal(|ui| {
                    cell(
                        ui,
                        half,
                        height,
                        digits,
                        &row.a,
                        removed.then_some(theme.red),
                    );
                    cell(
                        ui,
                        half,
                        height,
                        digits,
                        &row.b,
                        added.then_some(theme.green),
                    );
                });
            }
        },
    );
}

fn cell(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    digits: usize,
    line: &Option<(usize, String)>,
    mark: Option<egui::Color32>,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if let Some(color) = mark {
        ui.painter().rect_filled(rect, 0.0, color.gamma_multiply(0.24));
    }
    let Some((number, text)) = line else { return };
    let builder = egui::UiBuilder::new()
        .max_rect(rect)
        .layout(egui::Layout::left_to_right(egui::Align::Center));
    let mut ui = ui.new_child(builder);
    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    ui.label(RichText::new(format!("{number:>digits$}")).monospace().weak());
    let shown = RichText::new(clip(text, CELL_CHARS)).monospace();
    let label =
        ui.add(egui::Label::new(shown).truncate().show_tooltip_when_elided(false));
    let long = ui.fonts_mut(|f| {
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        f.glyph_width(&font, 'M') * text.chars().take(CELL_CHARS).count() as f32
    }) > rect.width() - 40.0;
    if long {
        label.on_hover_ui(|ui| {
            ui.monospace(clip(text, HOVER_CHARS));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_rows_and_counts() {
        let d = diff_lines("linea1\nlinea2\nlinea3", "linea1\nMOD\nlinea3\nlinea4");
        let kinds: Vec<LineKind> = d.rows.iter().map(|r| r.kind).collect();
        use LineKind::{Added, Equal, Removed};
        assert_eq!(kinds, [Equal, Removed, Added, Equal, Added]);
        assert_eq!((d.added, d.removed), (2, 1));
        assert_eq!(d.rows[1].a, Some((2, "linea2".into())));
        assert_eq!(d.rows[1].b, None);
        assert_eq!(d.rows[4].b, Some((4, "linea4".into())));
    }

    /// Regresión: el salto final hacía distinta la última línea.
    #[test]
    fn trailing_newline_does_not_change_the_last_line() {
        let d = diff_lines("a\nb\n", "a\nb");
        assert_eq!((d.added, d.removed), (0, 1));
        assert_eq!(d.rows[1].kind, LineKind::Equal);
        assert_eq!(d.rows[2].a, Some((3, String::new())));
    }

    #[test]
    fn empty_texts_are_equal() {
        let d = diff_lines("", "");
        assert_eq!((d.rows.len(), d.added, d.removed), (1, 0, 0));
    }

    #[test]
    fn clip_respects_characters() {
        assert_eq!(clip("áéí", 2), "áé");
        assert_eq!(clip("ab", 5), "ab");
    }
}
