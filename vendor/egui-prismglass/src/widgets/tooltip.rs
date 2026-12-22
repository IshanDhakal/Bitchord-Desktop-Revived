//! Tooltips with an optional shortcut hint ([`GlassTooltip`]).

use egui::{Frame, Margin, Response, Tooltip};

use super::kit::GlassKbd;
use super::overlay::{floating_tokens, glass_layer, glass_popup_style};
use crate::theme::PrismTheme;
use crate::typography::{FontWeight, prism_font};

/// A compact glass tooltip: one line that names the control, an optional shortcut, and an
/// optional second line of explanation.
///
/// Icon-only buttons should always have one. It follows egui's tooltip timing and also shows
/// for disabled widgets, which is the right place to say *why* something is unavailable.
///
/// ```no_run
/// # use egui_prismglass::{GlassButton, GlassTooltip, Icon};
/// # fn demo(ui: &mut egui::Ui) {
/// let mute = ui.add(GlassButton::icon_only(Icon::Mic));
/// GlassTooltip::new("Mute microphone").shortcut(["Ctrl", "M"]).show(&mute);
/// # }
/// ```
#[derive(Debug, Clone)]
#[must_use = "Call `.show(&response)` to attach the tooltip"]
pub struct GlassTooltip {
    text: String,
    detail: Option<String>,
    keys: Vec<String>,
}

impl GlassTooltip {
    /// Creates a tooltip with the given text.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            detail: None,
            keys: Vec::new(),
        }
    }

    /// A second, muted line that wraps at 260 pt.
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Key caps shown after the text.
    pub fn shortcut<S: Into<String>>(mut self, keys: impl IntoIterator<Item = S>) -> Self {
        self.keys = keys.into_iter().map(Into::into).collect();
        self
    }

    /// Shows the tooltip while `response` is hovered.
    pub fn show(self, response: &Response) {
        let mut tooltip = if response.enabled() {
            Tooltip::for_enabled(response)
        } else {
            Tooltip::for_disabled(response)
        }
        .gap(6.0);
        tooltip.popup = tooltip.popup.frame(Frame::NONE).style(glass_popup_style);
        tooltip.show(|ui| {
            let theme = PrismTheme::from_ctx(ui.ctx());
            let radius = (theme.radius.sm * theme.radius_scale.clamp(0.0, 2.0)).min(12.0);
            let mut tokens = floating_tokens(&theme, Some(radius));
            // A tooltip is a small, near layer: the full floating shadow would swallow it.
            tokens.shadow = egui::Shadow {
                offset: [0, 4],
                blur: 14,
                spread: 0,
                color: egui::Color32::from_black_alpha(tokens.shadow.color.a().min(90)),
            };
            glass_layer(ui, Margin::symmetric(9, 6), &tokens, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&self.text)
                                .font(prism_font(ui.ctx(), 12.0, FontWeight::Medium))
                                .color(theme.palette.text_primary),
                        )
                        .extend(),
                    );
                    if !self.keys.is_empty() {
                        ui.add(GlassKbd::combo(self.keys));
                    }
                });
                if let Some(detail) = &self.detail {
                    ui.set_max_width(260.0);
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(detail)
                            .font(prism_font(ui.ctx(), 11.5, FontWeight::Regular))
                            .color(theme.palette.text_secondary),
                    );
                }
            });
        });
    }
}
