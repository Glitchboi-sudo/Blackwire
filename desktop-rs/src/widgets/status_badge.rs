//! Etiquetas chicas coloreadas para status HTTP y método.

/// Badge de status HTTP coloreado por clase (2xx/3xx/4xx/5xx).
pub fn status_badge(ui: &mut egui::Ui, status: Option<i64>) {
    let (text, color) = match status {
        Some(code) => (
            code.to_string(),
            crate::theme::status_color(code),
        ),
        None => ("—".to_string(), egui::Color32::GRAY),
    };
    ui.monospace(egui::RichText::new(text).color(color).strong());
}

/// Método HTTP en monospace con su color característico.
pub fn method_label(ui: &mut egui::Ui, method: &str) {
    ui.monospace(
        egui::RichText::new(method)
            .color(crate::theme::method_color(method))
            .strong(),
    );
}
