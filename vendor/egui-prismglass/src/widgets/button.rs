//! Modern Apple/Antigravity-style glassmorphic button widget ([`GlassButton`]).

#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use egui::{Color32, FontId, Response, Sense, Stroke, Ui, Vec2, Widget, WidgetText, pos2, vec2};

use crate::icons::Icon;
use crate::painter::paint_glass_gradient_fill;
use crate::theme::{PrismTheme, SurfaceStyle, ThemeMode};
use crate::tokens::scale_alpha;

/// Visual prominence variant for [`GlassButton`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GlassButtonVariant {
    /// High-contrast solid monochrome CTA (pure white on dark, `#121317` onyx on light).
    Primary,
    /// Apple-style translucent frosted glass button with a crisp 1px hairline border.
    #[default]
    Secondary,
    /// Signature Antigravity electric blue (`#3279F9`) CTA button.
    Accent,
    /// Minimal transparent button that reveals a subtle frosted glass surface on hover.
    Ghost,
    /// Destructive action (solid red). Classic presets render it like [`Self::Accent`] tinted red.
    Danger,
}

/// The leading icon of a [`GlassButton`]: a text glyph (as in v0.3) or a vector [`Icon`].
///
/// Created implicitly by [`GlassButton::icon`] from `&str`, `String` or [`Icon`].
#[derive(Debug, Clone, PartialEq)]
pub enum ButtonIcon {
    /// A glyph or short string rendered with the label font (must exist in the font).
    Glyph(String),
    /// A vector icon painted with the label color.
    Vector(Icon),
}

impl From<&str> for ButtonIcon {
    fn from(glyph: &str) -> Self {
        Self::Glyph(glyph.to_owned())
    }
}

impl From<String> for ButtonIcon {
    fn from(glyph: String) -> Self {
        Self::Glyph(glyph)
    }
}

impl From<Icon> for ButtonIcon {
    fn from(icon: Icon) -> Self {
        Self::Vector(icon)
    }
}

/// A clean, modern frosted-glass button with crisp hairline borders and refined variants.
///
/// Implements [`egui::Widget`], so it can be added directly with `ui.add(GlassButton::primary("Launch"))`.
#[derive(Clone)]
pub struct GlassButton {
    text: WidgetText,
    icon: Option<ButtonIcon>,
    variant: GlassButtonVariant,
    pill: bool,
    min_size: Option<Vec2>,
    enabled: bool,
    selected: bool,
    custom_tint: Option<Color32>,
    font_size: f32,
}

impl GlassButton {
    /// Creates a [`GlassButtonVariant::Secondary`] frosted glass button.
    pub fn new(text: impl Into<WidgetText>) -> Self {
        Self {
            text: text.into(),
            icon: None,
            variant: GlassButtonVariant::Secondary,
            pill: false,
            min_size: None,
            enabled: true,
            selected: false,
            custom_tint: None,
            font_size: 13.0,
        }
    }

    /// Creates a [`GlassButtonVariant::Primary`] high-contrast Antigravity CTA button.
    pub fn primary(text: impl Into<WidgetText>) -> Self {
        Self::new(text).variant(GlassButtonVariant::Primary)
    }

    /// Creates a [`GlassButtonVariant::Secondary`] Apple frosted glass button.
    pub fn secondary(text: impl Into<WidgetText>) -> Self {
        Self::new(text).variant(GlassButtonVariant::Secondary)
    }

    /// Creates a [`GlassButtonVariant::Accent`] Antigravity blue (`#3279F9`) CTA button.
    pub fn accent(text: impl Into<WidgetText>) -> Self {
        Self::new(text).variant(GlassButtonVariant::Accent)
    }

    /// Creates a [`GlassButtonVariant::Ghost`] minimal hover-glass button.
    pub fn ghost(text: impl Into<WidgetText>) -> Self {
        Self::new(text).variant(GlassButtonVariant::Ghost)
    }

