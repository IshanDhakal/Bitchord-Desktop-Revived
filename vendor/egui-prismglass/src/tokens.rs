//! Optical design tokens for `egui-prismglass`.
//!
//! Tokens decouple visual material properties (translucency tint, gradients, directional 3D
//! bevels, dual shadows, corner radii, blur radius, vibrancy, optical edge refraction,
//! prismatic chromatic dispersion, and frosted micro-grain) from specific rendering backends.
//!
//! Every token works out-of-the-box with the pure-`egui` fallback renderer and unlocks full
//! optical fidelity automatically when `feature = "blur-wgpu"` or `feature = "blur-glow"` is active.

use egui::{Color32, Shadow};

/// Elevation tier for glass surfaces.
///
/// Higher tiers increase blur depth, directional bevel intensity, and 3D shadow elevation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GlassElevation {
    /// Minimal translucency, flat against the canvas with no drop shadow.
    Flat,
    /// Subtle frosted container, ideal for nested sections and list rows.
    Subtle,
    /// Standard glass card elevation with grounded contact shadow and 3D bevel.
    #[default]
    Elevated,
    /// High-prominence floating surface (modals, command palettes, popovers).
    Floating,
}

/// Built-in procedural studio backdrop scenes behind glass surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BackdropScene {
    /// Sleek 3D sculpted volumetric titanium/frost studio light waves (default).
    #[default]
    SculptedWaves,
    /// Apple-inspired luminous studio ribbons with rich chromatic depth behind glass.
    LiquidPrism,
    /// High-contrast architectural rings and precision light beams (ideal for inspecting real blur & refraction).
    ArchitecturalGrid,
    /// Clean, distraction-free architectural studio gradient with no diagonal bars, waves, or grid.
    /// Ideal for pro workstations, streaming studios, DAWs, and video editors.
    StudioNeutral,
    /// Soft multi-color aurora wallpaper (violet, blue, teal and pink light pools). The default
    /// scene of the Prism presets: gives glass sidebars and popovers colorful light to frost
    /// without competing with content.
    Aurora,
    /// Disables the procedural backdrop completely. `paint_prism_backdrop_ui` becomes a no-op and
    /// `blur-wgpu` automatically switches glass surfaces to real GPU alpha-blended translucent
    /// overlays over live `egui` content unless an external GPU/RGBA8 backdrop is installed.
    None,
}

impl BackdropScene {
    /// Human-readable label for UI pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::SculptedWaves => "3D Waves",
            Self::LiquidPrism => "Liquid Prism",
            Self::ArchitecturalGrid => "Studio Grid",
            Self::StudioNeutral => "Studio Neutral",
            Self::Aurora => "Aurora",
            Self::None => "None",
        }
    }

    /// Numeric identifier passed to GPU WGSL backdrop shaders.
    pub fn shader_id(self) -> u32 {
        match self {
            Self::SculptedWaves => 0,
            Self::LiquidPrism => 1,
            Self::ArchitecturalGrid => 2,
            Self::StudioNeutral => 3,
            Self::None => 4,
            Self::Aurora => 5,
        }
    }
}

/// Curated vibrant studio accent palettes supported across every Glass and Minimal theme.
///
/// Apply via [`crate::PrismTheme::with_accent_palette`] or [`crate::PrismTheme::set_accent_palette`]
/// so buttons, sliders, toggles, badges, and glass prism highlights harmonize around your brand color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AccentPalette {
    /// Electric Cobalt (`#2563FF` / `#3B82F6`) — crisp flagship blue.
    #[default]
    Cobalt,
    /// Royal Violet (`#7C3AED` / `#8B5CF6`) — vivid studio indigo-violet.
    Violet,
    /// Emerald Pulse (`#059669` / `#10B981`) — fresh luminous emerald green.
    Emerald,
    /// Crimson Ruby (`#E11D48` / `#F43F5E`) — bold ruby-coral red.
    Ruby,
    /// Solar Amber (`#EA580C` / `#F97316`) — energetic warm tangerine-amber.
    Amber,
    /// Electric Cyan (`#0284C7` / `#06B6D4`) — bright glacial cyan.
    Cyan,
    /// Magenta Rose (`#C026D3` / `#EC4899`) — vibrant magenta-fuchsia.
    Magenta,
    /// Monochrome Ink (`#18181B` light / `#F4F4F5` dark) — pure high-contrast monochrome.
    Graphite,
}

