//! The Liquid Glass material system: every floating surface — the player island, the
//! sidebar, the queue drawer, dialogs, toasts — takes its material from here, so blur
//! depth, tints, rims and bevels are tuned in one place instead of scattered across the
//! files that draw them.
//!
//! Rendering: egui paints flat shapes and cannot re-filter what it has already drawn, so
//! a real backdrop blur needs a hook into the renderer's own pass. egui-prismglass
//! provides one per backend: on OpenGL — the renderer the app starts with — its glow
//! provider grabs each surface's rect from the live framebuffer and frosts it on the GPU
//! (dual-Kawase, no CPU readback); on wgpu, whose render target can't be read back
//! mid-pass, the same provider blurs a supplied backdrop image instead, which here is the
//! playing cover — the thing the background itself is made of, fed as it changes
//! ([`Glass::feed_art`]). Where no provider is installed (a GL context that couldn't
//! start the blur, some future backend) surfaces fall back to prismglass's pure-egui
//! frost: a translucent gradient film, micro-grain and a machined bevel, all ordinary
//! shapes every renderer can draw. With Settings › Appearance's blur switch off the
//! surfaces fall back to that film too — except the player island over the scrolling page,
//! which stands opaque on its tint, as it did before the glass.
//!
//! A surface's own shapes never reach its blur: the grab runs as a paint callback placed
//! ahead of everything the caller draws into the rect, and the frost composite only
//! samples the framebuffer as of that moment — the background and the page, not the glass.

use std::sync::atomic::{AtomicBool, Ordering};

use egui::{Color32, Pos2, Rect, Shape, Ui, pos2, vec2};

use egui_prismglass::blur::BackdropRequest;
use egui_prismglass::tokens::GlassSurfaceTokens;
use egui_prismglass::{EdgeStyle, ThemeMode, blur_provider, glass_surface_shapes_with_ctx};

/// The far side a blur reaches, points. egui-prismglass clamps internally per backend,
/// and 48 is where its dual-Kawase pyramid reads as a full frost rather than a smear.
const MAX_BLUR: f32 = 48.0;

/// Whether surfaces may blur at all: Settings › Appearance's blur switch, mirrored here
/// every frame (`set_blur_enabled`), so a flag the widgets can't see still reaches the
/// material, the way `theme::light` reaches every colour.
static BLUR: AtomicBool = AtomicBool::new(true);

pub fn set_blur_enabled(on: bool) {
    BLUR.store(on, Ordering::Relaxed);
}

fn blur_enabled() -> bool {
    BLUR.load(Ordering::Relaxed)
}

/// Whether the page background under the fixed panels (the sidebar, the queue drawer)
/// is a flat fill this frame — decided and mirrored by `shell::background`, the one
/// that paints it, ahead of the panels drawing over it. Where the page stands on its
/// flat fill a panel's backdrop is one colour, so the frosted grab of it and the plain
/// film read the same, and the grab pass is spared.
static FLAT_PAGE: AtomicBool = AtomicBool::new(false);

pub fn set_page_backdrop_flat(flat: bool) {
    FLAT_PAGE.store(flat, Ordering::Relaxed);
}

fn page_backdrop_flat() -> bool {
    FLAT_PAGE.load(Ordering::Relaxed)
}

/// The playing cover's accent, as the app publishes it each frame for surfaces that have
/// no `App` at hand (the modals take a bare `Context`). The app's own pink until one
/// arrives.
pub fn ambient(ctx: &egui::Context) -> Color32 {
    ctx.data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(crate::theme::RED)
}

/// The blur providers, held for what sits outside a frame's lifetime: the glow one owns
/// GPU programs and framebuffers that must be freed while the GL context is current, and
/// the wgpu one takes the playing cover for its backdrop. Both register themselves in the
/// egui context ([`egui_prismglass::blur_glow::install`]), which is where the surfaces
/// find them.
pub struct Glass {
    glow: Option<std::sync::Arc<egui_prismglass::blur_glow::GlowBlurProvider>>,
    wgpu: Option<std::sync::Arc<egui_prismglass::blur_wgpu::WgpuBlurProvider>>,
}

impl Glass {
    /// Install the blur backend that matches the run's renderer. A failure is a log line,
    /// never a crash: the surfaces drop to the frosted fallback on their own.
    pub fn install(ctx: &egui::Context, gl: Option<&eframe::glow::Context>, rs: Option<&eframe::egui_wgpu::RenderState>) -> Self {
        let glow = gl.and_then(|gl| match egui_prismglass::blur_glow::install(ctx, gl) {
            Ok(p) => {
                log::info!("glass: OpenGL backdrop blur ready");
                Some(p)
            }
            Err(e) => {
                log::warn!("glass: no OpenGL backdrop blur ({e:#}); surfaces frost without it");
                None
            }
        });
        let wgpu = rs.map(|rs| {
            let p = egui_prismglass::blur_wgpu::install(ctx, rs);
            // wgpu's screen pass can't be read back mid-draw, so its blur runs over a
            // supplied backdrop: the idle art, until the first cover arrives.
            p.set_external_backdrop_rgba8(crate::art::SIZE, crate::art::SIZE, crate::art::idle().rgba.clone());
            log::info!("glass: {} backdrop blur over the playing cover", crate::renderer::api_name());
            p
        });
        Self { glow, wgpu }
    }

    /// Hand the playing cover to the wgpu blur: its backdrop image is what its glass
    /// surfaces frost, so a track change re-frosts them into the new colours. No-ops on
    /// OpenGL, where the grab pass frosts whatever is really under each surface.
    pub fn feed_art(&self, art: &crate::art::Art) {
        if let Some(p) = &self.wgpu {
            p.set_external_backdrop_rgba8(crate::art::SIZE, crate::art::SIZE, art.rgba.clone());
        }
    }

