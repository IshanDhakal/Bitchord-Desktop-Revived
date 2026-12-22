//! The Prism presets: Inter typography, a 12-step neutral ramp, one accent, hairline borders
//! and no bevels — in a [`SurfaceStyle::Layered`] (glass only where it floats) and a
//! [`SurfaceStyle::Frosted`] (everything glass) material.

use egui::{Color32, Context, CornerRadius, Shadow, Stroke, TextStyle, Visuals, vec2};

use crate::spectrum::SpectrumTokens;
use crate::theme::{PrismTheme, SurfaceStyle, ThemeMode};
use crate::tokens::{
    AccentPalette, BackdropScene, Density, EdgeStyle, GlassSurfaceTokens, MotionTokens,
    PrismNeutrals, PrismPalette, RadiusTokens, SpacingTokens, blend_colors, readable_ink,
};
use crate::typography::{FontWeight, Typeface, prism_font, prism_mono_font};

/// Opaque content surface: flat fill plus a hairline border, no optics.
fn solid(fill: Color32, border: Color32, radius: f32, shadow: Shadow) -> GlassSurfaceTokens {
    GlassSurfaceTokens {
        tint: fill,
        gradient_top: fill,
        gradient_bottom: fill,
        border,
        specular_top: Color32::TRANSPARENT,
        specular_accent: Color32::TRANSPARENT,
        inner_glow: Color32::TRANSPARENT,
        shadow,
        contact_shadow: Shadow::NONE,
        corner_radius: radius,
        blur_radius: 0.0,
        border_width: 1.0,
        prism_intensity: 0.0,
        vibrancy: 1.0,
        refraction_strength: 0.0,
        chromatic_dispersion: 0.0,
        grain_intensity: 0.0,
        blur_tint_alpha: 1.0,
        edge: EdgeStyle::Hairline,
    }
}

/// Frosted glass material: translucent film, hairline border and a 1px top highlight.
///
/// `tint` is the film used by the CPU fallback (no real blur, so it is denser); with real GPU
/// blur the film alpha is multiplied by `blur_tint_alpha` so the backdrop shows through.
struct GlassSpec {
    tint: Color32,
    border: Color32,
    highlight: Color32,
    radius: f32,
    blur: f32,
    blur_tint_alpha: f32,
    shadow: Shadow,
}

fn glass(spec: &GlassSpec) -> GlassSurfaceTokens {
    let [r, g, b, a] = spec.tint.to_srgba_unmultiplied();
    GlassSurfaceTokens {
        tint: spec.tint,
        // A barely-there top-to-bottom falloff keeps the fallback renderer on its glass path
        // (gradient body + rim) instead of the flat solid path.
        gradient_top: Color32::from_rgba_unmultiplied(r, g, b, a.saturating_sub(6)),
        gradient_bottom: Color32::from_rgba_unmultiplied(r, g, b, a.saturating_add(6)),
        border: spec.border,
        specular_top: spec.border,
        specular_accent: Color32::TRANSPARENT,
        inner_glow: spec.highlight,
        shadow: spec.shadow,
        contact_shadow: Shadow::NONE,
        corner_radius: spec.radius,
        blur_radius: spec.blur,
        border_width: 1.0,
        prism_intensity: 0.0,
        vibrancy: 1.3,
        refraction_strength: 0.0,
        chromatic_dispersion: 0.0,
        grain_intensity: 0.0,
        blur_tint_alpha: spec.blur_tint_alpha,
        edge: EdgeStyle::Hairline,
    }
}

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied_const(r, g, b, a)
}

fn shadow(offset_y: i8, blur: u8, color: Color32) -> Shadow {
    Shadow {
        offset: [0, offset_y],
        blur,
        spread: 0,
        color,
    }
}

impl PrismTheme {
    /// **Prism Dark**: solid, flat content with frosted glass only on floating layers.
    pub fn prism_dark() -> Self {
        Self::prism(ThemeMode::Dark, SurfaceStyle::Layered)
    }