impl AccentPalette {
    /// All 8 built-in vibrant accent palettes in display order.
    pub const ALL: [Self; 8] = [
        Self::Cobalt,
        Self::Violet,
        Self::Emerald,
        Self::Ruby,
        Self::Amber,
        Self::Cyan,
        Self::Magenta,
        Self::Graphite,
    ];

    /// Human-readable display label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Cobalt => "Cobalt",
            Self::Violet => "Violet",
            Self::Emerald => "Emerald",
            Self::Ruby => "Ruby",
            Self::Amber => "Amber",
            Self::Cyan => "Cyan",
            Self::Magenta => "Magenta",
            Self::Graphite => "Ink",
        }
    }

    /// Representative vibrant swatch color for color pickers.
    pub fn swatch(self) -> Color32 {
        match self {
            Self::Cobalt => Color32::from_rgb(47, 118, 255),
            Self::Violet => Color32::from_rgb(132, 76, 255),
            Self::Emerald => Color32::from_rgb(16, 185, 129),
            Self::Ruby => Color32::from_rgb(244, 53, 94),
            Self::Amber => Color32::from_rgb(249, 115, 22),
            Self::Cyan => Color32::from_rgb(6, 182, 212),
            Self::Magenta => Color32::from_rgb(232, 62, 162),
            Self::Graphite => Color32::from_rgb(76, 82, 98),
        }
    }

    /// Primary vibrant accent color calibrated for light (`is_dark = false`) or dark (`is_dark = true`) themes.
    pub fn primary(self, is_dark: bool) -> Color32 {
        match (self, is_dark) {
            (Self::Cobalt, false) => Color32::from_rgb(37, 99, 255),
            (Self::Cobalt, true) => Color32::from_rgb(66, 138, 255),
            (Self::Violet, false) => Color32::from_rgb(124, 58, 237),
            (Self::Violet, true) => Color32::from_rgb(148, 98, 255),
            (Self::Emerald, false) => Color32::from_rgb(5, 150, 105),
            (Self::Emerald, true) => Color32::from_rgb(16, 198, 138),
            (Self::Ruby, false) => Color32::from_rgb(225, 29, 72),
            (Self::Ruby, true) => Color32::from_rgb(248, 68, 104),
            (Self::Amber, false) => Color32::from_rgb(234, 88, 12),
            (Self::Amber, true) => Color32::from_rgb(252, 128, 36),
            (Self::Cyan, false) => Color32::from_rgb(2, 132, 199),
            (Self::Cyan, true) => Color32::from_rgb(14, 196, 226),
            (Self::Magenta, false) => Color32::from_rgb(192, 38, 211),
            (Self::Magenta, true) => Color32::from_rgb(236, 78, 178),
            (Self::Graphite, false) => Color32::from_rgb(24, 26, 32),
            (Self::Graphite, true) => Color32::from_rgb(238, 241, 248),
        }
    }

    /// Accent calibrated for the Prism presets ([`crate::PrismTheme::prism_dark`] and friends).
    ///
    /// Every color keeps at least 4.5:1 contrast against white label text (Graphite in dark
    /// mode flips to a light fill with dark text instead), so solid accent buttons stay legible.
    pub fn prism(self, is_dark: bool) -> Color32 {
        match (self, is_dark) {
            (Self::Cobalt, _) => Color32::from_rgb(79, 91, 255),
            (Self::Violet, _) => Color32::from_rgb(124, 58, 237),
            (Self::Emerald, _) => Color32::from_rgb(13, 127, 98),
            (Self::Ruby, _) => Color32::from_rgb(214, 48, 74),
            (Self::Amber, _) => Color32::from_rgb(194, 65, 12),
            (Self::Cyan, _) => Color32::from_rgb(8, 120, 168),
            (Self::Magenta, _) => Color32::from_rgb(190, 42, 168),
            (Self::Graphite, false) => Color32::from_rgb(24, 24, 27),
            (Self::Graphite, true) => Color32::from_rgb(237, 237, 240),
        }
    }

    /// Secondary highlight / companion accent color for gradients, badges, and glass prism sheen.
    pub fn companion(self, is_dark: bool) -> Color32 {
        match (self, is_dark) {
            (Self::Cobalt, false) => Color32::from_rgb(96, 152, 255),
            (Self::Cobalt, true) => Color32::from_rgb(138, 184, 255),
            (Self::Violet, false) => Color32::from_rgb(167, 122, 255),
            (Self::Violet, true) => Color32::from_rgb(196, 162, 255),
            (Self::Emerald, false) => Color32::from_rgb(52, 211, 153),
            (Self::Emerald, true) => Color32::from_rgb(110, 231, 183),
            (Self::Ruby, false) => Color32::from_rgb(251, 113, 133),
            (Self::Ruby, true) => Color32::from_rgb(253, 156, 172),
            (Self::Amber, false) => Color32::from_rgb(251, 146, 60),
            (Self::Amber, true) => Color32::from_rgb(253, 186, 116),
            (Self::Cyan, false) => Color32::from_rgb(56, 189, 248),
            (Self::Cyan, true) => Color32::from_rgb(125, 224, 252),
            (Self::Magenta, false) => Color32::from_rgb(232, 121, 249),
            (Self::Magenta, true) => Color32::from_rgb(249, 168, 212),
            (Self::Graphite, false) => Color32::from_rgb(82, 88, 102),
            (Self::Graphite, true) => Color32::from_rgb(176, 182, 198),
        }
    }
}

