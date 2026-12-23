//! Glassmorphic slider widget ([`GlassSlider`]).

use std::ops::RangeInclusive;

use egui::{
    Align2, Color32, CornerRadius, FontId, Response, Sense, Stroke, Ui, Widget, pos2, vec2,
};

use crate::theme::{PrismTheme, SurfaceStyle, ThemeMode};
use crate::tokens::scale_alpha;

/// A frosted-glass horizontal slider with a luminous filled track, specular thumb,
/// optional label, and formatted value readout.
pub struct GlassSlider<'a> {
    value: &'a mut f32,
    range: RangeInclusive<f32>,
    label: Option<String>,
    suffix: Option<String>,
    decimals: usize,
    accent: Option<Color32>,
}

impl<'a> GlassSlider<'a> {
    /// Creates a new [`GlassSlider`] bound to `value` over `range`.
    pub fn new(value: &'a mut f32, range: RangeInclusive<f32>) -> Self {
        Self {
            value,
            range,
            label: None,
            suffix: None,
            decimals: 2,
            accent: None,
        }
    }

    /// Displays a descriptive label above the slider track.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Appends a unit suffix to the numeric readout (e.g. `"px"` or `"%"`).
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.suffix = Some(suffix.into());
        self
    }

    /// Sets the number of fractional digits displayed in the readout.
    pub fn decimals(mut self, decimals: usize) -> Self {
        self.decimals = decimals;
        self
    }

    /// Overrides the filled-track accent color.
    pub fn accent(mut self, accent: Color32) -> Self {
        self.accent = Some(accent);
        self
    }

    /// Renders the slider inside `ui`.
    pub fn show(self, ui: &mut Ui) -> Response {
        ui.add(self)
    }
}

fn normalize_slider_range(range: &RangeInclusive<f32>) -> (f32, f32, f32) {
    let a = *range.start();
    let b = *range.end();
    let (min, max) = if a <= b { (a, b) } else { (b, a) };
    let span = max - min;
    (min, max, span)
}

fn update_slider_interaction(
    ui: &Ui,
    value: &mut f32,
    bounds: (f32, f32),
    rail_x: (f32, f32),
    response: &mut Response,
) {
    let (min, max) = bounds;
    let (rail_min_x, rail_max_x) = rail_x;
    let span = max - min;
    let enabled = ui.is_enabled();
    if enabled && (response.hovered() || response.dragged()) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    if !enabled || span <= 0.0 || !span.is_finite() {
        return;
    }

    if (response.dragged() || response.clicked())
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let norm = ((pointer.x - rail_min_x) / (rail_max_x - rail_min_x)).clamp(0.0, 1.0);
        let next = min + norm * span;
        if !value.is_finite() || (*value - next).abs() > f32::EPSILON {
            *value = next;
            response.mark_changed();
        }
    }

    crate::focus::capture_arrows(ui, response, true, true);
    if response.has_focus() {
        let cur = if value.is_finite() {
            value.clamp(min, max)
        } else {
            min
        };
        let next = ui.ctx().input_mut(|i| {
            let step = if i.modifiers.shift {
                span * 0.1
            } else {
                span * 0.01
            };
            if i.consume_key(i.modifiers, egui::Key::ArrowRight)
                || i.consume_key(i.modifiers, egui::Key::ArrowUp)
            {
                Some((cur + step).clamp(min, max))
            } else if i.consume_key(i.modifiers, egui::Key::ArrowLeft)
                || i.consume_key(i.modifiers, egui::Key::ArrowDown)
            {
                Some((cur - step).clamp(min, max))
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::Home) {
                Some(min)
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::End) {
                Some(max)
            } else {
                None
            }
        });
        if let Some(next) = next
            && (!value.is_finite() || (*value - next).abs() > f32::EPSILON)
        {
            *value = next;
            response.mark_changed();
        }
    }
}