    /// **Prism Light**: solid, flat content with frosted glass only on floating layers.
    pub fn prism_light() -> Self {
        Self::prism(ThemeMode::Light, SurfaceStyle::Layered)
    }

    /// **Prism Glass Dark**: the Prism language with every container made of frosted glass.
    pub fn prism_glass_dark() -> Self {
        Self::prism(ThemeMode::Dark, SurfaceStyle::Frosted)
    }

    /// **Prism Glass Light**: the Prism language with every container made of frosted glass.
    pub fn prism_glass_light() -> Self {
        Self::prism(ThemeMode::Light, SurfaceStyle::Frosted)
    }

    /// Builds a Prism theme for any polarity and material.
    ///
    /// [`SurfaceStyle::Spectrum`] returns [`PrismTheme::spectrum`]; the classic styles are
    /// treated as [`SurfaceStyle::Layered`].
    pub fn prism(mode: ThemeMode, style: SurfaceStyle) -> Self {
        if style == SurfaceStyle::Spectrum {
            return Self::spectrum(mode);
        }
        let style = if style.is_prism() {
            style
        } else {
            SurfaceStyle::Layered
        };
        let dark = mode == ThemeMode::Dark;
        let accent = AccentPalette::Cobalt;

        let palette = if dark {
            PrismPalette {
                canvas: Color32::from_rgb(9, 9, 13),
                canvas_secondary: Color32::from_rgb(104, 38, 84),
                orb_primary: Color32::from_rgb(74, 54, 148),
                orb_secondary: Color32::from_rgb(34, 72, 140),
                orb_accent: Color32::from_rgb(16, 84, 88),
                text_primary: Color32::from_rgb(237, 237, 240),
                text_secondary: Color32::from_rgb(161, 161, 170),
                text_muted: Color32::from_rgb(138, 138, 148),
                accent: accent.prism(true),
                accent_warm: accent.companion(true),
                success: Color32::from_rgb(61, 214, 140),
                warning: Color32::from_rgb(245, 185, 70),
                danger: Color32::from_rgb(255, 99, 105),
            }
        } else {
            PrismPalette {
                canvas: Color32::from_rgb(232, 235, 244),
                canvas_secondary: Color32::from_rgb(240, 178, 208),
                orb_primary: Color32::from_rgb(190, 176, 246),
                orb_secondary: Color32::from_rgb(152, 194, 246),
                orb_accent: Color32::from_rgb(142, 220, 192),
                text_primary: Color32::from_rgb(24, 24, 27),
                text_secondary: Color32::from_rgb(82, 82, 91),
                text_muted: Color32::from_rgb(104, 104, 115),
                accent: accent.prism(false),
                accent_warm: accent.companion(false),
                success: Color32::from_rgb(20, 128, 70),
                warning: Color32::from_rgb(158, 96, 0),
                danger: Color32::from_rgb(220, 38, 38),
            }
        };
        let neutrals = if dark {
            PrismNeutrals::DARK
        } else {
            PrismNeutrals::LIGHT
        };
        let radius = RadiusTokens {
            sm: 6.0,
            md: 8.0,
            lg: 12.0,
            xl: 14.0,
            pill: 999.0,
        };
        let spacing = SpacingTokens {
            xs: 4.0,
            sm: 8.0,
            md: 12.0,
            lg: 16.0,
            xl: 24.0,
        };

        let float_shadow = if dark {
            shadow(16, 40, rgba(0, 0, 0, 115))
        } else {
            shadow(16, 40, rgba(40, 45, 80, 46))
        };
        let panel_shadow = if dark {
            shadow(8, 24, rgba(0, 0, 0, 70))
        } else {
            shadow(8, 24, rgba(40, 45, 80, 26))
        };

        // Floating layers are glass in both materials. Their film is dense: the blur samples the
        // backdrop, not the widgets below, and text showing through a menu is unreadable.
        let (sidebar, floating) = if dark {
            (
                glass(&GlassSpec {
                    tint: rgba(20, 20, 26, 214),
                    border: rgba(255, 255, 255, 23),
                    highlight: rgba(255, 255, 255, 18),
                    radius: radius.lg,
                    blur: 28.0,
                    blur_tint_alpha: 0.90,
                    shadow: Shadow::NONE,
                }),
                glass(&GlassSpec {
                    tint: rgba(28, 28, 36, 246),
                    border: rgba(255, 255, 255, 26),
                    highlight: rgba(255, 255, 255, 18),
                    radius: radius.lg,
                    blur: 24.0,
                    blur_tint_alpha: 0.80,
                    shadow: float_shadow,
                }),
            )
        } else {
            (
                glass(&GlassSpec {
                    tint: rgba(255, 255, 255, 178),
                    border: rgba(0, 0, 0, 18),
                    highlight: rgba(255, 255, 255, 200),
                    radius: radius.lg,
                    blur: 28.0,
                    blur_tint_alpha: 0.75,
                    shadow: Shadow::NONE,
                }),
                glass(&GlassSpec {
                    tint: rgba(255, 255, 255, 246),
                    border: rgba(0, 0, 0, 16),
                    highlight: rgba(255, 255, 255, 230),
                    radius: radius.lg,
                    blur: 24.0,
                    blur_tint_alpha: 0.82,
                    shadow: float_shadow,
                }),
            )
        };

        let (subtle, card, panel) = match (style, dark) {
            (SurfaceStyle::Frosted, true) => (
                solid(
                    rgba(255, 255, 255, 12),
                    rgba(255, 255, 255, 18),
                    radius.lg,
                    Shadow::NONE,
                ),
                glass(&GlassSpec {
                    tint: rgba(26, 26, 36, 185),
                    border: rgba(255, 255, 255, 23),
                    highlight: rgba(255, 255, 255, 16),
                    radius: radius.lg,
                    blur: 24.0,
                    blur_tint_alpha: 0.62,
                    shadow: Shadow::NONE,
                }),
                glass(&GlassSpec {
                    tint: rgba(18, 18, 26, 195),
                    border: rgba(255, 255, 255, 23),
                    highlight: rgba(255, 255, 255, 16),
                    radius: radius.xl,
                    blur: 32.0,
                    blur_tint_alpha: 0.60,
                    shadow: panel_shadow,
                }),
            ),
            (SurfaceStyle::Frosted, false) => (
                solid(
                    rgba(255, 255, 255, 110),
                    rgba(0, 0, 0, 14),
                    radius.lg,
                    Shadow::NONE,
                ),
                glass(&GlassSpec {
                    tint: rgba(255, 255, 255, 190),
                    border: rgba(0, 0, 0, 16),
                    highlight: rgba(255, 255, 255, 210),
                    radius: radius.lg,
                    blur: 24.0,
                    blur_tint_alpha: 0.72,
                    shadow: Shadow::NONE,
                }),
                glass(&GlassSpec {
                    tint: rgba(255, 255, 255, 170),
                    border: rgba(0, 0, 0, 16),
                    highlight: rgba(255, 255, 255, 210),
                    radius: radius.xl,
                    blur: 32.0,
                    blur_tint_alpha: 0.70,
                    shadow: panel_shadow,
                }),
            ),
            (_, _) => (
                solid(neutrals.raised, neutrals.border, radius.lg, Shadow::NONE),
                solid(neutrals.raised, neutrals.border, radius.lg, Shadow::NONE),
                solid(neutrals.surface, neutrals.border, radius.lg, Shadow::NONE),
            ),
        };

        let name = match (style, dark) {
            (SurfaceStyle::Frosted, true) => "Prism Glass Dark",
            (SurfaceStyle::Frosted, false) => "Prism Glass Light",
            (_, true) => "Prism Dark",
            (_, false) => "Prism Light",
        };

        Self {
            name: name.to_owned(),
            mode,
            surface_style: style,
            backdrop_scene: BackdropScene::Aurora,
            accent_palette: accent,
            palette,
            neutrals,
            spacing,
            radius,
            surface_subtle: subtle,
            surface_card: card,
            surface_floating: floating,
            surface_sidebar: sidebar,
            surface_panel: panel,
            real_blur_enabled: true,
            glass_opacity_scale: 1.0,
            specular_scale: 1.0,
            radius_scale: 1.0,
            prism_scale: 1.0,
            blur_radius_scale: 1.0,
            refraction_scale: 1.0,
            dispersion_scale: 1.0,
            vibrancy_scale: 1.0,
            grain_scale: 1.0,
            typeface: Typeface::Inter,
            density: Density::default(),
            motion: MotionTokens::default(),
            spectrum: SpectrumTokens::default(),
        }
    }