/// How the perimeter of a glass surface is lit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EdgeStyle {
    /// A machined 3D rim: key light on the top left, bounce light on the bottom right, soft inner
    /// halo. The look of the classic Liquid Glass presets.
    #[default]
    Beveled,
    /// An even 1px border plus a single 1px highlight along the top edge. The look of the Prism
    /// and Spectrum presets; stays clean at square corners.
    Hairline,
}

/// The window edge a docked region is attached to (see [`crate::GlassSidebar::docked`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DockSide {
    /// Attached to the left edge; the divider is drawn on the right.
    Left,
    /// Attached to the right edge; the divider is drawn on the left.
    Right,
    /// Attached to the top edge; the divider is drawn at the bottom.
    Top,
    /// Attached to the bottom edge; the divider is drawn at the top.
    Bottom,
}

/// How tightly controls and rows are packed.
///
/// Every Prism control derives its height from this one setting, so a whole app can switch
/// between a dense pro tool and a touch-friendly layout without touching call sites.
/// Explicit sizes (`GlassButton::min_size`, `GlassListRow::height`, …) are never scaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Density {
    /// 28 pt controls: DAWs, editors, monitoring walls.
    Compact,
    /// 32 pt controls: the default for desktop apps.
    #[default]
    Comfortable,
    /// 40 pt controls, 46 pt rows: touch screens and kiosks.
    Spacious,
}

impl Density {
    /// All densities, from the tightest to the roomiest.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Comfortable, Self::Spacious];

    /// Human-readable label for UI pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Comfortable => "Comfortable",
            Self::Spacious => "Spacious",
        }
    }

    /// Scales a comfortable control height (for example `32.0`) to this density, rounded to an
    /// even number of points so centered text stays on the pixel grid.
    pub fn height(self, comfortable: f32) -> f32 {
        let factor = match self {
            Self::Compact => 0.875,
            Self::Comfortable => return comfortable,
            Self::Spacious => 1.25,
        };
        ((comfortable * factor) * 0.5).round() * 2.0
    }
}

