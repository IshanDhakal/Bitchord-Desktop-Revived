//! Small painting helpers shared by the Prism-style widget renderers.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Shadow, Stroke, StrokeKind, pos2};

use crate::theme::{PrismTheme, SurfaceStyle, ThemeMode};
use crate::tokens::blend_colors;

pub(crate) fn corner(radius: f32) -> CornerRadius {
    CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8)
}

/// Flat rounded fill with an optional inside hairline.
pub(crate) fn fill(painter: &Painter, rect: Rect, radius: f32, fill: Color32, border: Color32) {
    let cr = corner(radius.min(rect.height() * 0.5));
    if fill.a() > 0 {
        painter.rect_filled(rect, cr, fill);
    }
    if border.a() > 0 {
        painter.rect_stroke(rect, cr, Stroke::new(1.0, border), StrokeKind::Inside);
    }
}

pub(crate) fn drop_shadow(painter: &Painter, rect: Rect, radius: f32, shadow: Shadow) {
    if shadow.color.a() > 0 {
        painter.add(shadow.as_shape(rect, corner(radius.min(rect.height() * 0.5))));
    }
}

/// Slider knob: white with a contact shadow, or flat ink in the monochrome Spectrum language.
pub(crate) fn theme_knob(painter: &Painter, theme: &PrismTheme, center: Pos2, radius: f32) {
    if theme.surface_style == SurfaceStyle::Spectrum {
        // A gap in the canvas color keeps the knob legible on top of the filled rail.
        painter.circle_filled(center, radius + 1.5, theme.palette.canvas);
        painter.circle_filled(center, radius, theme.palette.text_primary);
    } else {
        knob(painter, center, radius);
    }
}

/// White switch / slider knob with a soft contact shadow.
pub(crate) fn knob(painter: &Painter, center: Pos2, radius: f32) {
    painter.circle_filled(
        pos2(center.x, center.y + 1.0),
        radius + 0.6,
        Color32::from_rgba_unmultiplied(0, 0, 0, 46),
    );
    painter.circle_filled(center, radius, Color32::WHITE);
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(0.5, Color32::from_rgba_unmultiplied(0, 0, 0, 40)),
    );
}

/// Fill and border for a raised control (secondary button, segmented track) in the active
/// Prism material: solid neutrals in Layered, translucent frost in Frosted.
pub(crate) fn control_colors(theme: &PrismTheme) -> (Color32, Color32) {
    let dark = theme.mode == ThemeMode::Dark;
    match (theme.surface_style, dark) {
        (SurfaceStyle::Frosted, true) => (
            Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            Color32::from_rgba_unmultiplied(255, 255, 255, 30),
        ),
        (SurfaceStyle::Frosted, false) => (
            Color32::from_rgba_unmultiplied(255, 255, 255, 150),
            Color32::from_rgba_unmultiplied(0, 0, 0, 24),
        ),
        (SurfaceStyle::Spectrum, _) => (Color32::TRANSPARENT, theme.neutrals.border_strong),
        _ => (theme.neutrals.raised, theme.neutrals.border_strong),
    }
}

/// Lays out one line of text, ending in an ellipsis when it is wider than `max_width`.
pub(crate) fn elided(
    painter: &Painter,
    text: impl Into<String>,
    font: egui::FontId,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(0.0));
    painter.layout_job(job)
}

/// Recessed track color (slider rails, progress tracks, switch off state).
pub(crate) fn track_color(theme: &PrismTheme) -> Color32 {
    match (theme.surface_style, theme.mode) {
        (SurfaceStyle::Frosted, ThemeMode::Dark) => {
            Color32::from_rgba_unmultiplied(255, 255, 255, 26)
        }
        (SurfaceStyle::Frosted, ThemeMode::Light) => Color32::from_rgba_unmultiplied(0, 0, 0, 22),
        _ => theme.neutrals.sunken,
    }
}

/// Lightens (`amount > 0`) or darkens (`amount < 0`) a solid fill for hover / press states.
pub(crate) fn shade(color: Color32, amount: f32) -> Color32 {
    if amount >= 0.0 {
        blend_colors(color, Color32::WHITE, amount)
    } else {
        blend_colors(color, Color32::BLACK, -amount)
    }
}

/// `color` with its alpha replaced by `alpha` (for opaque theme colors used as light tints).
pub(crate) fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    let _ = a;
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}
