//! # egui-prismglass
//!
//! A design system and widget kit for [`egui`]: design tokens, themes, typography, motion, and
//! 30+ accessible components, with opt-in **real GPU backdrop blur**.
//!
//! The [design guide](https://github.com/kayoinreality/egui-prismglass/blob/main/docs/DESIGN.md)
//! explains the principles, the tokens, and when to use which component.
//!
//! ## Presets
//!
//! - **Prism** (default): [`PrismTheme::prism_dark`], [`PrismTheme::prism_light`] use the
//!   [`SurfaceStyle::Layered`] material (solid content, glass only on floating layers);
//!   [`PrismTheme::prism_glass_dark`], [`PrismTheme::prism_glass_light`] use
//!   [`SurfaceStyle::Frosted`] (every container is glass).
//! - **Spectrum**: [`PrismTheme::spectrum_dark`], [`PrismTheme::spectrum_light`] use the
//!   [`SurfaceStyle::Spectrum`] material (opaque ink on black or white; color only as a signal,
//!   see [`spectrum`]). Turn on the `geist` feature for its typeface.
//! - **Classic** (v0.2, unchanged): 3D Liquid Glass ([`PrismTheme::frost`], [`PrismTheme::onyx`],
//!   [`PrismTheme::glacial`]) and Neumorphic ([`PrismTheme::minimal_light`],
//!   [`PrismTheme::minimal_dark`]).
//!
//! ## Rendering Modes
//!
//! - **Fallback (no blur feature)**: works on every `egui` backend with translucent films,
//!   micro-grain, shadows and hairlines.
//! - **`feature = "blur-wgpu"`**: pure-WGSL Dual-Kawase blur pyramid and glass composite shader
//!   for `eframe` (`wgpu`), custom `egui-wgpu` loops and headless `egui_kittest`.
//! - **`feature = "blur-glow"`**: live-framebuffer OpenGL grab-pass blur for `eframe` (`glow`).
//!
//! All with `#![forbid(unsafe_code)]`.
//!
//! ## Quick Start
//!
//! ```no_run
//! use egui_prismglass::{
//!     GlassButton, GlassCard, GlassElevation, PrismContextExt, PrismTheme,
//!     paint_prism_backdrop_ui,
//! };
//!
//! fn draw_ui(ui: &mut egui::Ui) {
//!     // Once during setup: the bundled Inter typeface (feature `inter`, on by default).
//!     egui_prismglass::install_fonts(ui.ctx());
//!
//!     // Apply once during setup (or whenever switching themes):
//!     let theme = PrismTheme::prism_dark();
//!     ui.ctx().set_prism_theme(theme.clone());
//!
//!     // Paint the Aurora backdrop (GPU-accelerated when `blur-wgpu` is installed):
//!     let rect = ui.max_rect();
//!     paint_prism_backdrop_ui(ui, rect, &theme, 0.0, 1.0);
//!
//!     GlassCard::new()
//!         .elevation(GlassElevation::Elevated)
//!         .show(ui, |ui| {
//!             ui.heading("Render queue");
//!             if ui.add(GlassButton::primary("New render")).clicked() {
//!                 // Handle click
//!             }
//!         });
//! }
//! ```
//!
//! ## Components
//!
//! - **Containers**: [`GlassCard`], [`GlassPanel`], [`GlassSidebar`], [`GlassGroup`]
//! - **Actions**: [`GlassButton`], [`GlassMenu`], [`CommandPalette`]
//! - **Choice**: [`GlassTabs`], [`GlassSegmented`], [`GlassSelect`], [`GlassChoiceCard`],
//!   [`GlassToggle`], [`GlassCheckbox`]
//! - **Input**: [`GlassTextField`], [`GlassNumberField`], [`GlassSlider`]
//! - **Data**: [`GlassTable`], [`GlassListRow`], [`GlassBadge`], [`GlassChip`],
//!   [`GlassProgress`], [`GlassEmptyState`]
//! - **Feedback**: [`GlassBanner`], [`GlassToasts`], [`GlassModal`], [`GlassPopover`],
//!   [`GlassTooltip`]
//! - **Live and audio**: [`LivePill`], [`LiveBeam`], [`SpectrumButton`], [`GlassMeter`],
//!   [`GlassFader`]
//!
//! All of them follow the theme's [`Density`] and [`MotionTokens`] (including reduced motion).
//!
//! ## Settings, data and commands
//!
//! ```no_run
//! use egui_prismglass::{
//!     CommandPalette, GlassGroup, GlassSelect, GlassTable, GlassTabs, GlassToggle, Icon,
//!     PaletteCommand, TableColumn,
//! };
//!
//! struct App { tab: usize, encoder: usize, replay: bool, row: Option<usize>, palette: CommandPalette }
//!
//! fn ui(app: &mut App, ui: &mut egui::Ui, files: &[(String, u64)]) {
//!     ui.add(GlassTabs::new(&mut app.tab, &["Output", "Files"]));
//!
//!     GlassGroup::new().title("Video").show(ui, |rows| {
//!         rows.row("Encoder", |ui| {
//!             ui.add(GlassSelect::new("encoder", &mut app.encoder, &["NVENC", "x264"]).width(140.0))
//!         });
//!         rows.row_with("Replay buffer", "Keeps the last 30 s.", |ui| {
//!             ui.add(GlassToggle::new(&mut app.replay))
//!         });
//!     });
//!
//!     let table = GlassTable::new("files")
//!         .column(TableColumn::new("Name").flex(2.0))
//!         .column(TableColumn::new("MB").width(80.0).right())
//!         .selected(app.row)
//!         .show(ui, files.len(), |row| {
//!             let (name, bytes) = &files[row.index()];
//!             row.text(name);
//!             row.number((bytes / 1_000_000).to_string());
//!         });
//!     app.row = table.clicked.or(app.row);
//!
//!     if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
//!         app.palette.toggle();
//!     }
//!     let commands = [
//!         PaletteCommand::new("Toggle replay buffer").group("Video").icon(Icon::Clock),
//!         PaletteCommand::new("Show files").group("Navigate").shortcut(["Ctrl", "2"]),
//!     ];
//!     match app.palette.show(ui.ctx(), &commands) {
//!         Some(0) => app.replay = !app.replay,
//!         Some(1) => app.tab = 1,
//!         _ => {}
//!     }
//! }
//! ```
//!
//! ## Inputs, overlays and icons
//!
//! [`GlassTextField`], [`GlassMenu`] / [`GlassPopover`] (on [`egui::Popup`]), [`GlassModal`]
//! (on [`egui::Modal`]), [`GlassToasts`], the shared [`Icon`] set and kit components such as
//! [`GlassListRow`], [`GlassChip`], [`GlassKbd`], [`GlassEmptyState`] and [`SectionHeader`].
//!
//! ```no_run
//! use egui_prismglass::{
//!     GlassButton, GlassMenu, GlassModal, GlassTextField, GlassToasts, Icon, MenuItem, Toast,
//! };
//!
//! struct App { query: String, confirm: bool, toasts: GlassToasts }
//!
//! fn ui(app: &mut App, ui: &mut egui::Ui) {
//!     ui.add(GlassTextField::new(&mut app.query).placeholder("Search").icon(Icon::Search));
//!
//!     let more = ui.add(GlassButton::icon_only(Icon::More));
//!     let _ = GlassMenu::new(&more).show(|ui| {
//!         ui.add(MenuItem::new("Duplicate").icon(Icon::Copy).shortcut("Ctrl+D"));
//!         GlassMenu::separator(ui);
//!         if ui.add(MenuItem::new("Delete").icon(Icon::Trash).danger(true)).clicked() {
//!             app.confirm = true;
//!         }
//!     });
//!
//!     let mut deleted = false;
//!     let _ = GlassModal::new("delete")
//!         .title("Delete scene?")
//!         .icon(Icon::Trash)
//!         .show(ui.ctx(), &mut app.confirm, |ui| {
//!             GlassModal::footer(ui, |ui| {
//!                 if ui.add(GlassButton::danger("Delete")).clicked() {
//!                     deleted = true;
//!                     ui.close();
//!                 }
//!                 if ui.add(GlassButton::secondary("Cancel")).clicked() {
//!                     ui.close();
//!                 }
//!             });
//!         });
//!     if deleted {
//!         app.toasts.add(Toast::success("Scene deleted"));
//!     }
//!     app.toasts.show(ui.ctx()); // once per frame, after the rest of the UI
//! }
//! ```

