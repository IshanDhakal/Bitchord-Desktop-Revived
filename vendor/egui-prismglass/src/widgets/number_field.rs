//! Compact numeric field ([`GlassNumberField`]).

use std::ops::RangeInclusive;

use egui::emath::Numeric;
use egui::{DragValue, Response, Shape, Ui, Widget, pos2, vec2};

use super::prism_paint::corner;
use super::text_field::{FieldState, field_colors};
use crate::theme::PrismTheme;
use crate::typography::{FontWeight, prism_font, prism_numeric_font};

/// A number you can drag, type or step with the arrow keys, with a short label inside the field
/// (`X`, `W`, `Opacity`), as found in design tools and inspectors.
///
/// Wraps [`egui::DragValue`], so dragging, double-click editing, accessibility actions and
/// `Shift` for fine control all behave as egui users expect.
///
/// ```no_run
/// # use egui_prismglass::GlassNumberField;
/// # fn demo(ui: &mut egui::Ui, x: &mut f32, opacity: &mut u8) {
/// ui.add(GlassNumberField::new(x).label("X").suffix(" px"));
/// ui.add(GlassNumberField::new(opacity).label("Opacity").range(0..=100).suffix("%"));
/// # }
/// ```
#[must_use = "Add the widget with `ui.add(...)`"]
pub struct GlassNumberField<'a> {
    drag: DragValue<'a>,
    configure: Option<Box<dyn FnOnce(DragValue<'a>) -> DragValue<'a> + 'a>>,
    label: Option<String>,
    width: f32,
    /// Change per point dragged, when it was set here.
    speed: f64,
    integral: bool,
}

impl<'a> GlassNumberField<'a> {
    /// Creates a field bound to `value` (any integer or float type).
    pub fn new<N: Numeric>(value: &'a mut N) -> Self {
        Self {
            drag: DragValue::new(value),
            configure: None,
            label: None,
            width: 104.0,
            speed: 0.0,
            integral: N::INTEGRAL,
        }
    }

    /// Short label shown inside the field, before the value.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Limits the value.
    pub fn range<N: Numeric>(mut self, range: RangeInclusive<N>) -> Self {
        self.drag = self.drag.range(range);
        self
    }

    /// How much the value changes per point dragged, and per press of an arrow key (whole numbers
    /// always move by at least 1 per press).
    pub fn speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self.drag = self.drag.speed(speed);
        self
    }

    /// Text after the value, e.g. `" px"` or `"%"`.
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.drag = self.drag.suffix(suffix.into());
        self
    }

    /// Shows exactly this many decimals.
    pub fn decimals(mut self, decimals: usize) -> Self {
        self.drag = self.drag.fixed_decimals(decimals);
        self
    }

    /// Total width in points (default `104`).
    pub fn width(mut self, width: f32) -> Self {
        self.width = width.max(40.0);
        self
    }

    /// Full access to the wrapped [`DragValue`] (custom formatting, parsing, …).
    ///
    /// Applied after the widget's own defaults, so a speed set here is kept.
    pub fn configure(mut self, f: impl FnOnce(DragValue<'a>) -> DragValue<'a> + 'a) -> Self {
        let previous = self.configure.take();
        self.configure = Some(Box::new(move |drag| {
            let drag = match previous {
                Some(previous) => previous(drag),
                None => drag,
            };
            f(drag)
        }));
        self
    }
}

impl Widget for GlassNumberField<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let height = theme.density.height(28.0);
        let name = self.label;
        let label = name.as_ref().map(|label| {
            ui.painter().layout_no_wrap(
                label.clone(),
                prism_font(ui.ctx(), 12.0, FontWeight::Regular),
                theme.palette.text_muted,
            )
        });
        let (_, rect) = ui.allocate_space(vec2(self.width, height));
        let label_w = label.as_ref().map_or(0.0, |g| g.size().x + 6.0);
        let mut value_rect = rect;
        value_rect.min.x = (rect.min.x + 6.0 + label_w).min(rect.max.x - 24.0);

        let bg = ui.painter().add(Shape::Noop);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(value_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        // egui's own button frame would double the field's outline.
        let style = child.style_mut();
        style.drag_value_text_style = egui::TextStyle::Name("prism_number".into());
        style.text_styles.insert(
            egui::TextStyle::Name("prism_number".into()),
            prism_numeric_font(ui.ctx(), 12.5, FontWeight::Regular),
        );
        style.spacing.button_padding = vec2(6.0, 0.0);
        style.spacing.interact_size = vec2(24.0, height);
        style.visuals.override_text_color = Some(theme.palette.text_primary);
        let widgets = &mut style.visuals.widgets;
        for visuals in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            visuals.weak_bg_fill = egui::Color32::TRANSPARENT;
            visuals.bg_fill = egui::Color32::TRANSPARENT;
            visuals.bg_stroke = egui::Stroke::NONE;
            visuals.expansion = 0.0;
        }
        style.visuals.extreme_bg_color = egui::Color32::TRANSPARENT;
        style.visuals.selection.stroke.color = theme.palette.text_primary;
        let mut drag = self.drag.min_size(vec2(24.0, height));
        // `DragValue` steps integers by its drag speed too, 0.25 by default, which rounds back to
        // the same number: arrow keys would do nothing.
        if self.integral && !ui.ctx().is_being_dragged(child.next_auto_id()) {
            drag = drag.speed(self.speed.max(1.0));
        }
        if let Some(configure) = self.configure {
            drag = configure(drag);
        }
        let mut response = child.add(drag);
        if let Some(name) = name {
            response = response.accessible_name(name);
        }

        let state = if !ui.is_enabled() {
            FieldState::Disabled
        } else if response.has_focus() || response.dragged() {
            FieldState::Focused
        } else if response.hovered() || ui.rect_contains_pointer(rect) {
            FieldState::Hovered
        } else {
            FieldState::Idle
        };
        if ui.is_rect_visible(rect) {
            let radius = (theme.radius.sm * theme.radius_scale.clamp(0.0, 2.0)).min(12.0);
            let (fill_color, border) = field_colors(&theme, state);
            // Collect the shapes first, then slot them under the value.
            let cr = corner(radius);
            ui.painter().set(
                bg,
                Shape::Vec(vec![
                    Shape::rect_filled(rect, cr, fill_color),
                    Shape::rect_stroke(
                        rect,
                        cr,
                        egui::Stroke::new(1.0, border),
                        egui::StrokeKind::Inside,
                    ),
                ]),
            );
            if let Some(galley) = label {
                ui.painter().galley(
                    pos2(rect.left() + 8.0, rect.center().y - galley.size().y * 0.5),
                    galley,
                    theme.palette.text_muted,
                );
            }
        }
        response
    }
}
