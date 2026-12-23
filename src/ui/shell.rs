//! App chrome: background, sidebar, top bar, player bar, queue drawer, toasts.

use egui::{Align2, Color32, Pos2, Rect, Sense, Ui, Vec2, pos2, vec2};

use super::glass;
use super::row_drag;
use super::widgets::{self, icon_at, icon_button, named, paint_cover, text_at};
use super::{Action, App, LibTab, NpTab, Page, Repeat, fmt_time, glyphs};
use super::lists::LIKED_MUSIC;
use crate::backend::Req;
use crate::link::{self, Link};
use crate::model::Target;
use crate::shader::Params;
use crate::theme::{self, icon};

// ------------------------------------------------------------------ background

/// Vertical gradient (top colour → bottom colour) over `rect`.
pub fn vgradient(painter: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    gradient(painter, rect, [top, top, bottom, bottom]);
}

/// Horizontal gradient (left colour → right colour) over `rect`.
pub fn hgradient(painter: &egui::Painter, rect: Rect, left: Color32, right: Color32) {
    gradient(painter, rect, [left, right, left, right]);
}

/// Corner colours: left top, right top, left bottom, right bottom.
fn gradient(painter: &egui::Painter, rect: Rect, c: [Color32; 4]) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), c[0]);
    mesh.colored_vertex(rect.right_top(), c[1]);
    mesh.colored_vertex(rect.left_bottom(), c[2]);
    mesh.colored_vertex(rect.right_bottom(), c[3]);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(egui::Shape::mesh(mesh));
}

