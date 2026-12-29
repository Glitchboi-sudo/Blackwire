//! Barra de navegación lateral (equivalente a `widgets/nav_rail.py`).
//!
//! Rail sobrio, sin iconos: secciones con título en mayúsculas y botones de
//! texto. El activo se marca con una barra vertical del color de acento del
//! tema (un solo acento, como en la referencia de UI de Lab217).

use egui::{Align, Layout, RichText, Sense, Ui};

use crate::tabs::TabId;

pub const RAIL_WIDTH: f32 = 176.0;
const ITEM_HEIGHT: f32 = 28.0;

pub struct NavSection {
    pub title: &'static str,
    pub items: &'static [TabId],
}

/// Mismo orden que el shell PySide6: Config · Traffic · Tools.
pub const SECTIONS: &[NavSection] = &[
    NavSection {
        title: "Config",
        items: &[TabId::Projects, TabId::Scope, TabId::Bypass],
    },
    NavSection {
        title: "Traffic",
        items: &[
            TabId::Proxy,
            TabId::Repeater,
            TabId::Intruder,
            TabId::Collections,
            TabId::Authz,
            TabId::Issues,
            TabId::Findings,
        ],
    },
    NavSection {
        title: "Tools",
        items: &[
            TabId::Cipher,
            TabId::Compare,
            TabId::Sensitive,
            TabId::AssetProfile,
            TabId::Session,
            TabId::Macros,
            TabId::MatchReplace,
            TabId::WebhookSite,
            TabId::Extensions,
        ],
    },
];

/// Dibuja el rail y devuelve la página clickeada (si la hay).
/// `enabled` dice si el tab está habilitado (los que requieren proyecto se
/// deshabilitan sin proyecto activo).
pub fn show(ui: &mut Ui, active: TabId, enabled: impl Fn(TabId) -> bool) -> Option<TabId> {
    let mut clicked = None;
    let accent = ui.visuals().hyperlink_color;
    let txt = ui.visuals().widgets.noninteractive.fg_stroke.color;
    let txt_hover = ui.visuals().widgets.hovered.fg_stroke.color;
    let bg_hover = ui.visuals().widgets.hovered.bg_fill;
    let bg_active = ui.visuals().selection.bg_fill;

    ui.add_space(6.0);
    for (i, sec) in SECTIONS.iter().enumerate() {
        if i > 0 {
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(
                RichText::new(crate::i18n::t(sec.title).to_uppercase())
                    .small()
                    .strong()
                    .weak(),
            );
        });
        ui.add_space(2.0);

        for &id in sec.items {
            let is_active = id == active;
            let is_enabled = enabled(id);
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_HEIGHT), Sense::click());
            let resp = if is_enabled {
                resp
            } else {
                resp.on_hover_text("Selecciona un proyecto primero")
            };
            if resp.clicked() && is_enabled {
                clicked = Some(id);
            }
            let painter = ui.painter();
            if is_active {
                painter.rect_filled(rect, 0.0, bg_active);
                // Barra de acento a la izquierda (2 px).
                let bar = egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height()));
                painter.rect_filled(bar, 0.0, accent);
            } else if resp.hovered() && is_enabled {
                painter.rect_filled(rect, 0.0, bg_hover);
            }
            let color = if !is_enabled {
                txt.gamma_multiply(0.4)
            } else if is_active || resp.hovered() {
                txt_hover
            } else {
                txt
            };
            let text = RichText::new(crate::i18n::menu(id.title())).color(color).size(13.0);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(rect.shrink2(egui::vec2(10.0, 0.0)))
                    .layout(Layout::left_to_right(Align::Center)),
            );
            // No seleccionable: si no, el texto se queda con el clic de la fila.
            child.add(egui::Label::new(text).selectable(false));
        }
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pinchar sobre las letras navega igual que pinchar en el hueco.
    #[test]
    fn clicking_the_text_navigates() {
        let ctx = egui::Context::default();
        let mut clicked = None;
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(input, |ui| {
                clicked = clicked.or(show(ui, TabId::Proxy, |_| true));
            })
            .drop_without_applying_deltas();
        };
        frame(vec![]);
        frame(vec![]);
        // Recorre el rail de arriba abajo por encima del texto.
        for y in (0..400).step_by(8) {
            let pos = egui::pos2(24.0, y as f32);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            frame(vec![button(true)]);
            frame(vec![button(false)]);
        }
        assert!(clicked == Some(TabId::Projects), "la primera fila responde");
    }
}