    /// Sets the visual variant.
    pub fn variant(mut self, variant: GlassButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Adds a leading icon before the label: a vector [`Icon`] (`Icon::Plus`) or, as in v0.3,
    /// a glyph string (`"+"`). With an empty label the button becomes a square icon button.
    pub fn icon(mut self, icon: impl Into<ButtonIcon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Creates a square, label-less [`GlassButtonVariant::Ghost`] icon button
    /// (toolbars, list-row actions). Add a tooltip with `.on_hover_text(...)` on the response.
    pub fn icon_only(icon: Icon) -> Self {
        Self::ghost("").icon(icon)
    }

    /// Enables pill-shaped rounding (`corner_radius = height / 2`).
    pub fn pill(mut self, pill: bool) -> Self {
        self.pill = pill;
        self
    }

    /// Creates a [`GlassButtonVariant::Danger`] destructive button.
    pub fn danger(text: impl Into<WidgetText>) -> Self {
        Self::new(text).variant(GlassButtonVariant::Danger)
    }

    /// Sets a minimum button size (defaults to `34` pt tall, `32` pt in the Prism presets).
    pub fn min_size(mut self, min_size: Vec2) -> Self {
        self.min_size = Some(min_size);
        self
    }

    /// Overrides the label font size in logical points (defaults to `13.0`).
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size.max(8.0);
        self
    }

    /// Tints the button as a vibrant colored Liquid Glass pill (e.g. ruby, cobalt, amber, violet).
    pub fn tint(mut self, tint: Color32) -> Self {
        self.custom_tint = Some(tint);
        self
    }

    /// Marks the button as visually selected/active (useful for segmented controls).
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Enables or disables interaction.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Renders the button inside `ui`.
    pub fn show(self, ui: &mut Ui) -> Response {
        ui.add(self)
    }
}

impl Widget for GlassButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let theme = PrismTheme::from_ctx(ui.ctx());
        if theme.surface_style.is_prism() {
            return self.prism_ui(ui, &theme);
        }
        let enabled = self.enabled && ui.is_enabled();
        let min_size = self.min_size.unwrap_or(vec2(0.0, 34.0));
        let padding = vec2(16.0, 8.0);

        let accessible_label = self.accessible_label();
        let icon_slot = self.icon_slot();

        let font_id = FontId::proportional(self.font_size);
        let galley = self.layout_label(ui, font_id, enabled);

        let desired = vec2(
            (galley.size().x + icon_slot + padding.x * 2.0).max(min_size.x),
            (galley.size().y + padding.y * 2.0).max(min_size.y),
        );

