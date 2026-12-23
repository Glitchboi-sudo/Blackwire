//! Tab Comparer: dos textos editables (A/B) y su diff por líneas lado a lado.
//!
//! Se rellenan a mano o con "Comparar: fijar A/B" desde otras tabs; cada lado
//! puede mostrar el request o la response del item recibido. Por defecto, como
//! en el original, A toma el request y B la response.

use std::sync::mpsc::{Receiver, channel};

use crate::ctx::{AppCtx, TabAction};
use crate::widgets::diff_view::{Diff, diff_lines};
use crate::widgets::{Axis, CodeEditor, Highlight, diff_view, split};

use super::Tab;
use super::webhook_site::take;

/// El resaltado se recalcula en cada frame: solo para textos moderados.
const HIGHLIGHT_MAX: usize = 100_000;

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Source {
    Request,
    Response,
}

struct Item {
    label: String,
    request: String,
    response: String,
}

struct Side {
    text: String,
    item: Option<Item>,
    source: Source,
}

impl Side {
    fn new() -> Self {
        Self { text: String::new(), item: None, source: Source::Request }
    }

    fn set(&mut self, item: Item, source: Source) {
        self.item = Some(item);
        self.load(source);
    }

    /// Vuelca en el editor el request o la response del item.
    fn load(&mut self, source: Source) {
        let Some(item) = &self.item else { return };
        self.source = source;
        self.text = match source {
            Source::Request => item.request.clone(),
            Source::Response if item.response.is_empty() => "(sin respuesta)".into(),
            Source::Response => item.response.clone(),
        };
    }

    /// Devuelve `true` si cambió el texto.
    fn ui(&mut self, ui: &mut egui::Ui, name: &str, color: egui::Color32) -> bool {
        let mut load = None;
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.colored_label(color, egui::RichText::new(name).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let filled = !self.text.is_empty() || self.item.is_some();
                clear = ui
                    .add_enabled(filled, egui::Button::new("✕"))
                    .on_hover_text("Limpiar este lado")
                    .clicked();
                let Some(item) = &self.item else { return };
                for (source, label) in
                    [(Source::Response, "Response"), (Source::Request, "Request")]
                {
                    let on = self.source == source;
                    if ui.add(egui::Button::selectable(on, label)).clicked() {
                        load = Some(source);
                    }
                }
                let text = egui::RichText::new(&item.label).weak().small();
                ui.add(egui::Label::new(text).truncate());
            });
        });
        let highlight = if self.text.len() < HIGHLIGHT_MAX {
            Highlight::Http
        } else {
            Highlight::None
        };
        let edited = egui::ScrollArea::vertical()
            .id_salt(name)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                CodeEditor::new(&mut self.text).highlight(highlight).show(ui).changed()
            })
            .inner;
        if clear {
            *self = Self::new();
        }
        if let Some(source) = load {
            self.load(source);
        }
        edited || clear || load.is_some()
    }
}

pub struct CompareTab {
    a: Side,
    b: Side,
    diff: Option<Diff>,
    diff_rx: Option<Receiver<Diff>>,
    /// Comparar en cuanto se pinte la tab (llegaron items nuevos).
    pending: bool,
    /// El texto cambió después de comparar.
    stale: bool,
    inputs: f32,
    sides: f32,
}

impl CompareTab {
    pub fn new() -> Self {
        Self {
            a: Side::new(),
            b: Side::new(),
            diff: None,
            diff_rx: None,
            pending: false,
            stale: false,
            inputs: 0.4,
            sides: 0.5,
        }
    }

    /// Calcula el diff en otro hilo (con textos grandes tarda segundos).
    fn compare(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        self.diff_rx = Some(rx);
        self.pending = false;
        self.stale = false;
        let (a, b, ctx) = (self.a.text.clone(), self.b.text.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(diff_lines(&a, &b));
            ctx.request_repaint();
        });
    }

    fn clear(&mut self) {
        let (inputs, sides) = (self.inputs, self.sides);
        *self = Self { inputs, sides, ..Self::new() };
    }

    fn actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Comparar").clicked() {
                self.compare(ui.ctx());
            }
            if ui.button("⇄").on_hover_text("Intercambiar A y B").clicked() {
                std::mem::swap(&mut self.a, &mut self.b);
                self.pending = self.diff.is_some();
            }
            if ui.button("Limpiar").clicked() {
                self.clear();
            }
            if self.diff_rx.is_some() {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let Some(d) = &self.diff else { return };
                ui.label(format!("{} añadidas · {} eliminadas", d.added, d.removed));
                if self.stale {
                    ui.weak("(el texto cambió, vuelve a comparar)");
                }
            });
        });
    }
}

