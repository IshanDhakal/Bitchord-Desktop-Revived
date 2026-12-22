//! Typography for `egui-prismglass`: two bundled typefaces in several weights, with tabular
//! (fixed-width) figures for numbers that must line up.
//!
//! - **Inter** (feature `inter`, on by default) is the voice of the Prism presets.
//! - **Geist** and **Geist Mono** (feature `geist`) belong to the Spectrum presets, where every
//!   number is set in the monospaced cut.
//!
//! The active theme decides which one is used ([`crate::PrismTheme::typeface`]), so widgets and
//! your own labels follow a theme switch without changing call sites.
//!
//! `egui` has no notion of font weight, so this module registers each weight under its own
//! named [`FontFamily`]. Widgets ask for a weight with [`prism_font`] and transparently fall back
//! to the other bundled typeface, or to the regular proportional font, when the requested one is
//! not compiled in or not installed. Nothing ever panics on a missing family.
//!
//! ```no_run
//! # fn setup(ctx: &egui::Context) {
//! // Once during setup (e.g. in your `eframe` creation closure):
//! egui_prismglass::install_fonts(ctx);
//! # }
//! ```
//!
//! [Inter]: https://rsms.me/inter/
//! [Geist]: https://vercel.com/font

use egui::{Context, FontFamily, FontId, Id};

const FONTS_INSTALLED_ID: &str = "egui_prismglass_fonts_installed";
const ACTIVE_TYPEFACE_ID: &str = "egui_prismglass_active_typeface";

/// Font weight used by `PrismGlass` widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FontWeight {
    /// Body copy (`400`).
    #[default]
    Regular,
    /// Labels, buttons and navigation (`500`).
    Medium,
    /// Headings and key figures (`600`).
    Semibold,
}

impl FontWeight {
    /// All weights registered by [`install_fonts`].
    pub const ALL: [Self; 3] = [Self::Regular, Self::Medium, Self::Semibold];

    /// Numeric CSS-style weight (`400`, `500`, `600`).
    pub fn value(self) -> u16 {
        match self {
            Self::Regular => 400,
            Self::Medium => 500,
            Self::Semibold => 600,
        }
    }
}

/// The typeface a theme is set in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Typeface {
    /// Inter, with tabular figures for numbers (feature `inter`).
    #[default]
    Inter,
    /// Geist, with Geist Mono for numbers and code (feature `geist`).
    Geist,
}

impl Typeface {
    /// Human-readable label for UI pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::Inter => "Inter",
            Self::Geist => "Geist",
        }
    }

    /// Whether this typeface was compiled in (cargo features `inter` / `geist`).
    pub fn is_bundled(self) -> bool {
        match self {
            Self::Inter => cfg!(feature = "inter"),
            Self::Geist => cfg!(feature = "geist"),
        }
    }

    /// The closest typeface that is actually compiled in.
    fn resolved(self) -> Self {
        match self {
            Self::Geist if !Self::Geist.is_bundled() => Self::Inter,
            Self::Inter if !Self::Inter.is_bundled() => Self::Geist,
            available => available,
        }
    }

    fn text_family(self, weight: FontWeight) -> &'static str {
        match (self, weight) {
            (Self::Inter, FontWeight::Regular) => "prism-400",
            (Self::Inter, FontWeight::Medium) => "prism-500",
            (Self::Inter, FontWeight::Semibold) => "prism-600",
            (Self::Geist, FontWeight::Regular) => "prism-geist-400",
            (Self::Geist, FontWeight::Medium) => "prism-geist-500",
            (Self::Geist, FontWeight::Semibold) => "prism-geist-600",
        }
    }

    fn numeric_family(self, weight: FontWeight) -> &'static str {
        match (self, weight) {
            (Self::Inter, FontWeight::Regular) => "prism-num-400",
            (Self::Inter, FontWeight::Medium) => "prism-num-500",
            (Self::Inter, FontWeight::Semibold) => "prism-num-600",
            (Self::Geist, FontWeight::Regular) => "prism-geist-mono-400",
            (Self::Geist, FontWeight::Medium) => "prism-geist-mono-500",
            (Self::Geist, FontWeight::Semibold) => "prism-geist-mono-600",
        }
    }
}

