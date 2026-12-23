//! Divisor arrastrable entre dos zonas.
//!
//! Los rectángulos se calculan a partir de una fracción y cada zona se pinta
//! recortada al suyo: el contenido nunca puede empujar al vecino ni agrandar
//! el panel (la causa del resize inestable del layout anterior).

use egui::{CursorIcon, Rect, Sense, Stroke, Ui, UiBuilder};

const HANDLE: f32 = 7.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Izquierda | derecha.
    Horizontal,
    /// Arriba / abajo.
    Vertical,
}

/// Longitud de la primera zona, respetando un mínimo en ambos lados.
fn first_len(total: f32, frac: f32, min: f32) -> f32 {
    let usable = (total - HANDLE).max(0.0);
    let min = min.min(usable / 2.0);
    (usable * frac).clamp(min, usable - min)
}

/// Pinta `a` y `b` separados por un divisor. `frac` (0..1) se actualiza al
/// arrastrar; doble clic lo devuelve a `default`.
pub fn split(
    ui: &mut Ui,
    id: &str,
    axis: Axis,
    frac: &mut f32,
    default: f32,
    min: f32,
    add: impl FnOnce(&mut Ui, &mut Ui),
) {
    let area = ui.available_rect_before_wrap();
    ui.allocate_rect(area, Sense::hover());
    let id = ui.id().with(id);
    let horizontal = axis == Axis::Horizontal;
    let (start, total) = if horizontal {
        (area.min.x, area.width())
    } else {
        (area.min.y, area.height())
    };
    let cut = |len: f32| -> (Rect, Rect, Rect) {
        let at = start + len;
        if horizontal {
            let (a, rest) = area.split_left_right_at_x(at);
            let (h, b) = rest.split_left_right_at_x(at + HANDLE);
            (a, h, b)
        } else {
            let (a, rest) = area.split_top_bottom_at_y(at);
            let (h, b) = rest.split_top_bottom_at_y(at + HANDLE);
            (a, h, b)
        }
    };

    let (_, handle, _) = cut(first_len(total, *frac, min));
    let resp = ui.interact(handle, id, Sense::click_and_drag());
    if resp.double_clicked() {
        *frac = default;
    } else if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
        // Posición absoluta del puntero: no acumula error entre frames.
        let at = if horizontal { pos.x } else { pos.y } - start - HANDLE / 2.0;
        let len = first_len(total, at / (total - HANDLE).max(1.0), min);
        *frac = len / (total - HANDLE).max(1.0);
    }
    let (a, handle, b) = cut(first_len(total, *frac, min));

    let active = resp.hovered() || resp.dragged();
    if active {
        ui.ctx().set_cursor_icon(if horizontal {
            CursorIcon::ResizeHorizontal
        } else {
            CursorIcon::ResizeVertical
        });
    }
    let visuals = ui.visuals();
    let color = if active {
        visuals.hyperlink_color
    } else {
        visuals.widgets.noninteractive.bg_stroke.color
    };
    let stroke = Stroke::new(1.0, color);
    if horizontal {
        ui.painter().vline(handle.center().x, handle.y_range(), stroke);
    } else {
        ui.painter().hline(handle.x_range(), handle.center().y, stroke);
    }

    let mut child = |name: &str, rect: Rect| {
        let builder = UiBuilder::new()
            .id_salt(id.with(name))
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Min));
        let mut child = ui.new_child(builder);
        child.set_clip_rect(rect.intersect(ui.clip_rect()));
        child
    };
    let (mut ui_a, mut ui_b) = (child("a", a), child("b", b));
    add(&mut ui_a, &mut ui_b);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, pos2, vec2};

    #[test]
    fn both_sides_keep_their_minimum() {
        assert_eq!(first_len(1007.0, 0.0, 100.0), 100.0);
        assert_eq!(first_len(1007.0, 1.0, 100.0), 900.0);
        // Sin sitio para los mínimos: mitad y mitad, sin pánico.
        assert_eq!(first_len(57.0, 0.9, 100.0), 25.0);
        assert_eq!(first_len(0.0, 0.5, 100.0), 0.0);
    }

    /// Regresión: con contenido más ancho que su zona, el divisor sigue al
    /// puntero y se queda donde se suelta.
    #[test]
    fn wide_content_does_not_move_the_divider() {
        let ctx = egui::Context::default();
        let mut frac = 0.5;
        let frame = |events: Vec<Event>, frac: &mut f32| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 500.0))),
                events,
                ..Default::default()
            };
            let mut widths = (0.0, 0.0);
            let out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                    split(ui, "s", Axis::Horizontal, frac, 0.5, 50.0, |a, b| {
                        widths = (a.max_rect().width(), b.max_rect().width());
                        for ui in [a, b] {
                            ui.allocate_space(vec2(5000.0, 20.0));
                        }
                    });
                });
            });
            out.drop_without_applying_deltas();
            widths
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let start = pos2(500.0, 250.0);
        frame(vec![], &mut frac);
        frame(vec![Event::PointerMoved(start)], &mut frac);
        frame(vec![button(start, true)], &mut frac);
        for x in [480.0, 400.0, 300.0] {
            frame(vec![Event::PointerMoved(pos2(x, 250.0))], &mut frac);
        }
        frame(vec![button(pos2(300.0, 250.0), false)], &mut frac);
        let (a, b) = frame(vec![], &mut frac);
        assert!((a - 296.5).abs() < 1.5, "izquierda {a}");
        assert!((a + b + HANDLE - 1000.0).abs() < 0.5, "suma {}", a + b);
        for _ in 0..20 {
            assert_eq!(frame(vec![], &mut frac), (a, b), "deriva sin arrastrar");
        }
    }
}