    /// **Spectrum Dark**: absolute black, white light, Geist, color only as a signal.
    pub fn spectrum_dark() -> Self {
        Self::spectrum(ThemeMode::Dark)
    }

    /// **Spectrum Light**: the Spectrum language on white paper.
    pub fn spectrum_light() -> Self {
        Self::spectrum(ThemeMode::Light)
    }

    /// Builds a Spectrum theme: the monochrome language designed for the `PrismCast` streaming
    /// studio.
    ///
    /// Everything is opaque and flat. Depth comes from four ink steps and two hairlines, the
    /// accent is the text color itself ([`AccentPalette::Graphite`]), and hues are left to
    /// signals (see [`SpectrumTokens`]). Any other [`AccentPalette`] still works when a product
    /// needs its brand color.
    pub fn spectrum(mode: ThemeMode) -> Self {
        let dark = mode == ThemeMode::Dark;
        let rgb = Color32::from_rgb;
        let signal = SpectrumTokens::PRISM;
        let mut theme = Self::prism(mode, SurfaceStyle::Layered);
        theme.name = String::from(if dark {
            "Spectrum Dark"
        } else {
            "Spectrum Light"
        });
        theme.surface_style = SurfaceStyle::Spectrum;
        theme.backdrop_scene = BackdropScene::None;
        theme.typeface = Typeface::Geist;
        theme.real_blur_enabled = false;

        // The third text step is one notch stronger than in PrismCast, so that captions keep
        // 4.5:1 contrast on every ink step.
        let (canvas, text, text_2, text_3) = if dark {
            (
                Color32::BLACK,
                rgb(0xF5, 0xF5, 0xF7),
                rgb(0xA1, 0xA1, 0xA6),
                rgb(0x7E, 0x7E, 0x84),
            )
        } else {
            (
                Color32::WHITE,
                rgb(0x0A, 0x0A, 0x0B),
                rgb(0x4A, 0x4A, 0x50),
                rgb(0x6A, 0x6A, 0x70),
            )
        };
        theme.palette = PrismPalette {
            canvas,
            canvas_secondary: canvas,
            orb_primary: canvas,
            orb_secondary: canvas,
            orb_accent: canvas,
            text_primary: text,
            text_secondary: text_2,
            text_muted: text_3,
            accent: text,
            accent_warm: text,
            // Signals double as text on light paper, where the pure spectrum is too pale.
            success: if dark {
                signal.green
            } else {
                rgb(0x1E, 0x80, 0x46)
            },
            warning: if dark {
                signal.yellow
            } else {
                rgb(0x8F, 0x66, 0x00)
            },
            danger: if dark {
                rgb(0xEE, 0x5A, 0x50)
            } else {
                rgb(0xC9, 0x2F, 0x27)
            },
        };
        theme.neutrals = if dark {
            PrismNeutrals::SPECTRUM_DARK
        } else {
            PrismNeutrals::SPECTRUM_LIGHT
        };
        theme.radius = RadiusTokens {
            sm: 6.0,
            md: 8.0,
            lg: 12.0,
            xl: 16.0,
            pill: 999.0,
        };
        theme.set_accent_palette(AccentPalette::Graphite);

        let n = theme.neutrals;
        let group = solid(n.surface, n.border, theme.radius.lg, Shadow::NONE);
        theme.surface_subtle = group;
        theme.surface_card = group;
        theme.surface_panel = solid(canvas, n.border, theme.radius.lg, Shadow::NONE);
        theme.surface_sidebar = solid(canvas, n.border, 0.0, Shadow::NONE);
        // Floating layers are opaque on purpose: text over live video must never compete with it.
        theme.surface_floating = solid(
            if dark {
                rgb(14, 14, 16)
            } else {
                rgb(250, 250, 251)
            },
            n.border_strong,
            theme.radius.xl,
            shadow(
                30,
                80,
                Color32::from_black_alpha(if dark { 179 } else { 46 }),
            ),
        );
        theme
    }

