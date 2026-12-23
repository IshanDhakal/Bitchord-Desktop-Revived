//! Broadcast indicators: [`LivePill`], [`LiveBeam`] and [`SpectrumButton`].
//!
//! These are the only components allowed to use the full spectrum, and only while something is
//! really on air. If everything glows, nothing is live.

use egui::{
    Color32, CornerRadius, Rect, Response, Role, Sense, Stroke, StrokeKind, Ui, Widget, WidgetInfo,
    pos2, vec2,
};

use super::prism_paint::{shade, with_alpha};
use crate::anim::animate_loop;
use crate::icons::Icon;
use crate::spectrum::{paint_spectrum_rect, paint_spectrum_stroke};
use crate::theme::{PrismTheme, SurfaceStyle, ThemeMode};
use crate::typography::{FontWeight, prism_font, prism_numeric_font};

/// State of a transmission or recording, from idle to on air.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LiveState {
    /// Nothing is running (gray).
    #[default]
    Offline,
    /// Starting, reconnecting or on standby (yellow).
    Pending,
    /// Running well, but not public: preview, connected (green).
    Ready,
    /// On air or recording (solid red).
    Live,
}

/// A status pill for transmissions: a dot, a word, and an optional running time in tabular
/// figures so it never jitters.
///
/// Only [`LiveState::Live`] is filled; every other state is an outline with a colored dot. The
/// word always says the state too, so it never depends on color alone.
///
/// ```no_run
/// # use egui_prismglass::{LivePill, LiveState};
/// # fn demo(ui: &mut egui::Ui) {
/// ui.add(LivePill::new(LiveState::Live, "LIVE").time("01:24:07"));
/// ui.add(LivePill::new(LiveState::Pending, "Reconnecting"));
/// # }
/// ```
#[derive(Debug, Clone)]
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct LivePill {
    state: LiveState,
    text: String,
    time: Option<String>,
}

impl LivePill {
    /// Creates a pill.
    pub fn new(state: LiveState, text: impl Into<String>) -> Self {
        Self {
            state,
            text: text.into(),
            time: None,
        }
    }

    /// Elapsed time, shown after the text.
    pub fn time(mut self, time: impl Into<String>) -> Self {
        self.time = Some(time.into());
        self
    }
}

impl Widget for LivePill {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let live = self.state == LiveState::Live;
        let fill = live_red(&theme);
        let ink = if live {
            Color32::WHITE
        } else {
            theme.palette.text_secondary
        };
        let text = ui.painter().layout_no_wrap(
            self.text.clone(),
            prism_font(
                ui.ctx(),
                12.0,
                if live {
                    FontWeight::Semibold
                } else {
                    FontWeight::Medium
                },
            ),
            ink,
        );
        let time = self.time.as_ref().map(|t| {
            ui.painter().layout_no_wrap(
                t.clone(),
                prism_numeric_font(ui.ctx(), 12.0, FontWeight::Medium),
                ink,
            )
        });
        let width = 8.0
            + 6.0
            + 6.0
            + text.size().x
            + time.as_ref().map_or(0.0, |g| g.size().x + 8.0)
            + 10.0;
        let (rect, response) = ui.allocate_exact_size(vec2(width, 24.0), Sense::hover());
        response.widget_info(|| {
            let label = match &self.time {
                Some(time) => format!("{} {time}", self.text),
                None => self.text.clone(),
            };
            WidgetInfo::labeled(Role::Status, true, label)
        });
        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            let cr = CornerRadius::same(12);
            let dot = match self.state {
                LiveState::Offline => theme.neutrals.muted,
                LiveState::Pending => theme.palette.warning,
                LiveState::Ready => theme.palette.success,
                LiveState::Live => Color32::WHITE,
            };
            if live {
                painter.rect_filled(rect, cr, fill);
            } else {
                painter.rect_stroke(
                    rect,
                    cr,
                    Stroke::new(1.0, theme.neutrals.border_strong),
                    StrokeKind::Inside,
                );
            }
            let cy = rect.center().y;
            painter.circle_filled(pos2(rect.left() + 11.0, cy), 3.0, dot);
            let x = rect.left() + 20.0;
            let text_w = text.size().x;
            painter.galley(pos2(x, cy - text.size().y * 0.5), text, ink);
            if let Some(time) = time {
                painter.galley(pos2(x + text_w + 8.0, cy - time.size().y * 0.5), time, ink);
            }
        }
        response
    }
}

/// The spectrum's red, deepened until white text on it reaches 4.5:1.
fn live_red(theme: &PrismTheme) -> Color32 {
    let mut red = theme.spectrum.red;
    for _ in 0..40 {
        if crate::tokens::contrast_ratio(red, Color32::WHITE) >= 4.5 {
            break;
        }
        red = shade(red, -0.05);
    }
    red
}

/// A 2 pt line across the available width: the slowly drifting spectrum while `live`, and a
/// plain hairline otherwise. Put it under the title bar of a studio or call window.
///
/// Takes the same space in both states, so going live never shifts the layout.
///
/// ```no_run
/// # use egui_prismglass::LiveBeam;
/// # fn demo(ui: &mut egui::Ui, on_air: bool) {
/// ui.add(LiveBeam::new(on_air));
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct LiveBeam {
    live: bool,
}