/// Everything that only exists when at least one typeface is compiled in.
#[cfg(any(feature = "inter", feature = "geist"))]
mod bundled {
    use egui::epaint::text::VariationCoords;
    use egui::{
        Context, FontData, FontDefinitions, FontFamily, FontInsert, FontPriority, FontTweak, Id,
        InsertFontFamily,
    };

    use super::{FONTS_INSTALLED_ID, FontWeight, Typeface};

    /// One registered font: its key, data, `wght` axis value and the families it joins.
    struct Face {
        key: String,
        data: &'static [u8],
        wght: Option<f32>,
        families: Vec<(FontFamily, FontPriority)>,
    }

    fn named(name: &'static str) -> FontFamily {
        FontFamily::Name(name.into())
    }

    /// Our own fonts are never treated as "fallbacks" when syncing families.
    pub(super) fn is_prism_font_key(name: &str) -> bool {
        name.starts_with("prism-inter-") || name.starts_with("prism-geist-")
    }

    pub(super) fn typefaces() -> impl Iterator<Item = Typeface> {
        [Typeface::Inter, Typeface::Geist]
            .into_iter()
            .filter(|t| t.is_bundled())
    }

    /// Every family registered by [`super::install_fonts`] with the enabled features.
    pub(super) fn families() -> impl Iterator<Item = FontFamily> {
        typefaces().flat_map(|t| {
            FontWeight::ALL
                .into_iter()
                .flat_map(move |w| [named(t.text_family(w)), named(t.numeric_family(w))])
        })
    }

    pub(super) fn families_present(defs: &FontDefinitions) -> bool {
        families().all(|f| defs.families.get(&f).is_some_and(|list| !list.is_empty()))
    }

    #[cfg(feature = "geist")]
    fn geist_faces(faces: &mut Vec<Face>) {
        const TEXT: [&[u8]; 3] = [
            include_bytes!("../fonts/Geist-Regular.ttf"),
            include_bytes!("../fonts/Geist-Medium.ttf"),
            include_bytes!("../fonts/Geist-SemiBold.ttf"),
        ];
        const MONO_REGULAR: &[u8] = include_bytes!("../fonts/GeistMono-Regular.ttf");
        const MONO_MEDIUM: &[u8] = include_bytes!("../fonts/GeistMono-Medium.ttf");

        for (weight, data) in FontWeight::ALL.into_iter().zip(TEXT) {
            let mut families = vec![
                (
                    named(Typeface::Geist.text_family(weight)),
                    FontPriority::Highest,
                ),
                // Symbols missing from the monospaced cut come from the text cut.
                (
                    named(Typeface::Geist.numeric_family(weight)),
                    FontPriority::Lowest,
                ),
            ];
            if weight == FontWeight::Regular && !Typeface::Inter.is_bundled() {
                families.push((FontFamily::Proportional, FontPriority::Highest));
            }
            faces.push(Face {
                key: format!("prism-geist-{}", weight.value()),
                data,
                wght: None,
                families,
            });
        }
        faces.push(Face {
            key: "prism-geist-mono-400".to_owned(),
            data: MONO_REGULAR,
            wght: None,
            families: vec![
                (
                    named(Typeface::Geist.numeric_family(FontWeight::Regular)),
                    FontPriority::Highest,
                ),
                // Only a fallback: it keeps the app's own monospaced font in front, but code
                // still renders in apps that turned egui's `default_fonts` off.
                (FontFamily::Monospace, FontPriority::Lowest),
            ],
        });
        // The monospaced cut has no semibold; Medium already reads as emphasis next to Regular.
        faces.push(Face {
            key: "prism-geist-mono-500".to_owned(),
            data: MONO_MEDIUM,
            wght: None,
            families: [FontWeight::Medium, FontWeight::Semibold]
                .map(|w| {
                    (
                        named(Typeface::Geist.numeric_family(w)),
                        FontPriority::Highest,
                    )
                })
                .to_vec(),
        });
    }

