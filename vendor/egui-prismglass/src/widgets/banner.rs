//! Inline message banner ([`GlassBanner`]).

use egui::{Color32, Frame, Margin, Rect, Response, Role, Sense, Ui, Vec2, WidgetInfo, vec2};

use super::prism_paint::{corner, with_alpha};
use super::toast::ToastVariant;
use crate::icons::Icon;
use crate::theme::{PrismTheme, SurfaceStyle};
use crate::typography::{FontWeight, prism_font};

/// A full-width message that stays on the page until the situation changes: connection lost,
/// disk almost full, unsaved changes.
///
/// Use [`crate::Toast`] for things that just happened, and a banner for things that are *still
/// true*.
///
/// ```no_run
/// # use egui_prismglass::{GlassBanner, GlassButton, ToastVariant};
/// # fn demo(ui: &mut egui::Ui, dismissed: &mut bool) {
/// if !*dismissed {
///     let banner = GlassBanner::new(ToastVariant::Warning, "Disk almost full")
///         .body("About 12 minutes of recording left on D:.")
///         .closable(true)
///         .show(ui, |ui| ui.add(GlassButton::secondary("Free up space")).clicked());
///     *dismissed = banner.closed;
/// }
/// # }
/// ```
#[derive(Debug, Clone)]
#[must_use = "Call `.show(...)` to display the banner"]
pub struct GlassBanner {
    variant: ToastVariant,
    title: String,
    body: Option<String>,
    icon: Option<Icon>,
    closable: bool,
}

/// What happened in a [`GlassBanner`] this frame.
#[derive(Debug)]
pub struct GlassBannerResponse<R> {
    /// The value returned by the actions closure.
    pub inner: R,
    /// The response of the banner surface.
    pub response: Response,
    /// `true` when the close button was clicked.
    pub closed: bool,
}

impl GlassBanner {
    /// Creates a banner.
    pub fn new(variant: ToastVariant, title: impl Into<String>) -> Self {
        Self {
            variant,
            title: title.into(),
            body: None,
            icon: None,
            closable: false,
        }
    }

    /// Explanation or next step, under the title.
    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Replaces the variant's icon.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Adds a close button.
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    /// Shows the banner across the available width, with `actions` on the right (added right to
    /// left, so the most important one comes first).
    pub fn show<R>(
        self,
        ui: &mut Ui,
        actions: impl FnOnce(&mut Ui) -> R,
    ) -> GlassBannerResponse<R> {
        let theme = PrismTheme::from_ctx(ui.ctx());
        let color = self.variant.color(&theme);
        let (tint, border) = if theme.surface_style == SurfaceStyle::Spectrum {
            (theme.neutrals.surface, theme.neutrals.border_strong)
        } else {
            (with_alpha(color, 20), with_alpha(color, 64))
        };
        let radius = theme.radius.md * theme.radius_scale.clamp(0.0, 2.0);
        let mut closed = false;
        let framed = Frame::NONE
            .fill(tint)
            .stroke(egui::Stroke::new(1.0, border))
            .corner_radius(corner(radius))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let row = vec2(ui.available_width(), theme.density.height(32.0));
                let layout = egui::Layout::left_to_right(egui::Align::Center);
                ui.allocate_ui_with_layout(row, layout, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    self.icon.unwrap_or_else(|| self.variant.icon()).paint(
                        ui.painter(),
                        Rect::from_center_size(icon_rect.center(), Vec2::splat(16.0)),
                        color,
                    );
                    // Lay out the actions first: the text gets whatever width they leave.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.closable {
                            closed = close_button(ui, &theme);
                        }
                        let inner = actions(ui);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            if self.body.is_some() {
                                ui.vertical(|ui| self.text(ui, &theme));
                            } else {
                                self.text(ui, &theme);
                            }
                        });
                        inner
                    })
                    .inner
                })
                .inner
            });
        framed.response.widget_info(|| {
            let text = match &self.body {
                Some(body) => format!("{}. {body}", self.title),
                None => self.title.clone(),
            };
            WidgetInfo::labeled(Role::Status, true, text)
        });
        GlassBannerResponse {
            inner: framed.inner,
            response: framed.response,
            closed,
        }
    }

    fn text(&self, ui: &mut Ui, theme: &PrismTheme) {
        ui.spacing_mut().item_spacing.y = 1.0;
        let line = |text: &str, size: f32, weight: FontWeight, color: Color32| {
            egui::Label::new(
                egui::RichText::new(text)
                    .font(prism_font(ui.ctx(), size, weight))
                    .color(color),
            )
            .wrap()
        };
        let title = line(
            &self.title,
            13.0,
            FontWeight::Medium,
            theme.palette.text_primary,
        );
        let body = self.body.as_ref().map(|body| {
            line(
                body,
                12.0,
                FontWeight::Regular,
                theme.palette.text_secondary,
            )
        });
        ui.add(title);
        if let Some(body) = body {
            ui.add(body);
        }
    }
}

/// A 24 pt "×" button, shared by dismissible surfaces.
pub(crate) fn close_button(ui: &mut Ui, theme: &PrismTheme) -> bool {
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, "Close"));
    let hovered = enabled && response.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        ui.painter().rect_filled(rect, 6.0, theme.neutrals.selected);
    }
    Icon::Close.paint(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(12.0)),
        if hovered {
            theme.palette.text_primary
        } else {
            theme.palette.text_secondary
        },
    );
    crate::focus::paint_focus_ring(ui, &response, rect, 6.0);
    response.clicked()
}
