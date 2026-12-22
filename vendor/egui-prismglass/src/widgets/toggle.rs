//! Glassmorphic toggle switch widget ([`GlassToggle`]).

use egui::{
    Align2, Color32, CornerRadius, FontId, Response, Sense, Stroke, StrokeKind, Ui, Widget, pos2,
    vec2,
};

use crate::theme::{PrismTheme, SurfaceStyle, ThemeMode};
use crate::tokens::{blend_colors, scale_alpha};

/// A frosted-glass boolean toggle switch with smooth thumb animation and optional label.
pub struct GlassToggle<'a> {
    on: &'a mut bool,
    label: Option<String>,
}

impl<'a> GlassToggle<'a> {
    /// Creates a new [`GlassToggle`] bound to `on`.
    pub fn new(on: &'a mut bool) -> Self {
        Self { on, label: None }
    }

    /// Attaches a label rendered cleanly beside the switch.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Renders the toggle switch inside `ui`.
    pub fn show(self, ui: &mut Ui) -> Response {
        ui.add(self)
    }
}

impl Widget for GlassToggle<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        if theme.surface_style.is_prism() {
            return self.prism_ui(ui, &theme);
        }
        let switch_w: f32 = 40.0;
        let switch_h: f32 = 22.0;

        let font = FontId::proportional(13.0);
        let label_galley = self.label.as_ref().map(|text| {
            ui.painter()
                .layout_no_wrap(text.clone(), font.clone(), theme.palette.text_primary)
        });

        let total_w = match &label_galley {
            Some(g) => switch_w + 10.0 + g.size().x,
            None => switch_w,
        };
        let enabled = ui.is_enabled();
        let (outer_rect, mut response) =
            ui.allocate_exact_size(vec2(total_w, switch_h.max(24.0)), Sense::click());

        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if response.clicked() {
            *self.on = !*self.on;
            response.mark_changed();
        }
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::Switch,
                enabled,
                *self.on,
                self.label.clone().unwrap_or_default(),
            )
        });

        let anim = ui.ctx().animate_bool_responsive(response.id, *self.on);

        if ui.is_rect_visible(outer_rect) {
            let switch_rect = egui::Rect::from_center_size(
                pos2(outer_rect.min.x + switch_w * 0.5, outer_rect.center().y),
                vec2(switch_w, switch_h),
            );

            let off_bg = match theme.mode {
                ThemeMode::Dark => Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                ThemeMode::Light => Color32::from_rgba_unmultiplied(77, 80, 110, 34),
            };
            let on_bg = scale_alpha(theme.palette.accent, 0.85);
            let bg = blend_colors(off_bg, on_bg, anim);

            let border_off = match theme.mode {
                ThemeMode::Dark => Color32::from_rgba_unmultiplied(210, 220, 255, 42),
                ThemeMode::Light => Color32::from_rgba_unmultiplied(108, 114, 172, 48),
            };
            let border = blend_colors(border_off, scale_alpha(Color32::WHITE, 0.5), anim);

            let cr = CornerRadius::same((switch_h * 0.5).round() as u8);
            ui.painter().rect_filled(switch_rect, cr, bg);
            ui.painter().rect_stroke(
                switch_rect,
                cr,
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );

            let knob_r = 8.0;
            let x_off = switch_rect.min.x + knob_r + 3.0;
            let x_on = switch_rect.max.x - knob_r - 3.0;
            let knob_center = pos2(x_off + (x_on - x_off) * anim, switch_rect.center().y);

            if anim > 0.05 {
                ui.painter().circle_filled(
                    knob_center,
                    knob_r + 3.5,
                    scale_alpha(theme.palette.accent, 0.22 * anim),
                );
            }
            ui.painter()
                .circle_filled(knob_center, knob_r, Color32::from_rgb(248, 250, 255));

            if let Some(label) = &self.label {
                ui.painter().text(
                    pos2(switch_rect.max.x + 10.0, outer_rect.center().y),
                    Align2::LEFT_CENTER,
                    label,
                    font,
                    theme.palette.text_primary,
                );
            }
            crate::focus::paint_focus_ring(ui, &response, switch_rect, switch_h * 0.5);
        }

        response
    }
}

impl GlassToggle<'_> {
    /// Prism-style switch: 36×20 track, flat accent when on, white knob with a contact shadow
    /// (30×18 and flat in the Spectrum language).
    fn prism_ui(self, ui: &mut Ui, theme: &PrismTheme) -> Response {
        use super::prism_paint::{fill, knob, track_color};
        use crate::typography::{FontWeight, prism_font};

        let enabled = ui.is_enabled();
        let spectrum = theme.surface_style == SurfaceStyle::Spectrum;
        let (switch_w, switch_h) = if spectrum {
            (30.0_f32, 18.0_f32)
        } else {
            (36.0, 20.0)
        };
        let font = prism_font(ui.ctx(), 13.0, FontWeight::Regular);
        let label_galley = self.label.as_ref().map(|text| {
            ui.painter()
                .layout_no_wrap(text.clone(), font.clone(), theme.palette.text_primary)
        });
        let total_w = label_galley
            .as_ref()
            .map_or(switch_w, |g| switch_w + 10.0 + g.size().x);
        let (outer_rect, mut response) =
            ui.allocate_exact_size(vec2(total_w, theme.density.height(24.0)), Sense::click());
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            *self.on = !*self.on;
            response.mark_changed();
        }
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::Switch,
                enabled,
                *self.on,
                self.label.clone().unwrap_or_default(),
            )
        });
        let anim = ui.ctx().animate_bool_responsive(response.id, *self.on);

        if ui.is_rect_visible(outer_rect) {
            let painter = ui.painter();
            let switch_rect = egui::Rect::from_center_size(
                pos2(outer_rect.min.x + switch_w * 0.5, outer_rect.center().y),
                vec2(switch_w, switch_h),
            );
            let off = track_color(theme);
            let bg = blend_colors(off, theme.palette.accent, anim);
            let border = if spectrum {
                Color32::TRANSPARENT
            } else {
                scale_alpha(theme.neutrals.border_strong, 1.0 - anim)
            };
            fill(painter, switch_rect, switch_h * 0.5, bg, border);

            let knob_r = switch_h * 0.5 - 2.0;
            let x_off = switch_rect.min.x + 2.0 + knob_r;
            let x_on = switch_rect.max.x - 2.0 - knob_r;
            let center = pos2(x_off + (x_on - x_off) * anim, switch_rect.center().y);
            if spectrum || theme.on_accent() != Color32::WHITE {
                // A white knob would vanish on a light accent; use the ink that contrasts.
                let off_knob = if spectrum {
                    theme.palette.text_secondary
                } else {
                    Color32::WHITE
                };
                painter.circle_filled(
                    center,
                    knob_r,
                    blend_colors(off_knob, theme.on_accent(), anim),
                );
            } else {
                knob(painter, center, knob_r);
            }
            if let Some(galley) = label_galley {
                let pos = pos2(
                    switch_rect.max.x + 10.0,
                    outer_rect.center().y - galley.size().y * 0.5,
                );
                painter.galley(pos, galley, theme.palette.text_primary);
            }
            crate::focus::paint_focus_ring(ui, &response, switch_rect, switch_h * 0.5);
        }
        response
    }
}