    #[cfg(feature = "inter")]
    fn inter_faces(faces: &mut Vec<Face>) {
        const VARIABLE: &[u8] = include_bytes!("../fonts/InterVariable.ttf");
        const TABULAR_DIGITS: &[u8] = include_bytes!("../fonts/InterTabularDigits.ttf");

        for weight in FontWeight::ALL {
            let mut families = vec![
                (
                    named(Typeface::Inter.text_family(weight)),
                    FontPriority::Highest,
                ),
                (
                    named(Typeface::Inter.numeric_family(weight)),
                    FontPriority::Lowest,
                ),
            ];
            if weight == FontWeight::Regular {
                families.push((FontFamily::Proportional, FontPriority::Highest));
                families.push((FontFamily::Monospace, FontPriority::Lowest));
            }
            if Typeface::Geist.is_bundled() {
                // Inter covers far more scripts than Geist, so it backs it up.
                families.push((
                    named(Typeface::Geist.text_family(weight)),
                    FontPriority::Lowest,
                ));
                families.push((
                    named(Typeface::Geist.numeric_family(weight)),
                    FontPriority::Lowest,
                ));
            }
            let wght = Some(f32::from(weight.value()));
            faces.push(Face {
                key: format!("prism-inter-{}", weight.value()),
                data: VARIABLE,
                wght,
                families,
            });
            faces.push(Face {
                key: format!("prism-inter-tnum-{}", weight.value()),
                data: TABULAR_DIGITS,
                wght,
                families: vec![(
                    named(Typeface::Inter.numeric_family(weight)),
                    FontPriority::Highest,
                )],
            });
        }
    }

    pub(super) fn install(ctx: &Context) {
        let mut faces = Vec::new();
        #[cfg(feature = "geist")]
        geist_faces(&mut faces);
        #[cfg(feature = "inter")]
        inter_faces(&mut faces);
        for face in faces {
            let tweak = FontTweak {
                coords: face
                    .wght
                    .map(|w| VariationCoords::new([(b"wght", w)]))
                    .unwrap_or_default(),
                ..FontTweak::default()
            };
            ctx.add_font(FontInsert::new(
                &face.key,
                FontData::from_static(face.data).tweak(tweak),
                face.families
                    .into_iter()
                    .map(|(family, priority)| InsertFontFamily { family, priority })
                    .collect(),
            ));
        }
        ctx.add_plugin(PrismFontsPlugin);
    }