        let (rect, response) = if enabled {
            ui.allocate_exact_size(desired, Sense::click())
        } else {
            ui.add_enabled_ui(false, |ui| ui.allocate_exact_size(desired, Sense::click()))
                .inner
        };
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, enabled, accessible_label.clone())
        });

        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        if ui.is_rect_visible(rect) {
            let hovered = enabled && response.hovered();
            let pressed = enabled && response.is_pointer_button_down_on();
            let corner_radius = if self.pill {
                rect.height() * 0.5
            } else {
                theme.radius.md * theme.radius_scale.clamp(0.4, 1.5)
            };
            let alpha_mult = if enabled { 1.0 } else { 0.42 };

            if let Some(custom_tint) = self.custom_tint {
                let mut tokens = theme.surface(crate::tokens::GlassElevation::Floating);
                let [r, g, b, _] = custom_tint.to_srgba_unmultiplied();
                let top_alpha = if pressed {
                    210
                } else if hovered {
                    188
                } else {
                    168
                };
                let bot_alpha = if pressed { 226 } else { 196 };
                tokens.tint = Color32::from_rgba_unmultiplied(r, g, b, top_alpha);
                tokens.gradient_top = Color32::from_rgba_unmultiplied(
                    r.saturating_add(18),
                    g.saturating_add(18),
                    b.saturating_add(18),
                    top_alpha,
                );
                tokens.gradient_bottom = Color32::from_rgba_unmultiplied(
                    (f32::from(r) * 0.65) as u8,
                    (f32::from(g) * 0.65) as u8,
                    (f32::from(b) * 0.65) as u8,
                    bot_alpha,
                );
                tokens.corner_radius = corner_radius;
                tokens.blur_radius = 4.0;
                tokens.refraction_strength = 1.0;
                tokens.chromatic_dispersion = 0.52;
                tokens.blur_tint_alpha = 0.60;
                tokens.specular_top = Color32::from_rgba_unmultiplied(255, 255, 255, 245);
                tokens.specular_accent = Color32::from_rgba_unmultiplied(
                    r.saturating_add(110),
                    g.saturating_add(110),
                    b.saturating_add(110),
                    195,
                );
                tokens.border = Color32::from_rgba_unmultiplied(255, 255, 255, 92);
                tokens.grain_intensity = 0.004;

                let btn_id = response.id.with("prism_tinted_btn");
                let shapes =
                    crate::blur::resolve_glass_surface_shapes(ui, btn_id, rect, &tokens, &theme);
                ui.painter().add(egui::Shape::Vec(shapes));

                let ink = scale_alpha(contrast_ink(custom_tint), alpha_mult);
                let text_center = pos2(
                    rect.center().x + icon_slot * 0.5,
                    rect.center().y + if pressed { 0.5 } else { 0.0 },
                );
                self.paint_vector_icon(ui.painter(), text_center, galley.size().x, ink);
                ui.painter().galley(
                    pos2(
                        text_center.x - galley.size().x * 0.5,
                        text_center.y - galley.size().y * 0.5,
                    ),
                    galley,
                    ink,
                );
            } else {
                let (fill_col, border_col, inner_edge, text_col) =
                    resolve_button_colors(&theme, self.variant, hovered, pressed, self.selected);

                // In Minimal (Neumorphic) mode, extrude Secondary/Primary/Accent buttons with tactile soft shadows!
                if theme.surface_style == SurfaceStyle::Minimal && fill_col.a() > 0 && !pressed {
                    let cr =
                        egui::CornerRadius::same(corner_radius.round().clamp(0.0, 255.0) as u8);
                    match self.variant {
                        GlassButtonVariant::Accent | GlassButtonVariant::Primary => {
                            let glow_color = if self.variant == GlassButtonVariant::Accent
                                || theme.accent_palette != crate::tokens::AccentPalette::Graphite
                            {
                                scale_alpha(theme.palette.accent, 0.34 * alpha_mult)
                            } else {
                                Color32::from_rgba_unmultiplied(0, 0, 0, 48)
                            };
                            let drop = egui::Shadow {
                                offset: [0, 4],
                                blur: 12,
                                spread: 0,
                                color: glow_color,
                            };
                            ui.painter().add(egui::Shape::from(drop.as_shape(rect, cr)));
                        }
                        GlassButtonVariant::Secondary if !self.selected => {
                            let (drop_col, light_col) = match theme.mode {
                                ThemeMode::Light => (
                                    Color32::from_rgba_unmultiplied(150, 166, 194, 96),
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 220),
                                ),
                                ThemeMode::Dark => (
                                    Color32::from_rgba_unmultiplied(5, 7, 13, 170),
                                    Color32::from_rgba_unmultiplied(160, 180, 224, 18),
                                ),
                            };
                            let light_s = egui::Shadow {
                                offset: [-3, -3],
                                blur: 8,
                                spread: 0,
                                color: light_col,
                            };
                            let drop_s = egui::Shadow {
                                offset: [3, 4],
                                blur: 10,
                                spread: 0,
                                color: drop_col,
                            };
                            ui.painter()
                                .add(egui::Shape::from(drop_s.as_shape(rect, cr)));
                            ui.painter()
                                .add(egui::Shape::from(light_s.as_shape(rect, cr)));
                        }
                        _ => {}
                    }
                }

                if fill_col.a() > 0 || border_col.a() > 0 {
                    paint_glass_gradient_fill(
                        ui.painter(),
                        rect,
                        corner_radius,
                        scale_alpha(fill_col, alpha_mult),
                        scale_alpha(fill_col, alpha_mult),
                        Stroke::new(1.0, scale_alpha(border_col, alpha_mult)),
                        scale_alpha(inner_edge, alpha_mult),
                    );
                }

                let ink = scale_alpha(text_col, alpha_mult);
                let text_center = pos2(
                    rect.center().x + icon_slot * 0.5,
                    rect.center().y + if pressed { 0.5 } else { 0.0 },
                );
                self.paint_vector_icon(ui.painter(), text_center, galley.size().x, ink);
                ui.painter().galley(
                    pos2(
                        text_center.x - galley.size().x * 0.5,
                        text_center.y - galley.size().y * 0.5,
                    ),
                    galley,
                    ink,
                );
            }
            crate::focus::paint_focus_ring(ui, &response, rect, corner_radius);
        }

        response
    }
}

