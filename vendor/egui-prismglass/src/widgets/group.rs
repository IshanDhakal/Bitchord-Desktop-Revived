//! Settings groups ([`GlassGroup`]): titled lists of labeled rows.

use egui::{
    InnerResponse, Rect, Response, Role, Sense, Shape, Ui, UiBuilder, Vec2, WidgetInfo, pos2, vec2,
};

use crate::anim::animate_presence;
use crate::icons::Icon;
use crate::theme::PrismTheme;
use crate::typography::{FontWeight, prism_font};

const PAD_X: f32 = 14.0;

/// A group of settings: an optional title above a rounded surface with one row per setting,
/// separated by hairlines. Labels line up on the left and controls on the right.
///
/// ```no_run
/// # use egui_prismglass::{GlassGroup, GlassSelect, GlassToggle, Icon};
/// # fn demo(ui: &mut egui::Ui, hdr: &mut bool, fps: &mut usize, low: &mut bool) {
/// GlassGroup::new().title("Video").show(ui, |rows| {
///     rows.row("Frame rate", |ui| ui.add(GlassSelect::new("fps", fps, &["30", "60"])));
///     rows.row_with("HDR", "Needs a 10-bit display.", |ui| ui.add(GlassToggle::new(hdr)));
///     rows.disclosure("advanced", "Advanced", |rows| {
///         rows.row("Low latency", |ui| ui.add(GlassToggle::new(low)));
///     });
/// });
/// # }
/// ```
#[derive(Debug, Clone, Default)]
#[must_use = "Call `.show(...)` to display the group"]
pub struct GlassGroup {
    title: Option<String>,
    footer: Option<String>,
}

impl GlassGroup {
    /// Creates a group.
    pub fn new() -> Self {
        Self::default()
    }

    /// Title above the surface.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Muted note below the surface, for advice that concerns the whole group.
    pub fn footer(mut self, footer: impl Into<String>) -> Self {
        self.footer = Some(footer.into());
        self
    }

    /// Shows the group across the available width.
    pub fn show<R>(
        self,
        ui: &mut Ui,
        add_rows: impl FnOnce(&mut GroupRows<'_>) -> R,
    ) -> InnerResponse<R> {
        let theme = PrismTheme::from_ctx(ui.ctx());
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if let Some(title) = &self.title {
                ui.label(
                    egui::RichText::new(title)
                        .font(prism_font(ui.ctx(), 13.0, FontWeight::Semibold))
                        .color(theme.palette.text_primary),
                );
                ui.add_space(8.0);
            }
            let bg = ui.painter().add(Shape::Noop);
            let id = ui.unique_id().with("prism_group");
            let inner = ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                add_rows(&mut GroupRows {
                    ui,
                    theme: &theme,
                    first: true,
                    indent: 0.0,
                })
            });
            let shapes = crate::blur::resolve_glass_surface_shapes_with_overlay(
                ui,
                id,
                inner.response.rect,
                &theme.surface_subtle,
                &theme,
                false,
            );
            ui.painter().set(bg, Shape::Vec(shapes));
            if let Some(footer) = &self.footer {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(footer)
                        .font(prism_font(ui.ctx(), 11.5, FontWeight::Regular))
                        .color(theme.palette.text_muted),
                );
            }
            inner.inner
        })
    }
}

/// Adds rows to a [`GlassGroup`].
pub struct GroupRows<'u> {
    ui: &'u mut Ui,
    theme: &'u PrismTheme,
    first: bool,
    indent: f32,
}