fn slider_norm(value: f32, min: f32, span: f32) -> f32 {
    if span > 0.0 && span.is_finite() && value.is_finite() {
        ((value - min) / span).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

impl Widget for GlassSlider<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        if theme.surface_style.is_prism() {
            return self.prism_ui(ui, &theme);
        }
        let enabled = ui.is_enabled();
        let accent = self.accent.unwrap_or(theme.palette.accent);
        let (min, max, span) = normalize_slider_range(&self.range);

        let has_header = self.label.is_some();
        let header_h = if has_header { 20.0 } else { 0.0 };
        let track_area_h = 24.0;
        let width = ui.available_width().max(120.0);

        let (outer_rect, mut response) = ui.allocate_exact_size(
            vec2(width, header_h + track_area_h),
            Sense::click_and_drag(),
        );

        let track_rect = egui::Rect::from_min_max(
            pos2(outer_rect.min.x, outer_rect.min.y + header_h),
            outer_rect.max,
        );
        let thumb_r = 7.5;
        let rail_min_x = track_rect.min.x + thumb_r;
        let rail_max_x = (track_rect.max.x - thumb_r).max(rail_min_x + 1.0);

        update_slider_interaction(
            ui,
            self.value,
            (min, max),
            (rail_min_x, rail_max_x),
            &mut response,
        );

        let value = *self.value;
        response.widget_info(|| {
            egui::WidgetInfo::slider(
                enabled,
                f64::from(if value.is_finite() { value } else { min }),
                self.label.clone().unwrap_or_default(),
            )
        });
        let norm = slider_norm(value, min, span);

        if ui.is_rect_visible(outer_rect) {
            // Optional header with label on the left and tabular readout on the right.
            if let Some(label) = &self.label {
                let header_y = outer_rect.min.y + 8.0;
                ui.painter().text(
                    pos2(outer_rect.min.x, header_y),
                    Align2::LEFT_CENTER,
                    label,
                    FontId::proportional(12.5),
                    theme.palette.text_secondary,
                );

                let formatted = match &self.suffix {
                    Some(suf) => format!("{value:.prec$}{suf}", prec = self.decimals),
                    None => format!("{value:.prec$}", prec = self.decimals),
                };
                ui.painter().text(
                    pos2(outer_rect.max.x, header_y),
                    Align2::RIGHT_CENTER,
                    formatted,
                    FontId::monospace(11.5),
                    theme.palette.text_primary,
                );
            }

            let center_y = track_rect.center().y;
            let rail_h = 4.0;
            let rail_rect = egui::Rect::from_min_max(
                pos2(rail_min_x, center_y - rail_h * 0.5),
                pos2(rail_max_x, center_y + rail_h * 0.5),
            );

            // Clean translucent frosted track.
            let track_fill = match theme.mode {
                ThemeMode::Dark => Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                ThemeMode::Light => Color32::from_rgba_unmultiplied(18, 19, 23, 22),
            };
            ui.painter()
                .rect_filled(rail_rect, CornerRadius::same(2), track_fill);

            // Crisp active progress bar.
            let thumb_x = rail_min_x + (rail_max_x - rail_min_x) * norm;
            let fill_rect = egui::Rect::from_min_max(rail_rect.min, pos2(thumb_x, rail_rect.max.y));
            if fill_rect.width() > 1.0 {
                ui.painter()
                    .rect_filled(fill_rect, CornerRadius::same(2), accent);
            }

            // Minimal Apple-style circular white thumb with subtle hairline border.
            let thumb_center = pos2(thumb_x, center_y);
            let active = enabled && (response.hovered() || response.dragged());
            if active {
                ui.painter()
                    .circle_filled(thumb_center, thumb_r + 4.0, scale_alpha(accent, 0.18));
            }
            ui.painter()
                .circle_filled(thumb_center, thumb_r, Color32::WHITE);
            let thumb_border = match theme.mode {
                ThemeMode::Dark => Color32::from_rgba_unmultiplied(18, 19, 23, 95),
                ThemeMode::Light => Color32::from_rgba_unmultiplied(18, 19, 23, 42),
            };
            ui.painter()
                .circle_stroke(thumb_center, thumb_r, Stroke::new(1.0, thumb_border));
            focus_ring(ui, &response, thumb_center, thumb_r);
        }

        response
    }
}

