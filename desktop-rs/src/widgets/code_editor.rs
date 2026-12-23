//! Editor de texto multilínea con resaltado opcional de HTTP / JSON.

use super::body_view::{Kind, highlight_job};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Highlight {
    /// Mensaje completo: línea inicial, headers y body.
    Http,
    /// Solo headers.
    Headers,
    /// Solo body (JSON).
    Body,
    None,
}

pub struct CodeEditor<'a> {
    text: &'a mut String,
    readonly: bool,
    highlight: Highlight,
    desired_rows: usize,
}

impl<'a> CodeEditor<'a> {
    pub fn new(text: &'a mut String) -> Self {
        Self { text, readonly: false, highlight: Highlight::None, desired_rows: 12 }
    }

    /// Seleccionable y copiable, pero no editable.
    pub fn readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    pub fn highlight(mut self, highlight: Highlight) -> Self {
        self.highlight = highlight;
        self
    }

    pub fn desired_rows(mut self, rows: usize) -> Self {
        self.desired_rows = rows;
        self
    }

    pub fn show(self, ui: &mut egui::Ui) -> egui::Response {
        let kind = match self.highlight {
            Highlight::Http => Some(Kind::Message),
            Highlight::Headers => Some(Kind::Headers),
            Highlight::Body => Some(Kind::Body),
            Highlight::None => None,
        };
        let mut layouter = move |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let mut job = match kind {
                Some(kind) => highlight_job(buf.as_str(), kind, font.size),
                None => egui::text::LayoutJob::simple(
                    buf.as_str().to_string(),
                    font,
                    ui.visuals().text_color(),
                    wrap,
                ),
            };
            job.wrap.max_width = wrap;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let mut frozen = self.text.as_str();
        let edit = if self.readonly {
            egui::TextEdit::multiline(&mut frozen)
        } else {
            egui::TextEdit::multiline(&mut *self.text)
        };
        let out = edit
            .font(egui::TextStyle::Monospace)
            .desired_rows(self.desired_rows)
            .desired_width(f32::INFINITY)
            .layouter(&mut layouter)
            .show(ui);
        super::selection::attach(ui, &out, self.text, |_| {});
        out.response.response
    }
}