/// Durations shared by every animated component, plus the reduced-motion switch.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MotionTokens {
    /// Hover, press and dismissal, in seconds (`0.10`).
    pub fast: f32,
    /// Opening menus, dialogs and palettes; moving a selection (`0.16`).
    pub base: f32,
    /// Larger reveals such as disclosure groups (`0.24`).
    pub slow: f32,
    /// Turns every animation off: transitions jump to their end state, and pulses, shimmers and
    /// the spectrum stand still. Wire it to your accessibility settings.
    pub reduced: bool,
}

impl Default for MotionTokens {
    fn default() -> Self {
        Self {
            fast: 0.10,
            base: 0.16,
            slow: 0.24,
            reduced: false,
        }
    }
}

/// Consistent spacing scale in logical points.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SpacingTokens {
    /// Extra-small spacing (`4.0` pt).
    pub xs: f32,
    /// Small spacing (`8.0` pt).
    pub sm: f32,
    /// Medium spacing (`14.0` pt).
    pub md: f32,
    /// Large spacing (`20.0` pt).
    pub lg: f32,
    /// Extra-large spacing (`28.0` pt).
    pub xl: f32,
}

impl Default for SpacingTokens {
    fn default() -> Self {
        Self {
            xs: 4.0,
            sm: 8.0,
            md: 14.0,
            lg: 20.0,
            xl: 28.0,
        }
    }
}

/// Consistent corner radius scale in logical points.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RadiusTokens {
    /// Small controls, inputs, tags (`8.0` pt).
    pub sm: f32,
    /// Buttons and compact tiles (`10.0` pt).
    pub md: f32,
    /// Standard glass cards and panels (`14.0` pt).
    pub lg: f32,
    /// Prominent hero containers and modals (`18.0` pt).
    pub xl: f32,
    /// Full pill rounding (`999.0` pt).
    pub pill: f32,
}

impl Default for RadiusTokens {
    fn default() -> Self {
        Self {
            sm: 8.0,
            md: 10.0,
            lg: 14.0,
            xl: 18.0,
            pill: 999.0,
        }
    }
}

/// Semantic color palette defining the ambient backdrop, typography, and accents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PrismPalette {
    /// Base canvas color (top-left of ambient backdrop).
    pub canvas: Color32,
    /// Secondary canvas color (bottom-right of ambient backdrop).
    pub canvas_secondary: Color32,
    /// Primary ambient volumetric tone.
    pub orb_primary: Color32,
    /// Secondary ambient volumetric tone.
    pub orb_secondary: Color32,
    /// Luminous highlight spine tone.
    pub orb_accent: Color32,
    /// High-emphasis primary text color.
    pub text_primary: Color32,
    /// Medium-emphasis secondary text color.
    pub text_secondary: Color32,
    /// Low-emphasis muted caption / metadata color.
    pub text_muted: Color32,
    /// Primary brand accent (`#3279F9`).
    pub accent: Color32,
    /// Secondary accent highlight (`#8AB4F8`).
    pub accent_warm: Color32,
    /// Semantic success color.
    pub success: Color32,
    /// Semantic warning color.
    pub warning: Color32,
    /// Semantic danger / error color.
    pub danger: Color32,
}