/// `vgradient` along a smoothstep, so it has no visible start or end. Carried by the
/// "Most replayed" graph's shade (ytm-rs ffe10629); the rest of the fork's gradients
/// never minded the seam.
pub fn smooth_vgradient(painter: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    const ROWS: usize = 12;
    let mut mesh = egui::Mesh::default();
    for i in 0..=ROWS {
        let t = i as f32 / ROWS as f32;
        let c = top.lerp_to_gamma(bottom, t * t * (3.0 - 2.0 * t));
        let y = egui::lerp(rect.top()..=rect.bottom(), t);
        mesh.colored_vertex(pos2(rect.left(), y), c);
        mesh.colored_vertex(pos2(rect.right(), y), c);
        if i > 0 {
            let at = (i * 2) as u32;
            mesh.add_triangle(at - 2, at - 1, at);
            mesh.add_triangle(at - 1, at + 1, at);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// The background mode browse pages use: the theme's own choice, else whatever now
/// playing uses.
fn page_mode(look: &crate::preset::Preset) -> crate::preset::BgMode {
    use crate::preset::{BgMode, PageBg};
    match look.app.page_bg {
        PageBg::Same => look.background.mode,
        PageBg::Static => BgMode::CoverStatic,
        PageBg::Accent => BgMode::AccentGradient,
        PageBg::Solid => BgMode::Solid,
    }
}

/// Whether the pages move on their own while a song plays, beyond its progress line
/// and time: a drifting or music-swelling background — the animated pass over the art a
/// page that wears it runs. Without it, browsing needs far fewer frames (`App::update`).
pub fn browse_moves(app: &App) -> bool {
    use crate::preset::BgMode;
    let look = app.look();
    let b = &look.background;
    let mode = page_mode(look);
    // As `background` paints it: the art pass runs only over a page that wears it, and
    // never under "disable heavy blur".
    if app.bg.is_none() || app.disable_blur || !app.page_wears_art() || !matches!(mode, BgMode::Kawarp | BgMode::CoverStatic | BgMode::CoverFullbleed) {
        return false;
    }
    // As `background` moves it: the shader's clock, or the art swelling with the music
    // (a Static page is still, so the swell doesn't move it either).
    let drifts = app.anim_bg && matches!(b.mode, BgMode::Kawarp | BgMode::CoverFullbleed) && b.speed > 0.0;
    drifts || (app.reactive_bg && b.reactive > 0.0 && mode != BgMode::CoverStatic)
}

/// `only`: paint just this part (the rest is covered by now playing).
/// The background's flat colour, under its art and gradients.
pub fn base_color(app: &App) -> Color32 {
    app.look().solid()
}

pub fn background(app: &mut App, ui: &mut Ui, screen: Rect, now: f64, only: Option<Rect>) {
    use crate::preset::BgMode;
    let dt = (now - app.last_frame).clamp(0.0, 0.1);
    app.last_frame = now;
    let look = app.look();
    let b = &look.background;
    let mode = page_mode(look);
    // Light pages are the art at full strength under a white wash, a pale tint of the cover.
    let light = theme::light();
    let dim = if light { 1.0 } else { look.app.page_dim.unwrap_or(b.page_dim).clamp(0.02, 1.0) };
    // Now playing animates the shader itself, so keep the clock running for it too.
    let animated = matches!(b.mode, BgMode::Kawarp | BgMode::CoverFullbleed) && b.speed > 0.0;
    let moving = app.anim_bg && animated && app.playing();
    if moving {
        app.bg_time += dt * b.speed as f64;
    }
    let painter = match only {
        Some(r) => ui.painter().with_clip_rect(r),
        None => ui.painter().clone(),
    };
    let art = matches!(mode, BgMode::Kawarp | BgMode::CoverStatic | BgMode::CoverFullbleed);
    // Home, search and the rest wear the idle backdrop — colours that never change —
    // so the animated pass over them redraws the same picture every frame (and llvmpipe
    // with weak GPUs pays for it). Those pages stand on a flat fill instead; the panels
    // over it are told the same, so their frost has nothing to grab (glass.rs).
    let flat = art && !app.page_wears_art();
    glass::set_page_backdrop_flat(flat);
    let bg = app.bg.as_ref().filter(|_| art && !flat && !app.disable_blur);
    // The art is drawn opaque over all of it (alpha 1), and the flat branch fills the
    // whole screen itself: the base colour would never show under either.
    if bg.is_none() && !flat {
        painter.rect_filled(screen, 0.0, base_color(app));
    }
    if let Some(bg) = bg {
        let blend = theme::ease_in_out(((now - app.art_changed) / 1.4) as f32);
        if blend < 1.0 {
            // The crossfade to new art finishes even while paused.
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
        let level = if app.reactive_bg && app.playing() { app.audio.status.level() * b.reactive } else { 0.0 };
        let still = mode == BgMode::CoverStatic;
        bg.paint(
            &painter,
            screen,
            Params {
                time: app.bg_time as f32,
                blend,
                intensity: if still { 0.0 } else { b.intensity * 0.9 },
                saturation: b.saturation * 0.9,
                dim,
                scale: (b.scale - 0.08).max(1.0) + if still { 0.0 } else { level.min(0.5) * 0.08 },
            },
        );
    } else if flat {
        // The static page: black where the dark pages draw, the theme's own floor
        // where the light ones do. No art, no gradient, nothing moving.
        painter.rect_filled(screen, 0.0, if light { look.solid() } else { Color32::BLACK });
    } else if mode == BgMode::Solid {
        // Plain colour: nothing over it.
    } else {
        vgradient(&painter, screen, theme::with_alpha(app.accent_color(), 0.18 * dim / 0.5), look.solid());
    }
    if light {
        painter.rect_filled(screen, 0.0, Color32::from_white_alpha(212));
    } else if mode != BgMode::Solid {
        // Keep text readable: darken toward the bottom and under the sidebar. A gentler
        // curve than the flat washes of the old theme — the glass surfaces carry their
        // own contrast now, so the background can afford to stay luminous instead of
        // sinking to black at the foot of the window.
        vgradient(&painter, screen, theme::shade(0.06), theme::shade(0.42));
    }
}

/// The page background's colour at one screen line (`fy`, 0–1 down the screen): the
/// art the background wears ([`App::worn_art`]) sampled where the shader paints it,
/// under the page's own darkening wash — the colour a full-bleed header ends on when
/// it melts into the page, so the blend follows the background's colours instead of
/// sitting as a black band over it. Where no art is up (nothing wearing art, blur
/// off, a Solid theme), what the fallback paints instead.
pub fn page_line_color(app: &App, fy: f32) -> Color32 {
    use crate::preset::BgMode;
    let look = app.look();
    let b = &look.background;
    let mode = page_mode(look);
    if mode == BgMode::Solid {
        // Plain colour: nothing over it, so nothing to melt into.
        return base_color(app);
    }
    let light = theme::light();
    let dim = if light { 1.0 } else { look.app.page_dim.unwrap_or(b.page_dim).clamp(0.02, 1.0) };
    // A translucent fill composited over the opaque colour under it (premultiplied).
    let over = |src: Color32, dst: Color32| {
        let k = (255 - src.a()) as u32;
        let ch = |s: u8, d: u8| (s as u32 + d as u32 * k / 255).min(255) as u8;
        Color32::from_rgba_premultiplied(ch(src.r(), dst.r()), ch(src.g(), dst.g()), ch(src.b(), dst.b()), 255)
    };
    let art = matches!(mode, BgMode::Kawarp | BgMode::CoverStatic | BgMode::CoverFullbleed);
    // The same flat fill [`background`] paints where no page wears art, so the melt
    // lands on the colour the page really shows.
    let flat = art && !app.page_wears_art();
    let mut c = if flat {
        if light { look.solid() } else { Color32::BLACK }
    } else if art
        && !app.disable_blur
        && app.bg.is_some()
        && let Some(a) = app.worn_art()
    {
        // The shader stretches the 64×64 art over the screen, zoomed by `scale` about
        // the centre, so one screen line lands on one band of it. Its warp moves a
        // pixel's sample, not a whole line's average, and the crossfade in and out of
        // a track lands on the current art soon enough.
        let scale = (b.scale - 0.08).max(1.0);
        let side = crate::art::SIZE as usize;
        let row = (((fy + 0.5 * (scale - 1.0)) / scale).clamp(0.0, 1.0) * side as f32) as usize;
        let row = row.min(side - 1);
        let band = &a.rgba[row * side * 4..(row + 1) * side * 4];
        let pixels = band.as_chunks::<4>().0;
        let (mut r, mut g, mut bl) = (0.0f32, 0.0f32, 0.0f32);
        for p in pixels {
            r += p[0] as f32;
            g += p[1] as f32;
            bl += p[2] as f32;
        }
        let n = pixels.len() as f32;
        let (r, g, bl) = (r / n, g / n, bl / n);
        // The shader's own transforms on the sampled colour: its vignette (one line's
        // mean square offset from the screen's centre), the saturation and the dim.
        let v = 1.0 - (1.0 / 12.0 + (fy - 0.5) * (fy - 0.5)) * 0.3;
        let gray = 0.299 * r + 0.587 * g + 0.114 * bl;
        let sat = (b.saturation * 0.9).clamp(0.0, 1.0);
        let mix = |ch: f32| (gray + (ch - gray) * sat) * v * dim;
        Color32::from_rgb(mix(r) as u8, mix(g) as u8, mix(bl) as u8)
    } else {
        // The flat gradient the background paints without the shader: the accent wash
        // fading into the theme's solid, over the base.
        let top = theme::with_alpha(app.accent_color(), 0.18 * dim / 0.5);
        over(theme::lerp_color(top, look.solid(), fy), base_color(app))
    };
    // The wash over everything the background paints: white in light pages, the
    // darkening toward the screen's foot in dark ones.
    if light {
        c = theme::lerp_color(c, Color32::WHITE, 212.0 / 255.0);
    } else {
        c = theme::lerp_color(c, Color32::BLACK, 0.06 + (0.42 - 0.06) * fy);
    }
    c
}

// ------------------------------------------------------------------ sidebar

/// How the theme draws nav items.
#[derive(Clone, Copy)]
struct NavLook {
    style: crate::preset::NavStyle,
    radius: f32,
    accent: Color32,
}

impl NavLook {
    fn of(app: &App) -> Self {
        Self { style: app.look().app.nav, radius: (app.look().chrome.radius * 0.6).clamp(4.0, 16.0), accent: app.accent_color() }
    }
}

/// A nav item's background in the theme's nav style; returns its icon colour.
/// `h` and `s` are the hover and selected animations (0..1).
fn nav_bg(ui: &Ui, look: NavLook, rect: Rect, h: f32, s: f32) -> Color32 {
    use crate::preset::NavStyle;
    let (nav_r, accent) = (look.radius, look.accent);
    let icon_fg = theme::lerp_color(theme::text_dim(), theme::text(), (h + s).min(1.0));
    match look.style {
        NavStyle::Pill => {
            ui.painter().rect_filled(rect, nav_r, theme::glass(0.05 * h + 0.10 * s));
            icon_fg
        }
        NavStyle::Accent => {
            ui.painter().rect_filled(rect, nav_r, theme::glass(0.05 * h));
            ui.painter().rect_filled(rect, nav_r, theme::with_alpha(accent, 0.22 * s));
            theme::lerp_color(icon_fg, accent, s)
        }
        NavStyle::Bar => {
            ui.painter().rect_filled(rect, nav_r, theme::glass(0.05 * h));
            let bar = Rect::from_center_size(pos2(rect.left() + 2.0, rect.center().y), vec2(3.0, 20.0 * s));
            ui.painter().rect_filled(bar, 2.0, accent);
            icon_fg
        }
    }
}

/// A pinned playlist's pin leans over, like one stuck in a board.
const PIN_TILT: f32 = 45.0;

/// Where a sidebar playlist's cover play button answers: a square in the cover's middle,
/// clear of its rim, so a click on the rest of the cover still opens the playlist (#633).
fn cover_play_rect(cover: Rect) -> Rect {
    let side = (cover.width().min(cover.height()) - 10.0).clamp(0.0, 26.0);
    Rect::from_center_size(cover.center(), Vec2::splat(side))
}

/// A sidebar playlist row's right-click menu: pin or unpin it, or hide it from the
/// sidebar. The cover's play button has it too, so a right-click there is the same.
fn playlist_row_menu(resp: &egui::Response, id: &str, pinned: bool, actions: &mut Vec<Action>, hide: &mut Option<String>) {
    glass::popup(egui::Popup::context_menu(resp), |ui| {
        ui.set_min_width(190.0);
        if ui.button(if pinned { tr!("widget-unpin-playlist") } else { tr!("widget-pin-playlist") }).clicked() {
            actions.push(Action::Pin(id.to_owned(), !pinned));
            ui.close();
        }
        if ui.button(tr!("widget-hide-from-sidebar")).clicked() {
            *hide = Some(id.to_owned());
            ui.close();
        }
    });
}

/// Sidebar width expanded and collapsed to an icon rail (points).
pub const SIDEBAR_W: f32 = 236.0;
pub const RAIL_W: f32 = 76.0;

/// The rail's width: the panel's own, or wider where the window buttons sit over its
/// top (macOS), so its edge doesn't run up against them.
pub fn rail_w() -> f32 {
    RAIL_W.max(super::titlebar::rail_min())
}

/// How collapsed the sidebar is, 0 (full) to 1 (icon rail), eased over the toggle.
pub fn sidebar_collapse(app: &App, ctx: &egui::Context) -> f32 {
    let t = ctx.animate_bool_with_time(egui::Id::unique("sidebar-collapse"), app.sidebar_collapsed, 0.28 * theme::speed());
    // Ease in-out: starts and lands gently in both directions.
    t * t * (3.0 - 2.0 * t)
}

/// One of the two chevrons that walk the page history, drawn into `rect` on the logo's
/// line: right-aligned there when the sidebar is expanded, centred in the rail when it
/// has collapsed (the logo has faded out by then). `enabled` dims a chevron whose
/// direction has no pages to go to.
fn history_button(ui: &mut Ui, rect: Rect, glyph: char, name: &str, enabled: bool) -> bool {
    let resp = ui.interact(rect, egui::Id::unique("sidebar-history").with(name), Sense::click());
    let resp = named(resp, name);
    let resp = if enabled { resp.on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let h = if enabled { theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15) } else { 0.0 };
    if h > 0.0 {
        ui.painter().circle_filled(rect.center(), 11.0, theme::glass(0.10 * h));
    }
    let ink = if enabled { theme::lerp_color(theme::text_dim(), theme::text(), h) } else { theme::with_alpha(theme::text_dim(), 0.45) };
    icon_at(ui, rect.center(), glyph, 16.0, ink);
    resp.clicked()
}

/// One layout for both states, so collapsing animates: the panel narrows while icons
/// and covers keep their column (24 pt from the left) and the labels fade and clip.
pub fn sidebar(app: &mut App, ui: &mut Ui) {
    const ICON_X: f32 = 24.0;
    let t = sidebar_collapse(app, ui.ctx());
    let collapsed = app.sidebar_collapsed;
    // Labels fade out over the first two thirds of collapsing (and back in late).
    let a = ((1.0 - t) * 1.5 - 0.5).clamp(0.0, 1.0);
    // Content width when expanded: text keeps its truncation while the panel narrows.
    let w = ui.available_width();
    let full_w = w + (SIDEBAR_W - rail_w()) * t;
    // The icons sit `ICON_X` in, which centres them on the rail; a rail made wider (to
    // clear macOS's window buttons) moves them over by half what it added, as it
    // collapses.
    let shift = (rail_w() - RAIL_W).max(0.0) / 2.0 * t;
    let icon_x = ICON_X + shift;

    // Logo, with the page history on its line. The chevron pair is placed by hand rather
    // than laid out after the logo, so it can end up centred in the rail: it hugs the
    // content's right edge when expanded (as flow layout gave it) and slides left as the
    // panel narrows, landing in the middle of the collapsed rail, where the logo has
    // faded out to make room. Laid out after the logo instead, both chevrons would end
    // up past the rail's edge, the forward one entirely outside it.
    let row_top = ui.cursor().top();
    let row_left = ui.cursor().left();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(8.0 + shift);
        let (r, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
        app_logo(ui, r, theme::with_alpha(Color32::WHITE, a), "bitchord-logomark", LOGOMARK);
        let resp = named(resp, tr!("settings-home"));
        let resp = if collapsed { resp } else { resp.on_hover_cursor(egui::CursorIcon::PointingHand) };
        if resp.clicked() && !collapsed {
            app.actions.push(Action::Go(Page::Home));
        }
    });
    // Two 22 pt chevrons and the 4 pt gap between them.
    const PAIR_W: f32 = 48.0;
    let right_x = full_w - PAIR_W;
    let centre_x = ((w - PAIR_W) / 2.0).max(0.0);
    let pair_x = right_x + (centre_x - right_x) * t;
    let pair_y = row_top + 5.0;
    let back_r = Rect::from_min_size(pos2(row_left + pair_x, pair_y), Vec2::splat(22.0));
    let fwd_r = Rect::from_min_size(pos2(back_r.right() + 4.0, pair_y), Vec2::splat(22.0));
    // Back also closes the now-playing overlay, so it's live whenever that is open.
    let (can_back, can_forward) = (app.np_open || !app.back.is_empty(), !app.forward.is_empty());
    if history_button(ui, back_r, icon::CHEVRON_LEFT, tr!("nav-back"), can_back) {
        app.nav_back(ui.ctx());
    }
    if history_button(ui, fwd_r, icon::CHEVRON_RIGHT, tr!("nav-forward"), can_forward) {
        app.nav_forward();
    }
    ui.add_space(14.0);

    let mut go_to: Option<Page> = None;
    let look = NavLook::of(app);
    let nav = |ui: &mut Ui, glyph: &'static [u8], size: f32, label: &str, page: Page, selected: bool, go_to: &mut Option<Page>| {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
        let mut resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
        if collapsed {
            resp = resp.on_hover_text(label);
        }
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
        let s = theme::anim_bool(ui.ctx(), resp.id.with("s"), selected, 0.2);
        let icon_fg = nav_bg(ui, look, rect, h, s);
        glyphs::draw(ui, pos2(rect.left() + icon_x, rect.center().y), size, glyph, icon_fg);
        if a > 0.0 {
            let fg = theme::lerp_color(theme::text_dim(), theme::text(), (h + s).min(1.0));
            let font = if selected { theme::semibold(15.0) } else { theme::regular(15.0) };
            ui.painter().text(pos2(rect.left() + 48.0, rect.center().y), Align2::LEFT_CENTER, label, font, theme::with_alpha(fg, a));
        }
        if resp.clicked() {
            *go_to = Some(page);
        }
    };
    let p = app.page.clone();
    const APPLE: f32 = glyphs::APPLE_GLYPH;
    const LUCIDE: f32 = glyphs::LUCIDE_GLYPH;
    nav(ui, glyphs::SEARCH, APPLE, "Search", Page::Search(String::new()), matches!(p, Page::Search(_)), &mut go_to);
    nav(ui, glyphs::HOME, APPLE, "Home", Page::Home, p == Page::Home, &mut go_to);
    nav(ui, glyphs::EXPLORE, APPLE, "New", Page::New, matches!(p, Page::New | Page::NewReleases | Page::Mood(_)), &mut go_to);
    nav(ui, glyphs::LIBRARY, APPLE, tr!("nav-library"), Page::Library(LibTab::Playlists), matches!(p, Page::Library(_)), &mut go_to);
    nav(ui, glyphs::DOWNLOAD, APPLE, "Downloads", Page::Downloads, p == Page::Downloads, &mut go_to);

    ui.add_space(14.0);
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0.0, theme::glass(0.08));
    ui.add_space(14.0 - 4.0 * t);

    // Playlists that appeared since the order was last changed join it at the end, so a
    // drag can place any of them.
    if let Some(l) = &app.library {
        for c in &l.playlists {
            if let Target::Playlist(id) = &c.target
                && !app.playlist_order.contains(id)
            {
                app.playlist_order.push(id.clone());
            }
        }
    }
    // Drag-to-reorder and right-click-to-hide results, applied once the rows are done.
    let mut reorder: Option<(String, String)> = None;
    let mut hide: Option<String> = None;
    let drag_key = egui::Id::unique("sidebar-pl-drag");

    let transferring = super::transfer::sidebar_visible(app, ui.input(|i| i.time));
    // A downloaded update (Restart), or for a packaged copy a new one that's out (its notes).
    let (ready, available) = match app.updater.as_ref().map(|u| u.state()) {
        Some(crate::update::State::Ready { version, .. }) => (Some(version), false),
        Some(crate::update::State::Available { version, .. }) => (Some(version), true),
        _ => (None, false),
    };
    // Settings' 42 pt row, 8 pt of clearance above it, the divider on top of that, then
    // the transfer card and the update's: the list ends above them rather than run under
    // them. Each card is 6 pt and the gap egui leaves below its row, then the card: the
    // transfer's 58, the update's 52.
    let card_h = |h: f32| 6.0 + ui.spacing().item_spacing.y + h;
    // The divider's line and the 8 pt either side of it, with the gap egui leaves below it.
    let divider_h = 1.0 + 16.0 + ui.spacing().item_spacing.y;
    let bottom_h = 42.0 + 8.0 + divider_h + if transferring { card_h(58.0) } else { 0.0 } + if ready.is_some() { card_h(52.0) } else { 0.0 };
    let list_h = (ui.available_height() - bottom_h).max(0.0);
    let bars = if t > 0.0 { egui::scroll_area::ScrollBarVisibility::AlwaysHidden } else { egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded };
    ui.allocate_ui(vec2(ui.available_width(), list_h), |ui| {
        if !app.logged_in {
            // The Library page asks itself (all but Uploads, which needs no account): two
            // prompts side by side would be one too many.
            if matches!(&p, Page::Library(tab) if *tab != LibTab::Uploads) {
                return;
            }
            // In a low window it scrolls, as the playlists do, rather than run under Settings: no
            // taller than the room left (a scroll area is 64 pt at least, unless told otherwise).
            // The note and the rail's icon scroll apart: the note's offset would clip the icon.
            egui::ScrollArea::vertical().id_salt(("sidebar-sign-in", t < 0.5)).auto_shrink(false).min_scrolled_height(0.0).scroll_bar_visibility(bars).show(ui, |ui| {
                // Too wide to squeeze: cross-fade the message and the rail's icon.
                if t < 0.5 {
                    ui.multiply_opacity(1.0 - 2.0 * t);
                    ui.label(egui::RichText::new(tr!("nav-sign-in-playlists")).color(theme::text_dim()));
                    ui.add_space(8.0);
                    if widgets::pill(ui, tr!("nav-sign-in"), None, false).clicked() {
                        app.start_sign_in(ui.ctx());
                    }
                } else {
                    ui.multiply_opacity(2.0 * t - 1.0);
                    nav(ui, glyphs::PERSON_CIRCLE, LUCIDE, tr!("nav-sign-in"), Page::Settings, false, &mut go_to);
                }
            });
            return;
        }
        // No room for the heading either: nothing, rather than a heading under Settings.
        if list_h < 20.0 * (1.0 - t) + ui.spacing().item_spacing.y {
            return;
        }
        // The heading folds away with the labels.
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0 * (1.0 - t)), Sense::hover());
        if a > 0.0 {
            ui.painter().text(head.left_top() + vec2(8.0, 0.0), Align2::LEFT_TOP, "PLAYLISTS", theme::semibold(11.0), theme::with_alpha(theme::text_faint(), a));
            // A + at the heading's right end starts a new playlist, as the Library page's
            // pill does. Not on the rail: the heading is gone there, and this rect isn't.
            if !collapsed {
                let plus = Rect::from_center_size(pos2(head.right() - 10.0, head.top() + 7.0), Vec2::splat(22.0));
                let resp = named(ui.interact(plus, ui.scope_id().with("new-playlist"), Sense::click()), tr!("ui-new-playlist")).on_hover_text(tr!("ui-new-playlist")).on_hover_cursor(egui::CursorIcon::PointingHand);
                let color = if resp.hovered() { theme::text() } else { theme::text_faint() };
                let stroke = egui::Stroke::new(1.6, theme::with_alpha(color, a));
                ui.painter().line_segment([plus.center() - vec2(6.0, 0.0), plus.center() + vec2(6.0, 0.0)], stroke);
                ui.painter().line_segment([plus.center() - vec2(0.0, 6.0), plus.center() + vec2(0.0, 6.0)], stroke);
                if resp.clicked() {
                    app.actions.push(Action::NewPlaylist(Vec::new()));
                }
            }
        }
        // No taller than the room left, however low the window.
        egui::ScrollArea::vertical().id_salt("sidebar-pl").auto_shrink(false).min_scrolled_height(0.0).scroll_bar_visibility(bars).show(ui, |ui| {
            // Last launch's list until the library arrives.
            let Some(playlists) = app.library.as_ref().map(|l| &l.playlists).or(app.sidebar_cache.as_ref()) else {
                // The spinner animates every frame: give up on a request that never answered.
                if app.library_requested.elapsed() < std::time::Duration::from_secs(20) {
                    ui.horizontal(|ui| {
                        ui.add_space(icon_x - 8.0);
                        ui.spinner();
                    });
                } else if t < 0.5 {
                    ui.multiply_opacity(1.0 - 2.0 * t);
                    ui.label(egui::RichText::new(tr!("nav-playlists-failed")).color(theme::text_dim()));
                    ui.add_space(8.0);
                    if widgets::pill(ui, tr!("ui-try-again"), None, false).clicked() {
                        app.request_library();
                    }
                }
                return;
            };
            let mut visible: Vec<&crate::model::Card> = playlists
                .iter()
                .filter(|c| !matches!(&c.target, Target::Playlist(id) if app.hidden_playlists.contains(id)))
                .collect();
            visible.sort_by_key(|c| match &c.target {
                Target::Playlist(id) => app.playlist_order.iter().position(|x| x == id).unwrap_or(usize::MAX),
                _ => usize::MAX,
            });
            // Pinned playlists come first, last pinned on top, over the manual order.
            visible.sort_by_key(|c| match &c.target {
                Target::Playlist(id) => app.pinned.iter().position(|p| p == id).unwrap_or(usize::MAX),
                _ => usize::MAX,
            });
            let dragging: Option<String> = ui.data(|d| d.get_temp(drag_key));
            let down = ui.input(|i| i.pointer.any_down());
            let pointer = ui.input(|i| i.pointer.interact_pos());
            // A song dragged out of a list goes into the playlist it's let go on: your own
            // playlists (the ones "Add to playlist" offers) and Liked Music.
            let accent = app.accent_color();
            row_drag::scroll_targets(ui, &app.row_drag);
            let mut song_dropped = None;
            for c in &visible {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click_and_drag());
                let id = match &c.target {
                    Target::Playlist(id) => id.clone(),
                    _ => continue,
                };
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                // A song held over this playlist, or let go on it.
                let takes = id.starts_with("PL") || id == LIKED_MUSIC;
                let over = if takes { row_drag::target(ui, &mut app.row_drag, rect) } else { None };
                if let Some(row_drag::Over::Dropped(t)) = &over {
                    song_dropped = Some((id.clone(), t.clone()));
                }
                let is_dragged = dragging.as_deref() == Some(id.as_str());
                let mut resp = named(resp, &c.title).on_hover_cursor(if is_dragged { egui::CursorIcon::Grabbing } else { egui::CursorIcon::PointingHand });
                if collapsed {
                    resp = resp.on_hover_text(&c.title);
                }
                if resp.drag_started() {
                    ui.data_mut(|d| d.insert_temp(drag_key, id.clone()));
                }
                if let Some(did) = &dragging
                    && did != &id
                    && down
                    && pointer.is_some_and(|p| rect.contains(p))
                {
                    reorder = Some((did.clone(), id.clone()));
                }
                let selected = matches!(&c.target, Target::Playlist(id) if app.page == Page::Playlist(id.clone()));
                let pinned = app.pinned.contains(&id);
                let img = Rect::from_center_size(pos2(rect.left() + icon_x, rect.center().y), Vec2::splat(36.0));
                // A click on the cover's middle plays the playlist without opening it (#633),
                // as a card's cover does; the row itself still opens it everywhere else.
                let play = (a > 0.0).then(|| cover_play_rect(img)).map(|at| {
                    let name = format!("{} {}", tr!("ui-play"), c.title);
                    let resp = named(ui.interact(at, ui.scope_id().with(("sidebar-play", &id)), Sense::click()), &name);
                    playlist_row_menu(&resp, &id, pinned, &mut app.actions, &mut hide);
                    resp.on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand)
                });
                let play_hovered = play.as_ref().is_some_and(|r| r.hovered());
                let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || play_hovered, 0.15);
                let play_on = if play.is_some() { theme::anim_bool(ui.ctx(), resp.id.with("play"), resp.hovered() || play_hovered, 0.12) } else { 0.0 };
                let lift = if is_dragged { 0.10 } else { 0.0 };
                ui.painter().rect_filled(rect, theme::corner(8.0), theme::glass(0.05 * h + if selected { 0.08 } else { 0.0 } + lift));
                if matches!(over, Some(row_drag::Over::Held)) {
                    ui.painter().rect_filled(rect, theme::corner(8.0), theme::with_alpha(accent, 0.18));
                    ui.painter().rect_stroke(rect, theme::corner(8.0), egui::Stroke::new(1.5, accent), egui::StrokeKind::Inside);
                }
                paint_cover(ui, img, &c.thumbs, theme::thumb_radius(), 1.0);
                // Its play button's scrim, under the downloaded veil and the pin so both stay
                // readable; the triangle rides on top of them.
                if play_on > 0.0 {
                    ui.painter().rect_filled(img, theme::thumb_radius(), theme::shade(0.45 * play_on));
                }
                if let Target::Album(id) | Target::Playlist(id) = &c.target {
                    widgets::download_veil(ui, img, theme::thumb_radius(), id);
                }
                // Pinned: a badge on the cover's corner.
                if pinned {
                    let at = img.right_bottom() - vec2(1.0, 1.0);
                    ui.painter().circle_filled(at, 8.0, theme::shade(0.8));
                    widgets::icon_turned(ui, at, icon::PIN, 10.0, Color32::WHITE, PIN_TILT);
                }
                if play_on > 0.0 {
                    widgets::play_triangle(ui, img.center(), 7.0, theme::with_alpha(Color32::WHITE, play_on));
                }
                if a > 0.0 {
                    let w = full_w - 58.0;
                    // The one the queue was started from, while it plays from it: in the
                    // accent, as the playing song's row is.
                    let title_col = if widgets::active_state(ui, &c.target).is_some() { accent } else { theme::text() };
                    text_at(ui, pos2(img.right() + 10.0, rect.top() + 7.0), &c.title, theme::semibold(13.5), theme::with_alpha(title_col, a), w);
                    text_at(ui, pos2(img.right() + 10.0, rect.top() + 26.0), &c.subtitle, theme::regular(12.0), theme::with_alpha(theme::text_dim(), a), w);
                }
                playlist_row_menu(&resp, &id, pinned, &mut app.actions, &mut hide);
                // The first click opens it; a double click plays it too, as its menu's Play does.
                // Only if the first click was on it: the list can change between the two. The
                // one playing goes on (or out of pause), rather than starting over. A click on
                // the cover's play button plays it, and is never also an open.
                let first = egui::Id::unique("sidebar-first-click");
                if play.as_ref().is_some_and(|r| r.clicked()) {
                    app.actions.push(Action::PlayCollection(c.target.clone(), false));
                } else if resp.double_clicked() && !is_dragged && ui.data(|d| d.get_temp::<Target>(first)).as_ref() == Some(&c.target) {
                    match widgets::active_state(ui, &c.target) {
                        Some(true) => {}
                        Some(false) => app.actions.push(Action::TogglePlay),
                        None => app.actions.push(Action::PlayCollection(c.target.clone(), false)),
                    }
                } else if resp.clicked() && !is_dragged {
                    ui.data_mut(|d| d.insert_temp(first, c.target.clone()));
                    app.actions.push(Action::Open(c.target.clone()));
                }
            }
            match song_dropped {
                Some((id, t)) if id == LIKED_MUSIC => {
                    app.actions.push(Action::Like(t, true));
                    app.toast(tr!("status-added-liked"));
                }
                Some((playlist_id, t)) => app.backend.request(Req::AddToPlaylist { playlist_id, tracks: vec![t], duplicates: crate::ytm::Duplicates::Ask, done: false }),
                None => {}
            }
        });
    });
    // The release that ends a playlist drag, wherever the list has gone by then: in a low
    // window the list above is skipped altogether, and the dragged playlist's id left behind
    // in temp data would reorder it onto the next playlist pressed once the window grows
    // again. After the rows, so a drop still reads as a drag on its release frame.
    if ui.input(|i| i.pointer.any_released()) {
        ui.data_mut(|d| d.remove_temp::<String>(drag_key));
    }
    if let Some(id) = hide {
        app.hidden_playlists.insert(id);
    }
    if let Some((dragged, target)) = reorder {
        if let (Some(from), Some(to)) = (app.playlist_order.iter().position(|x| x == &dragged), app.playlist_order.iter().position(|x| x == &target)) {
            let id = app.playlist_order.remove(from);
            app.playlist_order.insert(to.min(app.playlist_order.len()), id);
        }
    }
    // The divider that separates the playlists from the Settings row at the bottom; its
    // height is counted in `bottom_h` so the list above ends above it rather than run
    // under it.
    ui.add_space(8.0);
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0.0, theme::glass(0.08));
    ui.add_space(8.0);
    let mut restart = false;
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        nav(ui, glyphs::SETTINGS, LUCIDE, tr!("settings-title"), Page::Settings, app.settings_open, &mut go_to);
        if transferring {
            super::transfer::sidebar_card(app, ui, collapsed, a, icon_x);
        }
        if let Some(v) = &ready {
            ui.add_space(6.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
            let title = if available { tr!("window-update-available") } else { tr!("settings-restart-to-update") };
            let mut resp = named(resp, title).on_hover_cursor(egui::CursorIcon::PointingHand);
            if collapsed {
                resp = resp.on_hover_text(if available { format!("BitChord {v} is out") } else { format!("Restart to update to BitChord {v}") });
            }
            let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
            ui.painter().rect_filled(rect, theme::corner(12.0), theme::with_alpha(look.accent, 0.22 + 0.12 * h));
            glyphs::draw(ui, pos2(rect.left() + icon_x, rect.center().y), LUCIDE, glyphs::SPARKLES, theme::text());
            if a > 0.0 {
                ui.painter().text(pos2(rect.left() + 46.0, rect.top() + 17.0), Align2::LEFT_CENTER, title, theme::semibold(13.5), theme::with_alpha(theme::text(), a));
                ui.painter().text(pos2(rect.left() + 46.0, rect.top() + 35.0), Align2::LEFT_CENTER, format!("BitChord {v}"), theme::regular(12.0), theme::with_alpha(theme::text(), 0.75 * a));
            }
            if resp.clicked() && available {
                app.notes_dialog = Some(super::notes::NotesDialog { version: v.clone(), ready: true });
            } else {
                restart = resp.clicked();
            }
        }
    });
    if restart {
        app.restart_to_update(ui.ctx());
    }
    if let Some(page) = go_to {
        if matches!(page, Page::Search(_)) {
            // Search lands on the search page with the caret in the box; already there,
            // it just brings the box back.
            app.search_refocus = true;
            if !matches!(app.page, Page::Search(_)) {
                app.actions.push(Action::Go(Page::Search(String::new())));
            }
        } else {
            app.actions.push(Action::Go(page));
        }
    }
}