fn contrast_ink(bg: Color32) -> Color32 {
    let [r, g, b, _] = bg.to_srgba_unmultiplied();
    crate::tokens::readable_ink(Color32::from_rgb(r, g, b))
}

fn resolve_button_colors(
    theme: &PrismTheme,
    variant: GlassButtonVariant,
    hovered: bool,
    pressed: bool,
    selected: bool,
) -> (Color32, Color32, Color32, Color32) {
    match variant {
        GlassButtonVariant::Primary => {
            if theme.surface_style == SurfaceStyle::Minimal
                && theme.accent_palette != crate::tokens::AccentPalette::Graphite
            {
                let base = theme.palette.accent;
                let fill = if pressed {
                    crate::tokens::blend_colors(base, Color32::BLACK, 0.16)
                } else if hovered {
                    crate::tokens::blend_colors(base, Color32::WHITE, 0.12)
                } else {
                    base
                };
                return (
                    fill,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 42),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 58),
                    Color32::WHITE,
                );
            }
            match theme.mode {
                ThemeMode::Dark => {
                    let fill = if pressed {
                        Color32::from_rgb(218, 222, 232)
                    } else if hovered {
                        Color32::from_rgb(232, 236, 244)
                    } else {
                        Color32::from_rgb(248, 249, 252)
                    };
                    (
                        fill,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 40),
                        Color32::TRANSPARENT,
                        Color32::from_rgb(18, 19, 23),
                    )
                }
                ThemeMode::Light => {
                    let fill = if pressed {
                        Color32::from_rgb(56, 58, 64)
                    } else if hovered {
                        Color32::from_rgb(47, 48, 52)
                    } else {
                        Color32::from_rgb(18, 19, 23)
                    };
                    (
                        fill,
                        Color32::from_rgba_unmultiplied(18, 19, 23, 255),
                        Color32::from_rgba_unmultiplied(255, 255, 255, 22),
                        Color32::from_rgb(255, 255, 255),
                    )
                }
            }
        }
        GlassButtonVariant::Accent | GlassButtonVariant::Danger => {
            let base = if variant == GlassButtonVariant::Danger {
                theme.palette.danger
            } else {
                theme.palette.accent
            };
            let fill = if pressed {
                crate::tokens::blend_colors(base, Color32::BLACK, 0.16)
            } else if hovered {
                crate::tokens::blend_colors(base, Color32::WHITE, 0.12)
            } else {
                base
            };
            let text_col = if variant == GlassButtonVariant::Accent
                && theme.accent_palette == crate::tokens::AccentPalette::Graphite
                && theme.mode == ThemeMode::Dark
            {
                Color32::from_rgb(18, 20, 26)
            } else {
                Color32::WHITE
            };
            (
                fill,
                Color32::from_rgba_unmultiplied(255, 255, 255, 44),
                Color32::from_rgba_unmultiplied(255, 255, 255, 48),
                text_col,
            )
        }
        GlassButtonVariant::Secondary => match (theme.surface_style, theme.mode) {
            // Prism styles never reach this table (see `GlassButton::prism_ui`); fall back to
            // the classic glass colors if they ever do.
            (SurfaceStyle::Layered | SurfaceStyle::Frosted | SurfaceStyle::Spectrum, mode) => {
                resolve_button_colors(
                    &PrismTheme {
                        surface_style: SurfaceStyle::Glass,
                        mode,
                        ..theme.clone()
                    },
                    variant,
                    hovered,
                    pressed,
                    selected,
                )
            }
            (SurfaceStyle::Minimal, ThemeMode::Light) => {
                let fill = if selected {
                    crate::tokens::blend_colors(
                        Color32::from_rgb(244, 247, 252),
                        theme.palette.accent,
                        0.12,
                    )
                } else if pressed {
                    Color32::from_rgb(225, 231, 241)
                } else if hovered {
                    Color32::from_rgb(248, 250, 254)
                } else {
                    Color32::from_rgb(241, 245, 251)
                };
                let border = if selected {
                    theme.palette.accent
                } else if hovered {
                    Color32::from_rgb(196, 208, 226)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 215)
                };
                let text = if selected {
                    theme.palette.accent
                } else {
                    theme.palette.text_primary
                };
                (
                    fill,
                    border,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 180),
                    text,
                )
            }
            (SurfaceStyle::Minimal, ThemeMode::Dark) => {
                let fill = if selected {
                    crate::tokens::blend_colors(
                        Color32::from_rgb(30, 35, 47),
                        theme.palette.accent,
                        0.18,
                    )
                } else if pressed {
                    Color32::from_rgb(22, 26, 36)
                } else if hovered {
                    Color32::from_rgb(38, 44, 59)
                } else {
                    Color32::from_rgb(32, 37, 50)
                };
                let border = if selected {
                    theme.palette.accent
                } else if hovered {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 38)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 22)
                };
                (
                    fill,
                    border,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 16),
                    theme.palette.text_primary,
                )
            }
            (SurfaceStyle::Glass, ThemeMode::Dark) => {
                let fill = if selected {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 34)
                } else if pressed {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                } else if hovered {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 28)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 18)
                };
                let border = if selected {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 76)
                } else if hovered {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 52)
                } else {
                    Color32::from_rgba_unmultiplied(230, 234, 240, 32)
                };
                let inner = Color32::from_rgba_unmultiplied(255, 255, 255, 14);
                (fill, border, inner, theme.palette.text_primary)
            }
            (SurfaceStyle::Glass, ThemeMode::Light) => {
                let fill = if selected {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 235)
                } else if pressed {
                    Color32::from_rgba_unmultiplied(238, 241, 247, 210)
                } else if hovered {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 224)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 175)
                };
                let border = if selected {
                    Color32::from_rgba_unmultiplied(50, 121, 249, 130)
                } else if hovered {
                    Color32::from_rgba_unmultiplied(18, 19, 23, 34)
                } else {
                    Color32::from_rgba_unmultiplied(18, 19, 23, 22)
                };
                let inner = Color32::from_rgba_unmultiplied(255, 255, 255, 190);
                (fill, border, inner, theme.palette.text_primary)
            }
        },
        GlassButtonVariant::Ghost => {
            if selected || hovered || pressed {
                let fill = match theme.mode {
                    ThemeMode::Dark => Color32::from_rgba_unmultiplied(255, 255, 255, 16),
                    ThemeMode::Light => Color32::from_rgba_unmultiplied(18, 19, 23, 12),
                };
                (
                    fill,
                    Color32::TRANSPARENT,
                    Color32::TRANSPARENT,
                    theme.palette.text_primary,
                )
            } else {
                (
                    Color32::TRANSPARENT,
                    Color32::TRANSPARENT,
                    Color32::TRANSPARENT,
                    theme.palette.text_secondary,
                )
            }
        }
    }
}