    /// Free the glow provider's GPU resources. eframe hands the GL context back here
    /// while it's still current — the one moment the delete calls are legal.
    pub fn destroy(&self, gl: &eframe::glow::Context) {
        if let Some(p) = &self.glow {
            p.destroy(gl);
        }
    }
}

// ------------------------------------------------------------------ materials

/// How a glass surface is built. Constructors carry the app's design tokens (the theme's
/// fills, the preset's chrome and radius) rather than raw numbers, so a theme preset
/// tunes every surface at once and light mode follows the pages.
#[derive(Clone)]
pub struct Material {
    /// Backdrop blur radius, points; `0` stands the surface opaque on its tint.
    blur: f32,
    /// The fill's tint, unmultiplied sRGBA. Reaches the GPU composite and the fallback
    /// film alike.
    tint: Color32,
    /// Corner radius, points — the island's capsule half-height, the preset's panel
    /// radius for dialogs, 0 where a surface hugs the window's edge.
    radius: f32,
    /// The playing cover's accent, for the prismatic tint the bevel picks up.
    ambient: Color32,
    /// How much edge light the bevel carries, 0–1, scaled again by the preset's chrome
    /// glass multiplier.
    sheen: f32,
    /// A panel that floats over the page background alone (the sidebar, the queue
    /// drawer): where that background is a flat fill the backdrop blur is skipped —
    /// there is nothing under the panel a frost would show.
    over_page: bool,
}

impl Material {
    /// The player island: the window's one deliberately loud surface — a deep frost and
    /// a bright rim, floating over the page's foot.
    pub fn island(ambient: Color32, radius: f32) -> Self {
        Self {
            blur: 30.0,
            tint: tint(0.62),
            radius,
            ambient,
            sheen: 1.0,
            over_page: false,
        }
    }

    /// A frosted navigation panel beside the page (the sidebar, the queue drawer). `alpha`
    /// is the theme's own sidebar weight — the heavier a theme wants its panel, the more
    /// the film carries. `radius` 0 where the panel meets the window's edges.
    pub fn panel(ambient: Color32, alpha: f32, radius: f32) -> Self {
        Self {
            blur: 24.0,
            tint: tint((0.42 + 0.28 * alpha.clamp(0.0, 1.0)).min(0.8)),
            radius,
            ambient,
            sheen: 0.55,
            over_page: true,
        }
    }

    /// Dialogs, the command palette, everything that floats over a dimmed page: a deep
    /// blur so the page behind reads only as coloured light.
    pub fn dialog(ambient: Color32) -> Self {
        Self {
            blur: 36.0,
            tint: tint(0.78),
            radius: crate::theme::menu_radius(),
            ambient,
            sheen: 0.8,
            over_page: false,
        }
    }

    /// Small floating cards — toasts, hover cards. A quiet frost.
    pub fn card(ambient: Color32) -> Self {
        Self {
            blur: 22.0,
            tint: tint(0.72),
            radius: 14.0,
            ambient,
            sheen: 0.5,
            over_page: false,
        }
    }

    /// Menus — the right-click ones and the button popups that open the same rows: a
    /// card's quiet frost, at the corner radius egui's menus wear (the preset's panel
    /// radius, floored at 12, as the dialogs').
    pub fn menu(ambient: Color32) -> Self {
        Self {
            radius: crate::theme::menu_radius(),
            ..Self::card(ambient)
        }
    }

    /// The same film at another corner radius, for a card that takes the menus' — the
    /// What's new card, matching the dialogs.
    pub fn at_radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    /// The same frosted film without a GPU backdrop blur grab (for capsules floating over a
    /// fully transparent window).
    pub fn without_blur(mut self) -> Self {
        self.blur = 0.0;
        self
    }

    fn resolved(self, rect: Rect) -> Self {
        let max_r = rect.width().min(rect.height()) / 2.0;
        Self {
            blur: m_blur(self.blur),
            radius: self.radius.min(max_r).max(0.0),
            ..self
        }
    }
}

/// The surface tint: the theme's own surface colour, leaned a touch toward the ambient
/// accent so glass picks up the sleeve's temperature without going neon. A share of it
/// scales with the preset's chrome glass multiplier, so a quiet theme quiets the glass.
fn tint(a: f32) -> Color32 {
    let base = crate::theme::surface_fill();
    let k = crate::theme::glass_multiplier().clamp(0.0, 2.5);
    crate::theme::with_alpha(base, (a * (0.35 + 0.65 * k)).clamp(0.0, 1.0))
}

/// Blur radii ride the chrome multiplier too, so Barebones-leaning presets don't blur
/// harder than they meant to — and nothing blurs past what the GPU pass can carry.
fn m_blur(b: f32) -> f32 {
    (b * crate::theme::glass_multiplier().clamp(0.4, 1.5)).min(MAX_BLUR)
}

// ------------------------------------------------------------------ painting

/// Paint a glass surface's backdrop into `ui`, ahead of whatever the caller draws into
/// `rect`. Never draws the surface's own content — that stays with the caller.
pub fn paint(ui: &Ui, rect: Rect, m: &Material) {
    for s in shapes(ui, rect, m) {
        ui.painter().add(s);
    }
}

/// The glass behind a framed surface — a panel's frosted side — painted first inside its
/// closure, at the rect the frame's inner margin leaves around the content. Each side
/// grows by its own margin: an outer margin is the gap outside the panel, so it stays
/// uncovered. Only for surfaces whose rect is already settled (panels have exact sizes);
/// content-sized ones take [`framed`].
pub fn frame_glass(ui: &Ui, margin: egui::Margin, m: &Material) {
    let content = ui.max_rect();
    let rect = Rect::from_min_max(
        content.min - vec2(margin.left as f32, margin.top as f32),
        content.max + vec2(margin.right as f32, margin.bottom as f32),
    );
    paint(ui, rect, m);
}