// ------------------------------------------------------------------ top bar

/// Round button with a clockwise arrow, drawn like the icon font's (Lucide's rotate-cw),
/// which the bundled subset doesn't have.
fn refresh_button(ui: &mut Ui) -> egui::Response {
    const SIZE: f32 = 18.0;
    let d = SIZE + 18.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(d), Sense::click());
    let resp = named(resp, tr!("nav-refresh")).on_hover_text(tr!("nav-refresh-shortcut")).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    if h > 0.0 {
        ui.painter().circle_filled(rect.center(), d / 2.0, theme::glass(0.10 * h));
    }
    let color = theme::lerp_color(theme::text_dim(), theme::text(), h);
    let press = if resp.is_pointer_button_down_on() { 0.9 } else { 1.0 };
    // On Lucide's 24-unit grid, centred on (12, 12).
    let unit = SIZE * press / 24.0;
    let at = |x: f32, y: f32| rect.center() + vec2(x - 12.0, y - 12.0) * unit;
    let stroke = egui::Stroke::new(2.0 * unit, color);
    // A circle of radius 9 from three o'clock round to the top right, then on to the arrow.
    let mut arc: Vec<Pos2> = (0..=40)
        .map(|i| {
            let a = (i as f32 / 40.0) * 315.0_f32.to_radians();
            at(12.0 + 9.0 * a.cos(), 12.0 + 9.0 * a.sin())
        })
        .collect();
    arc.push(at(21.0, 8.0));
    let painter = ui.painter();
    painter.add(egui::Shape::line(arc, stroke));
    painter.add(egui::Shape::line(vec![at(21.0, 3.0), at(21.0, 8.0), at(16.0, 8.0)], stroke));
    resp
}

pub fn top_bar(app: &mut App, ui: &mut Ui) {
    // The search field lives on the Search page: nothing here to anchor suggestions to.
    // Its focus flag is left alone here: the page still has to see it before the box
    // is drawn, or it would keep overwriting what's being typed with the page's query.
    app.search_rect = None;
    // With the app's own title bar the account button sits in the window buttons' notch,
    // before the row works out its room. While now playing is up, or on its way, the notch
    // is now playing's: the button doesn't come back to the row meanwhile.
    let in_notch = super::titlebar::notch_shown(ui.ctx());
    if in_notch
        && !app.np_open
        && let Some(mut n) = super::titlebar::notch_ui(ui, super::titlebar::Side::End, super::titlebar::NOTCH_BUTTON.x)
    {
        let (r, resp) = n.allocate_exact_size(super::titlebar::NOTCH_BUTTON, Sense::click());
        let h = theme::anim_bool(n.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
        super::titlebar::notch_highlight(&n, r, h, resp.is_pointer_button_down_on());
        account_button(app, &mut n, Rect::from_center_size(r.center(), Vec2::splat(22.0)), resp, 11.0);
    }
    // Painted over the panel's top-right rather than laid out: the page's heading can
    // then start on the title bar's line instead of under a row kept for the avatar.
    let panel = ui.max_rect();
    let row = Rect::from_min_size(panel.min, vec2(panel.width(), 44.0));
    let right = panel.right() - super::titlebar::right_gap(ui.ctx(), row, 20.0);
    let at = pos2(right - 36.0, panel.top());
    // The refresh button, beside the account circle (this fork has no back/forward row
    // in the top bar: they live on the sidebar's logo line): at the corner when the
    // account button has moved into the notch.
    let refresh_x = if in_notch { right - 44.0 } else { at.x - 68.0 };
    // The row on a layer of its own, over the page: header art scrolls up under the
    // buttons and would otherwise cover the refresh button, which sat in the page's
    // own layer, painted under by whatever scrolled past it.
    egui::Area::new(ui.scope_id().with("top-row")).order(egui::Order::Middle).fixed_pos(row.min).show(ui.ctx(), |ui| {
        let r = Rect::from_min_size(pos2(refresh_x, panel.top()), Vec2::splat(44.0));
        let mut rui = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight)));
        if refresh_button(&mut rui).clicked() {
            app.refresh();
        }
    });
    if !in_notch {
        // Its own layer, above the row's: a page's header art scrolls up into this corner
        // and would otherwise cover the picture and take its clicks.
        egui::Area::new(ui.scope_id().with("account")).order(egui::Order::Middle).fixed_pos(at).show(ui.ctx(), |ui| {
            let (r, resp) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::click());
            account_button(app, ui, r, resp, 18.0);
        });
    }
    if app.loading {
        let spin_x = if in_notch { refresh_x - 26.0 } else { at.x - 34.0 };
        egui::Area::new(ui.scope_id().with("loading")).order(egui::Order::Middle)
            .fixed_pos(pos2(spin_x, panel.top() + 8.0)).interactable(false).show(ui.ctx(), |ui| {
                ui.add(egui::Spinner::new().size(20.0));
            });
    }
}

/// The account button: the picture, or the name's first letter, or a person when signed
/// out, `radius` round in `r`; to Settings when clicked.
fn account_button(app: &mut App, ui: &mut Ui, r: Rect, resp: egui::Response, radius: f32) {
    let resp = named(resp, tr!("settings-account")).on_hover_cursor(egui::CursorIcon::PointingHand);
    let initial = app.account_name.as_deref().and_then(|n| n.chars().next()).unwrap_or('?');
    let scale = radius / 18.0;
    if app.logged_in {
        ui.painter().circle_filled(r.center(), radius, theme::lerp_color(app.accent_color(), Color32::BLACK, 0.35));
        if let Some(avatar) = &app.account_avatar {
            widgets::paint_remote(ui, avatar, r, radius, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else {
            ui.painter().text(r.center(), Align2::CENTER_CENTER, initial, theme::bold(16.0 * scale), Color32::WHITE);
        }
    } else {
        ui.painter().circle_filled(r.center(), radius, theme::glass(0.12));
        icon_at(ui, r.center(), icon::USER, 18.0 * scale.max(0.75), theme::text_dim());
    }
    if resp.clicked() {
        // The category rides with the open request: set apart and left to the queued
        // navigation, the sheet's closed frame clears it before that navigation runs,
        // and a narrow window opens on the list instead of the category.
        app.settings_page = true;
        app.go(Page::Settings);
    }
}

/// The search pill: typeahead, suggestions and Enter to search. The Search page draws
/// it; `app.search_rect` anchors the suggestions under it.
pub fn search_field(app: &mut App, ui: &mut Ui, width: f32) {
    // Anywhere on the pill focuses the box, not just on the text area inside it.
    let (rect, field) = ui.allocate_exact_size(vec2(width, 42.0), Sense::click());
    let field = field.on_hover_cursor(egui::CursorIcon::Text);
    let focus = theme::anim_bool(ui.ctx(), "search-focus", app.search_focused, 0.2);
    ui.painter().rect_filled(rect, 21.0, theme::glass(0.09 + 0.05 * focus));
    if focus > 0.0 {
        ui.painter().rect_stroke(rect, 21.0, egui::Stroke::new(1.0, theme::glass(0.25 * focus)), egui::StrokeKind::Inside);
    }
    icon_at(ui, pos2(rect.left() + 22.0, rect.center().y), icon::SEARCH, 17.0, theme::text_dim());
    let clearable = !app.search_text.is_empty();
    let inner = Rect::from_min_max(pos2(rect.left() + 42.0, rect.top() + 4.0), pos2(rect.right() - if clearable { 78.0 } else { 46.0 }, rect.bottom() - 4.0));
    // Up and Down walk the suggestions (past either end back to what was typed). Taken
    // before the box sees them, where they'd move the caret. Only bare arrows (Shift
    // selects text), and only suggestions for what's typed now, not ones still being replaced.
    let fresh = app.suggestions.0 == app.search_text.trim();
    let n = if fresh { app.suggestions.1.len() + app.suggestions.2.len() } else { 0 };
    if app.search_focused && n > 0 && ui.input(|i| i.modifiers.is_none()) {
        ui.input_mut(|i| {
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                app.suggest_sel = match app.suggest_sel {
                    None => Some(0),
                    Some(s) if s + 1 < n => Some(s + 1),
                    Some(_) => None,
                };
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                app.suggest_sel = match app.suggest_sel {
                    None => Some(n - 1),
                    Some(0) => None,
                    Some(s) => Some(s - 1),
                };
            }
        });
    }
    // A link pasted in takes the box, rather than join what's in it.
    if app.search_focused && ui.input(|i| link::pasted(&i.events).is_some()) {
        app.search_text.clear();
    }
    let edit = ui.put(
        inner,
        egui::TextEdit::singleline(&mut app.search_text)
            .hint_text(egui::RichText::new(if app.show_podcasts { tr!("nav-search-podcasts") } else { tr!("nav-search-music") }).color(theme::text_faint()))
            .font(theme::regular(15.0))
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER)
            .desired_width(inner.width()),
    );
    app.search_rect = Some(rect);
    if std::mem::take(&mut app.search_refocus) {
        edit.request_focus();
    }
    app.search_focused = edit.has_focus();
    // Recognize song, at the box's end: in the accent while it listens, and a click stops it.
    let busy = app.recognize.busy();
    let b = Rect::from_center_size(pos2(rect.right() - 25.0, rect.center().y), Vec2::splat(30.0));
    let name = if busy { "Cancel recognize song" } else { tr!("recognize-song") };
    let resp = named(ui.interact(b, ui.scope_id().with("search-recognize"), Sense::click()), name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    if h > 0.0 {
        ui.painter().circle_filled(b.center(), 15.0, theme::glass(0.10 * h));
    }
    let fg = if busy { app.accent_color() } else { theme::lerp_color(theme::text_dim(), theme::text(), h) };
    icon_at(ui, b.center(), icon::HEADPHONES, 16.0, fg);
    if resp.clicked() {
        super::recognize::toggle(app);
    }
    let mut cleared = false;
    if clearable {
        let x = Rect::from_center_size(pos2(rect.right() - 57.0, rect.center().y), Vec2::splat(30.0));
        let resp = named(ui.interact(x, ui.scope_id().with("search-clear"), Sense::click()), "Clear search").on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
        if h > 0.0 {
            ui.painter().circle_filled(x.center(), 15.0, theme::glass(0.10 * h));
        }
        icon_at(ui, x.center(), icon::X, 16.0, theme::lerp_color(theme::text_dim(), theme::text(), h));
        if resp.clicked() {
            // Back to the empty search page: the old results go with the text.
            app.search_text.clear();
            app.search_synced = String::new();
            app.suggestions = Default::default();
            app.suggest_sel = None;
            cleared = true;
            app.actions.push(Action::Go(Page::Search(String::new())));
            edit.request_focus();
        }
    }
    // A click focuses the box; `/` does it from any page (App::shortcuts), so the box
    // doesn't have to be on screen to be found.
    if field.clicked() {
        edit.request_focus();
    }
    // While it's empty and unfocused, the pill advertises the key that opens it.
    if !app.search_focused && app.search_text.is_empty() {
        let at = pos2(rect.right() - 22.0, rect.center().y);
        let h = theme::anim_bool(ui.ctx(), "search-hint", ui.rect_contains_pointer(Rect::from_center_size(at, Vec2::splat(24.0))), 0.15);
        let painter = ui.painter();
        painter.rect_filled(Rect::from_center_size(at, vec2(20.0, 20.0)), 5.0, theme::glass(0.07 + 0.05 * h));
        painter.text(at, egui::Align2::CENTER_CENTER, "/", theme::semibold(12.0), theme::text_dim());
    }
    if edit.changed() || edit.gained_focus() || cleared {
        app.suggest_sel = None;
        let now = ui.input(|i| i.time);
        // Show cached results immediately, then refresh after a short typing pause.
        let first = app.suggestions.1.is_empty() && app.suggestions.2.is_empty();
        let query = app.search_text.trim();
        app.suggestions = app.suggest_cache.iter()
            .find(|(q, _, _)| q == query)
            .cloned()
            .unwrap_or_default();
        let delay = if first || cleared || edit.gained_focus() { 0.0 } else { 0.06 };
        app.suggest_due = Some(now + delay);
    }
    // The event loop can otherwise sleep past the debounce deadline.
    if let Some(due) = app.suggest_due {
        let now = ui.input(|i| i.time);
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((due - now).max(0.0)));
    }
    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        let sel = app.suggest_sel.filter(|_| fresh);
        let hit = sel.and_then(|s| s.checked_sub(app.suggestions.1.len())).and_then(|h| app.suggestions.2.get(h)).map(|c| c.target.clone());
        let picked = sel.and_then(|s| app.suggestions.1.get(s)).map(|s| s.text.clone());
        let q = picked.unwrap_or_else(|| app.search_text.trim().to_owned());
        if let Some(target) = hit {
            app.suggestions = Default::default();
            app.actions.push(Action::Open(target));
        } else if let Some(link) = link::parse(&q) {
            // As it was with Enter, not since.
            let shift = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. } if modifiers.shift)));
            app.actions.push(Action::OpenLink(link, shift));
        } else if !q.is_empty() {
            app.suggestions = Default::default();
            app.actions.push(Action::Go(Page::Search(q)));
        }
    }
}

/// Whether the suggestions dropdown is on: the field has it (or a remove press holds it
/// open — its release briefly takes the box's focus), there's something to show, and now
/// playing isn't over it. The search page stands its "Recently Searched" list down while
/// it is — the dropdown shows the same searches, and both at once read as stray rows
/// hanging out of the panel.
pub fn suggestions_showing(app: &App) -> bool {
    (app.search_focused || app.forget_held) && suggesting_any(app) && !app.np_open
}