/// Neutral interface colors shared by controls (segmented controls, inputs, tracks, rows).
///
/// The Prism presets define these from a 12-step gray ramp; the classic presets derive them
/// from their palette so newer widgets ([`crate::GlassSegmented`], [`crate::GlassProgress`])
/// work with every theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PrismNeutrals {
    /// Main content background (solid panels in the Layered style).
    pub surface: Color32,
    /// Slightly raised fill: inputs, secondary buttons, stat strips, segmented tracks.
    pub raised: Color32,
    /// Recessed fill: slider rails, progress tracks, switches in the off state.
    pub sunken: Color32,
    /// The selected segment of a segmented control.
    pub control_on: Color32,
    /// Default hairline border.
    pub border: Color32,
    /// Stronger hairline for interactive controls and dividers inside floating layers.
    pub border_strong: Color32,
    /// Hover overlay for rows and ghost buttons.
    pub hover: Color32,
    /// Selected row / navigation item overlay.
    pub selected: Color32,
    /// De-emphasized status color (e.g. a queued item's dot).
    pub muted: Color32,
}

impl PrismNeutrals {
    /// Neutral ramp of the Prism dark presets.
    pub const DARK: Self = Self {
        surface: Color32::from_rgb(17, 17, 20),
        raised: Color32::from_rgb(23, 23, 27),
        sunken: Color32::from_rgb(34, 34, 40),
        control_on: Color32::from_rgb(42, 42, 49),
        border: Color32::from_rgba_premultiplied(18, 18, 18, 18),
        border_strong: Color32::from_rgba_premultiplied(31, 31, 31, 31),
        hover: Color32::from_rgba_premultiplied(10, 10, 10, 10),
        selected: Color32::from_rgba_premultiplied(20, 20, 20, 20),
        muted: Color32::from_rgb(92, 92, 102),
    };

    /// Neutral ramp of the Prism light presets.
    pub const LIGHT: Self = Self {
        surface: Color32::from_rgb(255, 255, 255),
        raised: Color32::from_rgb(247, 247, 248),
        sunken: Color32::from_rgb(236, 236, 239),
        control_on: Color32::from_rgb(255, 255, 255),
        border: Color32::from_rgba_premultiplied(0, 0, 0, 18),
        border_strong: Color32::from_rgba_premultiplied(0, 0, 0, 31),
        hover: Color32::from_rgba_premultiplied(0, 0, 0, 8),
        selected: Color32::from_rgba_premultiplied(0, 0, 0, 15),
        muted: Color32::from_rgb(196, 196, 204),
    };

    /// Neutral ramp of [`crate::PrismTheme::spectrum_dark`]: four ink steps above pure black.
    pub const SPECTRUM_DARK: Self = Self {
        surface: Color32::from_rgb(0x0A, 0x0A, 0x0B),
        raised: Color32::from_rgb(0x12, 0x12, 0x14),
        sunken: Color32::from_rgb(0x26, 0x26, 0x2A),
        control_on: Color32::from_rgb(0x26, 0x26, 0x2A),
        border: Color32::from_rgba_premultiplied(19, 19, 19, 19),
        border_strong: Color32::from_rgba_premultiplied(33, 33, 33, 33),
        hover: Color32::from_rgba_premultiplied(18, 18, 20, 255),
        selected: Color32::from_rgba_premultiplied(26, 26, 29, 255),
        muted: Color32::from_rgb(0x55, 0x55, 0x5B),
    };

    /// Neutral ramp of [`crate::PrismTheme::spectrum_light`]: four ink steps below white.
    pub const SPECTRUM_LIGHT: Self = Self {
        surface: Color32::from_rgb(0xF7, 0xF7, 0xF9),
        raised: Color32::from_rgb(0xF0, 0xF0, 0xF2),
        sunken: Color32::from_rgb(0xD4, 0xD4, 0xD9),
        control_on: Color32::from_rgb(0xFF, 0xFF, 0xFF),
        border: Color32::from_rgba_premultiplied(0, 0, 0, 20),
        border_strong: Color32::from_rgba_premultiplied(0, 0, 0, 36),
        hover: Color32::from_rgba_premultiplied(0, 0, 0, 10),
        selected: Color32::from_rgba_premultiplied(0, 0, 0, 20),
        muted: Color32::from_rgb(0xB0, 0xB0, 0xB6),
    };

