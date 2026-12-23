//! Keyboard focus: one consistent, visible focus ring for every `PrismGlass` widget.
//!
//! The ring follows the web's `:focus-visible` rule. It appears while the user navigates with
//! the keyboard (or assistive technology) and stays hidden after a mouse click, so pointer users
//! never see it and keyboard users always do.
//!
//! Use [`paint_focus_ring`] to give your own widgets the same treatment:
//!
//! ```no_run
//! # fn swatch(ui: &mut egui::Ui, color: egui::Color32) -> egui::Response {
//! let (rect, response) =
//!     ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
//! ui.painter().rect_filled(rect, 6.0, color);
//! egui_prismglass::paint_focus_ring(ui, &response, rect, 6.0);
//! response
//! # }
//! ```

use egui::{Context, CornerRadius, Event, Id, Rect, Response, Stroke, StrokeKind, Ui};

use crate::theme::PrismTheme;

const MODALITY_ID: &str = "egui_prismglass_keyboard_modality";

/// Returns `true` when `response` has keyboard focus *and* the user is navigating with the
/// keyboard, i.e. when a focus indicator should be drawn.
pub fn focus_visible(ctx: &Context, response: &Response) -> bool {
    // Track the modality even for unfocused widgets: the first one drawn each frame sees the
    // input that is about to move the focus.
    let keyboard = keyboard_modality(ctx);
    response.has_focus() && keyboard
}

/// Whether the last interaction came from the keyboard (or from code / assistive technology).
fn keyboard_modality(ctx: &Context) -> bool {
    let id = Id::NULL.with(MODALITY_ID);
    let latest = ctx.input(|i| {
        i.events.iter().rev().find_map(|event| match event {
            Event::PointerButton { pressed: true, .. } | Event::Touch { .. } => Some(false),
            Event::Key { pressed: true, .. } | Event::AccessKitActionRequest(_) => Some(true),
            _ => None,
        })
    });
    let stored = ctx.data(|d| d.get_temp::<bool>(id));
    let current = latest.or(stored).unwrap_or(true);
    if stored != Some(current) {
        ctx.data_mut(|d| d.insert_temp(id, current));
    }
    current
}

/// Draws the theme's focus ring around `rect` when [`focus_visible`]: 2 pt wide, 2 pt away from
/// the control, following its `corner_radius`.
pub fn paint_focus_ring(ui: &Ui, response: &Response, rect: Rect, corner_radius: f32) {
    ring(ui, response, rect.expand(2.0), corner_radius + 2.0, false);
}

/// Like [`paint_focus_ring`], but inside `rect`: for full-width rows and cells whose outside
/// would be clipped by the surrounding container.
pub fn paint_focus_ring_inside(ui: &Ui, response: &Response, rect: Rect, corner_radius: f32) {
    ring(ui, response, rect, corner_radius, true);
}

/// Keeps arrow keys inside a focused widget that uses them itself; otherwise `egui` would move
/// the focus to a neighbour at the same time as the value changes.
pub(crate) fn capture_arrows(ui: &Ui, response: &Response, horizontal: bool, vertical: bool) {
    if response.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    horizontal_arrows: horizontal,
                    vertical_arrows: vertical,
                    ..Default::default()
                },
            );
        });
    }
}

fn ring(ui: &Ui, response: &Response, rect: Rect, corner_radius: f32, inside: bool) {
    if !focus_visible(ui.ctx(), response) || !ui.is_rect_visible(rect) {
        return;
    }
    let theme = PrismTheme::from_ctx(ui.ctx());
    let radius = corner_radius.min(rect.height() * 0.5 + 2.0).max(0.0);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius.round().min(255.0) as u8),
        Stroke::new(2.0, theme.focus_color()),
        if inside {
            StrokeKind::Inside
        } else {
            StrokeKind::Outside
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GlassButton;
    use egui::{Key, Modifiers, PointerButton, pos2, vec2};

    fn frame(ctx: &Context, events: Vec<Event>) -> (bool, Rect) {
        let mut visible = false;
        let mut rect = Rect::NOTHING;
        let input = egui::RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 200.0))),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let r = ui.add(GlassButton::secondary("Save"));
            visible = focus_visible(ui.ctx(), &r);
            rect = r.rect;
        })
        .drop_without_applying_deltas();
        (visible, rect)
    }

    fn key(key: Key) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn ring_shows_for_tab_and_hides_for_clicks() {
        let ctx = Context::default();
        PrismTheme::prism_dark().apply(&ctx);
        let (visible, rect) = frame(&ctx, vec![]);
        assert!(!visible, "nothing is focused yet");

        frame(&ctx, vec![key(Key::Tab)]);
        let (visible, _) = frame(&ctx, vec![]);
        assert!(visible, "Tab focuses the button and shows the ring");

        let pos = rect.center();
        for pressed in [true, false] {
            frame(
                &ctx,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let (visible, _) = frame(&ctx, vec![]);
        assert!(!visible, "a click never leaves a ring behind");
    }
}