/// The glass behind a surface that sizes to its content — a modal's card, a toast:
/// `content` runs in a see-through frame with `margin`, and the frosted glass, reserved
/// ahead of the content's shapes before any of it is laid out, is filled at the rect the
/// frame measures. The reservation is what keeps a modal's first frame the right size
/// and its blur off its own content: the slot sits behind everything the content draws,
/// wherever the content ends up.
pub fn framed<R>(ui: &mut Ui, margin: egui::Margin, m: &Material, content: impl FnOnce(&mut Ui) -> R) -> R {
    let at = ui.painter().add(egui::Shape::Noop);
    let resp = egui::Frame::new().inner_margin(margin).show(ui, content);
    let shapes = shapes(ui, resp.response.rect, m);
    if !shapes.is_empty() {
        ui.painter().set(at, egui::Shape::Vec(shapes));
    }
    resp.inner
}

/// egui's menu shell, stood down to nothing. [`popup`] gives its popup `Frame::NONE`, so
/// the flat fill, hairline and shadow never paint anyway; a `SubMenu`'s flyout can't take
/// a frame, only a style, and for it this is what stands the shell down instead — its
/// margin with it, since the glass carries its own. egui's menu tweaks stay, so rows keep
/// the geometry they had.
pub fn menu_shell(style: &mut egui::Style) {
    egui::containers::menu::menu_style(style);
    style.spacing.menu_margin = egui::Margin::ZERO;
    style.visuals.window_fill = Color32::TRANSPARENT;
    style.visuals.window_stroke = egui::Stroke::NONE;
    style.visuals.popup_shadow = egui::epaint::Shadow::NONE;
}

/// A menu popup — `Popup::menu`, `Popup::context_menu`, `right_click_menu` — on the same
/// glass as every floating surface: the popup's shell stands down and the frosted card is
/// painted around the contents at the rect the frame measures, so the blur never frosts
/// the menu's own rows. The 6 pt takes the margin `Frame::popup` carried, so nothing
/// moves or resizes — only the material changes.
///
/// While it opens and closes the card morphs out of its trigger's bounds and back
/// ([BitChord-PC's Menu] — see the section below); the rows lay out at the menu's
/// full size throughout, so nothing reflows while it runs.
pub fn popup<R>(menu: egui::Popup<'_>, contents: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    let id = menu.get_id();
    let ctx = menu.ctx().clone();
    let now = ctx.input(|i| i.time);
    let k = crate::theme::speed();
    let open = egui::Popup::is_id_open(&ctx, id);
    let mut state = if k > 0.0 {
        ctx.data(|d| d.get_temp::<Morph>(id))
    } else {
        // Reduce motion lands menus at once, and the state it leaves behind is
        // spent: a closed menu's stale morph would start a collapse from the old
        // rect once motion returns, drawing its ghost for 0.31 s. A menu still
        // open keeps it, so resuming motion carries on where the morph stood
        // instead of replaying it from the trigger.
        if !open {
            ctx.data_mut(|d| d.remove::<Morph>(id));
        }
        None
    };
    if k > 0.0
        && let Some(s) = &mut state
        && s.closing.is_none()
        && !open
    {
        // the menu stood open last frame and its close has landed since: the collapse
        // begins this same frame, so the card never blinks out for one. It leaves
        // from where the panel stands this frame — an Escape mid-opening must not
        // snap the card to its settled bounds before it shrinks. A menu that had
        // settled opens at exactly those bounds, so the capture costs it nothing.
        s.close_from = Some(morph_rect(s, now - s.opened, false));
        s.closing = Some(now);
    }
    if let Some(t0) = state.as_ref().and_then(|s| s.closing) {
        // A trigger the keyboard closed can keep the focus, and its Enter or Space
        // during the collapse would queue a reopen the show below has to deliver.
        let acting = ctx.input(|i| i.pointer.any_pressed() || i.pointer.any_click() || i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space));
        if !open && now - t0 < (0.31 * k) as f64 && !acting {
            // closing: the card collapses into its trigger until the window is up
            if let Some(s) = state.clone() {
                let out = collapse(&ctx, id, &s, now, contents);
                ctx.data_mut(|d| d.insert_temp(id, s));
                return out;
            }
        }
        // the window is up — or the listener is acting again, and the frame's own
        // `show` below must run to deliver what they pressed (a menu's re-open, for
        // one): the collapse gives way at once rather than swallowing the click
        ctx.data_mut(|d| d.remove::<Morph>(id));
        state = None;
    }
    let anchor = menu.get_anchor_rect().filter(|r| r.is_finite());
    // Held until the frame knows where the contents run: the trigger's queued
    // close lands inside `show` below, which paints nothing and hands them back
    // for the collapse's first frame.
    let mut held = Some(contents);
    let out = menu
        .frame(egui::Frame::NONE)
        .style(menu_shell)
        .show(|ui| {
            let contents = held.take().expect("the popup paints its contents at most once a frame");
            if k > 0.0
                && let Some(s) = state.as_ref().filter(|s| s.closing.is_none())
            {
                morphing(ui, s, now, contents)
            } else if k > 0.0 && let Some(anchor) = anchor {
                // a menu just opened: this frame lays the rows out to be measured with
                // none of them showing — the morph's first frame is the trigger's own
                // bounds — and the rect they measured is what the card grows to
                let (out, full) = opening_framed(ui, anchor, contents);
                state = Some(Morph { anchor, anchor_r: anchor_radius(anchor), full, opened: now, closing: None, close_from: None });
                out
            } else {
                framed(ui, egui::Margin::same(crate::theme::MENU_INSET), &Material::menu(ambient(ui.ctx())), contents)
            }
        });
    // The trigger's queued close landed inside `show`: the popup painted nothing
    // this frame, so the collapse begins here — the same frame — or the card
    // blinks out for the one in between.
    if out.is_none()
        && open
        && k > 0.0
        && let Some(s) = state.as_mut().filter(|s| s.closing.is_none())
        && let Some(contents) = held.take()
    {
        s.close_from = Some(morph_rect(s, now - s.opened, false));
        s.closing = Some(now);
        let collapsed = collapse(&ctx, id, s, now, contents);
        ctx.data_mut(|d| d.insert_temp(id, s.clone()));
        return collapsed;
    }
    if let Some(s) = &mut state {
        if let Some(full) = out.as_ref().map(|o| o.response.rect) {
            // the frame that laid the menu out: its measured rect is what it grows to
            s.full = full;
        }
        ctx.data_mut(|d| d.insert_temp(id, s.clone()));
    }
    out.map(|r| r.inner)
}