use std::sync::Arc;

pub mod anim;
pub mod blur;
#[cfg(feature = "blur-glow")]
pub mod blur_glow;
#[cfg(feature = "blur-wgpu")]
pub mod blur_wgpu;
pub mod focus;
pub mod icons;
pub mod painter;
mod prism;
pub mod spectrum;
pub mod theme;
pub mod tokens;
pub mod typography;
pub mod widgets;

pub use anim::{
    Easing, PrismAnimExt, SpringConfig, SpringState, animate_hover, animate_loop, animate_presence,
    animate_pulse, animate_shimmer, animate_spring, animate_tween, reduced_motion,
};
pub use blur::{
    BackdropBlurProvider, BackdropRequest, BlurCapability, FallbackBlurProvider, blur_provider,
    clear_blur_provider, effective_blur_capability, set_blur_provider,
};
pub use focus::{focus_visible, paint_focus_ring, paint_focus_ring_inside};
pub use icons::{GlassIcon, Icon, paint_icon};
pub use painter::{
    glass_bevel_and_shadow_shapes, glass_surface_shapes, glass_surface_shapes_with_ctx,
    paint_dock_edge, paint_glass_surface, paint_glass_surface_ui, paint_gradient_rect,
    paint_prism_backdrop, paint_prism_backdrop_ui, paint_radial_glow_orb,
};
pub use spectrum::{SpectrumTokens, paint_spectrum_rect, paint_spectrum_stroke};
pub use theme::{PrismPreset, PrismTheme, SurfaceStyle, ThemeMode};
pub use tokens::{
    AccentPalette, BackdropScene, Density, DockSide, EdgeStyle, GlassElevation, GlassSurfaceTokens,
    MotionTokens, PrismNeutrals, PrismPalette, RadiusTokens, SpacingTokens, contrast_ratio,
    readable_ink,
};
pub use typography::{
    FontWeight, Typeface, fonts_installed, install_fonts, prism_font, prism_mono_font,
    prism_numeric_font,
};
pub use widgets::{
    BadgeVariant, ButtonIcon, CommandPalette, GlassBadge, GlassBanner, GlassBannerResponse,
    GlassButton, GlassButtonVariant, GlassCard, GlassCheckbox, GlassChip, GlassChoiceCard,
    GlassEmptyState, GlassFader, GlassGroup, GlassKbd, GlassListRow, GlassMenu, GlassMeter,
    GlassModal, GlassModalResponse, GlassNumberField, GlassPanel, GlassPopover, GlassProgress,
    GlassSegmented, GlassSelect, GlassSidebar, GlassSlider, GlassTable, GlassTabs, GlassTextField,
    GlassToasts, GlassToggle, GlassTooltip, GroupRows, LiveBeam, LivePill, LiveState,
    METER_FLOOR_DB, MenuItem, MeterBallistics, PaletteCommand, SectionHeader, SidebarIcon,
    SidebarItem, SpectrumButton, TableColumn, TableResponse, TableRow, TableSort, Toast,
    ToastAnchor, ToastId, ToastVariant, db_to_fraction, eyebrow_text, fuzzy_match,
};