impl LiveBeam {
    /// Creates the beam; `live` turns the light on.
    pub fn new(live: bool) -> Self {
        Self { live }
    }
}

impl Widget for LiveBeam {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
        if ui.is_rect_visible(rect) {
            if self.live {
                let phase = animate_loop(ui.ctx(), 6.0);
                paint_spectrum_rect(ui.painter(), rect, &theme.spectrum, phase);
            } else {
                let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.max);
                ui.painter().rect_filled(line, 0.0, theme.neutrals.border);
            }
        }
        response
    }
}

/// The one button that puts you on air: outlined by the spectrum.
///
/// Use at most one per window. While live, switch to a plain
/// [`GlassButton::danger`](crate::GlassButton::danger) that ends the broadcast.
///
/// ```no_run
/// # use egui_prismglass::{Icon, SpectrumButton};
/// # fn demo(ui: &mut egui::Ui) {
/// if ui.add(SpectrumButton::new("Go live").icon(Icon::Broadcast)).clicked() {
///     // start streaming…
/// }
/// # }
/// ```
#[derive(Debug, Clone)]
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct SpectrumButton {
    text: String,
    icon: Option<Icon>,
    min_width: f32,
}

impl SpectrumButton {
    /// Creates the button.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            icon: None,
            min_width: 0.0,
        }
    }

    /// Adds a leading icon.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Minimum width in points.
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width.max(0.0);
        self
    }
}

impl Widget for SpectrumButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let enabled = ui.is_enabled();
        let ink = theme.palette.text_primary;
        let galley = ui.painter().layout_no_wrap(
            self.text.clone(),
            prism_font(ui.ctx(), 13.0, FontWeight::Semibold),
            ink,
        );
        let icon_w = if self.icon.is_some() { 21.0 } else { 0.0 };
        let content_w = galley.size().x + icon_w;
        let (rect, response) = ui.allocate_exact_size(
            vec2(
                (content_w + 28.0).max(self.min_width),
                theme.density.height(32.0),
            ),
            Sense::click(),
        );
        response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, self.text.clone()));
        if ui.is_rect_visible(rect) {
            let hovered = enabled && response.hovered();
            let pressed = enabled && response.is_pointer_button_down_on();
            if hovered {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let painter = ui.painter();
            let radius =
                (theme.radius.md * theme.radius_scale.clamp(0.0, 2.0)).min(rect.height() * 0.5);
            let base = match (theme.surface_style, theme.mode) {
                (SurfaceStyle::Spectrum, _) => theme.palette.canvas,
                (_, ThemeMode::Dark) => Color32::from_rgb(16, 16, 19),
                (_, ThemeMode::Light) => Color32::WHITE,
            };
            let lift = if pressed {
                20
            } else if hovered {
                12
            } else {
                0
            };
            let cr = super::prism_paint::corner(radius);
            painter.rect_filled(rect, cr, base);
            painter.rect_filled(rect, cr, with_alpha(ink, lift));
            // The light only moves under the pointer: an idle window must not repaint.
            let phase = if hovered {
                animate_loop(ui.ctx(), 4.0)
            } else {
                0.0
            };
            paint_spectrum_stroke(painter, rect, radius, 1.5, &theme.spectrum, phase);
            let mut x = rect.center().x - content_w * 0.5;
            if let Some(icon) = self.icon {
                icon.paint(
                    painter,
                    Rect::from_min_size(pos2(x, rect.center().y - 7.5), egui::Vec2::splat(15.0)),
                    ink,
                );
                x += icon_w;
            }
            painter.galley(
                pos2(x, rect.center().y - galley.size().y * 0.5),
                galley,
                ink,
            );
            crate::focus::paint_focus_ring(ui, &response, rect, radius);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PrismPreset;

    #[test]
    fn live_red_carries_white_text_in_every_preset() {
        for preset in PrismPreset::ALL {
            let red = live_red(&preset.into_theme());
            assert!(crate::contrast_ratio(red, Color32::WHITE) >= 4.5);
        }
    }

    #[test]
    fn beam_keeps_its_height_and_only_animates_while_live() {
        for (live, animates) in [(false, false), (true, true)] {
            let ctx = egui::Context::default();
            PrismTheme::spectrum_dark().apply(&ctx);
            let mut height = 0.0;
            let mut delay = std::time::Duration::ZERO;
            for frame in 0..3 {
                let input = egui::RawInput {
                    time: Some(f64::from(frame) * 10.0),
                    ..Default::default()
                };
                let out = ctx.run_ui(input, |ui| {
                    height = ui.add(LiveBeam::new(live)).rect.height();
                });
                delay = out.viewport_output.values().next().unwrap().repaint_delay;
                out.drop_without_applying_deltas();
            }
            assert!((height - 2.0).abs() < 1e-6);
            assert_eq!(delay < std::time::Duration::from_secs(1), animates);
        }
    }
}