// ------------------------------------------------------------------ menu morph
//
// BitChord-PC's Menu (Menu.tsx): the contextual glass menu morphs out of its trigger
// button's bounds — the panel springs from the anchor's size and radius to its own,
// the rows coming in scaled 0.86 and fading over the first half of it — and a close
// collapses it all back into the trigger, the rows scaling down and fading out ahead
// of the panel's own last-instant fade, the card gone 0.31 s in. The timing is
// theirs: `--spring-hero` 0.5 s in, `--spring-close` 0.3 s out, the radius 0.34 s /
// 0.26 s ease-out, the rows' scale `--spring-soft` 0.46 s (0.03 s in) and their fade
// 0.22 s ease-out (0.06 s in), the panel's own fade the last 0.1 s of the close.
//
// One deliberate divergence: their trigger button hides (its own opacity 0) while
// its menu is open, so the morph reads as the button becoming the menu. egui call
// sites paint their own buttons and the fork keeps its glass translucent, so the
// trigger stays visible under the growing card — under the frost it reads the same.

const SPRING_HERO: [f32; 61] = [
    0.0, 0.0111, 0.0407, 0.0844, 0.1382, 0.1988, 0.2634, 0.3297, 0.3961, 0.4611, 0.5236, 0.5828, 0.6381, 0.6893,
    0.7361, 0.7785, 0.8165, 0.8502, 0.8799, 0.9057, 0.928, 0.9471, 0.9632, 0.9766, 0.9877, 0.9966, 1.0037,
    1.0092, 1.0133, 1.0162, 1.0182, 1.0194, 1.0199, 1.0199, 1.0194, 1.0186, 1.0177, 1.0165, 1.0152, 1.0139,
    1.0126, 1.0113, 1.01, 1.0088, 1.0077, 1.0066, 1.0056, 1.0048, 1.004, 1.0033, 1.0026, 1.0021, 1.0016, 1.0012,
    1.0009, 1.0006, 1.0003, 1.0001, 1.0, 0.9999, 1.0
];
const SPRING_SOFT: [f32; 61] = [
    0.0, 0.0085, 0.0314, 0.0656, 0.108, 0.1564, 0.2088, 0.2634, 0.319, 0.3744, 0.4287, 0.4814, 0.5318, 0.5796,
    0.6246, 0.6666, 0.7054, 0.7412, 0.774, 0.8038, 0.8307, 0.8549, 0.8766, 0.8959, 0.9129, 0.928, 0.9411, 0.9525,
    0.9624, 0.9709, 0.9782, 0.9843, 0.9894, 0.9937, 0.9972, 1.0, 1.0023, 1.004, 1.0054, 1.0064, 1.007, 1.0075,
    1.0077, 1.0077, 1.0076, 1.0074, 1.0072, 1.0068, 1.0064, 1.006, 1.0056, 1.0052, 1.0047, 1.0043, 1.0039,
    1.0035, 1.0032, 1.0028, 1.0025, 1.0022, 1.0
];
const SPRING_CLOSE: [f32; 61] = [
    0.0, 0.0092, 0.0338, 0.0697, 0.1139, 0.1635, 0.2165, 0.2712, 0.3261, 0.3804, 0.4331, 0.4837, 0.5319, 0.5772,
    0.6196, 0.659, 0.6953, 0.7287, 0.7592, 0.787, 0.8121, 0.8348, 0.8552, 0.8735, 0.8898, 0.9043, 0.9172, 0.9285,
    0.9386, 0.9474, 0.9551, 0.9618, 0.9677, 0.9728, 0.9772, 0.981, 0.9842, 0.987, 0.9894, 0.9914, 0.9931, 0.9946,
    0.9958, 0.9968, 0.9976, 0.9983, 0.9988, 0.9993, 0.9996, 0.9999, 1.0001, 1.0003, 1.0004, 1.0005, 1.0006,
    1.0006, 1.0006, 1.0006, 1.0006, 1.0006, 1.0
];

/// One of their `linear(...)` springs, read between its evenly spaced stops.
fn spring(stops: &[f32], t: f32) -> f32 {
    let n = stops.len() - 1;
    let x = t.clamp(0.0, 1.0) * n as f32;
    let i = x.floor() as usize;
    if i >= n {
        return stops[n];
    }
    stops[i] + (stops[i + 1] - stops[i]) * (x - i as f32)
}

/// CSS `ease-out` and `ease-in`, the two the morph's other properties run under.
fn ease_out(t: f32) -> f32 {
    super::nowplaying::cubic_bezier(0.0, 0.0, 0.58, 1.0, t)
}

fn ease_in(t: f32) -> f32 {
    super::nowplaying::cubic_bezier(0.42, 0.0, 1.0, 1.0, t)
}