/// Search suggestions dropdown under the search box.
pub fn suggestions(app: &mut App, ctx: &egui::Context) {
    let Some(rect) = app.search_rect else { return };
    // The dropdown sits in Foreground, above the settings sheet's Middle, so while the
    // sheet is up it would paint over the sheet's own controls — during its close
    // animation included, from the frame the sheet starts opening. It stands down
    // entirely until the sheet is gone, driving its fade out meanwhile so it isn't
    // caught half-open when the sheet closes.
    let sheet = theme::anim_bool_linear(ctx, "settings-sheet", app.settings_open, 0.16);
    let show = suggestions_showing(app) && sheet <= 0.001;
    let t = theme::anim_bool(ctx, "suggest-open", show, 0.15);
    if t <= 0.0 || sheet > 0.001 {
        return;
    }
    let area_id = egui::Id::unique("suggestions");
    // The panel's gap from the box as it opens, at its full 6 pt once it has.
    let gap = 6.0 - 6.0 * (1.0 - t);
    egui::Area::new(area_id)
        .order(egui::Order::Foreground)
        .fixed_pos(rect.left_bottom() + vec2(0.0, gap))
        // Never pushed up over the box to stay in the window: its height is capped below.
        .constrain(false)
        .show(ctx, |ui| {
            ui.set_opacity(t);
            // Plain menu fill, not the glass: a frosted card here read as one more
            // floating box stacked over the field.
            egui::Frame::new()
                .fill(theme::menu_fill())
                .corner_radius(14)
                .inner_margin(6)
                .show(ui, |ui| {
                    ui.set_width(rect.width() - 12.0);
                    if !ui.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
                        app.forget_held = false;
                    }
                    // Releasing that press is a click outside the box, which takes its focus
                    // (and this list) away: give it back until the press is over.
                    if app.forget_held {
                        app.search_refocus = true;
                    }
                    // No taller than the room under the box: kept inside the window, a taller
                    // list would be pushed up over the box, hiding what's typed. The rest scrolls.
                    let room = (ctx.content_rect().bottom() - rect.bottom() - gap - 20.0).max(80.0);
                    // The area is only as tall as last frame (at first egui's default 400): let it grow.
                    ui.set_max_height(room);
                    // The row picked with the arrow keys scrolls into view, once each time it
                    // moves or the room for the list changes.
                    let shown = egui::Id::unique("suggest-sel-shown");
                    let sel = app.suggest_sel.map(|s| (s, room.round() as i32));
                    let follow = sel.filter(|&s| ctx.data(|d| d.get_temp::<(usize, i32)>(shown)) != Some(s)).map(|(s, _)| s);
                    ctx.data_mut(|d| match sel {
                        Some(s) => _ = d.insert_temp(shown, s),
                        None => _ = d.remove_temp::<(usize, i32)>(shown),
                    });
                    // Each query's list starts at its top.
                    egui::ScrollArea::vertical().id_salt(("suggestions", app.search_text.trim())).max_height(room).auto_shrink([false, true]).show(ui, |ui| {
                        if let Some(link) = link::parse(&app.search_text) {
                            link_row(ui, app, link);
                            return;
                        }
                        let now = ui.input(|i| i.time);
                        let mut picked = false;
                        for (i, s) in app.suggestions.1.clone().into_iter().enumerate() {
                            let term = s.text;
                            // The removed one folds away, and the rows below slide up into its place.
                            if let Some((_, at)) = app.forgetting.as_ref().filter(|(t, _)| s.forget.as_deref() == Some(t.as_str())) {
                                let p = ((now - at) / 0.18).clamp(0.0, 1.0) as f32;
                                let e = 1.0 - (1.0 - p).powi(3);
                                let gap = ui.spacing().item_spacing.y;
                                // Its spacing folds away with it, so nothing jumps at the end.
                                ui.spacing_mut().item_spacing.y = 0.0;
                                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), (40.0 + gap) * (1.0 - e)), Sense::hover());
                                ui.spacing_mut().item_spacing.y = gap;
                                ui.scope(|ui| {
                                    ui.set_clip_rect(r.intersect(ui.clip_rect()));
                                    ui.set_opacity(1.0 - e);
                                    let cy = r.top() + 20.0;
                                    icon_at(ui, pos2(r.left() + 20.0, cy), icon::HISTORY, 15.0, theme::text_dim());
                                    suggestion_text(ui, pos2(r.left() + 42.0, cy - 9.0), &term, &app.suggestions.0, r.width() - 88.0);
                                });
                                ui.ctx().request_repaint();
                                continue;
                            }
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                            let resp = named(resp, &term).on_hover_cursor(egui::CursorIcon::PointingHand);
                            let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.contains_pointer() || app.suggest_sel == Some(i), 0.1);
                            if follow == Some(i) {
                                resp.scroll_to_me(None);
                            }
                            ui.painter().rect_filled(r, 8.0, theme::glass(0.08 * h));
                            let glyph = if s.forget.is_some() { icon::HISTORY } else { icon::SEARCH };
                            icon_at(ui, pos2(r.left() + 20.0, r.center().y), glyph, 15.0, theme::text_dim());
                            let room = if s.forget.is_some() { 88.0 } else { 52.0 };
                            suggestion_text(ui, pos2(r.left() + 42.0, r.center().y - 9.0), &term, &app.suggestions.0, r.width() - room);
                            // A past search can be removed from the account's history.
                            if let Some(token) = s.forget {
                                let x = Rect::from_center_size(pos2(r.right() - 22.0, r.center().y), Vec2::splat(30.0));
                                let xr = named(ui.interact(x, resp.id.with("forget"), Sense::click()), "Remove from recent searches")
                                    .on_hover_text(tr!("ui-remove"))
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                                let xh = theme::anim_bool(ui.ctx(), xr.id.with("h"), xr.hovered(), 0.1);
                                if xh > 0.0 {
                                    ui.painter().circle_filled(x.center(), 15.0, theme::glass(0.12 * xh));
                                }
                                icon_at(ui, x.center(), icon::TRASH_2, 15.0, theme::lerp_color(theme::text_dim(), theme::text(), xh));
                                // On the press, and one per press: the next row's button slides
                                // under the held pointer.
                                if (xr.is_pointer_button_down_on() || xr.clicked()) && !app.forget_held {
                                    app.forget_held = true;
                                    // One still folding away is done.
                                    if let Some((t, _)) = app.forgetting.take() {
                                        app.suggestions.1.retain(|s| s.forget.as_deref() != Some(t.as_str()));
                                    }
                                    app.forgetting = Some((token.clone(), now));
                                    app.suggest_sel = None;
                                    app.suggest_round += 1;
                                    app.suggest_cache.clear();
                                    app.forgets_pending += 1;
                                    app.search_refocus = true;
                                    app.backend.request(crate::backend::Req::ForgetSearch(token));
                                }
                            }
                            // Pointer-down, not click: the text box loses focus (hiding this) first.
                            if resp.is_pointer_button_down_on() || resp.clicked() {
                                app.suggestions = Default::default();
                                app.search_focused = false;
                                app.actions.push(Action::Go(Page::Search(term)));
                                picked = true;
                                break;
                            }
                        }
                        if !picked {
                            suggested_hits(ui, app, follow);
                        }
                        if let Some((t, _)) = app.forgetting.take_if(|(_, at)| now - *at >= 0.18) {
                            app.suggestions.1.retain(|s| s.forget.as_deref() != Some(t.as_str()));
                            // The rows below moved up: a pick made while it folded away would
                            // now be another one, maybe a song where it was a search.
                            app.suggest_sel = None;
                        }
                    });
                    // A press on the list that picked nothing (its scroll bar, say) isn't one
                    // outside the box either: focus only leaves the box at the click's
                    // release, so it is still held here, on the press's frame.
                    let last = ctx.memory(|m| m.area_rect(area_id));
                    if app.search_focused && ui.input(|i| i.pointer.any_pressed() && i.pointer.press_origin().zip(last).is_some_and(|(p, r)| r.contains(p))) {
                        app.forget_held = true;
                        app.search_refocus = true;
                    }
                });
        });
}

/// Whether the dropdown has anything to show.
fn suggesting_any(app: &App) -> bool {
    !app.suggestions.1.is_empty() || !app.suggestions.2.is_empty() || link::parse(&app.search_text).is_some()
}

/// In place of suggestions, what Enter does with a link in the search box.
fn link_row(ui: &mut Ui, app: &mut App, link: Link) {
    let hint = tr!("link-queue-hint");
    let resp = match app.link_preview.as_ref().filter(|(l, _)| *l == link).map(|(_, song)| song.as_ref()) {
        Some(Ok(t)) if !(app.hide_explicit && t.explicit) => {
            let c = crate::model::Card { title: t.title.clone(), subtitle: String::new(), thumbs: t.thumbs.clone(), target: Target::Song(t.clone()), round: false, links: Vec::new(), album: None };
            hit_row(ui, &c, &format!("{} • {hint}", t.artist_line()), true)
        }
        // Not looked up yet, or nothing to show for it.
        preview => {
            let (glyph, label) = match &link {
                Link::Song { .. } | Link::Page(Target::Song(_)) => (icon::MUSIC, tr!("link-play-song")),
                Link::Page(Target::Album(_)) => (icon::DISC_3, tr!("link-open-album")),
                Link::Page(Target::Playlist(_)) => (icon::LIST_MUSIC, tr!("link-open-playlist")),
                Link::Page(Target::Artist(_)) => (icon::USER, tr!("link-open-artist")),
                Link::Resolve(_) => (icon::LINK, tr!("link-open")),
                Link::Jam(_, _) => (icon::USERS, tr!("nav-listen-together")),
            };
            let line = matches!(link, Link::Song { .. }).then(|| preview.and_then(Result::err).map_or(hint, String::as_str));
            // With a line under it, as tall as with its song.
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), if line.is_some() { 56.0 } else { 40.0 }), Sense::click());
            ui.painter().rect_filled(r, 8.0, theme::glass(0.08));
            icon_at(ui, pos2(r.left() + 20.0, r.center().y), glyph, 15.0, theme::text_dim());
            let (x, width) = (r.left() + 42.0, r.width() - 52.0);
            text_at(ui, pos2(x, r.center().y - if line.is_some() { 19.0 } else { 9.0 }), label, theme::semibold(15.0), theme::text(), width);
            if let Some(line) = line {
                text_at(ui, pos2(x, r.center().y + 3.0), line, theme::regular(13.0), theme::text_dim(), width);
            }
            named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand)
        }
    };
    // Pointer-down, as for the terms: the text box loses focus (hiding this) first.
    if resp.is_pointer_button_down_on() || resp.clicked() {
        app.search_focused = false;
        app.actions.push(Action::OpenLink(link, ui.input(|i| i.modifiers.shift)));
    }
}

/// A row of the dropdown: a card's art and title, with `line` under it.
fn hit_row(ui: &mut Ui, c: &crate::model::Card, line: &str, lit: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    let resp = named(resp, &c.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.contains_pointer() || lit, 0.1);
    ui.painter().rect_filled(r, 8.0, theme::glass(0.08 * h));
    let art = Rect::from_center_size(pos2(r.left() + 30.0, r.center().y), Vec2::splat(40.0));
    let radius = if c.round { 20.0 } else { theme::thumb_radius().min(6.0) };
    paint_cover(ui, art, &c.thumbs, radius, 1.0);
    let x = art.right() + 12.0;
    let width = r.right() - x - 12.0;
    let explicit = matches!(&c.target, Target::Song(t) if t.explicit);
    widgets::title_at(ui, pos2(x, r.center().y - 19.0), &c.title, explicit, theme::semibold(14.5), theme::text(), width);
    text_at(ui, pos2(x, r.center().y + 2.0), line, theme::regular(13.0), theme::text_dim(), width);
    resp
}

/// Under the search terms, the songs, videos, artists and albums the typed words most
/// likely mean, with their art: a song or video plays, an artist or album opens.
fn suggested_hits(ui: &mut Ui, app: &mut App, follow: Option<usize>) {
    let hits = app.suggestions.2.clone();
    if hits.is_empty() {
        return;
    }
    let first = app.suggestions.1.len();
    if first > 0 {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
        ui.painter().hline(r.x_range().shrink(12.0), r.center().y, egui::Stroke::new(1.0, theme::glass(0.08)));
    }
    for (j, c) in hits.into_iter().enumerate() {
        let resp = hit_row(ui, &c, &hit_line(&c), app.suggest_sel == Some(first + j));
        if follow == Some(first + j) {
            resp.scroll_to_me(None);
        }
        // Pointer-down, as for the terms: the text box loses focus (hiding this) first.
        if resp.is_pointer_button_down_on() || resp.clicked() {
            app.suggestions = Default::default();
            app.search_focused = false;
            app.actions.push(Action::Open(c.target));
            break;
        }
    }
}

/// The line under a suggested row's title. Songs, videos and albums come with theirs
/// ("Song • Daft Punk • 401M plays"); an artist's gives only its audience.
fn hit_line(c: &crate::model::Card) -> String {
    match &c.target {
        Target::Artist(_) if c.subtitle.is_empty() || c.subtitle == "Artist" => tr!("ui-artist").to_string(),
        Target::Artist(_) => format!("Artist • {}", c.subtitle),
        _ => c.subtitle.clone(),
    }
}

/// A suggestion with what's typed in bold and the rest dimmed, as on music.youtube.com.
fn suggestion_text(ui: &Ui, pos: Pos2, text: &str, typed: &str, width: f32) {
    let n = text.chars().zip(typed.chars()).take_while(|(a, b)| a.to_lowercase().eq(b.to_lowercase())).count();
    let split = if n == typed.chars().count() { text.char_indices().nth(n).map_or(text.len(), |(i, _)| i) } else { 0 };
    let (bold, rest) = text.split_at(split);
    let mut job = egui::text::LayoutJob::default();
    job.append(bold, 0.0, egui::TextFormat { font_id: theme::semibold(15.0), color: theme::text(), ..Default::default() });
    job.append(rest, 0.0, egui::TextFormat { font_id: theme::regular(15.0), color: theme::text_dim(), ..Default::default() });
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(10.0));
    let g = ui.fonts_mut(|f| f.layout_job(job));
    widgets::galley_tipped(ui, pos, g, theme::text(), text);
}

// ------------------------------------------------------------------ player bar

/// The player: one frosted capsule floating over the bottom of the window, as in the
/// BitChord desktop app. Transport on the left, the sleeve with its titles and seek
/// line in the middle, favourites / lyrics / queue / volume on the right.
/// The island's glide: while the pointer rests on the pill it holds where it stands,
/// so its buttons stay under it as a sidebar comes or goes, then eases to the page's
/// centre once the pointer leaves (Sonora's held island).
fn held_centre(ctx: &egui::Context, page: Rect, width: f32, held: bool) -> f32 {
    let centre = page.center().x;
    let travel = (page.width() / 2.0 - BAR_GUTTER - width / 2.0).max(0.0);
    let inside = |x: f32| x.clamp(centre - travel, centre + travel);
    let id = egui::Id::unique("player-island-at");
    let anim = egui::Id::unique("player-island");
    let shown = if held {
        let at = ctx.data(|d| d.get_temp::<f32>(id)).unwrap_or(centre);
        let at = inside(at);
        // Start the release glide at the actual held position, even after a resize.
        ctx.animate_value_with_time(anim, at, 0.0);
        at
    } else {
        inside(ctx.animate_value_with_time(anim, centre, 0.2 * theme::speed()))
    };
    ctx.data_mut(|d| d.insert_temp(id, shown));
    shown
}

/// The pill's height, and how far it keeps from the window's foot — the island's zone,
/// whose row the page's last rows pass behind. The fork's capsule size: sonora's island
/// is slimmer, but this pill's row was laid out for the height and width it had on main.
pub const BAR_H: f32 = 56.0;
pub const BAR_FOOT: f32 = 16.0;
const BAR_GUTTER: f32 = 12.0;
/// The least of an album name the player bar's byline shows after the artists.
const ALBUM_MIN_W: f32 = 48.0;
/// How tall the room the island stands in is, as a multiple of the pill's zone (sonora's
/// `ISLAND_FADE`): the page's last rows scroll through it, under the pill and its swipes.
const ISLAND_FADE: f32 = 2.0;

/// The room the island takes at the page's foot.
pub fn island_band() -> f32 {
    (BAR_H + BAR_FOOT) * ISLAND_FADE
}

/// Whether the now-playing sheet is mid-flight: the bar's art stands down so the
/// flying sleeve is the only one seen between the two places.
pub fn set_flight(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("np-flight"), on));
}

fn in_flight(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("np-flight"))).unwrap_or(false)
}

/// The player pill's rect, where the now-playing sheet grows from and collapses
/// back into: the island's own place while the bar is showing, else the same shape
/// from the window's foot.
pub fn pill_rect(ctx: &egui::Context, screen: Rect) -> Rect {
    if let Some(cap) = ctx.data(|d| d.get_temp::<Rect>(egui::Id::unique("player-island-cap"))) {
        if cap.width() > 1.0 && cap.height() > 1.0 {
            return cap;
        }
    }
    let w = (screen.width() - 2.0 * BAR_GUTTER).clamp(240.0, 668.0);
    Rect::from_min_size(pos2(screen.center().x - w / 2.0, screen.bottom() - BAR_FOOT - BAR_H), vec2(w, BAR_H))
}

/// The pill's artwork, where the flying sleeve starts and lands: the sleeve's own
/// place while the bar is showing, else its slot beside the pill's left.
pub fn pill_art_rect(ctx: &egui::Context, pill: Rect) -> Rect {
    if let Some(art) = ctx.data(|d| d.get_temp::<Rect>(egui::Id::unique("player-island-art"))) {
        if art.width() > 1.0 && art.height() > 1.0 {
            return art;
        }
    }
    Rect::from_center_size(pos2(pill.left() + 16.0 + 184.0 + 8.0 + 17.0, pill.center().y), Vec2::splat(34.0))
}

/// How high YouTube's "Most replayed" graph rises over the seek line, shown in full.
pub(super) const HEAT_H: f32 = 36.0;
/// How long Alt is held on its own before the graph shows: not for a quick Alt+Tab.
const ALT_WAIT: f64 = 0.25;