    /// Fallback fonts (emoji, icons, user-added CJK) registered for plain proportional text.
    fn proportional_fallbacks(defs: &FontDefinitions) -> Vec<String> {
        defs.families
            .get(&FontFamily::Proportional)
            .map(|list| {
                list.iter()
                    .filter(|name| !is_prism_font_key(name))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Ensures every bundled family inherits the fallback fonts of [`FontFamily::Proportional`],
    /// and detects when host code later overwrote the fonts via [`Context::set_fonts`].
    struct PrismFontsPlugin;

    impl egui::Plugin for PrismFontsPlugin {
        fn debug_name(&self) -> &'static str {
            "egui_prismglass::PrismFontsPlugin"
        }

        fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
            let ctx = ui.ctx();
            let flag = Id::NULL.with(FONTS_INSTALLED_ID);
            let was_flagged = ctx.data(|d| d.get_temp::<bool>(flag)).unwrap_or(false);

            let (present, needs_sync) = ctx.fonts(|fonts| {
                let defs = fonts.definitions();
                if !families_present(defs) {
                    return (false, false);
                }
                let fallbacks = proportional_fallbacks(defs);
                let missing = families().any(|family| {
                    defs.families
                        .get(&family)
                        .is_some_and(|list| fallbacks.iter().any(|fb| !list.contains(fb)))
                });
                (true, missing)
            });

            if present != was_flagged {
                ctx.data_mut(|d| d.insert_temp(flag, present));
                if !present {
                    crate::prism::refresh_prism_text_styles_if_active(ctx);
                }
            }
            if !needs_sync {
                return;
            }
            let mut defs = ctx.fonts(|fonts| fonts.definitions().clone());
            let fallbacks = proportional_fallbacks(&defs);
            for family in families() {
                if let Some(list) = defs.families.get_mut(&family) {
                    for fb in &fallbacks {
                        if !list.contains(fb) {
                            list.push(fb.clone());
                        }
                    }
                }
            }
            ctx.set_fonts(defs);
        }
    }
}

/// Installs the bundled typefaces (all weights plus tabular figures) into `ctx`.
///
/// Inter (or Geist, when only that one is compiled in) becomes the primary proportional font,
/// so plain `egui` labels pick it up too. Existing proportional fonts (including built-in
/// emoji/icon fonts and any user-added CJK fonts) are automatically appended as fallbacks to
/// every weight. Calling this more than once is cheap and has no effect.
///
/// Without the `inter` and `geist` cargo features this is a no-op and widgets keep using
/// `egui`'s fonts.
pub fn install_fonts(ctx: &Context) {
    #[cfg(any(feature = "inter", feature = "geist"))]
    {
        if fonts_installed(ctx) {
            return;
        }
        bundled::install(ctx);
        ctx.data_mut(|d| d.insert_temp(Id::NULL.with(FONTS_INSTALLED_ID), true));
        crate::prism::refresh_prism_text_styles_if_active(ctx);
    }
    #[cfg(not(any(feature = "inter", feature = "geist")))]
    {
        let _ = ctx;
    }
}

/// Returns `true` when [`install_fonts`] has registered the bundled typefaces in `ctx`
/// and they have not been removed by a subsequent [`Context::set_fonts`] call.
pub fn fonts_installed(ctx: &Context) -> bool {
    let flagged = ctx
        .data(|d| d.get_temp::<bool>(Id::NULL.with(FONTS_INSTALLED_ID)))
        .unwrap_or(false);
    if !flagged {
        return false;
    }
    #[cfg(any(feature = "inter", feature = "geist"))]
    if ctx.cumulative_pass_nr() > 0 {
        let present = ctx.fonts(|fonts| bundled::families_present(fonts.definitions()));
        if !present {
            ctx.data_mut(|d| d.insert_temp(Id::NULL.with(FONTS_INSTALLED_ID), false));
            return false;
        }
    }
    true
}

/// Remembers which typeface the active theme uses (set by [`crate::PrismTheme::apply`]).
pub(crate) fn set_active_typeface(ctx: &Context, typeface: Typeface) {
    ctx.data_mut(|d| d.insert_temp(Id::NULL.with(ACTIVE_TYPEFACE_ID), typeface));
}

fn active_typeface(ctx: &Context) -> Typeface {
    ctx.data(|d| d.get_temp::<Typeface>(Id::NULL.with(ACTIVE_TYPEFACE_ID)))
        .unwrap_or_default()
        .resolved()
}

/// Returns a [`FontId`] for the active theme's typeface at `size` and `weight`, or the default
/// proportional font when the bundled fonts are not installed.
pub fn prism_font(ctx: &Context, size: f32, weight: FontWeight) -> FontId {
    if fonts_installed(ctx) {
        let family = active_typeface(ctx).text_family(weight);
        FontId::new(size, FontFamily::Name(family.into()))
    } else {
        FontId::proportional(size)
    }
}

/// Like [`prism_font`], but with equal-width digits so numbers line up in columns, counters and
/// live readouts: Inter with tabular figures, or Geist Mono.
pub fn prism_numeric_font(ctx: &Context, size: f32, weight: FontWeight) -> FontId {
    if fonts_installed(ctx) {
        let family = active_typeface(ctx).numeric_family(weight);
        FontId::new(size, FontFamily::Name(family.into()))
    } else {
        FontId::proportional(size)
    }
}

/// A fully monospaced font for code, paths and identifiers: Geist Mono when the active theme is
/// set in Geist, and egui's monospace font otherwise.
pub fn prism_mono_font(ctx: &Context, size: f32, weight: FontWeight) -> FontId {
    if fonts_installed(ctx) && active_typeface(ctx) == Typeface::Geist {
        prism_numeric_font(ctx, size, weight)
    } else {
        FontId::monospace(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "inter")]
    use egui::{FontData, FontInsert, FontPriority, InsertFontFamily};

    #[test]
    fn prism_font_falls_back_until_installed() {
        let ctx = Context::default();
        assert_eq!(
            prism_font(&ctx, 13.0, FontWeight::Medium),
            FontId::proportional(13.0)
        );
        install_fonts(&ctx);
        #[cfg(feature = "inter")]
        {
            assert!(fonts_installed(&ctx));
            assert_eq!(
                prism_font(&ctx, 13.0, FontWeight::Medium).family,
                FontFamily::Name("prism-500".into())
            );
            assert_eq!(
                prism_numeric_font(&ctx, 12.0, FontWeight::Regular).family,
                FontFamily::Name("prism-num-400".into())
            );
        }
    }

    #[test]
    fn installed_fonts_lay_out_text() {
        let ctx = Context::default();
        install_fonts(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for weight in FontWeight::ALL {
                ui.label(egui::RichText::new("Render queue 1234").font(prism_font(
                    ui.ctx(),
                    13.0,
                    weight,
                )));
                ui.label(egui::RichText::new("74 / 240").font(prism_numeric_font(
                    ui.ctx(),
                    12.0,
                    weight,
                )));
            }
        });
        output.textures_delta.clear();
    }