    /// Derives neutrals for a classic preset from its canvas and text colors.
    pub fn derived(is_dark: bool, palette: &PrismPalette) -> Self {
        let base = if is_dark { Self::DARK } else { Self::LIGHT };
        Self {
            surface: palette.canvas,
            muted: palette.text_muted,
            ..base
        }
    }
}

/// Complete optical material definition for a single glass or minimal surface.
///
/// Consumed by [`crate::painter::glass_surface_shapes`] in fallback mode and by GPU
/// backdrop-blur backends (`blur-wgpu` / `blur-glow`) when active.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GlassSurfaceTokens {
    /// Core translucent surface tint (unmultiplied sRGBA).
    pub tint: Color32,
    /// Upper gradient stop for subtle frosted depth.
    pub gradient_top: Color32,
    /// Lower gradient stop for subtle depth.
    pub gradient_bottom: Color32,
    /// Perimeter hairline glass border color.
    pub border: Color32,
    /// Luminous top-left key-light specular highlight along the machined bevel.
    pub specular_top: Color32,
    /// Subtle prismatic refraction highlight tint blended along upper edges.
    pub specular_accent: Color32,
    /// Subtle inner thickness bevel rim (`1px` inset).
    pub inner_glow: Color32,
    /// Wide ambient elevation shadow.
    pub shadow: Shadow,
    /// Tight, dense 3D contact occlusion shadow anchoring the surface.
    pub contact_shadow: Shadow,
    /// Uniform corner radius in logical points.
    pub corner_radius: f32,
    /// Target backdrop blur radius in logical points (`0.0..=48.0`).
    pub blur_radius: f32,
    /// Perimeter border stroke width in logical points.
    pub border_width: f32,
    /// Strength (`0.0..=1.0`) of directional rim tinting.
    pub prism_intensity: f32,
    /// macOS-style vibrancy saturation multiplier (`1.0` = neutral, `1.15..=1.35` = vibrant glass).
    pub vibrancy: f32,
    /// Optical lens refraction intensity along rounded glass bevel edges (`0.0..=1.0`).
    pub refraction_strength: f32,
    /// Subtle RGB chromatic dispersion along the refracted glass bevel (`0.0..=1.0`).
    pub chromatic_dispersion: f32,
    /// Tactile frosted micro-grain amplitude (`0.0..=0.08`) to eliminate 8-bit banding.
    pub grain_intensity: f32,
    /// Multiplier (`0.15..=1.0`) applied to tint alpha when real GPU backdrop blur is active.
    pub blur_tint_alpha: f32,
    /// How the perimeter is lit: a 3D rim ([`EdgeStyle::Beveled`]) or a flat, even hairline
    /// ([`EdgeStyle::Hairline`]).
    #[cfg_attr(feature = "serde", serde(default))]
    pub edge: EdgeStyle,
}

impl GlassSurfaceTokens {
    /// Returns a copy for a region docked to a window edge: square, with no border, highlight or
    /// shadow of its own. Separate it from its neighbour with one hairline
    /// ([`crate::paint_dock_edge`]) instead of framing it on four sides.
    pub fn docked(mut self) -> Self {
        self.corner_radius = 0.0;
        self.border = Color32::TRANSPARENT;
        self.specular_top = Color32::TRANSPARENT;
        self.specular_accent = Color32::TRANSPARENT;
        self.inner_glow = Color32::TRANSPARENT;
        self.shadow = Shadow::NONE;
        self.contact_shadow = Shadow::NONE;
        self.edge = EdgeStyle::Hairline;
        self
    }

    /// Returns a copy with an overridden perimeter [`EdgeStyle`].
    pub fn with_edge(mut self, edge: EdgeStyle) -> Self {
        self.edge = edge;
        self
    }