/// Whether Alt has been held on its own a moment, in the focused window. A key with it
/// makes it a shortcut (Alt+Left goes back): nothing shows until it's let go. A click
/// doesn't, so the graph it shows can be clicked to seek.
pub(super) fn alt_alone(ui: &Ui) -> bool {
    // Alt itself comes as a key too (`AltLeft`), held down: not another one. A key counts
    // even when it went down and up within one frame (a quick Alt+Left).
    let not_alt = |k: &egui::Key| !matches!(k, egui::Key::AltLeft | egui::Key::AltRight);
    let (down, other, now) = ui.input(|i| {
        let m = i.modifiers;
        let key = i.keys_down.iter().any(not_alt) || i.events.iter().any(|e| matches!(e, egui::Event::Key { key, pressed: true, .. } if not_alt(key)));
        (i.focused && m.alt, m.ctrl || m.shift || m.command || m.mac_cmd || key, i.time)
    });
    let id = egui::Id::unique("alt-alone-since");
    // When it went down, or never (infinity) once it was used with something else.
    let since = ui.ctx().data_mut(|d| {
        let since = d.get_temp_mut_or_default::<Option<f64>>(id);
        *since = match (down, other) {
            (false, _) => None,
            (true, true) => Some(f64::INFINITY),
            (true, false) => Some(since.unwrap_or(now)),
        };
        *since
    });
    let Some(since) = since else { return false };
    let left = ALT_WAIT - (now - since);
    if left > 0.0 && since.is_finite() {
        ui.ctx().request_repaint_after_secs(left as f32);
    }
    left <= 0.0
}

/// YouTube's "Most replayed" graph over the seek `line`, `shown` of the way up: at rest
/// (0), nothing at all. Played up to x `played`.
pub(super) fn paint_heat(p: &egui::Painter, heat: &crate::heatmap::Heatmap, line: Rect, played: f32, shown: f32, played_c: Color32) {
    let base = line.top();
    let t_at = |x: f32| (x - line.left()) / line.width();
    let y_at = |t: f32| base - (3.0 + (HEAT_H - 3.0) * heat.at(t)) * shown;
    // A theme's inset can leave no line at all (or one turned inside out).
    if line.width() < 1.0 {
        return;
    }
    let rest_c = theme::text();
    let played = played.clamp(line.left(), line.right());
    if shown > 0.0 {
        // A shade behind it, so it reads over whatever is under it.
        let shade = Rect::from_x_y_ranges(line.x_range(), base - (HEAT_H + 20.0) * shown..=base);
        smooth_vgradient(p, shade, Color32::TRANSPARENT, theme::with_alpha(theme::bg(), 0.92 * shown));
        // Filled down to the line, fading toward it: what's played in the line's colour.
        let mut fill = egui::Mesh::default();
        let mut crests = Vec::new();
        for (x0, x1, c, top_a, bottom_a) in [(line.left(), played, played_c, 0.75, 0.15), (played, line.right(), rest_c, 0.4, 0.08)] {
            if x1 - x0 < 0.5 {
                continue;
            }
            let n = ((x1 - x0) / 2.0).ceil() as usize;
            let mut crest = Vec::with_capacity(n + 1);
            for i in 0..=n {
                let x = egui::lerp(x0..=x1, i as f32 / n as f32);
                let top = pos2(x, y_at(t_at(x)));
                crest.push(top);
                let k = fill.vertices.len() as u32;
                fill.colored_vertex(top, theme::with_alpha(c, top_a * shown));
                fill.colored_vertex(pos2(x, base), theme::with_alpha(c, bottom_a * shown));
                if i > 0 {
                    fill.add_triangle(k - 2, k - 1, k);
                    fill.add_triangle(k - 1, k + 1, k);
                }
            }
            crests.push((crest, c));
        }
        p.add(fill);
        // Its edge, with a soft glow under it.
        for (crest, c) in crests {
            p.add(egui::Shape::line(crest.clone(), egui::Stroke::new(5.0, theme::with_alpha(c, 0.12 * shown))));
            p.add(egui::Shape::line(crest, egui::Stroke::new(2.0, theme::with_alpha(c, shown))));
        }
        // The most replayed part: a dot on the graph's edge, fading in and out with it, so
        // none is left on the line once the graph is down.
        if let Some(peak) = heat.peak {
            let x = egui::lerp(line.x_range(), peak);
            let at = pos2(x, y_at(peak));
            let c = if x <= played { played_c } else { rest_c };
            let r = egui::lerp(2.5..=3.5, shown);
            p.circle_filled(at, r + 1.0, theme::with_alpha(theme::bg(), 0.9 * shown));
            p.circle_filled(at, r, theme::with_alpha(c, shown));
        }
    }
}