/// One menu's morph: where it opened from, and where its close stands.
#[derive(Clone)]
struct Morph {
    /// The trigger's bounds when it opened — the panel starts and ends there.
    anchor: Rect,
    /// The trigger's own corner radius, what the panel's starts and ends at.
    anchor_r: f32,
    /// The panel's full rect, as last laid out open.
    full: Rect,
    /// When it opened.
    opened: f64,
    /// When its close began, while the collapse runs.
    closing: Option<f64>,
    /// Where the panel stood when its close began — an Escape during the opening
    /// collapses from that mid-flight geometry, a settled menu from `full`.
    close_from: Option<(Rect, f32)>,
}

/// The trigger's own corner radius, where the card starts and ends: a round
/// button's own, capped at 16 — their `anchorRadiusPx` reads the CSS one, which
/// the fork's callers don't publish. A pointer's menu opens from a 10 pt point.
fn anchor_radius(anchor: Rect) -> f32 {
    if anchor.width() < 1.0 || anchor.height() < 1.0 {
        return 10.0;
    }
    (anchor.width().min(anchor.height()) / 2.0).min(16.0)
}

/// The corner of the panel that sits on the trigger while the morph runs, per the
/// placement egui picked — their `originFor` reads it off the placement: a menu
/// below its button grows from the button's foot, one above it from its head, a
/// dropdown from the shared side, a pointer's menu from the point itself.
fn morph_origin(anchor: Rect, full: Rect) -> Pos2 {
    if anchor.width() < 1.0 || anchor.height() < 1.0 {
        return anchor.min;
    }
    let near = |a: f32, b: f32| (a - b).abs() < 2.0;
    let x = if near(full.left(), anchor.left()) {
        anchor.left()
    } else if near(full.right(), anchor.right()) {
        anchor.right()
    } else {
        full.center().x
    };
    let y = if near(full.top(), anchor.bottom()) {
        anchor.bottom()
    } else if near(full.bottom(), anchor.top()) {
        anchor.top()
    } else if near(full.top(), anchor.top()) {
        anchor.top()
    } else if near(full.bottom(), anchor.bottom()) {
        anchor.bottom()
    } else {
        full.center().y
    };
    egui::pos2(x, y)
}

/// Where the morph's panel stands `since` its phase began: the edges lerp from the
/// trigger's to the menu's own, the radius alongside — over the spring the phase
/// runs on (`closing` picks its curve and times, and runs it the other way: from
/// where the panel stood back to the trigger).
fn morph_rect(s: &Morph, since: f64, closing: bool) -> (Rect, f32) {
    let k = crate::theme::speed();
    let (travel, radius_secs, curve) = if closing { (0.3, 0.26, &SPRING_CLOSE[..]) } else { (0.5, 0.34, &SPRING_HERO[..]) };
    let (mut p, mut r) = (spring(curve, ((since as f32) / (travel * k)).clamp(0.0, 1.0)), ease_out(((since as f32) / (radius_secs * k)).clamp(0.0, 1.0)));
    if closing {
        // the close travels from where the panel stood back to the trigger's
        p = 1.0 - p;
        r = 1.0 - r;
    }
    let p = p as f64;
    let lerp = |a: f32, b: f32, p: f64| a + (b - a) * p as f32;
    // a close interrupted mid-opening leaves from the captured geometry, not the
    // settled one; a settled menu captured exactly its full bounds
    let (start, start_r) = s.close_from.unwrap_or((s.full, crate::theme::menu_radius()));
    let rect = Rect {
        min: egui::pos2(lerp(s.anchor.left(), start.left(), p), lerp(s.anchor.top(), start.top(), p)),
        max: egui::pos2(lerp(s.anchor.right(), start.right(), p), lerp(s.anchor.bottom(), start.bottom(), p)),
    };
    (rect, s.anchor_r + (start_r - s.anchor_r) * r)
}

/// A menu's first open frame: the card sits at the trigger's own bounds with its own
/// radius, and the rows lay out behind opacity 0 — measured, nothing of them showing —
/// because the popup runs its sizing pass on this frame.
fn opening_framed<R>(ui: &mut Ui, anchor: Rect, contents: impl FnOnce(&mut Ui) -> R) -> (R, Rect) {
    let at = ui.painter().add(Shape::Noop);
    let opacity = ui.opacity();
    ui.set_opacity(0.0);
    let resp = egui::Frame::new().inner_margin(egui::Margin::same(crate::theme::MENU_INSET)).show(ui, contents);
    ui.set_opacity(opacity);
    let shapes = shapes(ui, anchor, &Material::menu(ambient(ui.ctx())).at_radius(anchor_radius(anchor)));
    if !shapes.is_empty() {
        ui.painter().set(at, egui::Shape::Vec(shapes));
    }
    (resp.inner, resp.response.rect)
}