impl GlassSlider<'_> {
    /// Prism-style slider: 4pt recessed rail, accent fill, white knob, Inter readout.
    fn prism_ui(self, ui: &mut Ui, theme: &PrismTheme) -> Response {
        use super::prism_paint::{theme_knob, track_color};
        use crate::typography::{FontWeight, prism_font, prism_numeric_font};

        let enabled = ui.is_enabled();
        let accent = self.accent.unwrap_or(theme.palette.accent);
        let (min, max, span) = normalize_slider_range(&self.range);
        let header_h = if self.label.is_some() { 22.0 } else { 0.0 };
        let width = ui.available_width().max(120.0);
        let (outer_rect, mut response) = ui.allocate_exact_size(
            vec2(width, header_h + theme.density.height(20.0)),
            Sense::click_and_drag(),
        );
        let track_rect = egui::Rect::from_min_max(
            pos2(outer_rect.min.x, outer_rect.min.y + header_h),
            outer_rect.max,
        );
        let spectrum = theme.surface_style == SurfaceStyle::Spectrum;
        let (thumb_r, rail_h) = if spectrum { (7.0, 3.0) } else { (8.0, 4.0) };
        let rail_min_x = track_rect.min.x + thumb_r;
        let rail_max_x = (track_rect.max.x - thumb_r).max(rail_min_x + 1.0);

        update_slider_interaction(
            ui,
            self.value,
            (min, max),
            (rail_min_x, rail_max_x),
            &mut response,
        );

        let value = *self.value;
        response.widget_info(|| {
            egui::WidgetInfo::slider(
                enabled,
                f64::from(if value.is_finite() { value } else { min }),
                self.label.clone().unwrap_or_default(),
            )
        });
        let norm = slider_norm(value, min, span);

        if ui.is_rect_visible(outer_rect) {
            let painter = ui.painter();
            if let Some(label) = &self.label {
                let y = outer_rect.min.y + 8.0;
                painter.text(
                    pos2(outer_rect.min.x, y),
                    Align2::LEFT_CENTER,
                    label,
                    prism_font(ui.ctx(), 12.0, FontWeight::Medium),
                    theme.palette.text_secondary,
                );
                let formatted = match &self.suffix {
                    Some(suf) => format!("{value:.prec$}{suf}", prec = self.decimals),
                    None => format!("{value:.prec$}", prec = self.decimals),
                };
                painter.text(
                    pos2(outer_rect.max.x, y),
                    Align2::RIGHT_CENTER,
                    formatted,
                    prism_numeric_font(ui.ctx(), 12.0, FontWeight::Medium),
                    theme.palette.text_primary,
                );
            }
            let cy = track_rect.center().y;
            // The rail spans the full width, in line with the label; only the knob is inset.
            let rail = egui::Rect::from_min_max(
                pos2(track_rect.min.x, cy - rail_h * 0.5),
                pos2(track_rect.max.x, cy + rail_h * 0.5),
            );
            painter.rect_filled(rail, CornerRadius::same(2), track_color(theme));
            let thumb_x = rail_min_x + (rail_max_x - rail_min_x) * norm;
            let filled = egui::Rect::from_min_max(rail.min, pos2(thumb_x, rail.max.y));
            if filled.width() > 0.5 {
                painter.rect_filled(filled, CornerRadius::same(2), accent);
            }
            let center = pos2(thumb_x, cy);
            if !spectrum && enabled && (response.hovered() || response.dragged()) {
                painter.circle_filled(center, thumb_r + 4.0, scale_alpha(accent, 0.18));
            }
            theme_knob(painter, theme, center, thumb_r);
            focus_ring(ui, &response, center, thumb_r);
        }
        response
    }
}

/// Focus ring around the knob, the part of the slider that the arrow keys move.
fn focus_ring(ui: &Ui, response: &Response, center: egui::Pos2, thumb_r: f32) {
    let knob = egui::Rect::from_center_size(center, egui::Vec2::splat(thumb_r * 2.0));
    crate::focus::paint_focus_ring(ui, response, knob, thumb_r);
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // exact values produced by clamps
mod tests {
    use super::*;

    #[test]
    fn slider_recovers_from_nan_and_handles_degenerate_ranges() {
        let ctx = egui::Context::default();
        PrismTheme::prism_dark().apply(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 200.0));

        // 1. Degenerate range (10..=10) must not mutate or mark changed.
        let mut flat = 10.0_f32;
        let mut changed = false;
        let mut center = egui::Pos2::ZERO;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let r = ui.add(GlassSlider::new(&mut flat, 10.0..=10.0));
                center = r.rect.center();
            },
        );
        out.textures_delta.clear();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![
                    egui::Event::PointerMoved(center),
                    egui::Event::PointerButton {
                        pos: center,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: center,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                changed = ui.add(GlassSlider::new(&mut flat, 10.0..=10.0)).changed();
            },
        );
        out.textures_delta.clear();
        assert!(!changed);
        assert_eq!(flat, 10.0);

        // 2. NaN value recovers on click/keyboard.
        let mut nan_val = f32::NAN;
        let mut id = egui::Id::NULL;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                id = ui.add(GlassSlider::new(&mut nan_val, 0.0..=100.0)).id;
            },
        );
        out.textures_delta.clear();
        ctx.memory_mut(|m| m.request_focus(id));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::Key {
                    key: egui::Key::End,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                ui.add(GlassSlider::new(&mut nan_val, 0.0..=100.0));
            },
        );
        out.textures_delta.clear();
        assert_eq!(nan_val, 100.0);
    }
}