pub fn player_bar(app: &mut App, ui: &mut Ui, now: f64, frosted: bool, page: Rect) {
    let full = ui.max_rect();
    if frosted {
        // The page runs under the island to the window's foot, and the pill's row takes
        // no click, though the page still scrolls there (sonora's island guard). No wash
        // over it: sonora's see-through island blurs the page as it is, and a haze here
        // reached the glass's read first, flattening the colours it was meant to glow.
        let guard = Rect::from_min_max(pos2(full.left(), full.bottom() - BAR_FOOT - BAR_H), full.max);
        ui.interact(guard, ui.scope_id().with("player-guard"), Sense::click());
    }
    // A finger swiping up the bar opens it too, and down closes it.
    super::bar_swipe::swipe(app, ui.ctx(), full, "bar", None);
    // The pill takes the page's width up to the fork's capsule, clear of its sides —
    // sonora's island runs to 800, but this row was laid out at the width it had on main.
    let w = (page.width() - 2.0 * BAR_GUTTER).clamp(0.0, 668.0);
    // Held where it stands while the pointer is on it, so the buttons stay under the
    // pointer as a sidebar or the queue comes and goes. The band is where the pill was
    // last drawn, clear of the page's edges and with a little slack above it.
    let band_id = egui::Id::unique("player-island-band");
    let band = ui.ctx().data(|d| d.get_temp::<Rect>(band_id)).unwrap_or(Rect::from_center_size(pos2(page.center().x, full.bottom() - BAR_FOOT - BAR_H / 2.0), vec2(w, BAR_H + 20.0)));
    let held = frosted && ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| band.contains(p));
    let centre = held_centre(ui.ctx(), page, w, held);
    let cap = Rect::from_min_size(pos2(centre - w / 2.0, full.bottom() - BAR_FOOT - BAR_H), vec2(w, BAR_H));
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("player-island-cap"), cap));
    ui.ctx().data_mut(|d| d.insert_temp(band_id, cap.expand(10.0)));
    let ctx = ui.ctx().clone();
    let fill = theme::surface_fill();
    // The island keeps its own glass (island_glass.rs), not the material system's: the
    // pill's backdrop is the page itself, and only a read of the framebuffer frosts it.
    // Read the bare page before the shadow; the glass covers the shadow's interior.
    let glass = if frosted { app.island_glass.prepare(ui, cap, !app.disable_blur, fill) } else { None };
    widgets::soft_shadow(ui, cap, BAR_H / 2.0, 14.0, 0.3);
    if let Some(tex) = glass {
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        ui.painter().image(tex, cap, uv, egui::Color32::WHITE);
    } else {
        // Without a frame of glass (or with blur off), the pill stands opaque.
        ui.painter().rect_filled(cap, BAR_H / 2.0, fill);
    }
    // Sonora's island edge: one hairline border and the shadow, no lit top half — the
    // sheen rect stood half the pill tall, so egui clamped its corner arc to the rect's
    // own half-height and the wash spilled past the pill's rim onto the page.
    ui.painter().rect_stroke(cap, BAR_H / 2.0, egui::Stroke::new(1.0, theme::glass(0.2)), egui::StrokeKind::Inside);

    let status = app.audio.status.clone();
    // An Automix handoff keeps the outgoing song on this strip until the next one is
    // the louder of the two.
    let hold = app.mix_hold().map(|h| (h.total, h.mix, app.mix_hold_pos(h)));
    let track = match &hold {
        Some(_) => app.shown().cloned(),
        None => app.current().cloned(),
    };
    let enabled = track.is_some();
    let steer = app.steered();
    let playing = steer.as_ref().map(|r| r.playing).unwrap_or_else(|| app.playing());
    let accent = app.accent_color();
    let cy = cap.center().y;
    let narrow = cap.width() < 550.0;
    let pad = 16.0;
    let run_w = if narrow { 112.0 } else { 184.0 };
    // The speed button, when shown, takes a slot of its own at the right end.
    let right_w = if app.tempo_on { 198.0 } else { 165.0 };
    let run_l = cap.left() + pad;
    let right_l = cap.right() - pad - right_w;
    let lcd_l = run_l + run_w + 8.0;
    let cover = Rect::from_center_size(pos2(lcd_l + 17.0, cy), Vec2::splat(34.0));
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("player-island-art"), cover));
    let text_l = cover.right() + 8.0;
    // Hide the redundant green-dot steer pill for BitChord Connect (the output phone icon on the right already indicates it).
    let steer_here = steer
        .as_ref()
        .filter(|r| !app.is_connect_remote() && (r.song.is_some() || !r.up_next.is_empty()));
    let text_r = if steer_here.is_some() { right_l - 56.0 } else { right_l - 6.0 };
    let text_w = (text_r - text_l).max(20.0);
    let ink = |h: f32| {
        let c = theme::lerp_color(theme::text_dim(), theme::text(), h);
        if enabled { c } else { c.gamma_multiply(0.45) }
    };
    // Accent-coloured controls: the play state and the volume slider take the accent
    // colour, like the progress line (this fork's transport is glyphs only, so the
    // glyphs carry it rather than a filled circle). The flag is read out here: the
    // closure must not hold the app, for the transport's calls below.
    let accent_controls = app.accent_controls;
    let control = |h: f32| {
        if accent_controls {
            theme::lerp_color(theme::with_alpha(accent, 0.55), accent, h)
        } else {
            ink(h)
        }
    };

    // Transport: shuffle | previous · play · next | repeat. The glyphs alone carry the
    // state; no button fills.
    let tbtn = |ui: &mut Ui, x: f32, key: &str, name: &str| -> egui::Response {
        let r = Rect::from_center_size(pos2(x, cy), Vec2::splat(28.0));
        let resp = ui.interact(r, ui.scope_id().with(("bar-t", key)), Sense::click());
        named(resp, name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand)
    };
    let mid = run_l + (run_w - 8.0) / 2.0;
    if !narrow {
        let on = steer.as_ref().map(|r| r.shuffle).unwrap_or_else(|| app.queue.shuffled());
        let r = tbtn(ui, run_l + 14.0, "shuffle", if on { "Restore original order" } else { "Shuffle up next" });
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
        glyphs::draw(ui, r.rect.center(), 28.0, glyphs::SHUFFLE, if on { app.accent_color() } else { ink(h) });
        if r.clicked() {
            app.shuffle_toggle();
        }
    }
    let r = tbtn(ui, mid - 33.0, "prev", tr!("ui-previous"));
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
    glyphs::draw(ui, r.rect.center(), 26.0, glyphs::PREVIOUS, ink(h));
    if r.clicked() && enabled {
        app.prev();
    }
    let r = tbtn(ui, mid, "play", if playing { tr!("ui-pause") } else { tr!("ui-play") });
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
    let c = r.rect.center();
    let morph = theme::anim_bool(&ctx, "bar-play-morph", playing || app.buffering, 0.18);
    if app.buffering {
        let a = now as f32 * 6.0;
        let pts: Vec<Pos2> = (0..16).map(|i| c + vec2((a + i as f32 * 0.24).cos(), (a + i as f32 * 0.24).sin()) * 8.0).collect();
        ui.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(pts, egui::epaint::PathStroke::new(2.2, ink(0.6)))));
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    } else {
        // The glyphs cross-fade rather than swap: the site keeps its pause mark up
        // through a buffer, and a hard cut between the two weights flickers.
        let fg = control(0.55 + 0.45 * h);
        if morph < 1.0 {
            glyphs::draw(ui, c, 28.0, glyphs::PLAY, theme::with_alpha(fg, 1.0 - morph));
        }
        if morph > 0.0 {
            glyphs::draw(ui, c, 28.0, glyphs::PAUSE, theme::with_alpha(fg, morph));
        }
    }
    if r.clicked() && enabled {
        app.toggle();
    }
    let r = tbtn(ui, mid + 33.0, "next", tr!("ui-next"));
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
    glyphs::draw(ui, r.rect.center(), 26.0, glyphs::NEXT, ink(h));
    if r.clicked() && enabled {
        app.next();
    }
    if !narrow {
        let (glyph, on) = match app.queue.repeat {
            Repeat::Off => (glyphs::REPEAT, false),
            Repeat::All => (glyphs::REPEAT, true),
            Repeat::One => (glyphs::REPEAT_ONE, true),
        };
        let r = tbtn(ui, run_l + run_w - 8.0 - 14.0, "repeat", tr!("ui-repeat"));
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.12);
        glyphs::draw(ui, r.rect.center(), 28.0, glyph, if on { accent } else { ink(h) });
        if r.clicked() {
            app.repeat_toggle();
        }
    }

    // The steer pill: a phone is in the loop, its light saying whether it's around.
    if let Some(remote) = steer_here {
        let pill = Rect::from_center_size(pos2(right_l - 25.0, cy), vec2(44.0, 30.0));
        let resp = ui.interact(pill, ui.scope_id().with("bar-steer"), Sense::click());
        let name = format!("Steering {}", remote.name);
        let resp = named(resp, &name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(&ctx, resp.id.with("h"), resp.hovered(), 0.12);
        let painter = ui.painter();
        painter.rect_filled(pill, 15.0, theme::glass(0.10 + 0.10 * h));
        super::connect::link_icon(ui, pill.center(), "phone", 13.0, theme::text());
        let dot = if remote.reachable { theme::GREEN } else { Color32::from_rgb(0xff, 0x5c, 0x5c) };
        painter.circle_filled(pos2(pill.right() - 10.0, pill.center().y), 3.5, dot);
        if resp.clicked() {
            let tab = if app.is_connect_remote() {
                super::pages::SettingsTab::PhoneConnect
            } else {
                app.connect.open_device(&remote.id);
                super::pages::SettingsTab::Devices
            };
            super::pages::settings_open(app, tab);
            app.settings_open = true;
        }
    }

    // Seek: a thin line under the sleeve and titles, thicker while it has the pointer.
    let held = hold.is_some();
    let (total, mix) = match &hold {
        Some((total, mix, _)) => (*total, *mix),
        None if steer.is_some() => (steer.as_ref().map(|r| r.duration as f32).unwrap_or(0.0), 0.0),
        None => {
            let total = status
                .duration()
                .map(|d| d.as_secs_f32())
                .or(track.as_ref().and_then(|t| t.duration).map(|d| d as f32))
                .unwrap_or(0.0);
            let next = app.queue.upcoming().is_some() || app.autoplay;
            let mix = match (total > 0.0, next, app.queue.repeat) {
                (true, true, repeat) if repeat != Repeat::One => {
                    status.mix_secs(status.duration().or_else(|| track.as_ref().and_then(|t| t.duration).map(|s| std::time::Duration::from_secs(s as u64)))).min(total * 0.5)
                }
                _ => 0.0,
            };
            (total, mix)
        }
    };
    let smooth = match &hold {
        Some((_, _, pos)) => *pos,
        None if steer.is_some() => steer.as_ref().map(|_| app.steer_position() as f32).unwrap_or(0.0),
        None => status.position_smooth().as_secs_f32(),
    };
    let pos = app.seek_drag.unwrap_or(smooth).min(total.max(0.0));
    // YouTube's "Most replayed" graph, risen over the seek line with Alt held over the bar.
    // Literal ids, not the scope's: the bar is drawn from two places (the island's Area,
    // and the panel under Now playing), so its open state carries across the swap.
    let heat_id = egui::Id::unique("bar-heat-shown");
    let open_id = egui::Id::unique("bar-heat-open");
    let heat = (total > 0.0).then(|| app.heatmap(total).cloned()).flatten();
    let heat_was = if heat.is_some() { ctx.data(|d| d.get_temp::<f32>(heat_id)).unwrap_or(0.0) } else { 0.0 };
    // Shown, the graph's strip over the line is part of the seek's target: pointed at, it
    // stays up, and a click on it seeks there.
    let seek_hit = Rect::from_min_max(pos2(text_l, cap.bottom() - 13.0 - HEAT_H * heat_was), pos2(text_r, cap.bottom() - 2.0));
    let sresp = ui.interact(seek_hit, ui.scope_id().with("bar-seek"), if held { Sense::hover() } else { Sense::click_and_drag() });
    let sresp = if total > 0.0 && !held { sresp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { sresp };
    sresp.widget_info(|| egui::WidgetInfo::slider(total > 0.0 && !held, pos as f64, tr!("ui-seek")));
    // Pointed at, the wheel seeks (see `seek_wheel`).
    app.seek_wheel.hover(&sresp);
    let focus = theme::anim_bool(&ctx, "bar-seek-h", total > 0.0 && !held && (sresp.hovered() || sresp.dragged()), 0.15);
    // Alt over the bar brings the graph up; then pointing anywhere in it or the bar keeps
    // it, Alt let go or not.
    let on_bar = sresp.hovered() || sresp.dragged() || ui.rect_contains_pointer(cap);
    let was_open = ctx.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    // Asked every frame: it keeps track of when Alt went down.
    let alt = alt_alone(ui);
    let open = heat.is_some() && on_bar && (was_open || alt);
    ctx.data_mut(|d| d.insert_temp(open_id, open));
    let heat_shown = if heat.is_some() { theme::anim_bool(&ctx, "bar-heat", open, 0.2) } else { 0.0 };
    ctx.data_mut(|d| d.insert_temp(heat_id, heat_shown));
    let (sx0, sx1) = (text_l, text_r);
    let sy = cap.bottom() - 7.0;
    let thick = 2.0 + 2.0 * focus;
    let line_r = Rect::from_min_max(pos2(sx0, sy - thick / 2.0), pos2(sx1, sy + thick / 2.0));
    ui.painter().rect_filled(line_r, thick / 2.0, theme::glass(0.18));
    // Automix's handoff window, tinted on the part still to play.
    if mix > 0.5 {
        let edge = sx0 + (sx1 - sx0) * ((total - mix) / total);
        let band = Rect::from_min_max(pos2(edge, line_r.top()), line_r.max);
        ui.painter().rect_filled(band, thick / 2.0, theme::with_alpha(accent, 0.30));
        let tick = Rect::from_min_size(pos2(edge - 0.75, line_r.top()), vec2(1.5, thick));
        ui.painter().rect_filled(tick, 0.75, theme::with_alpha(accent, 0.9));
    }
    let frac = if total > 0.0 { (pos / total).clamp(0.0, 1.0) } else { 0.0 };
    if frac > 0.0 {
        ui.painter().rect_filled(Rect::from_min_size(line_r.min, vec2(line_r.width() * frac, thick)), thick / 2.0, accent);
    }
    let at = |p: Pos2| (((p.x - sx0) / (sx1 - sx0)).clamp(0.0, 1.0) * total).max(0.0);

    // Sleeve: the mark when nothing is playing; a click goes up into the player.
    match &track {
        Some(t) => {
            // The sleeve keeps its click through the flight (the sheet lands over it);
            // only its painting stands down for the flying sleeve.
            if !in_flight(&ctx) {
                widgets::paint_cover_xfade(ui, egui::Id::unique("player-bar-art"), cover, &t.thumbs, 6.0, 1.0);
            }
            let ar = ui.interact(cover, ui.scope_id().with("bar-art"), Sense::click());
            let ar = named(ar, tr!("ui-open-now-playing")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let ah = theme::anim_bool(&ctx, ar.id.with("h"), ar.hovered(), 0.15);
            if ah > 0.0 {
                // egui has no blur of what's already drawn: frost the sleeve with a milky
                // pane and a scrim, so the art reads soft under the expand mark.
                ui.painter().rect_filled(cover, 6.0, theme::glass(0.16 * ah));
                ui.painter().rect_filled(cover, 6.0, theme::shade(0.3 * ah));
                glyphs::draw(ui, cover.center(), 14.0, glyphs::MAXIMIZE_2, theme::with_alpha(Color32::WHITE, ah));
            }
            if ar.clicked() {
                app.actions.push(Action::OpenNowPlaying(true));
            }
        }
        None => {
            ui.painter().rect_filled(cover, 6.0, theme::glass(0.08));
            app_logo(ui, cover.shrink(2.0), Color32::WHITE, "bitchord-logo", crate::appicon::PNG);
        }
    }

    // Titles, dimmed while the seek line has the pointer; the artist line gives way to
    // the times, which take the same row so nothing overlaps.
    let (title, _) = match &track {
        Some(t) => (t.title.clone(), ()),
        None => ("BitChord".to_owned(), ()),
    };
    // Keep the existing target alive as the pointer or focus moves off the seek band.
    let time_active = ctx.read_response(widgets::time_toggle_id(ui))
        .is_some_and(|r| r.hovered() || r.has_focus());
    let seek_active = !held && (sresp.hovered() || sresp.dragged() || sresp.has_focus());
    let time_focus = theme::anim_bool(&ctx, "bar-time-h", total > 0.0 && (seek_active || time_active), 0.15);
    let fade = 1.0 - 0.7 * time_focus;
    let afade = 1.0 - time_focus;
    let explicit = track.as_ref().is_some_and(|t| t.explicit);
    let (tr, _title_elided) = widgets::title_at_elided(ui, pos2(text_l, cy - 15.0), &title, explicit, theme::semibold(13.0), theme::with_alpha(theme::text(), fade), text_w);
    if let Some(t) = &track {
        let tre = ui.interact(tr, ui.scope_id().with("bar-title"), Sense::click());
        if named(tre, &widgets::song_name(&t.title, t.explicit)).on_hover_text(&t.title).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            app.actions.push(Action::OpenNowPlaying(true));
        }
    }
    let mut ax = text_l;
    if afade > 0.01 && let Some(t) = &track {
        let full_artists = t.artist_line();
        let mut cut = false;
        for (i, a) in t.artists.iter().enumerate() {
            let s = if i + 1 < t.artists.len() { format!("{}, ", a.name) } else { a.name.clone() };
            let (r, elided) = widgets::text_at_elided(ui, pos2(ax, cy + 2.0), &s, theme::regular(11.5), theme::with_alpha(theme::text_dim(), afade), (text_l + text_w - ax).max(10.0));
            let clipped = elided || (i + 1 < t.artists.len() && r.right() > text_l + text_w);
            cut |= clipped;
            if let Some(id) = &a.id {
                let resp = ui.interact(r, ui.scope_id().with(("bar-artist", i)), Sense::click());
                let resp = named(resp, &a.name).on_hover_cursor(egui::CursorIcon::PointingHand);
                let resp = if clipped { resp.on_hover_text(&full_artists) } else { resp };
                if resp.hovered() {
                    ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, theme::text_dim()));
                }
                if resp.clicked() {
                    app.actions.push(Action::Open(Target::Artist(id.clone())));
                }
            } else if clipped {
                ui.interact(r, ui.scope_id().with(("bar-artist-tip", i)), Sense::hover()).on_hover_text(&full_artists);
            }
            ax = r.right();
            if ax > text_l + text_w {
                break;
            }
        }
        // Then the album, as on the website, when the artists leave room for some of it; it
        // opens the album. Most videos and episodes have none.
        if let Some(album) = t.album.as_ref().filter(|a| !cut && !a.name.trim().is_empty()) {
            let sep = if t.artists.is_empty() { "" } else { " • " };
            let byline_font = theme::regular(11.5);
            let byline_color = theme::with_alpha(theme::text_dim(), afade);
            let sep_w = ui.painter().layout_no_wrap(sep.to_owned(), byline_font.clone(), byline_color).size().x;
            let room = text_l + text_w - ax - sep_w;
            if room >= ALBUM_MIN_W {
                ui.painter().text(pos2(ax, cy + 2.0), Align2::LEFT_TOP, sep, byline_font.clone(), byline_color);
                let (r, elided) = widgets::text_at_elided(ui, pos2(ax + sep_w, cy + 2.0), &album.name, byline_font.clone(), byline_color, room);
                if let Some(id) = &album.id {
                    let resp = ui.interact(r, ui.scope_id().with("bar-album"), Sense::click());
                    let resp = named(resp, &album.name).on_hover_cursor(egui::CursorIcon::PointingHand);
                    let resp = if elided { resp.on_hover_text(&album.name) } else { resp };
                    if resp.hovered() {
                        ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, theme::text_dim()));
                    }
                    if resp.clicked() {
                        app.actions.push(Action::Open(Target::Album(id.clone())));
                    }
                } else if elided {
                    ui.interact(r, ui.scope_id().with("bar-album-tip"), Sense::hover()).on_hover_text(&album.name);
                }
            }
        }
    }
    if time_focus > 0.0 && total > 0.0 {
        let col = theme::with_alpha(theme::text(), time_focus);
        let elapsed = widgets::time_galley(ui, &fmt_time(pos as u32), theme::semibold(11.5), theme::text());
        ui.painter().galley(pos2(text_l, cy + 2.0), elapsed, col);
        let g = widgets::time_galley(ui, &super::fmt_end(pos, total, app.time_left), theme::semibold(11.5), theme::text());
        let at = pos2(text_r - g.size().x, cy + 2.0);
        // Wide as the time left gets (the whole song), so a second click lands on it too.
        let w = widgets::time_galley(ui, &super::fmt_end(0.0, total, true), theme::semibold(11.5), theme::text()).size().x;
        let hit = Rect::from_min_max(pos2(text_r - w, at.y), pos2(text_r, at.y + g.size().y));
        widgets::time_toggle(ui, hit, at, g, [theme::with_alpha(theme::text_dim(), time_focus), theme::text()], &mut app.time_left);
    }

    // Right: favourite, lyrics, up next, output, speed, volume. Hovering the volume
    // slides a slider over the others, as in the reference.
    // A steered phone that says its volume is the one the bar shows and turns.
    let vol = volume_now(app);
    let rslot = |i: usize| right_l + 21.0 + i as f32 * 33.0;
    // With the speed button on, it slots in beside the output button and the volume
    // moves a slot along, as in the reference's own order.
    let vol_at = if app.tempo_on { 5 } else { 4 };
    let vol_r = Rect::from_center_size(pos2(rslot(vol_at), cy), Vec2::splat(28.0));
    let slider = Rect::from_min_size(pos2(vol_r.left() - 136.0, cy - 10.0), vec2(129.0, 20.0));
    let open_id = ui.scope_id().with("bar-vol");
    let was = ui.data(|d| d.get_temp::<bool>(open_id).unwrap_or(false));
    // Pointer position, not `rect_contains_pointer`: the window's own title-bar layers
    // sit above this bar, so egui would report the pointer as being over them.
    let hover = |r: Rect| ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| r.contains(p));
    let band = Rect::from_min_max(pos2(slider.left() - 3.0, cy - 14.0), pos2(vol_r.right(), cy + 14.0));
    let open = hover(vol_r) || (was && (hover(band) || ui.input(|i| i.pointer.any_down())));
    ui.data_mut(|d| d.insert_temp(open_id, open));
    let reveal = theme::anim_bool(&ctx, "bar-vol-reveal", open, 0.15);
    let rbtn = |ui: &mut Ui, i: usize, key: &str, name: &str| -> egui::Response {
        let r = Rect::from_center_size(pos2(rslot(i), cy), Vec2::splat(28.0));
        let resp = ui.interact(r, ui.scope_id().with(("bar-r", key)), Sense::click());
        named(resp, name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand)
    };
    if reveal < 0.5 {
        // What's heard, like Now playing's menu: a song version standing in for the video.
        let heard = if held { track.clone() } else { app.playing_track().cloned().or_else(|| track.clone()) };
        let liked = heard.as_ref().is_some_and(|t| app.song_is_liked(&t.id));
        let r = rbtn(ui, 0, "like", if liked { "Remove from favourites" } else { "Add to favourites" });
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
        let pop = heard.as_ref().map_or(0.0, |t| theme::anim_bool(&ctx, ("liked", &t.id), liked, 0.3));
        let dim = if heard.is_some() { 1.0 } else { 0.4 };
        // Held, the star drains and the like goes only once the hold is done (see `ratings`).
        let gesture = super::ratings::like_gesture(ui, &r, heard.as_ref().map(|t| (t.id.clone(), app.generation)), liked, None);
        // The filled star grows in under the ring rather than replacing it, as the
        // reference's own two-weight mark does.
        let tint = theme::lerp_color(ink(h), accent, pop).gamma_multiply(dim);
        glyphs::draw(ui, r.rect.center(), 18.0, glyphs::STAR, tint);
        if pop > 0.0 {
            glyphs::draw(ui, r.rect.center(), 18.0, glyphs::STAR_FILLED, theme::with_alpha(tint, tint.a() as f32 / 255.0 * pop * (1.0 - gesture.progress)));
        }
        if gesture.hint {
            super::ratings::unlike_hint(ui, &r);
        }
        if gesture.activate
            && let Some(t) = heard
        {
            app.actions.push(Action::Like(t, !liked));
        }
        let lyrics_on = app.np_open && app.np_tab == NpTab::Lyrics && !app.no_lyrics();
        let r = rbtn(ui, 1, "lyrics", tr!("settings-lyrics"));
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
        glyphs::draw(ui, r.rect.center(), 18.0, if lyrics_on { glyphs::LYRICS } else { glyphs::LYRICS_OFF }, if lyrics_on { accent } else { ink(h) });
        if r.clicked() {
            app.toggle_lyrics();
        }
        // In now playing the queue is its Up next panel; elsewhere, the side panel.
        let r = rbtn(ui, 2, "queue", tr!("ui-up-next"));
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
        glyphs::draw(ui, r.rect.center(), 18.0, glyphs::QUEUE, if app.queue_shown() { accent } else { ink(h) });
        if r.clicked() {
            app.toggle_queue();
        }
        // Where the music plays: network speakers' kind, its name saying which, lit only while
        // the music goes (or is on its way) to them. Not found yet, or let go of while nothing
        // plays, they're only what's picked.
        use crate::audio::RemoteState;
        let live_out = app.audio.active_output();
        let mut lit = false;
        let mut fallback = false;
        let name = match app.steered() {
            Some(remote) => {
                lit = true;
                format!("Playing on {}", remote.name)
            }
            None => match app.destination.kind() {
                None => {
                    if cfg!(windows) && app.output_mode.is_exclusive() {
                        if let Some(reason) = &live_out.fallback_reason {
                            fallback = true;
                            format!("{} unavailable ({reason}); Shared", app.output_mode.label())
                        } else {
                            lit = true;
                            let dev = if live_out.device_name.is_empty() {
                                super::pages::destination_label(app)
                            } else {
                                live_out.device_name.clone()
                            };
                            if live_out.sample_rate > 0 {
                                format!("{}: {} · {}", app.output_mode.label(), dev, super::pages::format_rate_khz(live_out.sample_rate))
                            } else {
                                format!("{}: {dev}", app.output_mode.label())
                            }
                        }
                    } else {
                        "Output device".to_owned()
                    }
                }
                Some(_) => {
                    let to = super::pages::destination_label(app);
                    if app.destination.is_remote() {
                        match app.audio.remote_state() {
                            RemoteState::Connecting => {
                                lit = true;
                                format!("Connecting to {to}…")
                            }
                            RemoteState::Playing => {
                                lit = true;
                                format!("Playing on {to}")
                            }
                            RemoteState::Failed(_) => format!("Couldn't play on {to}: playing on this computer"),
                            RemoteState::Idle => format!("Output device: {to}"),
                        }
                    } else if cfg!(windows) && app.output_mode.is_exclusive() {
                        if let Some(reason) = &live_out.fallback_reason {
                            fallback = true;
                            format!("{} unavailable ({reason}); {to} (Shared)", app.output_mode.label())
                        } else {
                            lit = true;
                            format!("{}: {to}", app.output_mode.label())
                        }
                    } else {
                        format!("Output device: {to}")
                    }
                }
            },
        };
        let r = rbtn(ui, 3, "output", &name);
        let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
        let steering = app.steered().is_some();
        let glyph = if steering {
            glyphs::PHONE
        } else if app.destination.is_remote() {
            glyphs::AIRPLAY
        } else {
            glyphs::MONITOR_SPEAKER
        };
        let tint = if fallback {
            theme::RED
        } else if lit {
            accent
        } else {
            ink(h)
        };
        glyphs::draw(ui, r.rect.center(), 18.0, glyph, tint);
        super::pages::play_on_menu(app, &r, 320.0);
    } else {
        volume_slider(app, ui, slider, "bar");
    }
    let vol_locked = app.volume_locked();
    let r = rbtn(ui, vol_at, "vol", if vol_locked { "Volume locked at 100%" } else { tr!("ui-mute") });
    let h = theme::anim_bool(&ctx, r.id.with("h"), r.hovered(), 0.15);
    // Three arcs, not two: the desktop app lights them a third at a time.
    let step = glyphs::volume_step(vol);
    let icon_color = if vol_locked {
        theme::text_faint()
    } else {
        theme::lerp_color(theme::text_dim(), theme::text(), h)
    };
    glyphs::draw(ui, r.rect.center(), 18.0, glyphs::VOLUME[step], icon_color);
    if !vol_locked {
        if r.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                set_volume(app, (vol + scroll * app.volume_per_px()).clamp(0.0, 1.0));
            }
        }
        if r.clicked() {
            toggle_mute(app, ui.ctx());
        }
    }
    // The speed button, when the setting is on: the speed it's at, lit (with the dot
    // under it) when it isn't 1×. Clicking opens a small card with its slider.
    if app.tempo_on {
        // What's off normal rides the hover, as upstream's tooltip does: the speed
        // it's at and the reverb's amount.
        let bypassed = app.jam.active() || app.bit_perfect_active();
        let details = [
            (!bypassed && (app.speed - 1.0).abs() > 0.001).then(|| super::pages::times(app.speed)),
            (!bypassed && app.reverb > 0).then(|| tr!("player-reverb-amount", percent = app.reverb)),
        ].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let name = if details.is_empty() { "Playback speed".to_owned() } else { format!("Playback speed · {details}") };
        let resp = rbtn(ui, 4, "tempo", &name);
        tempo_button(app, ui, resp, accent, cap.bottom());
    }

    if let Some(heat) = &heat {
        // The graph rises over the pill's rows above the line (upstream's line runs along
        // its bar's top edge, over the page; the island's runs inside it, under the text),
        // so it is drawn after them.
        paint_heat(ui.painter(), heat, line_r, line_r.left() + line_r.width() * frac, heat_shown, accent);
    }

    // This line's own drag, kept for itself and cleared when it ends: a position
    // another surface left in the shared `seek_drag` is never this line's to commit.
    // The generation alone doesn't tell a steered phone's songs apart, so the
    // displayed song and the steered phone ride along too.
    type BarSeekDrag = (u64, Option<String>, Option<String>, f32);
    let own_id = egui::Id::new("bar-seek-own");
    if total > 0.0
        && let Some(p) = sresp.interact_pointer_pos()
    {
        if sresp.dragged() {
            app.seek_drag = Some(at(p));
            let drag = (app.generation, app.steered().map(|r| r.id), app.shown().map(|t| t.id.clone()), at(p));
            ui.ctx().data_mut(|d| *d.get_temp_mut_or_default::<Option<BarSeekDrag>>(own_id) = Some(drag));
        }
        if sresp.drag_stopped() || sresp.clicked() {
            app.seek_drag = None;
            ui.ctx().data_mut(|d| *d.get_temp_mut_or_default::<Option<BarSeekDrag>>(own_id) = None);
            app.actions.push(Action::Seek(at(p)));
        }
    }
    // A drag here whose target went away under it (the island's hold moving its strip,
    // as the pill grows) ends with no drag stopped: seek to where it got to, rather than
    // leave the line there. Only this line's own drag — its position is its own, not
    // whatever now playing's or the mini player's left in the shared one — and only on
    // the generation, displayed song and steered phone it was dragged on: a bar that
    // comes back after any of them moved on drops it.
    let dragging = sresp.dragged_by(egui::PointerButton::Primary);
    // Literal ids, not the scope's: the bar is drawn from two places (the island's Area,
    // and the panel under Now playing), and the drag must carry across the swap.
    let was_id = egui::Id::new("bar-seek-was-dragged");
    if ui.ctx().data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(was_id), dragging))
        && !dragging
        && let Some((song_gen, phone, song, t)) = ui.ctx().data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<Option<BarSeekDrag>>(own_id), None))
        && song_gen == app.generation
        && phone == app.steered().map(|r| r.id)
        && song == app.shown().map(|t| t.id.clone())
    {
        app.seek_drag = None;
        app.actions.push(Action::Seek(t));
    }
}