    /// Returns a copy of this theme switched to another material ([`SurfaceStyle::Layered`],
    /// [`SurfaceStyle::Frosted`] or [`SurfaceStyle::Spectrum`]), keeping polarity, density,
    /// motion, blur setting and scale multipliers. Classic themes are returned unchanged.
    ///
    /// Between Layered and Frosted the accent, backdrop scene, typeface, spacing and radius are
    /// kept too. Spectrum brings its own (ink accent, Geist, flat canvas), because they are what
    /// makes it a different language.
    #[must_use]
    pub fn with_material(self, style: SurfaceStyle) -> Self {
        if !self.surface_style.is_prism() || !style.is_prism() {
            return self;
        }
        let mut next = Self::prism(self.mode, style);
        let same_language =
            (self.surface_style == SurfaceStyle::Spectrum) == (style == SurfaceStyle::Spectrum);
        if same_language {
            next.backdrop_scene = self.backdrop_scene;
            next.spacing = self.spacing;
            next.radius = self.radius;
            next.typeface = self.typeface;
            next.set_accent_palette(self.accent_palette);
        }
        next.density = self.density;
        next.motion = self.motion;
        next.spectrum = self.spectrum;
        next.real_blur_enabled = self.real_blur_enabled;
        next.glass_opacity_scale = self.glass_opacity_scale;
        next.specular_scale = self.specular_scale;
        next.radius_scale = self.radius_scale;
        next.prism_scale = self.prism_scale;
        next.blur_radius_scale = self.blur_radius_scale;
        next.refraction_scale = self.refraction_scale;
        next.dispersion_scale = self.dispersion_scale;
        next.vibrancy_scale = self.vibrancy_scale;
        next.grain_scale = self.grain_scale;
        next
    }

