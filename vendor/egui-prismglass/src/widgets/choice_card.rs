//! Radio card ([`GlassChoiceCard`]).

use egui::{
    Rect, Response, Role, Sense, Stroke, StrokeKind, Ui, Vec2, Widget, WidgetInfo, pos2, vec2,
};

use super::kit::selection_tint;
use super::prism_paint::{control_colors, corner};
use crate::icons::Icon;
use crate::theme::PrismTheme;
use crate::tokens::blend_colors;
use crate::typography::{FontWeight, prism_font};

/// A large radio option with a title and a description, for choices that deserve an explanation:
/// a plan, a profile, a recording mode.
///
/// Lay several out in a row or column; exactly one should be selected.
///
/// ```no_run
/// # use egui_prismglass::{GlassChoiceCard, Icon};
/// # fn demo(ui: &mut egui::Ui, mode: &mut usize) {
/// let options = [
///     (Icon::Bolt, "Low latency", "Under one second. For live chat."),
///     (Icon::CheckCircle, "Quality", "Two seconds of buffer. For events."),
/// ];
/// for (i, (icon, title, text)) in options.into_iter().enumerate() {
///     let card = GlassChoiceCard::new(*mode == i, title).icon(icon).description(text);
///     if ui.add(card).clicked() {
///         *mode = i;
///     }
/// }
/// # }
/// ```
#[derive(Debug, Clone)]
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct GlassChoiceCard {
    selected: bool,
    title: String,
    description: Option<String>,
    icon: Option<Icon>,
    width: Option<f32>,
}

impl GlassChoiceCard {
    /// Creates a card.
    pub fn new(selected: bool, title: impl Into<String>) -> Self {
        Self {
            selected,
            title: title.into(),
            description: None,
            icon: None,
            width: None,
        }
    }

    /// Explanation under the title. Wraps.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Leading icon.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Width in points (default: the available width).
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width.max(80.0));
        self
    }
}

impl Widget for GlassChoiceCard {
    fn ui(self, ui: &mut Ui) -> Response {
        const PAD: f32 = 12.0;
        const RADIO: f32 = 16.0;
        let theme = PrismTheme::from_ctx(ui.ctx());
        let ctx = ui.ctx().clone();
        let enabled = ui.is_enabled();
        let icon_w = if self.icon.is_some() { 26.0 } else { 0.0 };
        let width = self
            .width
            .unwrap_or_else(|| ui.available_width())
            .max(80.0 + icon_w);
        let text_w = (width - PAD * 2.0 - icon_w - RADIO - 10.0).max(24.0);
        let title = ui.painter().layout(
            self.title.clone(),
            prism_font(&ctx, 13.0, FontWeight::Medium),
            theme.palette.text_primary,
            text_w,
        );
        let description = self.description.as_ref().map(|d| {
            ui.painter().layout(
                d.clone(),
                prism_font(&ctx, 12.0, FontWeight::Regular),
                theme.palette.text_secondary,
                text_w,
            )
        });
        let text_h = title.size().y + description.as_ref().map_or(0.0, |d| d.size().y + 2.0);
        let (rect, response) = ui.allocate_exact_size(
            vec2(width, (text_h + PAD * 2.0).max(theme.density.height(44.0))),
            Sense::click(),
        );
        response.widget_info(|| {
            let label = match &self.description {
                Some(d) => format!("{}. {d}", self.title),
                None => self.title.clone(),
            };
            WidgetInfo::selected(Role::RadioButton, enabled, self.selected, label)
        });
        if !ui.is_rect_visible(rect) {
            return response;
        }
        let hovered = enabled && response.hovered();
        if hovered {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let on = ctx.animate_bool_responsive(response.id.with("choice"), self.selected);
        let painter = ui.painter();
        let radius = (theme.radius.md + 2.0) * theme.radius_scale.clamp(0.0, 2.0);
        let cr = corner(radius);
        let (base, border) = control_colors(&theme);
        painter.rect_filled(rect, cr, base);
        if self.selected {
            painter.rect_filled(rect, cr, selection_tint(&theme));
        } else if hovered {
            painter.rect_filled(rect, cr, theme.neutrals.hover);
        }
        painter.rect_stroke(
            rect,
            cr,
            Stroke::new(
                1.0 + 0.5 * on,
                blend_colors(border, theme.palette.accent, on),
            ),
            StrokeKind::Inside,
        );

        let mut x = rect.left() + PAD;
        let top = rect.center().y - text_h * 0.5;
        let first_line = top + title.size().y.min(18.0) * 0.5;
        if let Some(icon) = self.icon {
            icon.paint(
                painter,
                Rect::from_center_size(pos2(x + 8.0, first_line), Vec2::splat(16.0)),
                if self.selected {
                    theme.palette.text_primary
                } else {
                    theme.palette.text_secondary
                },
            );
            x += icon_w;
        }
        let title_h = title.size().y;
        painter.galley(pos2(x, top), title, theme.palette.text_primary);
        if let Some(d) = description {
            painter.galley(
                pos2(x, top + title_h + 2.0),
                d,
                theme.palette.text_secondary,
            );
        }

        let radio = pos2(rect.right() - PAD - RADIO * 0.5, first_line);
        painter.circle_stroke(
            radio,
            RADIO * 0.5 - 0.75,
            Stroke::new(
                1.5,
                blend_colors(theme.palette.text_muted, theme.palette.accent, on),
            ),
        );
        if on > 0.0 {
            painter.circle_filled(radio, 4.0 * on, theme.palette.accent);
        }
        crate::focus::paint_focus_ring(ui, &response, rect, radius);
        response
    }
}