impl GlassButton {
    /// Lays out the button label while preserving [`egui::RichText`] / [`egui::text::LayoutJob`]
    /// formatting (underline, strikethrough, explicit color/font) and defaulting uncolored text
    /// to [`Color32::PLACEHOLDER`] so the button's resolved ink color applies automatically.
    fn layout_label(
        &self,
        ui: &Ui,
        font_id: FontId,
        enabled: bool,
    ) -> std::sync::Arc<egui::Galley> {
        let glyph_prefix = match &self.icon {
            Some(ButtonIcon::Glyph(ic)) => Some(format!("{ic}  ")),
            _ => None,
        };
        match &self.text {
            WidgetText::Text(plain) => {
                let text = match glyph_prefix {
                    Some(prefix) => format!("{prefix}{plain}"),
                    None => plain.clone(),
                };
                ui.painter()
                    .layout_no_wrap(text, font_id, Color32::PLACEHOLDER)
            }
            WidgetText::RichText(_) | WidgetText::LayoutJob(_) => {
                let mut style = (**ui.style()).clone();
                style.visuals.override_text_color = None;
                let mut job = std::sync::Arc::unwrap_or_clone(self.text.clone().into_layout_job(
                    &style,
                    font_id.clone().into(),
                    ui.text_valign(),
                ));
                if let Some(prefix) = glyph_prefix {
                    let prefix_len = prefix.len();
                    job.text.insert_str(0, &prefix);
                    for sec in &mut job.sections {
                        sec.byte_range.start =
                            egui::text::ByteIndex(sec.byte_range.start.0 + prefix_len);
                        sec.byte_range.end =
                            egui::text::ByteIndex(sec.byte_range.end.0 + prefix_len);
                    }
                    job.sections.insert(
                        0,
                        egui::text::LayoutSection {
                            leading_space: 0.0,
                            byte_range: egui::text::ByteIndex(0)..egui::text::ByteIndex(prefix_len),
                            format: egui::text::TextFormat {
                                font_id,
                                color: Color32::PLACEHOLDER,
                                ..Default::default()
                            },
                        },
                    );
                }
                if !enabled {
                    for sec in &mut job.sections {
                        if sec.format.color != Color32::PLACEHOLDER {
                            sec.format.color = scale_alpha(sec.format.color, 0.42);
                        }
                    }
                }
                job.wrap = egui::text::TextWrapping::no_max_width();
                ui.painter().layout_job(job)
            }
            WidgetText::Galley(galley) => std::sync::Arc::clone(galley),
        }
    }