    /// Color for text and icons drawn on top of a solid accent fill.
    pub fn on_accent(&self) -> Color32 {
        readable_ink(self.palette.accent)
    }

    /// Color of the keyboard focus ring: the accent, lifted in dark themes so it stays visible
    /// next to accent-colored fills.
    pub fn focus_color(&self) -> Color32 {
        match self.mode {
            ThemeMode::Dark => blend_colors(self.palette.accent, Color32::WHITE, 0.35),
            ThemeMode::Light => self.palette.accent,
        }
    }

    /// Configures `egui` visuals, spacing and the type scale for the Prism presets.
    pub(crate) fn apply_prism_style(&self, ctx: &Context) {
        let n = &self.neutrals;
        let p = &self.palette;
        let dark = self.mode == ThemeMode::Dark;
        let mut visuals = if dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };

        let radius = CornerRadius::same(self.radius.md as u8);
        let window_fill = if self.surface_style == SurfaceStyle::Spectrum {
            self.surface_floating.tint
        } else if dark {
            Color32::from_rgb(28, 28, 34)
        } else {
            Color32::WHITE
        };

        visuals.override_text_color = Some(p.text_primary);
        // The canvas, not the group fill, sits behind content in the monochrome language.
        visuals.panel_fill = if self.surface_style == SurfaceStyle::Spectrum {
            p.canvas
        } else {
            n.surface
        };
        visuals.window_fill = window_fill;
        visuals.window_stroke = Stroke::new(1.0, n.border_strong);
        visuals.window_shadow = self.surface_floating.shadow;
        visuals.window_corner_radius = CornerRadius::same(self.radius.lg as u8);
        visuals.menu_corner_radius = CornerRadius::same(self.radius.md as u8);
        visuals.popup_shadow = self.surface_floating.shadow;
        visuals.faint_bg_color = n.raised;
        visuals.extreme_bg_color = n.raised;
        visuals.code_bg_color = n.raised;
        visuals.hyperlink_color = p.accent;
        visuals.warn_fg_color = p.warning;
        visuals.error_fg_color = p.danger;
        let [ar, ag, ab, _] = p.accent.to_srgba_unmultiplied();
        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(ar, ag, ab, 72);
        visuals.selection.stroke = Stroke::new(1.0, p.accent);