/// A menu opening: the card grows out of its trigger over the 0.5 s spring, the rows
/// laid out at the menu's full size all the while — clipped to the growing card,
/// scaling from 0.86 about the anchored corner as they fade in.
fn morphing<R>(ui: &mut Ui, s: &Morph, now: f64, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let k = crate::theme::speed();
    let (rect, radius) = morph_rect(s, now - s.opened, false);
    // the rows' own scale (`--spring-soft`, 0.03 s in) and fade (ease-out, 0.06 s in)
    let scale = 0.86 + 0.14 * spring(&SPRING_SOFT, (((now - s.opened - 0.03) as f32) / (0.46 * k)).clamp(0.0, 1.0));
    let fade = ease_out((((now - s.opened - 0.06) as f32) / (0.22 * k)).clamp(0.0, 1.0));
    let origin = morph_origin(s.anchor, s.full);
    let out = glassed(ui, rect, radius, |ui| {
        let clip = ui.clip_rect();
        let opacity = ui.opacity();
        ui.set_clip_rect(rect.intersect(clip));
        ui.multiply_opacity(fade);
        let out = contents(ui);
        ui.set_clip_rect(clip);
        ui.set_opacity(opacity);
        out
    }, origin, scale);
    if scale < 0.9995 {
        // The rows paint under the scale but their hit rectangles sit where they
        // laid out full-size, so a press near a drawn edge would reach its
        // neighbour — a card still growing has nothing settled to press. A quiet
        // click target over the whole laid-out area takes the press until the
        // rows stand where they hit; laid out last, it is the one on top. It
        // blocks row activation only: dismissal stays with the popup's own
        // close behaviour, so a CloseOnClick menu still closes on this press.
        ui.interact(ui.min_rect(), ui.scope_id().with("morph-shield"), egui::Sense::click());
    }
    if now - s.opened < (0.55 * k) as f64 {
        ui.ctx().request_repaint();
    }
    out
}

/// The glass card at `rect` (radius `radius`) behind rows laid out at the menu's full
/// size: the card is painted after them, into the slot reserved ahead of them, so the
/// blur never frosts the rows and the card stays out of their transform. The rows
/// are scaled about `origin` (`scale`); the card's own fade — the close's last
/// instant — is the caller's `ui` opacity, which [`shapes`] carries into the blur
/// request as `presence`.
fn glassed<R>(ui: &mut Ui, rect: Rect, radius: f32, contents: impl FnOnce(&mut Ui) -> R, origin: Pos2, scale: f32) -> R {
    let at = ui.painter().add(Shape::Noop);
    let resp = egui::Frame::new().inner_margin(egui::Margin::same(crate::theme::MENU_INSET)).show(ui, contents);
    if scale < 0.9995 {
        let t = egui::emath::TSTransform::from_translation(origin.to_vec2()) * egui::emath::TSTransform::from_scaling(scale) * egui::emath::TSTransform::from_translation(-origin.to_vec2());
        let layer = ui.layer_id();
        ui.ctx().graphics_mut(|g| {
            let list = g.entry(layer);
            let end = list.next_idx();
            list.transform_range(at, end, t);
        });
    }
    let card = shapes(ui, rect, &Material::menu(ambient(ui.ctx())).at_radius(radius));
    if !card.is_empty() {
        ui.painter().set(at, egui::Shape::Vec(card));
    }
    resp.inner
}

/// The close's half: the card collapses back into its trigger over the 0.3 s
/// spring-close, the rows scaling down to 0.86 and fading out ahead of it, the card's
/// own opacity holding until the last 0.1 s. Drawn on this side of egui's popup
/// memory — a plain Area at the rect the menu last had, its clicks passed through,
/// like their `pointer-events-none` — until 0.31 s have passed and it's gone.
fn collapse<R>(ctx: &egui::Context, id: egui::Id, s: &Morph, now: f64, contents: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    let close_at = s.closing?;
    let k = crate::theme::speed();
    let since = now - close_at;
    let (rect, radius) = morph_rect(s, since, true);
    let scale = 0.86 + 0.14 * (1.0 - ease_in(((since as f32) / (0.22 * k)).clamp(0.0, 1.0)));
    let fade = 1.0 - ease_in(((since as f32) / (0.1 * k)).clamp(0.0, 1.0));
    let panel = 1.0 - ease_out((((since - 0.2) as f32) / (0.1 * k)).clamp(0.0, 1.0));
    let origin = morph_origin(s.anchor, s.full);
    let out = egui::Area::new(id)
        .order(egui::Order::Foreground)
        .fixed_pos(s.full.min)
        .sense(egui::Sense::hover())
        .interactable(false)
        .show(ctx, |ui| {
            // the same shell and layout the popup wore, so the rows lay out as they did
            menu_shell(ui.style_mut());
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                // the card's own fade rides the `ui` opacity, which `shapes` carries
                // into the blur request as `presence`
                let opacity = ui.opacity();
                ui.multiply_opacity(panel);
                let out = glassed(ui, rect, radius, |ui| {
                    let clip = ui.clip_rect();
                    let row_opacity = ui.opacity();
                    ui.set_clip_rect(rect.intersect(clip));
                    ui.multiply_opacity(fade);
                    let out = contents(ui);
                    ui.set_clip_rect(clip);
                    ui.set_opacity(row_opacity);
                    out
                }, origin, scale);
                ui.set_opacity(opacity);
                out
            }).inner
        });
    ctx.request_repaint();
    Some(out.inner)
}

/// A `SubMenu`'s flyout — its row in a menu opens it — on the same glass as its parent.
/// The shell is stood down by style alone (`MenuConfig` takes no frame), the card painted
/// around the contents as in [`popup`].
pub fn sub_menu<R>(ui: &Ui, resp: &egui::Response, contents: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    // The parent menu's close policy rides along: a fresh config would stand it down
    // and flyouts would close on padding clicks their parent deliberately ignored.
    egui::containers::menu::SubMenu::new()
        .config(egui::containers::menu::MenuConfig::find(ui).style(menu_shell))
        .show(ui, resp, |ui| framed(ui, egui::Margin::same(crate::theme::MENU_INSET), &Material::menu(ambient(ui.ctx())), contents))
        .map(|r| r.inner)
}