    /// Horizontal room reserved for a vector icon (icon plus gap), `0` otherwise.
    fn icon_slot(&self) -> f32 {
        match self.icon {
            Some(ButtonIcon::Vector(_)) => {
                let size = (self.font_size * 1.1).round();
                if self.text.text().is_empty() {
                    size
                } else {
                    size + 6.0
                }
            }
            _ => 0.0,
        }
    }

    /// Paints the vector icon to the left of a label centered at `label_center`.
    fn paint_vector_icon(
        &self,
        painter: &egui::Painter,
        label_center: egui::Pos2,
        label_width: f32,
        color: Color32,
    ) {
        if let Some(ButtonIcon::Vector(icon)) = self.icon {
            let size = (self.font_size * 1.1).round();
            let left = label_center.x - label_width * 0.5 - self.icon_slot();
            let rect = egui::Rect::from_min_size(
                pos2(left, label_center.y - size * 0.5),
                vec2(size, size),
            );
            icon.paint(painter, rect, color);
        }
    }

    fn accessible_label(&self) -> String {
        let text = self.text.text();
        if !text.is_empty() {
            return text.to_owned();
        }
        match &self.icon {
            Some(ButtonIcon::Vector(icon)) => icon.name().to_owned(),
            Some(ButtonIcon::Glyph(glyph)) => glyph.clone(),
            None => String::new(),
        }
    }