        let hover_fill = blend_colors(n.raised, p.text_primary, 0.05);
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = n.surface;
        widgets.noninteractive.weak_bg_fill = n.surface;
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, n.border);
        widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
        widgets.noninteractive.corner_radius = radius;

        widgets.inactive.bg_fill = n.raised;
        widgets.inactive.weak_bg_fill = n.raised;
        widgets.inactive.bg_stroke = Stroke::new(1.0, n.border_strong);
        widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
        widgets.inactive.corner_radius = radius;
        widgets.inactive.expansion = 0.0;

        widgets.hovered.bg_fill = hover_fill;
        widgets.hovered.weak_bg_fill = hover_fill;
        widgets.hovered.bg_stroke = Stroke::new(1.0, n.border_strong);
        widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
        widgets.hovered.corner_radius = radius;
        widgets.hovered.expansion = 0.0;

        widgets.active.bg_fill = n.sunken;
        widgets.active.weak_bg_fill = n.sunken;
        widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
        widgets.active.fg_stroke = Stroke::new(1.0, p.text_primary);
        widgets.active.corner_radius = radius;
        widgets.active.expansion = 0.0;

        widgets.open = widgets.hovered;

        ctx.set_visuals(visuals);

        let spacing = self.spacing;
        apply_prism_text_styles(ctx);
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = vec2(spacing.sm, spacing.sm);
            style.spacing.button_padding = vec2(spacing.md, 6.0);
            style.spacing.interact_size.y = self.density.height(28.0);
            style.spacing.window_margin = egui::Margin::same(spacing.md as i8);
            style.spacing.menu_margin = egui::Margin::same(4);
            style.interaction.selectable_labels = true;
        });
    }
}

pub(crate) fn apply_prism_text_styles(ctx: &Context) {
    let body = prism_font(ctx, 13.0, FontWeight::Regular);
    let button = prism_font(ctx, 13.0, FontWeight::Medium);
    let heading = prism_font(ctx, 20.0, FontWeight::Semibold);
    let small = prism_font(ctx, 12.0, FontWeight::Regular);
    let mono = prism_mono_font(ctx, 12.0, FontWeight::Regular);
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(TextStyle::Body, body.clone());
        style.text_styles.insert(TextStyle::Button, button.clone());
        style
            .text_styles
            .insert(TextStyle::Heading, heading.clone());
        style.text_styles.insert(TextStyle::Small, small.clone());
        style.text_styles.insert(TextStyle::Monospace, mono.clone());
    });
}