/// The player bar's speed button: the speed it's at, lit (with the dot under it) when
/// the speed or the reverb isn't normal. Clicking opens a small card with its sliders.
fn tempo_button(app: &mut App, ui: &mut Ui, resp: egui::Response, accent: Color32, dot_floor: f32) {
    let ctx = ui.ctx().clone();
    let jam = app.jam.active();
    let bp = app.bit_perfect_active();
    let bypassed = jam || bp;
    let changed = !bypassed && ((app.speed - 1.0).abs() > 0.001 || app.reverb > 0);
    let r = resp.rect;
    let h = theme::anim_bool(&ctx, resp.id.with("h"), resp.hovered(), 0.15);
    if h > 0.0 {
        ui.painter().rect_filled(r, r.height() / 2.0, theme::glass(0.10 * h));
    }
    let color = if changed { theme::text() } else { theme::lerp_color(theme::text_dim(), theme::text(), h) };
    let speed = if bypassed { 1.0 } else { app.speed };
    let g = widgets::galley(ui, &super::pages::times(speed), theme::semibold(12.5), color, 60.0);
    ui.painter().galley(r.center() - g.size() / 2.0, g, color);
    if changed {
        ui.painter().circle_filled(pos2(r.center().x, (r.bottom() + 3.0).min(dot_floor)), 2.0, accent);
    }
    // A small card over the button: the speed, its slider under it.
    glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| {
        use crate::audio::tempo::{MAX_SPEED, MIN_SPEED};
        widgets::menu_body(ui, 248.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        ui.add_space(6.0);
        let pad = 10.0;
        if bypassed {
            let note = if jam { super::pages::tempo_in_jam() } else { super::pages::BIT_PERFECT_BYPASS };
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.add(egui::Label::new(egui::RichText::new(note).font(theme::regular(12.5)).color(theme::text_dim())).wrap());
            });
            ui.add_space(6.0);
        }
        ui.add_enabled_ui(!bypassed, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.label(egui::RichText::new(tr!("settings-speed")).font(theme::semibold(13.5)).color(theme::text()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(pad);
                    ui.label(egui::RichText::new(super::pages::times(speed)).font(theme::regular(13.0)).color(theme::text_dim()));
                });
            });
            ui.horizontal(|ui| {
                ui.add_space(pad - 8.0);
                super::pages::slider_track(ui, &mut app.speed, (MIN_SPEED, MAX_SPEED, 0.05), Some(1.0), ui.available_width() - pad + 8.0, tr!("settings-speed"));
            });
            ui.add_space(7.0);
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.label(egui::RichText::new(tr!("settings-reverb")).font(theme::semibold(13.5)).color(theme::text()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(pad);
                    ui.label(egui::RichText::new(super::pages::reverb_amount(app.reverb)).font(theme::regular(13.0)).color(theme::text_dim()));
                });
            });
            let mut reverb = app.reverb as f32;
            ui.horizontal(|ui| {
                ui.add_space(pad - 8.0);
                super::pages::slider_track(ui, &mut reverb, (0.0, 100.0, 5.0), Some(0.0), ui.available_width() - pad + 8.0, tr!("settings-reverb"));
            });
            app.reverb = reverb.round() as u8;
            // The room sizes share the sliders' width.
            ui.horizontal(|ui| {
                ui.add_space(pad);
                let rooms = crate::audio::reverb::RoomSize::ALL;
                let gap = 6.0;
                ui.spacing_mut().item_spacing.x = gap;
                let each = (ui.available_width() - pad - gap * (rooms.len() - 1) as f32) / rooms.len() as f32;
                for room in rooms {
                    if widgets::chip_at_least(ui, room.label(), room == app.reverb_room, each).clicked() {
                        app.reverb_room = room;
                    }
                }
            });
            ui.add_space(4.0);
            // Always there, so the card keeps its size while the slider moves.
            ui.add_space(5.0);
            let (d, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(d.shrink2(vec2(8.0, 0.0)), 0.0, theme::glass(0.08));
            ui.add_space(5.0);
            let normal = (app.speed - 1.0).abs() < 0.001 && app.reverb == 0;
            ui.add_enabled_ui(!normal, |ui| {
                if normal {
                    ui.multiply_opacity(0.4);
                }
                if widgets::menu_action(ui, Some(icon::HISTORY), tr!("ui-back-normal")) {
                    app.speed = 1.0;
                    app.reverb = 0;
                }
            });
        });
        ui.add_space(4.0);
    });
}

/// The sidebar's logomark: the fork's three waves, white on transparent so the tint
/// paints it (the app icon keeps its own colours under the same tint).
const LOGOMARK: &[u8] = include_bytes!("../../assets/icon/logomark.png");

/// An embedded logo fitted into `rect` and tinted, cached by `key`: the sidebar's
/// logomark and the player bar's idle-sleeve app icon.
fn app_logo(ui: &Ui, r: Rect, tint: Color32, key: &'static str, bytes: &'static [u8]) {
    let id = egui::Id::unique(key);
    let tex = match ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        Some(t) => t,
        None => {
            let Ok(img) = image::load_from_memory(bytes) else { return };
            let img = img.into_rgba8();
            let color = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
            let t = ui.ctx().load_texture(key, color, egui::TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(id, t.clone()));
            t
        }
    };
    let size = tex.size_vec2();
    let scale = (r.width() / size.x).min(r.height() / size.y);
    let dst = Rect::from_center_size(r.center(), size * scale);
    ui.painter().image(tex.id(), dst, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
}

/// Where Mute keeps the volume to go back to (the player bar's, the mini player's and
/// the keyboard's — one slot, not one per caller).
pub fn unmute_id() -> egui::Id {
    egui::Id::unique("unmute")
}

/// Mute and back, from the player bar, the mini strip or the keyboard. What the volume
/// was before the mute is remembered, so unmuting returns to it rather than to a guess.
/// The steered phone mutes with the rest: its volume is what the trip reads and turns.
pub fn toggle_mute(app: &mut App, ctx: &egui::Context) {
    if app.volume_locked() {
        return;
    }
    let vol = volume_now(app);
    if vol > 0.0 {
        ctx.data_mut(|d| d.insert_temp(unmute_id(), vol));
        set_volume(app, 0.0);
    } else {
        set_volume(app, ctx.data(|d| d.get_temp::<f32>(unmute_id())).unwrap_or(0.6));
    }
}


/// What volume normalization does to the song playing, for its setting. None while it's off.
pub(super) fn normalization_note(app: &App) -> Option<String> {
    if app.normalize == crate::audio::Normalize::Off {
        return None;
    }
    Some(match app.audio.normalization() {
        None => "no loudness figure from YouTube, so it plays as it is".to_owned(),
        Some(db) if db.abs() < 0.05 => "already at the level".to_owned(),
        Some(db) => format!("turned {} {:.1} dB", if db > 0.0 { "up" } else { "down" }, db.abs()),
    })
}

/// The volume the controls show and turn: a steered phone that says its volume,
/// this computer's own speaker otherwise.
pub(super) fn volume_now(app: &App) -> f32 {
    // While a phone is steered, the level this side last asked it for stands
    // in until the phone could have answered — two turns of the wheel before
    // the next poll would otherwise send the same level twice.
    app.steer_volume_now().unwrap_or_else(|| app.audio.volume())
}

/// One volume change, aimed where it belongs: the steered phone that reports a
/// volume, or this computer's own speaker.
pub(super) fn set_volume(app: &mut App, level: f32) {
    if app.steer_volume_now().is_some() {
        app.steer_volume_sent(level);
        if let Some(remote) = app.steered()
            && remote.kind == "bitchord"
        {
            app.connect.manager.send(
                &remote.id,
                crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                    action: "volume".to_owned(),
                    volume: Some(level.clamp(0.0, 1.0)),
                    ..crate::connect::ConnectControl::default()
                }),
            );
        } else {
            app.connect.link.remote_command(serde_json::json!({ "action": "volume", "value": level }));
        }
    } else {
        app.audio.set_volume(level);
    }
}

/// The volume track: click or drag to set, scroll over it to nudge. Pointed at, the
/// volume shows above the knob.
pub(super) fn volume_slider(app: &mut App, ui: &mut Ui, slider: Rect, salt: &str) {
    let locked = app.volume_locked();
    // A phone too old to say its volume can't be turned from here, so the bar moves this computer's.
    let vol = volume_now(app);
    let mut vresp = ui.interact(
        slider,
        ui.scope_id().with(salt),
        if locked { Sense::hover() } else { Sense::click_and_drag() },
    );
    if !locked {
        vresp = vresp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    vresp.widget_info(|| egui::WidgetInfo::slider(!locked, vol as f64, tr!("ui-volume")));
    let vh = theme::anim_bool(
        ui.ctx(),
        ui.scope_id().with((salt, "h")),
        vresp.hovered() || (!locked && vresp.dragged()),
        0.15,
    );
    let track_r = Rect::from_center_size(slider.center(), vec2(slider.width(), 4.0));
    ui.painter().rect_filled(track_r, 2.0, theme::glass(0.15));
    let fill = Rect::from_min_size(track_r.min, vec2(track_r.width() * vol, 4.0));
    let (bar, knob) = if locked {
        (theme::text_faint(), theme::text_dim())
    } else if app.accent_controls {
        let a = app.accent_color();
        (a, a)
    } else {
        (theme::lerp_color(theme::text_dim(), theme::text(), vh), theme::text())
    };
    ui.painter().rect_filled(fill, 2.0, bar);
    ui.painter().circle_filled(
        pos2(fill.right(), track_r.center().y),
        2.0 + if locked { 2.0 } else { 4.5 } * vh,
        knob,
    );
    if !locked {
        if let Some(p) = vresp.interact_pointer_pos()
            && (vresp.dragged() || vresp.clicked())
        {
            set_volume(app, ((p.x - track_r.left()) / track_r.width()).clamp(0.0, 1.0));
        }
        if vresp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                set_volume(app, (vol + scroll * app.volume_per_px()).clamp(0.0, 1.0));
            }
        }
    }
    if vh > 0.0 {
        // Where the volume is now, after this frame's drag or scroll. Above everything,
        // so the player bar's popup slider doesn't cut it off.
        let now = volume_now(app);
        let label = if locked {
            "100% (Locked)".to_owned()
        } else {
            format!("{}%", (now * 100.0).round())
        };
        let at = pos2(track_r.left() + track_r.width() * now, track_r.top() - 12.0);
        let layer = egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with((salt, "pct")));
        ui.ctx().layer_painter(layer).text(at, Align2::CENTER_BOTTOM, label, theme::semibold(12.0), theme::with_alpha(theme::text(), vh));
    }
}

// ------------------------------------------------------------------ queue drawer

/// The side Up next's width: narrowest, as it starts, and widest.
pub const QUEUE_W: (f32, f32, f32) = (300.0, 340.0, 720.0);
/// What the page keeps beside a widened Up next.
pub const QUEUE_PAGE_MIN: f32 = 480.0;

/// The width saved, or as it starts.
pub fn load_queue_w(saved: Option<String>) -> f32 {
    saved.and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(QUEUE_W.1).clamp(QUEUE_W.0, QUEUE_W.2)
}

/// How wide Up next is drawn: as dragged, within `room`, but never narrower than its least.
pub fn queue_w(app: &App, room: f32) -> f32 {
    app.queue_w.min(room).max(QUEUE_W.0)
}

/// Up next's left edge (`panel` is the panel): drag it to make Up next wider or narrower,
/// within `room`; a double click puts it back.
pub fn queue_resize_handle(app: &mut App, ctx: &egui::Context, panel: Rect, room: f32) {
    // Below the title bar's row, which moves the window, and mostly over the panel: the
    // page's scroll bar is just left of it.
    let edge = Rect::from_min_max(pos2(panel.left() - 2.0, panel.top() + super::titlebar::HEIGHT), pos2(panel.left() + 5.0, panel.bottom()));
    egui::Area::new(egui::Id::unique("queue-resize")).order(egui::Order::Middle).fixed_pos(edge.min).show(ctx, |ui| {
        let resp = ui.allocate_rect(edge, Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if resp.dragged() {
            // Leftwards is wider. From the width drawn, so a drag starts where the edge is.
            let from = app.queue_w.min(room).max(QUEUE_W.0);
            app.queue_w = (from - resp.drag_delta().x).clamp(QUEUE_W.0, room.clamp(QUEUE_W.0, QUEUE_W.2));
        }
        if resp.double_clicked() {
            app.queue_w = QUEUE_W.1;
        }
        let shown = theme::anim_bool(ctx, "queue-resize-hover", resp.hovered() || resp.dragged(), 0.12);
        if shown > 0.0 {
            let x = panel.left() + 1.0;
            ui.painter().line_segment([pos2(x, edge.top()), pos2(x, edge.bottom())], egui::Stroke::new(2.0, theme::with_alpha(theme::text(), 0.3 * shown)));
        }
    });
}

pub fn queue_drawer(app: &mut App, ui: &mut Ui) {
    // Below the window buttons when they're over the drawer's top, not beside them: its
    // Close next to the window's own was easy to mix up.
    let top = ui.cursor().min.y;
    if let Some(b) = super::titlebar::buttons_rect(ui.ctx()).filter(|b| b.left() < ui.max_rect().right() && b.bottom() > top) {
        ui.add_space(b.bottom() + 8.0 - top);
    }
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tr!("ui-up-next")).font(theme::bold(20.0)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Picking songs out of the queue, for what to do with them at once below the
            // list: Clear queue and Save queue stand down, so neither reads as working on
            // just the picks.
            let picking = app.queue.sel.on;
            if !picking {
                // Left of Close, with more in the queue than the song playing.
                if app.queue.tracks.len() > usize::from(app.queue.index.is_some()) && icon_button(ui, icon::TRASH_2, 15.0, tr!("ui-clear-queue"), false).clicked() {
                    app.actions.push(Action::QueueClear);
                }
                // Left of Clear queue, signed in: all of it into a new playlist or one of yours.
                if app.logged_in && !app.queue.tracks.is_empty() && icon_button(ui, icon::LIST_PLUS, 15.0, tr!("ui-save-queue"), false).clicked() {
                    app.actions.push(Action::AddToPlaylist(app.queue.songs_once()));
                }
            }
            if icon_button(ui, icon::X, 16.0, tr!("ui-close-queue"), false).clicked() {
                app.queue_open = false;
            }
            // Left of Close: the picks' own button.
            if !app.queue.tracks.is_empty() {
                let what = if picking { tr!("ui-done") } else { tr!("ui-select") };
                if icon_button(ui, icon::LIST_CHECKS, 15.0, what, false).clicked() {
                    if picking {
                        app.queue.sel.clear();
                    } else {
                        app.queue.sel.start();
                    }
                }
            }
        });
    });
    ui.add_space(8.0);
    queue_list(app, ui, "drawer", 14.0);
}