    /// Returns a copy with an overridden corner radius.
    pub fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius.max(0.0);
        self
    }

    /// Returns a copy with an overridden target blur radius (`0.0..=48.0` logical points).
    pub fn with_blur_radius(mut self, blur_radius: f32) -> Self {
        self.blur_radius = blur_radius.clamp(0.0, 48.0);
        self
    }

    /// Returns a copy with an overridden prism rim intensity (`0.0..=1.0`).
    pub fn with_prism_intensity(mut self, intensity: f32) -> Self {
        self.prism_intensity = intensity.clamp(0.0, 1.0);
        self
    }

    /// Returns a copy with an overridden vibrancy saturation multiplier (`0.5..=2.0`).
    pub fn with_vibrancy(mut self, vibrancy: f32) -> Self {
        self.vibrancy = vibrancy.clamp(0.5, 2.0);
        self
    }

    /// Returns a copy with an overridden Apple Liquid Glass edge refraction strength (`0.0..=1.0`).
    pub fn with_refraction(mut self, strength: f32) -> Self {
        self.refraction_strength = strength.clamp(0.0, 1.0);
        self
    }

    /// Returns a copy with an overridden bevel chromatic dispersion intensity (`0.0..=1.0`).
    pub fn with_dispersion(mut self, dispersion: f32) -> Self {
        self.chromatic_dispersion = dispersion.clamp(0.0, 1.0);
        self
    }

    /// Returns a copy with an overridden frosted micro-grain intensity (`0.0..=0.10`).
    pub fn with_grain(mut self, grain: f32) -> Self {
        self.grain_intensity = grain.clamp(0.0, 0.10);
        self
    }

    /// Returns a copy with an overridden contact shadow.
    pub fn with_contact_shadow(mut self, shadow: Shadow) -> Self {
        self.contact_shadow = shadow;
        self
    }

    /// Returns a copy with a custom core tint color, also nudging top/bottom gradient stops.
    pub fn with_tint(mut self, tint: Color32) -> Self {
        self.tint = tint;
        self.gradient_top = blend_colors(self.gradient_top, tint, 0.55);
        self.gradient_bottom = blend_colors(self.gradient_bottom, tint, 0.55);
        self
    }

    /// Scales the alpha of the translucent surface fill (`0.15..=2.0`).
    pub fn with_opacity_scale(mut self, scale: f32) -> Self {
        let s = scale.clamp(0.15, 2.0);
        self.tint = scale_alpha(self.tint, s);
        self.gradient_top = scale_alpha(self.gradient_top, s);
        self.gradient_bottom = scale_alpha(self.gradient_bottom, s);
        self
    }

    /// Scales the specular rim and inner thickness edge intensity (`0.0..=2.0`).
    pub fn with_specular_scale(mut self, scale: f32) -> Self {
        let s = scale.clamp(0.0, 2.0);
        self.specular_top = scale_alpha(self.specular_top, s);
        self.specular_accent = scale_alpha(self.specular_accent, s);
        self.inner_glow = scale_alpha(self.inner_glow, s);
        self
    }

    /// Adapts surface tint translucency for real GPU backdrop blur so the blurred backdrop
    /// shines through cleanly rather than being masked by opaque fallback fill alpha.
    pub fn resolved_for_real_blur(mut self) -> Self {
        let mult = self.blur_tint_alpha.clamp(0.15, 1.0);
        self.tint = scale_alpha(self.tint, mult);
        self.gradient_top = scale_alpha(self.gradient_top, mult);
        self.gradient_bottom = scale_alpha(self.gradient_bottom, mult);
        self
    }

    /// Returns `true` when this surface is an opaque solid/neumorphic fill (`Minimal` or `Layered`).
    pub(crate) fn is_solid_opaque(&self) -> bool {
        self.tint.a() == 255 && self.gradient_top.a() == 255 && self.gradient_bottom.a() == 255
    }

    /// Returns an elevated visual variant suitable for hovered interactive surfaces.
    pub fn hovered(mut self) -> Self {
        if self.is_solid_opaque() {
            let [r, g, b, _] = self.tint.to_srgba_unmultiplied();
            let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
            let (target, factor) = if luma < 128.0 {
                (Color32::WHITE, 0.04)
            } else {
                (Color32::BLACK, 0.025)
            };
            self.tint = blend_colors(self.tint, target, factor);
            self.gradient_top = blend_colors(self.gradient_top, target, factor);
            self.gradient_bottom = blend_colors(self.gradient_bottom, target, factor);
            self.border = scale_alpha(self.border, 1.35);
            return self;
        }
        self.gradient_top = scale_alpha(self.gradient_top, 1.14);
        self.gradient_bottom = scale_alpha(self.gradient_bottom, 1.10);
        self.border = scale_alpha(self.border, 1.38);
        self.specular_top = scale_alpha(self.specular_top, 1.30);
        self.inner_glow = scale_alpha(self.inner_glow, 1.25);
        self.prism_intensity = (self.prism_intensity + 0.15).min(1.0);
        self
    }

    /// Returns a pressed/active visual variant for interactive controls.
    pub fn pressed(mut self) -> Self {
        if self.is_solid_opaque() {
            let [r, g, b, _] = self.tint.to_srgba_unmultiplied();
            let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
            let factor = if luma < 128.0 { 0.08 } else { 0.05 };
            self.tint = blend_colors(self.tint, Color32::BLACK, factor);
            self.gradient_top = blend_colors(self.gradient_top, Color32::BLACK, factor);
            self.gradient_bottom = blend_colors(self.gradient_bottom, Color32::BLACK, factor);
            self.border = scale_alpha(self.border, 1.5);
            return self;
        }
        self.gradient_top = scale_alpha(self.gradient_top, 0.92);
        self.gradient_bottom = scale_alpha(self.gradient_bottom, 1.05);
        self.border = scale_alpha(self.border, 1.5);
        self.specular_top = scale_alpha(self.specular_top, 0.85);
        self
    }
}