#[cfg(any(feature = "inter", feature = "geist"))]
pub(crate) fn refresh_prism_text_styles_if_active(ctx: &Context) {
    if PrismTheme::from_ctx_opt(ctx).is_some_and(|theme| theme.surface_style.is_prism()) {
        apply_prism_text_styles(ctx);
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // exact values produced by clamps and constants
mod tests {
    use super::*;
    use crate::tokens::GlassElevation;

    #[test]
    fn prism_presets_have_expected_materials() {
        let layered = PrismTheme::prism_dark();
        assert_eq!(layered.surface_style, SurfaceStyle::Layered);
        assert_eq!(layered.backdrop_scene, BackdropScene::Aurora);
        // Content is solid in the Layered material, floating layers are glass.
        assert_eq!(layered.surface(GlassElevation::Elevated).blur_radius, 0.0);
        assert_eq!(layered.panel_surface().tint.a(), 255);
        assert!(layered.sidebar_surface().blur_radius > 0.0);
        assert!(layered.surface(GlassElevation::Floating).blur_radius > 0.0);

        // Everything that contains content is glass in the Frosted material.
        let frosted = PrismTheme::prism_glass_light();
        assert_eq!(frosted.surface_style, SurfaceStyle::Frosted);
        assert!(frosted.surface(GlassElevation::Elevated).blur_radius > 0.0);
        assert!(frosted.panel_surface().blur_radius > 0.0);
        assert!(frosted.panel_surface().tint.a() < 255);
    }

    #[test]
    fn prism_accents_keep_white_text_legible() {
        fn lin(c: u8) -> f32 {
            let c = f32::from(c) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        for palette in AccentPalette::ALL {
            for dark in [false, true] {
                let theme = PrismTheme::prism(
                    if dark {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    SurfaceStyle::Layered,
                )
                .with_accent_palette(palette);
                let [r, g, b, _] = theme.palette.accent.to_srgba_unmultiplied();
                let l = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
                let [tr, tg, tb, _] = theme.on_accent().to_srgba_unmultiplied();
                let lt = 0.2126 * lin(tr) + 0.7152 * lin(tg) + 0.0722 * lin(tb);
                let contrast = (l.max(lt) + 0.05) / (l.min(lt) + 0.05);
                assert!(
                    contrast >= 4.5,
                    "{palette:?} dark={dark}: contrast {contrast:.2}"
                );
            }
        }
    }

    #[test]
    fn with_material_switches_between_layered_and_frosted() {
        let mut base = PrismTheme::prism_dark().with_accent_palette(AccentPalette::Emerald);
        base.blur_radius_scale = 1.6;
        base.radius_scale = 0.85;
        base.glass_opacity_scale = 1.25;
        base.vibrancy_scale = 1.4;
        base.grain_scale = 0.5;
        let theme = base.with_material(SurfaceStyle::Frosted);
        assert_eq!(theme.surface_style, SurfaceStyle::Frosted);
        assert_eq!(theme.mode, ThemeMode::Dark);
        assert_eq!(theme.accent_palette, AccentPalette::Emerald);
        assert_eq!(theme.palette.accent, AccentPalette::Emerald.prism(true));
        assert_eq!(theme.blur_radius_scale, 1.6);
        assert_eq!(theme.radius_scale, 0.85);
        assert_eq!(theme.glass_opacity_scale, 1.25);
        assert_eq!(theme.vibrancy_scale, 1.4);
        assert_eq!(theme.grain_scale, 0.5);

        let classic = PrismTheme::onyx().with_material(SurfaceStyle::Frosted);
        assert_eq!(classic.surface_style, SurfaceStyle::Glass);
    }

    #[test]
    fn applying_theme_syncs_egui_context_theme_polarity() {
        let ctx = Context::default();
        PrismTheme::prism_light().apply(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Light);
        assert!(!ctx.style_of(egui::Theme::Light).visuals.dark_mode);

        PrismTheme::onyx().apply(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        assert!(ctx.style_of(egui::Theme::Dark).visuals.dark_mode);
    }

    #[test]
    fn applying_prism_then_classic_restores_text_styles() {
        let ctx = Context::default();
        let default_body = ctx.style_of(egui::Theme::Dark).text_styles[&TextStyle::Body].clone();
        PrismTheme::prism_dark().apply(&ctx);
        assert_eq!(
            ctx.style_of(egui::Theme::Dark).text_styles[&TextStyle::Body].size,
            13.0
        );
        PrismTheme::onyx().apply(&ctx);
        assert_eq!(
            ctx.style_of(egui::Theme::Dark).text_styles[&TextStyle::Body],
            default_body
        );
    }
}