impl GroupRows<'_> {
    /// A row with a label on the left and `control` on the right. Returns the control's response,
    /// so `rows.row("HDR", |ui| ui.add(toggle)).changed()` works.
    ///
    /// The label becomes the control's accessible name. For several controls in one row, return
    /// the response of the main one and name the others yourself.
    pub fn row(&mut self, label: &str, control: impl FnOnce(&mut Ui) -> Response) -> Response {
        self.labeled(label, None, control)
    }

    /// Like [`GroupRows::row`], with a muted explanation under the label.
    pub fn row_with(
        &mut self,
        label: &str,
        hint: &str,
        control: impl FnOnce(&mut Ui) -> Response,
    ) -> Response {
        self.labeled(label, Some(hint), control)
    }

    /// A full-width row with free-form contents (a slider, a preview, a list).
    pub fn custom<R>(&mut self, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        self.separator();
        let left = (PAD_X + self.indent) as i8;
        egui::Frame::NONE
            .inner_margin(egui::Margin {
                left,
                right: PAD_X as i8,
                top: 10,
                bottom: 10,
            })
            .show(self.ui, |ui| {
                ui.set_width(ui.available_width());
                contents(ui)
            })
    }

    /// A clickable row that opens and closes more rows. The open state is kept in egui memory
    /// under `id_salt`; it starts closed.
    pub fn disclosure<R>(
        &mut self,
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        label: &str,
        rows: impl FnOnce(&mut GroupRows<'_>) -> R,
    ) -> (Response, Option<R>) {
        self.separator();
        let id = self.ui.make_persistent_id(("prism_disclosure", id_salt));
        let ctx = self.ui.ctx().clone();
        let mut open = ctx
            .data_mut(|d| d.get_persisted::<bool>(id))
            .unwrap_or(false);
        let enabled = self.ui.is_enabled();
        let height = self.theme.density.height(44.0);
        let (rect, response) = self
            .ui
            .allocate_exact_size(vec2(self.ui.available_width(), height), Sense::click());
        if response.clicked() {
            open = !open;
            ctx.data_mut(|d| d.insert_persisted(id, open));
        }
        response.widget_info(|| {
            WidgetInfo::selected(Role::DisclosureTriangle, enabled, open, label.to_owned())
        });
        let presence = animate_presence(&ctx, id, open);
        if self.ui.is_rect_visible(rect) {
            let painter = self.ui.painter();
            if enabled && response.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                painter.rect_filled(
                    rect.shrink(2.0),
                    super::kit::row_radius(self.theme),
                    self.theme.neutrals.hover,
                );
            }
            let color = self.theme.palette.text_primary;
            let galley = super::prism_paint::elided(
                painter,
                label,
                prism_font(&ctx, 13.0, FontWeight::Medium),
                color,
                rect.width() - PAD_X * 2.0 - 24.0 - self.indent,
            );
            painter.galley(
                pos2(
                    rect.left() + PAD_X + self.indent,
                    rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                color,
            );
            let chevron = Rect::from_center_size(
                pos2(rect.right() - PAD_X - 6.0, rect.center().y),
                Vec2::splat(12.0),
            );
            let icon = if open {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            };
            icon.paint(painter, chevron, self.theme.palette.text_muted);
            crate::focus::paint_focus_ring_inside(
                self.ui,
                &response,
                rect.shrink(2.0),
                super::kit::row_radius(self.theme),
            );
        }
        if presence <= 0.0 {
            return (response, None);
        }

        // Reveal the rows by growing a clipped region to their measured height.
        let height_id = id.with("height");
        let known: f32 = ctx.data(|d| d.get_temp(height_id)).unwrap_or(0.0);
        let start = self.ui.cursor().min;
        let shown = if presence >= 1.0 {
            f32::INFINITY
        } else {
            known * presence
        };
        let region = Rect::from_min_size(start, vec2(self.ui.available_width(), known.max(1.0)));
        let mut child = self.ui.new_child(
            UiBuilder::new()
                .id_salt(id.with("rows"))
                .max_rect(region)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        if shown.is_finite() {
            let clip = Rect::from_min_size(start, vec2(region.width(), shown));
            child.shrink_clip_rect(clip);
            child.multiply_opacity(presence);
        }
        child.spacing_mut().item_spacing.y = 0.0;
        let inner = rows(&mut GroupRows {
            ui: &mut child,
            theme: self.theme,
            first: false,
            indent: self.indent + 12.0,
        });
        let full = child.min_rect().height();
        if (full - known).abs() > 0.5 {
            ctx.data_mut(|d| d.insert_temp(height_id, full));
            ctx.request_repaint();
        }
        self.ui
            .allocate_space(vec2(region.width(), full.min(shown)));
        (response, Some(inner))
    }

    fn separator(&mut self) {
        if !std::mem::take(&mut self.first) {
            let (_, rect) = self.ui.allocate_space(vec2(self.ui.available_width(), 1.0));
            self.ui.painter().rect_filled(
                Rect::from_min_max(
                    pos2(rect.left() + PAD_X + self.indent, rect.top()),
                    rect.max,
                ),
                0.0,
                self.theme.neutrals.border,
            );
        }
    }

    fn labeled(
        &mut self,
        label: &str,
        hint: Option<&str>,
        control: impl FnOnce(&mut Ui) -> Response,
    ) -> Response {
        self.separator();
        let theme = self.theme;
        let min_height = theme
            .density
            .height(if hint.is_some() { 56.0 } else { 44.0 });
        let width = self.ui.available_width();
        let top_left = self.ui.cursor().min;
        let left = top_left.x + PAD_X + self.indent;
        let right = top_left.x + width - PAD_X;

        // The control is measured first: the text wraps in whatever width remains. A long hint
        // or a tall control can make the row taller than usual, so the control is centered in
        // the height measured last frame.
        let size_id = self.ui.scope_id().with(("prism_group_row", label));
        let known: (f32, f32) = self
            .ui
            .data(|d| d.get_temp(size_id))
            .unwrap_or((min_height, min_height));
        let control_top = top_left.y + ((known.0 - known.1) * 0.5).max(0.0);
        // Reserve the label column before measuring, or a fill-width control covers the label.
        let control_left = (left + 60.0).min(right);
        let mut control_ui = self.ui.new_child(
            UiBuilder::new()
                .id_salt(label)
                .max_rect(Rect::from_min_max(
                    pos2(control_left, control_top),
                    pos2(right, control_top + min_height),
                ))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        control_ui.spacing_mut().item_spacing.x = 8.0;
        let inner = control(&mut control_ui);
        let control_rect = control_ui.min_rect();

        let text_w = (control_rect.left() - 12.0 - left).max(48.0);
        let ctx = self.ui.ctx().clone();
        let color = if self.ui.is_enabled() {
            theme.palette.text_primary
        } else {
            theme.palette.text_muted
        };
        let title = self.ui.painter().layout(
            label.to_owned(),
            prism_font(&ctx, 13.0, FontWeight::Medium),
            color,
            text_w,
        );
        let hint = hint.map(|h| {
            self.ui.painter().layout(
                h.to_owned(),
                prism_font(&ctx, 12.0, FontWeight::Regular),
                theme.palette.text_secondary,
                text_w,
            )
        });
        let text_h = title.size().y + hint.as_ref().map_or(0.0, |h| h.size().y + 1.0);
        // A centered horizontal layout fills its region, so this is the true height only when the
        // control overflows it; that is exactly the case that matters.
        let control_h = control_rect.height();
        let mut height = min_height.max(text_h + 16.0);
        if control_h > min_height + 0.5 {
            height = height.max(control_h + 12.0);
        }
        height = height.round();
        let (rect, response) = self
            .ui
            .allocate_exact_size(vec2(width, height), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, label.to_owned()));
        if (height - known.0).abs() > 0.5 || (control_h - known.1).abs() > 0.5 {
            self.ui
                .data_mut(|d| d.insert_temp(size_id, (height, control_h)));
            self.ui.ctx().request_repaint();
        }
        let y = rect.center().y - text_h * 0.5;
        let title_h = title.size().y;
        self.ui.painter().galley(pos2(left, y), title, color);
        if let Some(h) = hint {
            self.ui.painter().galley(
                pos2(left, y + title_h + 1.0),
                h,
                theme.palette.text_secondary,
            );
        }
        inner.labelled_by(response.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GlassToggle;

    /// Lays out the same group for several frames; returns its height in each.
    fn heights(control_height: f32) -> Vec<f32> {
        let ctx = egui::Context::default();
        PrismTheme::prism_dark().apply(&ctx);
        let mut on = false;
        (0..5)
            .map(|_| {
                let mut height = 0.0;
                ctx.run_ui(egui::RawInput::default(), |ui| {
                    ui.set_max_width(320.0);
                    let group = GlassGroup::new().show(ui, |rows| {
                        rows.row("HDR", |ui| ui.add(GlassToggle::new(&mut on)));
                        rows.row_with(
                            "A row with a hint",
                            "Long enough to wrap over several lines next to a control that \
                             leaves it little room, which makes the whole row taller.",
                            |ui| ui.allocate_response(vec2(120.0, control_height), Sense::hover()),
                        );
                    });
                    height = group.response.rect.height();
                })
                .drop_without_applying_deltas();
                height
            })
            .collect()
    }

    #[test]
    fn row_heights_are_stable_across_frames() {
        for control_height in [20.0, 150.0] {
            let h = heights(control_height);
            assert!(
                h.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5),
                "rows must not grow: {h:?}"
            );
            assert!(h[0] > 44.0 + control_height);
        }
    }

    #[test]
    fn disclosure_starts_closed_and_toggles() {
        let ctx = egui::Context::default();
        PrismTheme::prism_dark()
            .with_reduced_motion(true)
            .apply(&ctx);
        let mut center = egui::Pos2::ZERO;
        let mut frame = |events: Vec<egui::Event>| {
            let mut shown = false;
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                GlassGroup::new().show(ui, |rows| {
                    let (header, inner) = rows.disclosure("more", "Advanced", |rows| {
                        rows.row("Low latency", |ui| ui.label("on"));
                    });
                    center = header.rect.center();
                    shown = inner.is_some();
                });
            })
            .drop_without_applying_deltas();
            (shown, center)
        };
        let (shown, at) = frame(vec![]);
        assert!(!shown);
        let click = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let toggle = || vec![egui::Event::PointerMoved(at), click(true), click(false)];
        assert!(frame(toggle()).0, "a click opens it");
        assert!(frame(vec![]).0, "and it stays open");
        assert!(!frame(toggle()).0, "another click closes it");
    }
}