/// WCAG 2 contrast ratio between two opaque colors, from `1.0` (identical) to `21.0` (black on
/// white). Body text needs `4.5`, large text and control outlines need `3.0`.
///
/// ```
/// use egui::Color32;
/// use egui_prismglass::{PrismTheme, contrast_ratio};
///
/// assert!((contrast_ratio(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
/// let theme = PrismTheme::prism_dark();
/// assert!(contrast_ratio(theme.palette.text_secondary, theme.neutrals.surface) > 4.5);
/// ```
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    fn luminance(c: Color32) -> f32 {
        let linear = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let [r, g, b, _] = c.to_srgba_unmultiplied();
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Near-black or white, whichever reads better on top of `background`.
///
/// White is preferred on mid-tones (saturated brand colors look heavier with dark labels) as
/// long as it reaches 4.5:1.
pub fn readable_ink(background: Color32) -> Color32 {
    const INK: Color32 = Color32::from_rgb(17, 17, 20);
    if contrast_ratio(background, Color32::WHITE) >= 4.5
        || contrast_ratio(background, Color32::WHITE) >= contrast_ratio(background, INK)
    {
        Color32::WHITE
    } else {
        INK
    }
}

/// Scales the alpha channel of a [`Color32`] while preserving its RGB values.
pub(crate) fn scale_alpha(color: Color32, factor: f32) -> Color32 {
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    let new_a = (f32::from(a) * factor).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(r, g, b, new_a)
}

/// Linearly interpolates two unmultiplied sRGBA [`Color32`] values.
pub(crate) fn blend_colors(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let [ar, ag, ab, aa] = a.to_srgba_unmultiplied();
    let [br, bg, bb, ba] = b.to_srgba_unmultiplied();
    let lerp = |x: u8, y: u8| -> u8 {
        (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(lerp(ar, br), lerp(ag, bg), lerp(ab, bb), lerp(aa, ba))
}