impl Tab for CompareTab {
    fn on_action(&mut self, action: &TabAction) {
        let (side, source, label, request, response) = match action {
            TabAction::SetCompareA { label, request, response } => {
                (&mut self.a, Source::Request, label, request, response)
            }
            TabAction::SetCompareB { label, request, response } => {
                (&mut self.b, Source::Response, label, request, response)
            }
            _ => return,
        };
        let item = Item {
            label: label.clone(),
            request: request.clone(),
            response: response.clone(),
        };
        side.set(item, source);
        self.pending = !self.a.text.is_empty() && !self.b.text.is_empty();
        self.stale = true;
    }

    fn ui(&mut self, ui: &mut egui::Ui, _ctx: &AppCtx) {
        if let Some(diff) = take(&mut self.diff_rx) {
            self.diff = Some(diff);
        }
        if self.pending {
            self.compare(ui.ctx());
        }
        let theme = crate::theme::current();
        let (mut inputs, mut sides) = (self.inputs, self.sides);
        split(ui, "inputs", Axis::Vertical, &mut inputs, 0.4, 90.0, |top, bottom| {
            split(top, "sides", Axis::Horizontal, &mut sides, 0.5, 160.0, |a, b| {
                self.stale |= self.a.ui(a, "A", theme.accent);
                self.stale |= self.b.ui(b, "B", theme.green);
            });
            self.actions(bottom);
            bottom.separator();
            match &self.diff {
                Some(diff) => {
                    diff_view(bottom, diff);
                }
                None => {
                    bottom.weak(
                        "Pega dos textos o usa «Comparar: fijar A» y «Comparar: fijar B» \
                         en History, y pulsa Comparar.",
                    );
                }
            }
        });
        (self.inputs, self.sides) = (inputs, sides);
    }
}

#[cfg(test)]
mod tests {
    use super::super::webhook_site::testing::render;
    use super::*;

    fn action(a: bool, response: &str) -> TabAction {
        let (label, request) = ("GET u".to_string(), "GET u".to_string());
        let response = response.to_string();
        if a {
            TabAction::SetCompareA { label, request, response }
        } else {
            TabAction::SetCompareB { label, request, response }
        }
    }

    /// Flujo por defecto del original: A = request, B = response.
    #[test]
    fn request_goes_to_a_and_response_to_b() {
        let mut tab = CompareTab::new();
        tab.on_action(&action(true, "HTTP 200"));
        assert!(!tab.pending);
        tab.on_action(&action(false, "HTTP 200"));
        assert_eq!((tab.a.text.as_str(), tab.b.text.as_str()), ("GET u", "HTTP 200"));
        assert!(tab.pending);
        tab.a.load(Source::Response);
        assert_eq!(tab.a.text, "HTTP 200");
        assert_eq!(tab.b.source, Source::Response);
    }

    #[test]
    fn renders_the_diff_and_its_summary() {
        let mut tab = CompareTab::new();
        tab.on_action(&action(true, "HTTP 200"));
        tab.on_action(&action(false, "HTTP 200"));
        tab.pending = false;
        tab.diff = Some(diff_lines("igual\nviejo", "igual\nnuevo\nmás"));
        let text = render(&mut tab);
        assert!(text.contains("2 añadidas · 1 eliminadas"), "{text}");
        assert!(text.contains("viejo") && text.contains("más"), "{text}");
    }

    #[test]
    fn missing_response_is_explicit() {
        let mut tab = CompareTab::new();
        tab.on_action(&action(false, ""));
        assert_eq!(tab.b.text, "(sin respuesta)");
    }
}