/// The surface's shapes: real GPU blur where a provider is installed and blur is on,
/// prismglass's frosted film otherwise. An empty or fully transparent rect paints nothing.
fn shapes(ui: &Ui, rect: Rect, m: &Material) -> Vec<Shape> {
    if !rect.is_positive() || ui.opacity() <= 0.001 {
        return Vec::new();
    }
    let m = m.clone().resolved(rect);
    let ctx = ui.ctx();
    let tokens = tokens(&m);
    if m.blur > 0.1
        && blur_enabled()
        // A panel over the page's flat fill frosts one colour: the film over one
        // colour reads the same, and the grab pass is not free.
        && !(m.over_page && page_backdrop_flat())
        && let Some(p) = blur_provider(ctx)
    {
        // `presence` carries a fading surface's opacity to the GPU composite and the
        // grab pass; the tokens' `blur_radius` is already the material's.
        let req = BackdropRequest::from_tokens_with_mode(rect, &tokens, mode()).with_presence(ui.opacity());
        if let Some(s) = p.render_glass_surface(ui, egui::Id::NULL, &req) {
            return s;
        }
    }
    // The fallback frosts with shapes alone. It needs no fade of its own: the painter
    // already carries the surface's opacity into every shape it adds, and the provider
    // path above took it as `presence` instead.
    glass_surface_shapes_with_ctx(ctx, rect, &tokens)
}

fn mode() -> ThemeMode {
    if crate::theme::light() { ThemeMode::Light } else { ThemeMode::Dark }
}