    /// Prism-style rendering: flat fills, hairline borders, Inter Medium labels.
    fn prism_ui(self, ui: &mut Ui, theme: &PrismTheme) -> Response {
        use super::prism_paint::{control_colors, drop_shadow, fill, shade, with_alpha};
        use crate::typography::{FontWeight, prism_font};

        let enabled = self.enabled && ui.is_enabled();
        // Black on white looks lighter than white on black, so ink-filled labels go up a weight.
        let weight = if theme.surface_style == SurfaceStyle::Spectrum
            && matches!(
                self.variant,
                GlassButtonVariant::Primary | GlassButtonVariant::Accent
            ) {
            FontWeight::Semibold
        } else {
            FontWeight::Medium
        };
        let font_id = prism_font(ui.ctx(), self.font_size, weight);
        let accessible_label = self.accessible_label();
        let icon_slot = self.icon_slot();
        // The painter below carries the disabled fade for Prism, so sections must not fade twice.
        let galley = self.layout_label(ui, font_id, true);
        let min_size = self
            .min_size
            .unwrap_or_else(|| vec2(0.0, theme.density.height(32.0)));
        let desired = vec2(
            (galley.size().x
                + icon_slot
                + if icon_slot > 0.0 && self.text.text().is_empty() {
                    16.0
                } else {
                    24.0
                })
            .max(min_size.x),
            (galley.size().y + 12.0).max(min_size.y),
        );
        let (rect, response) = if enabled {
            ui.allocate_exact_size(desired, Sense::click())
        } else {
            ui.add_enabled_ui(false, |ui| ui.allocate_exact_size(desired, Sense::click()))
                .inner
        };
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, enabled, accessible_label.clone())
        });
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if !ui.is_rect_visible(rect) {
            return response;
        }

        let hovered = enabled && response.hovered();
        let pressed = enabled && response.is_pointer_button_down_on();
        let radius = if self.pill {
            rect.height() * 0.5
        } else {
            theme.radius.md * theme.radius_scale.clamp(0.0, 2.0)
        };
        let spectrum = theme.surface_style == SurfaceStyle::Spectrum;
        let dark = theme.mode == ThemeMode::Dark;
        let mut faded = ui.painter().clone();
        // A disabled parent already fades its painter; `.enabled(false)` on an enabled one must too.
        if !enabled && ui.is_enabled() {
            faded.multiply_opacity(0.42);
        }
        let painter = &faded;

        let solid_fill = match (self.custom_tint, self.variant) {
            (Some(tint), _) => Some(tint),
            (None, GlassButtonVariant::Primary | GlassButtonVariant::Accent) => {
                Some(theme.palette.accent)
            }
            (None, GlassButtonVariant::Danger) if !spectrum => Some(danger_fill(theme)),
            _ => None,
        };

        let text_color = if let Some(base) = solid_fill {
            let fill_col = if pressed {
                shade(base, -0.12)
            } else if hovered {
                shade(base, 0.08)
            } else {
                base
            };
            if !pressed && !spectrum {
                drop_shadow(
                    painter,
                    rect,
                    radius,
                    egui::Shadow {
                        offset: [0, 1],
                        blur: 2,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(0, 0, 0, if dark { 76 } else { 38 }),
                    },
                );
            }
            if spectrum {
                fill(painter, rect, radius, fill_col, Color32::TRANSPARENT);
            } else {
                // Lit from above. The middle, where the label sits, is exactly the fill color,
                // so its contrast is the one that was checked.
                crate::painter::paint_gradient_rect(
                    painter,
                    rect,
                    radius.min(rect.height() * 0.5),
                    shade(fill_col, 0.08),
                    shade(fill_col, -0.08),
                );
            }
            if let Some(tint) = self.custom_tint {
                contrast_ink(tint)
            } else if self.variant == GlassButtonVariant::Danger {
                Color32::WHITE
            } else {
                theme.on_accent()
            }
        } else if self.variant == GlassButtonVariant::Danger {
            // Spectrum: destructive actions are outlined in the signal color, never filled, so
            // the one filled button on screen stays the primary action.
            let danger = theme.palette.danger;
            let bg_alpha = if pressed {
                46
            } else if hovered {
                31
            } else {
                0
            };
            let (bg, border) = (with_alpha(danger, bg_alpha), with_alpha(danger, 89));
            fill(painter, rect, radius, bg, border);
            danger
        } else if self.variant == GlassButtonVariant::Ghost {
            let bg = if pressed || self.selected {
                theme.neutrals.selected
            } else if hovered {
                theme.neutrals.hover
            } else {
                Color32::TRANSPARENT
            };
            fill(painter, rect, radius, bg, Color32::TRANSPARENT);
            if hovered || self.selected {
                theme.palette.text_primary
            } else {
                theme.palette.text_secondary
            }
        } else {
            let (base, border) = control_colors(theme);
            let bg = if self.selected {
                theme.neutrals.control_on
            } else if spectrum {
                if pressed {
                    theme.neutrals.selected
                } else if hovered {
                    theme.neutrals.hover
                } else {
                    base
                }
            } else if pressed {
                crate::tokens::blend_colors(base, theme.palette.text_primary, 0.02)
            } else if hovered {
                crate::tokens::blend_colors(base, theme.palette.text_primary, 0.06)
            } else {
                base
            };
            if !dark && theme.surface_style == SurfaceStyle::Layered && !pressed {
                drop_shadow(
                    painter,
                    rect,
                    radius,
                    egui::Shadow {
                        offset: [0, 1],
                        blur: 2,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(0, 0, 0, 10),
                    },
                );
            }
            fill(painter, rect, radius, bg, border);
            theme.palette.text_primary
        };

        let ink = text_color;
        let text_pos = pos2(
            rect.center().x + icon_slot * 0.5 - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5 + if pressed { 0.5 } else { 0.0 },
        );
        self.paint_vector_icon(
            painter,
            pos2(
                rect.center().x + icon_slot * 0.5,
                rect.center().y + if pressed { 0.5 } else { 0.0 },
            ),
            galley.size().x,
            ink,
        );
        painter.galley(text_pos, galley, ink);
        crate::focus::paint_focus_ring(ui, &response, rect, radius);
        response
    }
}