    #[cfg(feature = "geist")]
    #[test]
    fn geist_follows_the_active_theme() {
        let ctx = Context::default();
        install_fonts(&ctx);
        crate::PrismTheme::spectrum_dark().apply(&ctx);
        assert_eq!(
            prism_font(&ctx, 13.0, FontWeight::Semibold).family,
            FontFamily::Name("prism-geist-600".into())
        );
        assert_eq!(
            prism_numeric_font(&ctx, 12.0, FontWeight::Regular),
            prism_mono_font(&ctx, 12.0, FontWeight::Regular)
        );
        assert_eq!(
            ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Monospace].family,
            FontFamily::Name("prism-geist-mono-400".into())
        );
        ctx.run_ui(egui::RawInput::default(), |ui| {
            // Every digit of the numeric cut has the same advance.
            let width = |s: &str| {
                ui.painter()
                    .layout_no_wrap(
                        s.to_owned(),
                        prism_numeric_font(ui.ctx(), 12.0, FontWeight::Medium),
                        egui::Color32::WHITE,
                    )
                    .size()
                    .x
            };
            assert!((width("1111") - width("0000")).abs() < 0.01);
        })
        .drop_without_applying_deltas();

        crate::PrismTheme::prism_dark().apply(&ctx);
        #[cfg(feature = "inter")]
        assert_eq!(
            prism_font(&ctx, 13.0, FontWeight::Regular).family,
            FontFamily::Name("prism-400".into())
        );
    }

    #[cfg(feature = "inter")]
    #[test]
    fn prism_families_inherit_proportional_fallbacks_and_detect_set_fonts_overwrite() {
        let ctx = Context::default();
        // Simulate an app (or `eframe`'s `default_fonts`) installing a fallback font (e.g. CJK/emoji)
        // into `FontFamily::Proportional`.
        ctx.add_font(FontInsert::new(
            "app-fallback",
            FontData::from_static(include_bytes!("../fonts/InterVariable.ttf")),
            vec![InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Lowest,
            }],
        ));
        crate::PrismTheme::prism_dark().apply(&ctx);
        install_fonts(&ctx);

        // Installing fonts after applying a Prism theme should refresh Body to prism-400.
        assert_eq!(
            ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].family,
            FontFamily::Name("prism-400".into())
        );

        ctx.run_ui(egui::RawInput::default(), |ui| {
            let defs = ui.ctx().fonts(|f| f.definitions().clone());
            let prop_fallbacks: Vec<&String> = defs.families[&FontFamily::Proportional]
                .iter()
                .filter(|name| !bundled::is_prism_font_key(name))
                .collect();
            assert!(
                prop_fallbacks
                    .iter()
                    .any(|name| name.as_str() == "app-fallback"),
                "custom proportional fallback should exist: {prop_fallbacks:?}"
            );
            for family in bundled::families() {
                let list = &defs.families[&family];
                for fb in &prop_fallbacks {
                    assert!(
                        list.contains(fb),
                        "family {family:?} missing fallback font {fb:?}: {list:?}"
                    );
                }
            }
        })
        .drop_without_applying_deltas();

        // Host code replacing FontDefinitions wipes custom `prism-*` families; PrismGlass must
        // detect this cleanly and fall back to Proportional instead of rendering invisible glyphs.
        ctx.set_fonts(egui::FontDefinitions::default());
        ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!fonts_installed(ui.ctx()));
            assert_eq!(
                prism_font(ui.ctx(), 13.0, FontWeight::Medium).family,
                FontFamily::Proportional
            );
            assert_eq!(
                ui.ctx().style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].family,
                FontFamily::Proportional
            );
        })
        .drop_without_applying_deltas();
    }
}