/// "Playing from playlist", and its name, which opens it.
fn playing_from(app: &mut App, ui: &mut Ui) {
    let Some((kind, name, target)) = app.playing_from() else { return };
    ui.label(egui::RichText::new(format!("Playing from {kind}")).font(theme::regular(12.5)).color(theme::text_dim()));
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
    let (r, elided) = widgets::text_at_elided(ui, pos2(rect.left(), rect.top() + 1.0), &name, theme::semibold(15.0), theme::text(), w);
    let resp = named(ui.interact(r, ui.scope_id().with("playing-from"), Sense::click()), &name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let resp = if elided { resp.on_hover_text(&name) } else { resp };
    if resp.hovered() {
        ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, theme::text()));
    }
    if resp.clicked() {
        // Liked Music is Library › Songs, where it was played from.
        let liked = matches!(&target, Target::Playlist(id) if id == super::lists::LIKED_MUSIC);
        app.actions.push(if liked { Action::Go(Page::Library(LibTab::Songs)) } else { Action::Open(target) });
    }
    ui.add_space(8.0);
}

/// The whole queue, scrolled to the current song when it changes: the songs already
/// played are above it. Shared by the drawer and now playing.
/// `bar_inset`: the strip at the right that stays clear of the rows, where the panel's
/// scroll bar hugs the edge — so it never crosses the remove ✕ or the ⋯ menu, and a
/// scrub down it doesn't light the rows' ✕ buttons up as it passes.
pub fn queue_list(app: &mut App, ui: &mut Ui, salt: &str, bar_inset: f32) {
    let rows = super::pages::Rows::new(app, ui.input(|i| i.time)).without_replay();
    if app.queue.tracks.is_empty() {
        app.queue.sel.clear();
        ui.label(egui::RichText::new(tr!("ui-empty-queue")).color(theme::text_dim()));
        return;
    }
    // Picking songs out of the queue: checkboxes lead the rows, clicks pick (Shift-click a
    // run of them), and a bar below takes what the picks are for.
    let picking = app.queue.sel.on;
    let start = app.queue.index.unwrap_or(0);
    // Above the list, so they stay in sight however far up it's scrolled.
    playing_from(app, ui);
    widgets::check(ui, &mut app.autoplay, &tr!("ui-auto-similar"));
    ui.add_space(6.0);
    // A new current song (or a new queue) brings it back to the top of the list.
    let mut area = egui::ScrollArea::vertical().id_salt(("queue", salt)).auto_shrink(false);
    let shown = egui::Id::unique(("queue-at", salt));
    let at = (app.queue.index, app.queue.current().map(|t| t.id.clone()));
    if ui.data(|d| d.get_temp::<(Option<usize>, Option<String>)>(shown)).as_ref() != Some(&at) {
        ui.data_mut(|d| d.insert_temp(shown, at));
        let h = widgets::ROW_H + ui.spacing().item_spacing.y;
        area = area.vertical_scroll_offset(start as f32 * h);
    }
    // A pick made while picking goes on `sel` once the list is done with `app.queue`; the
    // click itself is read inside, where it's borrowed.
    let mut picked_click = None;
    area.show(ui, |ui| {
        // The rows keep off the panel's edge by `bar_inset`, where the scroll bar hugs
        // the edge: it never crosses the remove ✕ or the ⋯ menu, and a scrub down it
        // doesn't light the rows' ✕ buttons up as it passes.
        let width = ui.max_rect().width() - bar_inset;
        ui.allocate_ui(vec2(width, 0.0), |ui| {
            let accent = app.accent_color();
            // Songs played from your own playlist can come out of it, by their row.
            let (editing, deleting) = (app.editing(), app.deleting().map(str::to_owned));
            let lists = &app.lists;
            let known: Vec<Option<std::sync::Arc<super::queue::Row>>> = (0..app.queue.tracks.len()).map(|i| app.queue.row(i)).collect();
            let own = |i: usize| known.get(i).cloned().flatten().filter(|r| editing && super::collections::own_row_in(lists, deleting.as_deref(), r).is_some());
            let (queue, liked, acts, has_current, drag, sel, picked_click) = (&app.queue.tracks, &app.liked, &mut app.actions, app.queue.index.is_some(), &mut app.row_drag, &app.queue.sel, &mut picked_click);
            let dur_col = widgets::list_dur_col(queue.iter());
            // Songs can be dragged into another order, those played too, as in YouTube
            // Music's queue, and songs dragged in from other lists land where they're let
            // go; in a room only the host drives, that's the relay's to say. Not while
            // picking: the picks go by place, so nothing moves.
            let (list, movable) = (egui::Id::unique(("queue", salt)), !app.jam.locked() && !picking);
            let top = ui.cursor().top();
            // The whole queue: the songs already played stay above the one playing.
            widgets::visible_rows(ui, queue.len(), |ui, i| {
                let t = &queue[i];
                let current = i == start && has_current;
                if movable && !current {
                    row_drag::grip(ui, drag, list, i, t);
                }
                let remove = own(i).map(widgets::PlaylistRemove::Queued);
                let queue_remove = (!current && drag.is_none() && !picking).then_some(i);
                let o = widgets::RowOpts { current, hide_duration_hover: !current, remove, queue_remove, dur_col, selected: picking.then(|| sel.rows.contains(&i)), hidden: app.hidden_tracks.contains(&t.id), ..rows.opts(liked, t, None, false) };
                let resp = widgets::track_row(ui, t, &o, acts);
                // Ctrl-click picks one, Shift-click a run of them, a plain one while picking
                // toggles, and with Double-click to play picks it alone: the playing row picks
                // like the rest.
                let click = widgets::row_click(ui, &resp, false, picking, sel.mode);
                if let Some(pick) = click.pick {
                    *picked_click = Some((i, pick));
                }
                if click.play {
                    // The playing row pauses/resumes instead of doing nothing.
                    acts.push(if current { Action::TogglePlay } else { Action::QueueJump(i) });
                }
                if !current && drag.is_none() && !picking && ui.rect_contains_pointer(Rect::from_min_max(resp.rect.min, pos2(resp.rect.right() + 42.0, resp.rect.bottom()))) {
                    // The remove ✗, in the length's place — the length makes way for it
                    // while the row is hovered (RowOpts::hide_duration_hover).
                    let x = Rect::from_center_size(resp.rect.right_center() - vec2(26.0, 0.0), Vec2::splat(28.0));
                    let xr = named(ui.interact(x, resp.id.with("rm"), Sense::click()), "Remove from queue").on_hover_cursor(egui::CursorIcon::PointingHand);
                    ui.painter().circle_filled(x.center(), 14.0, theme::panel(0.6));
                    icon_at(ui, x.center(), icon::X, 14.0, theme::text());
                    if xr.clicked() {
                        acts.push(Action::QueueRemove(i));
                    }
                }
            });
            let rows = row_drag::Rows { top, first: 0, lowest: 0, end: queue.len(), accent, spaced: None };
            if let Some(d) = row_drag::feedback(ui, drag, list, rows) {
                acts.push(Action::QueueMove { from: d.from, gap: d.gap, id: d.id });
            }
            if movable && let Some((gap, track)) = row_drag::receive(ui, drag, list, rows) {
                acts.push(Action::QueueInsert { gap, track });
            }
            // Room under the last song for the pick bar, so it scrolls clear of the bar.
            if picking {
                ui.add_space(64.0);
            }
        });
    });
    if let Some((i, pick)) = picked_click {
        app.queue.sel.click(i, pick);
    }
    if picking {
        pick_bar(app, ui.ctx(), ui.max_rect(), salt);
    }
}

/// While picking songs out of the queue (#754): what to do with the picks, floating over
/// the bottom of the list (`area`). Shift+arrows extend the pick, Ctrl+A (Cmd+A on macOS)
/// picks all of them.
fn pick_bar(app: &mut App, ctx: &egui::Context, area: Rect, salt: &str) {
    let n = app.queue.tracks.len();
    // Keys the picks answer to, with nothing in front of them and no box to type into.
    // (Upstream's hotkeys.capturing() has no counterpart: the fork never ported those.)
    let covered = egui::Popup::is_any_open(ctx) || ctx.memory(|m| m.top_modal_layer()).is_some() || app.dialog.is_some();
    let (mut extend, mut all) = (None, false);
    if !covered && !ctx.egui_wants_keyboard_input() {
        // Shift+arrows walk the pick, and with just Shift, so a caret or a listbox
        // elsewhere keeps its own; Ctrl+A takes (or leaves) all of them.
        let shifted = |key: egui::Key| {
            ctx.input(|i| {
                i.events.iter().any(|e| matches!(e, egui::Event::Key { key: which, pressed: true, modifiers, .. } if *which == key && modifiers.shift && !modifiers.ctrl && !modifiers.alt && !modifiers.command && !modifiers.mac_cmd))
            })
        };
        extend = if shifted(egui::Key::ArrowDown) {
            Some(true)
        } else if shifted(egui::Key::ArrowUp) {
            Some(false)
        } else {
            None
        };
        all = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::A));
    }
    if let Some(down) = extend {
        let from = app.queue.sel.cursor.or(app.queue.sel.anchor).unwrap_or(0);
        let to = if down { (from + 1).min(n - 1) } else { from.saturating_sub(1) };
        let anchor = app.queue.sel.anchor.unwrap_or(from);
        app.queue.sel.rows = (anchor.min(to)..=anchor.max(to)).collect();
        app.queue.sel.cursor = Some(to);
        app.queue.sel.anchor = Some(anchor);
    }
    if all {
        app.queue.sel.pick_all(n);
    }
    let mut acts = Vec::new();
    egui::Area::new(egui::Id::unique(("queue-pick-bar", salt)))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(pos2(area.center().x, area.bottom() - 14.0))
        .show(ctx, |ui| {
            glass::framed(ui, egui::Margin { left: 20, right: 10, top: 8, bottom: 8 }, &glass::Material::card(glass::ambient(&ctx)), |ui| {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let picked = app.queue.sel.rows.len();
                        let count = if picked == 0 { tr!("ui-select-songs").to_owned() } else { tr!("ui-selected-count", count = picked) };
                        ui.label(egui::RichText::new(count).font(theme::semibold(14.0)).color(theme::text()));
                        ui.add_space(6.0);
                        if picked > 0 {
                            // The picks in queue order, into a playlist of the listener's.
                            if widgets::icon_button(ui, icon::LIST_PLUS, 16.0, tr!("ui-add-playlist"), false).clicked() {
                                acts.push(Action::AddToPlaylist(app.queue.sel.rows.iter().filter_map(|&i| app.queue.tracks.get(i)).cloned().collect()));
                            }
                            if widgets::icon_button(ui, icon::TRASH_2, 15.0, tr!("ui-remove-queue"), false).clicked() {
                                acts.push(Action::QueueRemoveMany(app.queue.sel.rows.iter().copied().collect()));
                            }
                        }
                        if widgets::icon_button(ui, icon::LIST_CHECKS, 15.0, if picked == n { tr!("ui-select-none") } else { tr!("ui-select-all") }, false).clicked() {
                            app.queue.sel.pick_all(n);
                        }
                        if widgets::icon_button(ui, icon::X, 16.0, tr!("ui-done-selecting"), false).clicked() {
                            app.queue.sel.clear();
                        }
                    });
            });
        });
    // What the picks were for: with them gone, picking is done. Signed out, adding them to a
    // playlist only asks to sign in, so they stay picked.
    if !acts.is_empty() {
        if app.logged_in || !matches!(acts[..], [Action::AddToPlaylist(_)]) {
            app.queue.sel.clear();
        }
        app.actions.extend(acts);
    }
}

// ------------------------------------------------------------------ toast

/// Timed by `super::clock`, as the toast's time runs out in `logic`.
pub fn toast(app: &mut App, ctx: &egui::Context) {
    let now = super::clock();
    let Some((msg, shown)) = &app.toast else { return };
    if *shown < 0.0 {
        return;
    }
    let (msg, shown) = (msg.clone(), *shown);
    let mut age = (now - shown) as f32;
    let hold = app.toast_hold();
    let undo = app.undo.is_some();
    // An export's toast carries the folder it saved to, as its Open folder button.
    let folder = app.shown_folder().cloned();
    // Pointed at, it stays (and comes back if it was fading), to be read or undone.
    let over = ctx.pointer_hover_pos().zip(ctx.memory(|m| m.area_rect(egui::Id::unique("toast")))).is_some_and(|(p, r)| r.contains(p));
    if over && age > 0.25 {
        age = 0.25;
        if let Some((_, s)) = &mut app.toast {
            *s = now - 0.25;
        }
    }
    let t = theme::ease_out(age / 0.25) * (1.0 - ((age - hold) / 0.4).clamp(0.0, 1.0));
    let screen = ctx.content_rect();
    let (mut clicked, mut open) = (false, false);
    egui::Area::new(egui::Id::unique("toast"))
        .order(egui::Order::Tooltip)
        .pivot(Align2::CENTER_BOTTOM)
        // Above the player bar; in the mini player, over the strip's middle.
        .fixed_pos(Pos2::new(screen.center().x, if screen.height() < 200.0 { screen.center().y + 22.0 } else { screen.bottom() - 104.0 } + 14.0 * (1.0 - t)))
        .show(ctx, |ui| {
            ui.set_opacity(t);
            glass::framed(ui, egui::Margin::symmetric(18, 12), &glass::Material::card(glass::ambient(&ctx)), |ui| {
                    ui.set_max_width(520.0);
                    let color = theme::text();
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(msg.as_str()).font(theme::regular(14.0)).color(color));
                        if undo {
                            ui.add_space(10.0);
                            let text = ui.painter().layout_no_wrap(tr!("ui-undo").to_owned(), theme::semibold(14.0), color);
                            let (r, resp) = ui.allocate_exact_size(text.size(), Sense::click());
                            let resp = named(resp, tr!("ui-undo")).on_hover_text(tr!("ui-undo-shortcut")).on_hover_cursor(egui::CursorIcon::PointingHand);
                            if resp.hovered() {
                                ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, color));
                            }
                            ui.painter().galley(r.min, text, color);
                            clicked = resp.clicked();
                        } else if folder.is_some() {
                            ui.add_space(10.0);
                            let text = ui.painter().layout_no_wrap(tr!("nav-open-folder").to_owned(), theme::semibold(14.0), color);
                            let (r, resp) = ui.allocate_exact_size(text.size(), Sense::click());
                            let resp = named(resp, tr!("nav-open-folder")).on_hover_cursor(egui::CursorIcon::PointingHand);
                            if resp.hovered() {
                                ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, color));
                            }
                            ui.painter().galley(r.min, text, color);
                            open = resp.clicked();
                        }
                    });
                });
        });
    if clicked {
        app.actions.push(Action::Undo);
    }
    if open && let Some(dir) = folder {
        crate::downloads::open_dir(&dir);
    }
    // Frames only while it fades in or out; in between it just waits.
    if (0.25..hold).contains(&age) {
        ctx.request_repaint_after(std::time::Duration::from_secs_f32(hold - age));
    } else if age < hold + 0.4 {
        ctx.request_repaint();
    } else {
        // Faded out: gone, whatever else would have kept it.
        app.toast = None;
        app.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::{BAR_GUTTER, QUEUE_W, cover_play_rect, held_centre, load_queue_w};

    /// Up next starts at its own width; saved, it stays between its narrowest and widest.
    #[test]
    fn queue_width_loads_within_its_range() {
        assert_eq!(load_queue_w(None), QUEUE_W.1);
        assert_eq!(load_queue_w(Some("x".into())), QUEUE_W.1);
        assert_eq!(load_queue_w(Some("NaN".into())), QUEUE_W.1);
        assert_eq!(load_queue_w(Some("512".into())), 512.0);
        assert_eq!(load_queue_w(Some("10".into())), QUEUE_W.0);
        assert_eq!(load_queue_w(Some("5000".into())), QUEUE_W.2);
    }

    /// The sidebar's cover play button is the middle of the cover, clear of its rim, so the
    /// rest of the cover (and the row) still opens the playlist (#633).
    #[test]
    fn the_sidebar_play_button_keeps_off_the_covers_rim() {
        let cover = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(36.0, 36.0));
        let play = cover_play_rect(cover);
        assert_eq!(play.center(), cover.center());
        assert_eq!(play.size(), egui::vec2(26.0, 26.0));
        assert!(cover.contains_rect(play));
        assert!(play.contains(cover.center()));
        assert!(!play.contains(cover.left_top()));
        assert!(!play.contains(cover.right_bottom()));
    }

    #[test]
    fn island_holds_mid_glide_and_stays_clear_of_the_queue() {
        let ctx = egui::Context::default();
        let width = 668.0;
        let frame = |time, right, held| {
            let page = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(right, 600.0));
            let mut x = 0.0;
            ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |_| {
                x = held_centre(&ctx, page, width, held);
            }).drop_without_applying_deltas();
            x
        };

        assert_eq!(frame(0.0, 1120.0, false), 560.0);
        frame(0.01, 960.0, false);
        let moving = frame(0.04, 960.0, false);
        assert!(480.0 < moving && moving < 560.0);
        assert_eq!(frame(0.05, 960.0, true), moving);
        assert_eq!(frame(0.50, 960.0, true), moving);
        assert_eq!(frame(0.51, 960.0, false), moving);
        assert_eq!(frame(0.80, 960.0, false), 480.0);

        let shifted = frame(0.81, 780.0, true);
        assert_eq!(shifted + width / 2.0, 780.0 - BAR_GUTTER);
        assert_eq!(frame(1.0, 780.0, false), shifted);
        assert_eq!(frame(1.30, 780.0, false), 390.0);
    }
}