/// Compiles the examples of the design guide.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/DESIGN.md")]
struct DesignGuide;

/// Ergonomic extension methods on [`egui::Context`] for managing [`PrismTheme`] and GPU blur backends.
pub trait PrismContextExt {
    /// Applies `theme` to this `egui` context and stores it for all `PrismGlass` widgets.
    fn set_prism_theme(&self, theme: PrismTheme);

    /// Returns the currently active [`PrismTheme`] (or [`PrismTheme::prism_dark()`] if unset).
    fn prism_theme(&self) -> PrismTheme;

    /// Installs a custom or built-in [`BackdropBlurProvider`] into this `egui` context.
    fn set_prism_blur_provider(&self, provider: Arc<dyn BackdropBlurProvider>);

    /// Removes any installed [`BackdropBlurProvider`], reverting to pure-`egui` fallback glass.
    fn clear_prism_blur_provider(&self);

    /// Reports the effective [`BlurCapability`] for the current theme and context.
    fn prism_blur_capability(&self) -> BlurCapability;

    /// Installs the bundled Inter typeface used by the Prism presets (see [`install_fonts`]).
    fn install_prism_fonts(&self);
}

impl PrismContextExt for egui::Context {
    fn set_prism_theme(&self, theme: PrismTheme) {
        theme.apply(self);
    }

    fn prism_theme(&self) -> PrismTheme {
        PrismTheme::from_ctx(self)
    }

    fn set_prism_blur_provider(&self, provider: Arc<dyn BackdropBlurProvider>) {
        set_blur_provider(self, provider);
    }

    fn clear_prism_blur_provider(&self) {
        clear_blur_provider(self);
    }

    fn prism_blur_capability(&self) -> BlurCapability {
        let theme = self.prism_theme();
        effective_blur_capability(self, &theme)
    }