/// The material as prismglass tokens. The hairline rim and the bevel's light run through
/// the theme's `glass()` and the chrome multiplier, so a preset tunes the whole system;
/// the ambient accent reaches only the prismatic tint, and only as far as the sheen
/// allows. Every surface takes the Liquid Glass edge — the machined 3D bevel of the
/// classic presets, 0.5's `EdgeStyle::Beveled` — not the flat Prism hairline: the fork's
/// glass was always the liquid one, and the island's rim reads as its lens.
fn tokens(m: &Material) -> GlassSurfaceTokens {
    let sheen = m.sheen * 0.5 * crate::theme::glass_multiplier().clamp(0.0, 2.0);
    GlassSurfaceTokens {
        tint: m.tint,
        // Vertical depth: the top catches the light a touch, the foot keeps the weight.
        gradient_top: crate::theme::lift(m.tint, 0.05),
        gradient_bottom: crate::theme::lift(m.tint, -0.05),
        border: crate::theme::glass(0.16 + 0.10 * m.sheen),
        specular_top: Color32::from_white_alpha((sheen * 140.0).round().clamp(0.0, 120.0) as u8),
        specular_accent: crate::theme::with_alpha(m.ambient, (sheen * 110.0).round().clamp(0.0, 110.0) / 255.0),
        inner_glow: Color32::from_white_alpha((sheen * 50.0).round().clamp(0.0, 50.0) as u8),
        // A dark halo behind the glass read as dirt, not depth — the surfaces sit on
        // their frost alone, and prismglass paints no shadow while both stand at NONE.
        shadow: egui::epaint::Shadow::NONE,
        contact_shadow: egui::epaint::Shadow::NONE,
        corner_radius: m.radius,
        blur_radius: m.blur,
        border_width: 1.0,
        prism_intensity: (0.30 * sheen).clamp(0.0, 1.0),
        vibrancy: 1.14,
        refraction_strength: (0.30 * sheen).clamp(0.0, 1.0),
        chromatic_dispersion: 0.12,
        grain_intensity: 0.02,
        // Real blur frosts for the film; the fallback carries its own weight, so it keeps
        // the tint's full alpha.
        blur_tint_alpha: 0.86,
        // The liquid look itself: the bevel's key light and bounce, not a flat hairline.
        edge: EdgeStyle::Beveled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Their springs, as the morph reads them: they rise from 0 to 1 (a hair past it,
    /// then back — the hero's character), and nothing between the stops runs away.
    #[test]
    fn the_morphs_springs_rise_and_settle() {
        for stops in [&SPRING_HERO, &SPRING_SOFT, &SPRING_CLOSE] {
            assert_eq!(spring(stops, 0.0), 0.0);
            assert_eq!(spring(stops, 1.0), 1.0);
            for i in 0..100 {
                let t = i as f32 / 99.0;
                let v = spring(stops, t);
                assert!((-0.01..1.03).contains(&v), "spring at {t}: {v}");
            }
        }
        // between two stops, a linear read
        assert!((spring(&SPRING_HERO, 0.5 / 60.0) - 0.0111 / 2.0).abs() < 1e-4);
        // the hero overshoots past 1 as it settles — its character, kept
        assert!(SPRING_HERO.iter().any(|&v| v > 1.0));
    }

    /// The morph's panel starts at the trigger's bounds and ends at the menu's own,
    /// the radius alongside; the close runs its own, shorter clock.
    #[test]
    fn the_panel_travels_between_the_trigger_and_its_own_bounds() {
        let s = Morph {
            anchor: Rect::from_min_size(egui::pos2(100.0, 100.0), vec2(30.0, 30.0)),
            anchor_r: 15.0,
            full: Rect::from_min_size(egui::pos2(100.0, 100.0), vec2(200.0, 160.0)),
            opened: 0.0,
            closing: None,
            close_from: None,
        };
        let (at_open, r) = morph_rect(&s, 0.0, false);
        assert_eq!(at_open, s.anchor);
        assert_eq!(r, 15.0);
        let (full, r) = morph_rect(&s, 100.0, false);
        assert_eq!(full, s.full);
        assert!((r - crate::theme::menu_radius()).abs() < 0.01);
        // the close collapses back, over its own clock: from where it stood, to the
        // trigger's own bounds and radius
        let (at_close, _) = morph_rect(&s, 0.0, true);
        assert_eq!(at_close, s.full);
        let (gone, r) = morph_rect(&s, 100.0, true);
        assert_eq!(gone, s.anchor);
        assert_eq!(r, 15.0);
    }

    /// A close that catches the panel mid-opening leaves from where it stood: the
    /// collapse interpolates the captured geometry down to the trigger, never
    /// through the full bounds the panel never reached.
    #[test]
    fn an_interrupted_close_collapses_from_the_captured_geometry() {
        let anchor = Rect::from_min_size(egui::pos2(100.0, 100.0), vec2(30.0, 30.0));
        let full = Rect::from_min_size(egui::pos2(100.0, 100.0), vec2(200.0, 160.0));
        // where a panel caught early in its opening stands: partway out, radius between
        let mid = Rect::from_min_size(egui::pos2(100.0, 100.0), vec2(72.5, 62.5));
        let mid_r = 15.0 + (crate::theme::menu_radius() - 15.0) * 0.5;
        let s = Morph {
            anchor,
            anchor_r: 15.0,
            full,
            opened: 0.0,
            closing: Some(0.0),
            close_from: Some((mid, mid_r)),
        };
        let (at_close, r) = morph_rect(&s, 0.0, true);
        assert_eq!(at_close, mid, "the collapse starts where the panel stood");
        assert_eq!(r, mid_r);
        let (gone, r) = morph_rect(&s, 100.0, true);
        assert_eq!(gone, anchor);
        assert_eq!(r, 15.0);
        // it never swells to the menu's own bounds on the way down
        for i in 0..=50 {
            let (rect, _) = morph_rect(&s, i as f64 / 60.0, true);
            assert!(rect.width() <= mid.width() + 1e-3 && rect.height() <= mid.height() + 1e-3, "the collapse stays under the captured size");
        }
    }

    /// The morph scales about the corner the panel sits on the trigger: a menu
    /// below a button grows from the button's own top-left, one above it from the
    /// bottom-left; a pointer's menu from the point itself.
    #[test]
    fn the_rows_scale_about_the_anchored_corner() {
        let anchor = Rect::from_min_size(egui::pos2(100.0, 100.0), vec2(30.0, 30.0));
        let below = Rect::from_min_size(egui::pos2(100.0, 130.0), vec2(200.0, 160.0));
        assert_eq!(morph_origin(anchor, below), egui::pos2(100.0, 130.0));
        let above = Rect::from_min_size(egui::pos2(100.0, -30.0), vec2(200.0, 130.0));
        assert_eq!(morph_origin(anchor, above), egui::pos2(100.0, 100.0));
        let point = Rect::from_min_size(egui::pos2(300.0, 300.0), vec2(0.0, 0.0));
        assert_eq!(morph_origin(point, below), egui::pos2(300.0, 300.0));
        // a button's radius is its own roundness, capped at 16; a pointer's is 10
        assert_eq!(anchor_radius(anchor), 15.0);
        assert_eq!(anchor_radius(Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(400.0, 56.0))), 16.0);
        assert_eq!(anchor_radius(point), 10.0);
    }

    /// A surface never blurs past what the GPU pass carries, whatever a preset asks for.
    #[test]
    fn blur_stays_within_the_gpu_pass() {
        assert_eq!(m_blur(30.0), 30.0);
        assert_eq!(m_blur(400.0), MAX_BLUR);
    }

    /// Only the panels beside the page (the sidebar, the queue drawer) float over the
    /// page background alone; the island, the dialogs and the cards have content under
    /// them and keep their grab even where the page behind is flat.
    #[test]
    fn only_the_panels_stand_over_the_page_background() {
        assert!(Material::panel(Color32::BLACK, 0.5, 0.0).over_page);
        assert!(!Material::island(Color32::BLACK, 20.0).over_page);
        assert!(!Material::dialog(Color32::BLACK).over_page);
        assert!(!Material::card(Color32::BLACK).over_page);
        assert!(!Material::menu(Color32::BLACK).over_page);
    }

    /// Liquid for everything: every material the app builds takes the Liquid Glass
    /// bevel, so a surface someone forgets to carry through a future preset shows up
    /// here rather than as a flat hairline in the UI.
    #[test]
    fn every_material_wears_the_liquid_bevel() {
        let ambient = Color32::BLACK;
        for m in [
            Material::island(ambient, 20.0),
            Material::panel(ambient, 0.5, 0.0),
            Material::dialog(ambient),
            Material::card(ambient),
            Material::menu(ambient),
        ] {
            assert_eq!(tokens(&m).edge, EdgeStyle::Beveled);
        }
        // A card asked to take a menu's radius keeps the liquid edge with it.
        assert_eq!(tokens(&Material::card(ambient).at_radius(12.0)).edge, EdgeStyle::Beveled);
        // The blur-less capsule (the mini player over a transparent window) keeps it too.
        assert_eq!(tokens(&Material::card(ambient).without_blur()).edge, EdgeStyle::Beveled);
    }

    /// The mechanism [`framed`] relies on: a slot reserved ahead of the content keeps its
    /// place when it's filled later, so glass laid down once the frame has measured
    /// itself still paints behind everything the content drew meanwhile.
    #[test]
    fn a_reserved_slot_stays_ahead_of_shapes_drawn_after_it() {
        let ctx = egui::Context::default();
        let out = ctx.run_ui(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let at = ui.painter().add(egui::Shape::Noop);
                ui.painter().rect_filled(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(50.0, 50.0)), 0.0, Color32::BLUE);
                ui.painter().set(at, egui::Shape::rect_filled(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(220.0, 220.0)), 0.0, Color32::RED));
            });
        });
        let at = |w: f32| out.shapes.iter().position(|c| matches!(&c.shape, egui::Shape::Rect(r) if r.rect.width() == w));
        let (glass, content) = (at(220.0), at(50.0));
        assert!(matches!((glass, content), (Some(g), Some(c)) if g < c), "the filled slot paints before the content's shape");
        out.drop_without_applying_deltas();
    }
}