/// Solid destructive fill: the theme's danger color, deepened just enough to carry white text.
fn danger_fill(theme: &PrismTheme) -> Color32 {
    let mut fill = theme.palette.danger;
    for _ in 0..12 {
        if crate::tokens::contrast_ratio(fill, Color32::WHITE) >= 4.6 {
            break;
        }
        fill = crate::tokens::blend_colors(fill, Color32::from_rgb(176, 16, 24), 0.18);
    }
    fill
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AccentPalette;

    #[test]
    fn disabled_button_reports_response_disabled() {
        let ctx = egui::Context::default();
        for theme in [PrismTheme::prism_dark(), PrismTheme::onyx()] {
            theme.apply(&ctx);
            let mut enabled_flag = true;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let resp = ui.add(GlassButton::primary("Save").enabled(false));
                enabled_flag = resp.enabled();
            });
            out.textures_delta.clear();
            assert!(
                !enabled_flag,
                "disabled GlassButton must report response.enabled() == false"
            );
        }
    }

    #[test]
    fn danger_button_uses_white_text_under_graphite_dark() {
        let mut theme = PrismTheme::onyx();
        theme.set_accent_palette(AccentPalette::Graphite);
        let (_, _, _, text_col) =
            resolve_button_colors(&theme, GlassButtonVariant::Danger, false, false, false);
        assert_eq!(text_col, Color32::WHITE);
    }

    #[test]
    fn danger_fill_follows_the_theme_and_carries_white_text() {
        for preset in crate::PrismPreset::ALL {
            let theme = preset.into_theme();
            let ratio = crate::contrast_ratio(danger_fill(&theme), Color32::WHITE);
            assert!(ratio >= 4.5, "{preset:?}: {ratio:.2}");
        }
        let mut custom = PrismTheme::prism_light();
        custom.palette.danger = Color32::from_rgb(140, 20, 60);
        assert_eq!(danger_fill(&custom), Color32::from_rgb(140, 20, 60));
    }

    #[test]
    fn light_custom_tint_selects_dark_ink() {
        assert_eq!(
            contrast_ink(Color32::from_rgb(250, 224, 90)),
            Color32::from_rgb(17, 17, 20)
        );
        assert_eq!(contrast_ink(Color32::from_rgb(30, 64, 175)), Color32::WHITE);
    }
}