    fn install_prism_fonts(&self) {
        install_fonts(self);
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // exact values produced by clamps and constants
mod tests {
    use super::*;

    #[test]
    fn presets_produce_distinct_themes() {
        let onyx = PrismTheme::onyx();
        let frost = PrismTheme::frost();
        let glacial = PrismTheme::glacial();
        let minimal_light = PrismTheme::minimal_light();
        let minimal_dark = PrismTheme::minimal_dark();

        assert_eq!(onyx.mode, ThemeMode::Dark);
        assert_eq!(frost.mode, ThemeMode::Light);
        assert_eq!(glacial.mode, ThemeMode::Dark);
        assert_eq!(onyx.surface_style, SurfaceStyle::Glass);
        assert_eq!(minimal_light.surface_style, SurfaceStyle::Minimal);
        assert_eq!(minimal_dark.surface_style, SurfaceStyle::Minimal);
        assert_eq!(
            minimal_light.surface(GlassElevation::Elevated).blur_radius,
            0.0
        );
        assert_eq!(minimal_dark.surface(GlassElevation::Elevated).tint.a(), 255);
        assert_ne!(onyx.palette.canvas, frost.palette.canvas);
        assert_ne!(onyx.palette.accent, glacial.palette.accent);
    }

    #[test]
    fn surface_token_builders_clamp_values() {
        let base = PrismTheme::onyx().surface(GlassElevation::Elevated);
        let modified = base
            .with_corner_radius(-10.0)
            .with_blur_radius(-4.0)
            .with_prism_intensity(5.0)
            .with_vibrancy(4.5)
            .with_refraction(3.0)
            .with_dispersion(-1.0)
            .with_grain(1.0)
            .with_opacity_scale(0.5);

        assert_eq!(modified.corner_radius, 0.0);
        assert_eq!(modified.blur_radius, 0.0);
        assert_eq!(modified.prism_intensity, 1.0);
        assert_eq!(modified.vibrancy, 2.0);
        assert_eq!(modified.refraction_strength, 1.0);
        assert_eq!(modified.chromatic_dispersion, 0.0);
        assert_eq!(modified.grain_intensity, 0.10);
        assert!(modified.tint.a() < base.tint.a());
    }

    #[test]
    fn resolved_for_real_blur_reduces_film_opacity() {
        let onyx_card = PrismTheme::onyx().surface(GlassElevation::Elevated);
        let real_blur = onyx_card.resolved_for_real_blur();
        assert!(real_blur.tint.a() < onyx_card.tint.a());
        assert!(real_blur.gradient_top.a() < onyx_card.gradient_top.a());
    }

    #[test]
    fn backdrop_scenes_have_distinct_shader_ids() {
        assert_eq!(BackdropScene::SculptedWaves.shader_id(), 0);
        assert_eq!(BackdropScene::LiquidPrism.shader_id(), 1);
        assert_eq!(BackdropScene::ArchitecturalGrid.shader_id(), 2);
        assert_eq!(BackdropScene::StudioNeutral.shader_id(), 3);
        assert_eq!(BackdropScene::None.shader_id(), 4);
    }

    #[test]
    fn glass_surface_shapes_handles_empty_and_valid_rects() {
        let tokens = PrismTheme::onyx().surface(GlassElevation::Floating);
        assert_eq!(glass_surface_shapes(egui::Rect::NOTHING, &tokens).len(), 0);

        let valid = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(240.0, 140.0));
        let shapes = glass_surface_shapes(valid, &tokens);
        assert!(shapes.len() >= 4);
    }

    #[test]
    fn context_stores_theme_and_blur_provider() {
        struct DummyRealBlur;
        impl BackdropBlurProvider for DummyRealBlur {
            fn capability(&self) -> BlurCapability {
                BlurCapability::RealBackdrop { backend: "test" }
            }
        }

        let ctx = egui::Context::default();
        ctx.set_prism_theme(PrismTheme::frost());
        let active = ctx.prism_theme();
        assert_eq!(active.mode, ThemeMode::Light);
        assert_eq!(active.name, "Frost Light");
        assert_eq!(ctx.prism_blur_capability(), BlurCapability::FallbackOnly);

        ctx.set_prism_blur_provider(Arc::new(DummyRealBlur));
        assert_eq!(
            ctx.prism_blur_capability(),
            BlurCapability::RealBackdrop { backend: "test" }
        );

        let mut disabled = ctx.prism_theme();
        disabled.real_blur_enabled = false;
        ctx.set_prism_theme(disabled);
        assert_eq!(ctx.prism_blur_capability(), BlurCapability::FallbackOnly);

        ctx.clear_prism_blur_provider();
        ctx.set_prism_theme(PrismTheme::onyx());
        assert_eq!(ctx.prism_blur_capability(), BlurCapability::FallbackOnly);
    }

    #[test]
    fn fallback_blur_provider_reports_fallback_capability() {
        let provider = FallbackBlurProvider;
        assert_eq!(provider.capability(), BlurCapability::FallbackOnly);
    }

    #[test]
    fn accent_palettes_update_glass_and_minimal_themes() {
        for palette in AccentPalette::ALL {
            let light = PrismTheme::minimal_light().with_accent_palette(palette);
            let dark = PrismTheme::minimal_dark().with_accent_palette(palette);
            let glass = PrismTheme::glacial().with_accent_palette(palette);
            assert_eq!(light.accent_palette, palette);
            assert_eq!(dark.accent_palette, palette);
            assert_eq!(glass.accent_palette, palette);
            assert_eq!(light.palette.accent, palette.primary(false));
            assert_eq!(dark.palette.accent, palette.primary(true));
        }
    }
}
