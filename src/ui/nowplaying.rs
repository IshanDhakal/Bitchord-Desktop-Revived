//! Now-playing overlay: big art + synced lyrics / up next, over the full-strength
//! animated background. The lyrics themselves are drawn by `karaoke` (a port of the
//! better-lyrics renderer); this adds their toolbar and the plain-text fallback.

use egui::{Color32, Pos2, Rect, Sense, Ui, Vec2, pos2, vec2};

use super::widgets::{self, named, text_at};
use super::{Action, App, NpTab, Repeat, Sleep, glass, glyphs, karaoke};
use crate::lyrics::{Lyrics, Sync, SyncKind};
use crate::shader::Params;
use crate::theme::{self, icon};

/// A video's glow: its colours now, where they're easing to, and its picture.
pub(super) struct Glow {
    current: Vec<[f32; 3]>,
    target: Vec<[f32; 3]>,
    tex: egui::TextureHandle,
}

/// BitChord-PC's full-screen spring (fullScreenTransition.ts): critically damped,
/// Ω = 7.5 — a ~0.45 s settle without bounce — 480 ms in and 420 ms out, restarting
/// from wherever a reversed flight stood so rapid open/close continues smoothly.
const OPEN_SECS: f64 = 0.480;
const CLOSE_SECS: f64 = 0.420;
const OMEGA: f32 = 7.5;

fn spring(u: f32) -> f32 {
    if u <= 0.0 {
        return 0.0;
    }
    if u >= 1.0 {
        return 1.0;
    }
    let e = (-OMEGA * u).exp();
    (1.0 - (1.0 + OMEGA * u) * e) / (1.0 - (1.0 + OMEGA) * (-OMEGA).exp())
}

/// The flight in progress: where it stands (0 at the pill, 1 fully open) and when it
/// began, so a direction change takes over from the current position.
#[derive(Clone, Copy)]
struct NpOpen {
    on: bool,
    from: f32,
    t0: f64,
}

pub(super) fn open_progress(ctx: &egui::Context, on: bool) -> f32 {
    let now = ctx.input(|i| i.time);
    let id = egui::Id::unique("np-open-spring");
    // Reduce motion lands the flight at once.
    if theme::speed() <= 0.0 {
        let target = if on { 1.0 } else { 0.0 };
        ctx.data_mut(|d| d.insert_temp(id, NpOpen { on, from: target, t0: now }));
        return target;
    }
    let mut a = ctx.data(|d| d.get_temp::<NpOpen>(id)).unwrap_or(NpOpen { on, from: 0.0, t0: now });
    let val = |a: NpOpen| -> f32 {
        let dur = if a.on { OPEN_SECS } else { CLOSE_SECS };
        let u = ((now - a.t0) / dur).clamp(0.0, 1.0) as f32;
        let target = if a.on { 1.0 } else { 0.0 };
        a.from + (target - a.from) * spring(u)
    };
    if a.on != on {
        a.from = val(a);
        a.on = on;
        a.t0 = now;
    }
    let v = val(a);
    ctx.data_mut(|d| d.insert_temp(id, a));
    let dur = if a.on { OPEN_SECS } else { CLOSE_SECS };
    if now - a.t0 < dur {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    v
}

/// The sheet's artwork flight: while it runs the sleeve is drawn where the player
/// bar's art is, growing into the column's place (BitChord-PC's artwork FLIP).
#[derive(Clone, Copy)]
struct Flight {
    pill_art: Rect,
    t: f32,
}

pub fn overlay(app: &mut App, ctx: &egui::Context, now: f64) {
    use crate::preset::BgMode;
    const SWIPE_KEY: &str = "now-playing";
    let on = app.np_open && app.current().is_some();
    let t = open_progress(ctx, on);
    if t < 1.0 {
        super::bar_swipe::reset(ctx, SWIPE_KEY);
    }
    if t <= 0.001 {
        app.visualizer.hide();
        // Closed: nothing to decode for. It picks up from the music's place when opened.
        if app.video.take().is_some() {
            app.video_frame = None;
            app.glow = None;
        }
        return;
    }
    let screen = ctx.content_rect();
    // The player brings its own transport, so it takes the whole window: the capsule
    // under it belongs to the pages it covers.
    let full = screen;
    // The sheet grows out of the player bar's pill and collapses back into it, its
    // rect interpolated between the two — and the pill's art stands down for the
    // flight, so only the flying sleeve is seen between the two places.
    let pill = super::shell::pill_rect(ctx, full);
    let pill_art = super::shell::pill_art_rect(ctx, pill);
    let flying = t < 0.999;
    super::shell::set_flight(ctx, flying);
    let rect = Rect::from_min_max(pill.min.lerp(full.min, t), pill.max.lerp(full.max, t));
    let corner = (super::shell::BAR_H / 2.0) * (1.0 - t);
    // The flight's own progress: 0 as it starts, 1 as it lands, whichever way it goes.
    let prog = if on { t } else { 1.0 - t };
    // The backdrop blooms in over the open's first third and dissolves back into the
    // pill over the close; the whole sheet fades only in the close's last part, so the
    // real pill shows through as the copy lands on it.
    let bloom = if on { (prog / 0.35).clamp(0.0, 1.0) } else { 1.0 - ((prog - 0.38) / 0.54).clamp(0.0, 1.0) };
    let root = if on { 1.0 } else { 1.0 - ((prog - 0.85) / 0.15).clamp(0.0, 1.0) };
    // Chrome — everything but the artwork — rises in over the open's last stretch and
    // falls away first on the close.
    let chrome = root * (if on { ((prog - 0.16) / 0.62).clamp(0.0, 1.0) } else { 1.0 - (prog / 0.42).clamp(0.0, 1.0) });
    let dy = if on { 14.0 * (1.0 - ((prog - 0.12) / 0.72).clamp(0.0, 1.0)) } else { 10.0 * (prog / 0.5).clamp(0.0, 1.0) };
    let look = app.look();
    let b = &look.background;
    let video_only = app.fullscreen && app.video_full;
    let video_only = video_only.then(|| app.shown_video().cloned()).flatten();
    egui::Area::new(egui::Id::unique("now-playing"))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            // Swallow input so the page underneath doesn't react.
            let sheet_id = ui.allocate_rect(rect, Sense::click_and_drag()).id;
            if let Some(video) = &video_only {
                app.visualizer.hide();
                video_fullscreen(app, ui, rect, video, now);
                return;
            }
            // It covers the window's top too: that still moves the window.
            if !app.fullscreen {
                super::titlebar::drag_area(ui, Rect::from_min_size(rect.min, vec2(rect.width(), super::titlebar::HEIGHT)), "now-playing");
            }
            let painter = ui.painter_at(rect);
            let mode = app.np_bg.unwrap_or(b.mode);
            let art = matches!(mode, BgMode::Kawarp | BgMode::CoverStatic);
            let veil = bloom * root;
            if veil < 1.0 {
                // While the sheet is still mostly the pill the backdrop is a veil of
                // the view's own colour the glass shows through — the shader pass the
                // painter cannot alpha joins once the sheet has landed.
                painter.rect_filled(rect, corner, theme::with_alpha(look.solid(), veil));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
            } else if mode == BgMode::CoverFullbleed {
                // The cover itself fills the screen behind a scrim. With the lyrics-only
                // layout on a wide window it fills the height on the left instead and
                // fades out toward the lyrics (reCover).
                let solid = look.solid();
                painter.rect_filled(rect, 0.0, solid);
                if let Some(track) = app.shown() {
                    let side_by_side = look.cover.layout == crate::preset::Layout::LyricsOnly && rect.width() >= 900.0;
                    let area = if side_by_side { Rect::from_min_size(rect.min, Vec2::splat(rect.height())) } else { rect };
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
                    child.set_clip_rect(area);
                    widgets::paint_song_cover_fill(&child, area, track, Color32::from_gray((b.np_dim.clamp(0.0, 1.0) * 255.0) as u8));
                    if side_by_side {
                        let fade = Rect::from_min_max(pos2(area.center().x - area.width() * 0.1, area.top()), area.max);
                        super::shell::hgradient(&painter, fade, Color32::TRANSPARENT, solid);
                    }
                }
            } else if let Some(bg) = app.bg.as_ref().filter(|_| art && !app.disable_blur) {
                let blend = theme::ease_in_out(((now - app.art_changed) / 1.4) as f32);
                // Paused playback and a Solid page preset schedule no other frame for this
                // fade, so it would stall at its first value until other input arrives.
                if blend < 1.0 {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
                }
                let level = if app.reactive_bg && app.playing() { app.audio.status.level() * b.reactive } else { 0.0 };
                bg.paint(
                    &painter,
                    rect,
                    Params {
                        time: app.bg_time as f32,
                        blend,
                        intensity: if mode == BgMode::CoverStatic { 0.0 } else { b.intensity },
                        saturation: b.saturation,
                        dim: b.np_dim,
                        scale: b.scale + level.min(0.5) * 0.12,
                    },
                );
            } else if mode == BgMode::Solid {
                painter.rect_filled(rect, 0.0, look.solid());
            } else {
                painter.rect_filled(rect, 0.0, theme::lerp_color(theme::bg(), app.accent_color(), 0.25));
            }
            let k = b.scrim / 0.3;
            let scrim_top = theme::shade((0.18 * k).min(0.95));
            let scrim_bottom = theme::shade((0.42 * k).min(0.95));
            super::shell::vgradient(ui.painter(), rect, theme::with_alpha(scrim_top, veil), theme::with_alpha(scrim_bottom, veil));
            // The spectrum at the view's foot, over the scrim and behind everything the
            // view draws above it, whichever tab is showing. Not on the close flight:
            // the strip is pinned to the sheet's foot and floored at 160 pt, so as the
            // sheet collapses into the minibar's 56 pt pill it would stand over the
            // pill at full height. It drops out the moment the close begins, and the
            // rest of the close animation carries on as it was.
            if on {
                super::visualizer::draw(app, ui, rect);
            } else {
                app.visualizer.hide();
            }
            if app.ambient_light && app.shown_video().is_some() {
                paint_glow(app, ui, rect);
            }
            // The layout stays the open view's the whole flight: only what the sheet
            // has grown to is revealed, with the chrome faded in and settled by the
            // spring's end.
            let content = full.shrink2(vec2(32.0, 20.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(content.translate(vec2(0.0, dy))));
            child.set_clip_rect(rect);
            if chrome < 1.0 {
                child.multiply_opacity(chrome);
                if chrome > 0.001 {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
                }
            }
            let flight = flying.then(|| Flight { pill_art, t });
            body(app, &mut child, now, flight);
            // A finger swiping down it closes it, as on the bar; not one dragging the
            // lyrics, the seek line or the window. After `body`, so those drags are known.
            if t >= 1.0 {
                super::bar_swipe::swipe(app, ctx, rect, SWIPE_KEY, Some(sheet_id));
            }
        });
}

/// The chevron that closes now playing, drawn from two strokes with a round joint —
/// the way the window buttons draw theirs, with no font involved.
fn chevron_down(ui: &Ui, center: egui::Pos2, half: f32, color: Color32) {
    let stroke = egui::Stroke::new(2.0, color);
    let left = center + vec2(-half, -half * 0.45);
    let point = center + vec2(0.0, half * 0.55);
    let right = center + vec2(half, -half * 0.45);
    ui.painter().line_segment([left, point], stroke);
    ui.painter().line_segment([point, right], stroke);
    ui.painter().circle_filled(point, stroke.width / 2.0, color);
}

/// The side panel's motion for this pass: which panel is showing or leaving, and how far
/// the slide has got.
struct PanelMotion {
    /// The panel that would show, or the one leaving (never `Art`).
    tab: NpTab,
    /// Linear 0..1 over the transition; each part eases its own slice of it.
    p: f32,
    panel_vis: f32,
    art_vis: f32,
}

/// Whether the lyrics panel should be shown given the track's lyric state:
/// `loaded_lyrics` is `None` while lyrics are still fetching for the new track, in which
/// case we hold `prev_open` so switching between songs without lyrics stays centered
/// without flashing the loading spinner.
fn lyrics_panel_wanted(loaded_lyrics: Option<bool>, prev_open: bool) -> bool {
    match loaded_lyrics {
        Some(true) => true,
        Some(false) => false,
        None => prev_open,
    }
}

/// The panel's state for one pass: switching tabs and lyrics loading each change what's
/// wanted, and the same pass must answer the same.
#[derive(Clone, Copy)]
struct PanelState {
    pass: u64,
    tab: NpTab,
    last_panel: NpTab,
    lyrics_open: bool,
    want: bool,
}

/// The side panel (lyrics / up next / comments) slides in and out when its chip is
/// toggled, and when switching between songs with and without lyrics. Called again in
/// the same pass it gives the same answer.
fn panel_motion(app: &App, ctx: &egui::Context, no_lyrics: bool) -> PanelMotion {
    let state_id = egui::Id::unique("np-panel-state");
    let pass = ctx.cumulative_pass_nr();
    let prev = ctx.data(|d| d.get_temp::<PanelState>(state_id));
    let state = match prev {
        Some(s) if s.pass == pass => s,
        prev => {
            let mut last_panel = prev.map_or(NpTab::Lyrics, |s| s.last_panel);
            if app.np_tab != NpTab::Art {
                last_panel = app.np_tab;
            }
            // Manually switching into Lyrics opens the panel even while lyrics are loading.
            let mut lyrics_open = prev.is_none_or(|s| s.lyrics_open);
            if app.np_tab == NpTab::Lyrics && prev.is_some_and(|s| s.tab != NpTab::Lyrics) {
                lyrics_open = true;
            }
            let want = match app.np_tab {
                NpTab::Art => false,
                NpTab::UpNext | NpTab::Comments => true,
                NpTab::Lyrics => {
                    let loaded_lyrics = if no_lyrics {
                        Some(false)
                    } else if app.lyrics.is_some() {
                        Some(true)
                    } else {
                        None
                    };
                    let open = lyrics_panel_wanted(loaded_lyrics, lyrics_open);
                    lyrics_open = open;
                    open
                }
            };
            let next = PanelState { pass, tab: app.np_tab, last_panel, lyrics_open, want };
            ctx.data_mut(|d| d.insert_temp(state_id, next));
            next
        }
    };
    let p = ctx.animate_bool_with_time(egui::Id::unique("np-panel"), state.want, 0.6 * theme::speed());
    if p > 0.0 && p < 1.0 {
        // Every frame while sliding, not the now-playing view's usual 30 fps.
        ctx.request_repaint();
    }
    // Whichever is leaving slides and fades out over the first 45%, then the other
    // comes in over the last 70%, both easing out, in either direction.
    let (panel_vis, art_vis) = if state.want {
        (theme::ease_out((p - 0.3) / 0.7), 1.0 - theme::ease_out(p / 0.45))
    } else {
        let q = 1.0 - p;
        (1.0 - theme::ease_out(q / 0.45), theme::ease_out((q - 0.3) / 0.7))
    };
    PanelMotion { tab: state.last_panel, p, panel_vis, art_vis }
}

fn body(app: &mut App, ui: &mut Ui, now: f64, flight: Option<Flight>) {
    use crate::preset::{Layout, Side};
    // An Automix handoff keeps the outgoing song here until the next one is the louder
    // of the two (see `MixFrom`): its track, seek line and lyrics lag the queue's switch.
    let hold = app.mix_hold().map(|h| (h.total, h.mix, app.mix_hold_pos(h)));
    let Some(track) = app.current().cloned() else { return };
    let track = match &hold {
        Some(_) => app.shown().cloned().unwrap_or(track),
        None => track,
    };
    let look = app.look();
    let cs = &look.cover;
    let area = ui.max_rect();
    let video = app.shown_video().cloned();
    let video_mode = video.is_some();
    let no_lyrics = app.no_lyrics() || video_mode;
    // The content is this area less its margins: a cover column beside the panel needs
    // 860 points, and below that the cover gives way to the panel.
    let narrow = area.width() - 64.0 < 860.0;
    // Header: on the window buttons' line, when the app draws them.
    let lift = 20.0 - f32::from(super::titlebar::top_margin(20, 44.0));
    let header = Rect::from_min_size(area.min - vec2(0.0, if app.fullscreen { 0.0 } else { lift }), vec2(area.width(), 44.0));
    // A song gets the switch too once its music video is found (or is playing). Songs, not
    // music videos, with videos off: no switch on a song, and no music video looked up for
    // it, unless this play already chose a side. A music video keeps its own: it's the only
    // way from its song back to the video, and the switch's choice for this play keeps it
    // there after Song.
    let songs_only = app.play_songs && !app.show_video;
    // Looked up only where the switch could show because of it, as before.
    let song_video_found = !app.jam.active()
        && !track.has_video()
        && !songs_only
        && app.video_choice().is_none()
        && app.playing_as().is_none()
        && app.song_video().is_some();
    let switch = super::playback::shows_video_switch(songs_only, app.video_choice(), track.has_video(), app.playing_as().is_some(), song_video_found, app.jam.active());
    if switch {
        song_video_switch(app, ui, header);
    }
    // Its actions (like, download, share…) are for what's heard: a song version
    // standing in for the music video. It lives beside the star under the cover; only
    // when the cover column is hidden (a narrow window showing lyrics) does it stay up
    // here. One clone a frame, shared with the cover column rather than taken again
    // inside it.
    let cover_hidden = (narrow || cs.layout == Layout::LyricsOnly) && app.np_tab != NpTab::Art && !no_lyrics;
    let heard = heard_track(app, &track, hold.is_some());
    let lyrics_menu = app.np_tab == NpTab::Lyrics && (!no_lyrics || app.lyrics.is_some());
    // With the app's own title bar these go in the notches: the close arrow in its own
    // at the top left, and the ⋯, when the cover column hides it, in the window
    // buttons'. While now playing closes the notch is the page's again (the account
    // button): they don't come back to the header meanwhile.
    if super::titlebar::notch_shown(ui.ctx()) {
        if app.np_open {
            notch_header(app, ui, cover_hidden, &heard, lyrics_menu);
        }
    } else {
        let mut hui = ui.new_child(egui::UiBuilder::new().max_rect(header).layout(egui::Layout::left_to_right(egui::Align::Center)));
        // macOS: past the traffic lights, which stay over now playing.
        let gap = super::titlebar::left_gap(hui.ctx(), hui.max_rect(), 0.0);
        if gap > 0.0 {
            hui.add_space(gap);
        }
        // The player's own close, top left; the window buttons keep the top right. The
        // chevron is drawn with strokes rather than read from the icon font: a glyph the
        // atlas hasn't got paints nothing at all, which used to leave this button
        // clickable but without a visible icon.
        let (close_rect, close_resp) = hui.allocate_exact_size(Vec2::splat(38.0), Sense::click());
        let close_resp = widgets::named(close_resp, tr!("ui-close-now-playing")).on_hover_text(tr!("ui-close-now-playing")).on_hover_cursor(egui::CursorIcon::PointingHand);
        let hover = theme::anim_bool(ui.ctx(), close_resp.id.with("h"), close_resp.hovered(), 0.15);
        if hover > 0.0 {
            ui.painter().circle_filled(close_rect.center(), 19.0, theme::glass(0.10 * hover));
        }
        let press = if close_resp.is_pointer_button_down_on() { 0.9 } else { 1.0 };
        chevron_down(ui, close_rect.center(), 11.0 * press, theme::lerp_color(theme::text_dim(), theme::text(), hover));
        if close_resp.clicked() {
            app.np_open = false;
            if app.fullscreen {
                app.set_fullscreen(ui.ctx(), false);
            }
        }
        hui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(super::titlebar::right_gap(ui.ctx(), ui.max_rect(), 0.0));
            if cover_hidden {
                let (r, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                options_menu(app, ui, r, &heard, lyrics_menu, false);
            }
        });
    }

    let content = Rect::from_min_max(pos2(area.left(), header.bottom() + 12.0), area.max);
    if let Some(video) = video.as_ref() {
        video_stage(app, ui, content, video);
        return;
    }
    if app.video.take().is_some() {
        app.video_frame = None;
        app.glow = None;
    }
    // What the margins came off: the whole player. The queue panel runs to its edge so
    // its scroll bar hugs the window's edge.
    let full = area.expand2(vec2(32.0, 20.0));
    // The side panel (lyrics / up next) slides in and out when its chip is toggled, or
    // between songs with and without lyrics.
    let motion = panel_motion(app, ui.ctx(), no_lyrics);
    let panel_tab = motion.tab;
    let p = motion.p;
    let ppp = ui.ctx().pixels_per_point();
    let (panel_vis, art_vis) = (motion.panel_vis, motion.art_vis);
    // The cover gliding between its two places (wide layouts): a gentle S-curve.
    let glide = p * p * (3.0 - 2.0 * p);
    let lyrics_only = narrow || cs.layout == Layout::LyricsOnly;
    // reCover: the backdrop cover sits on the left, so the lyrics take the right side.
    // The backdrop override counts: the layout follows the mode actually showing.
    let beside_cover = !narrow && cs.layout == Layout::LyricsOnly
        && app.np_bg.unwrap_or(look.background.mode) == crate::preset::BgMode::CoverFullbleed;
    let centered = lyrics_only && !beside_cover;
    // Artwork alone: centered.
    let col_art = Rect::from_center_size(content.center(), vec2(content.width().min(content.height() * 0.9), content.height()));
    let slide = 72.0;
    let right = if lyrics_only {
        // No cover column next to the panel: the artwork fades in from the left as the panel leaves.
        let px = (art_side(cs, col_art) * ppp) as u32;
        if art_vis > 0.001 {
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(content));
            cui.multiply_opacity(art_vis);
            cover_column(app, &mut cui, col_art.translate(vec2(-slide * (1.0 - art_vis), 0.0)), &track, &heard, no_lyrics, now, px, flight);
        } else {
            // Hidden behind the lyrics: have it loaded for when they're turned off.
            widgets::preload_cover(ui.ctx(), &track.thumbs, px);
        }
        if beside_cover { Rect::from_min_max(pos2(content.left() + content.width() * 0.46, content.top()), content.max) } else { content }
    } else {
        // Cover column, on the preset's side; it glides to the center as the panel leaves.
        let frac = if cs.layout == Layout::CoverHero { 0.5 } else { 0.42 };
        let col_w = content.width() * frac;
        let col_panel = if cs.side == Side::Right {
            Rect::from_min_size(pos2(content.right() - col_w, content.top()), vec2(col_w, content.height()))
        } else {
            Rect::from_min_size(content.min, vec2(col_w, content.height()))
        };
        let col = Rect::from_min_max(col_art.min.lerp(col_panel.min, glide), col_art.max.lerp(col_panel.max, glide));
        // One image size for the whole glide, the bigger of its two ends.
        let px = (art_side(cs, col_art).max(art_side(cs, col_panel)) * ppp) as u32;
        cover_column(app, ui, col, &track, &heard, no_lyrics, now, px, flight);
        if cs.side == Side::Right {
            Rect::from_min_max(content.min, pos2(col_panel.left() - 28.0, content.bottom()))
        } else {
            Rect::from_min_max(pos2(col_panel.right() + 28.0, content.top()), content.max)
        }
    };
    if panel_vis > 0.001 {
        let toward = if !lyrics_only && cs.side == Side::Right { -slide } else { slide };
        let rect = right.translate(vec2(toward * (1.0 - panel_vis), 0.0));
        // Switching between Lyrics and Up next: the old one fades out over the first 55%,
        // the new one fades in and rises into place from a third of the way.
        for (tab, key) in [(NpTab::Lyrics, "np-tab-lyrics"), (NpTab::UpNext, "np-tab-upnext"), (NpTab::Comments, "np-tab-comments")] {
            let w = ui.ctx().animate_bool_with_time(egui::Id::unique(key), panel_tab == tab, 0.45 * theme::speed());
            if w > 0.0 && w < 1.0 {
                ui.ctx().request_repaint();
            }
            let vis = if panel_tab == tab {
                theme::ease_out((w - 0.35) / 0.65)
            } else {
                let x = ((w - 0.45) / 0.55).clamp(0.0, 1.0);
                x * x * (3.0 - 2.0 * x)
            };
            if vis <= 0.001 || (tab == NpTab::Lyrics && no_lyrics) {
                continue;
            }
            let rise = if panel_tab == tab { 18.0 * (1.0 - vis) } else { 0.0 };
            let mut r = rect.translate(vec2(0.0, rise));
            if tab == NpTab::UpNext && r.right() >= content.right() - 0.5 {
                // The queue's scroll bar hugs the window's edge (less the resize border,
                // like the drawer's): its panel runs out to there, the rows inset inside.
                r.max.x = full.right() - super::titlebar::edge_inset();
            }
            let mut rui = ui.new_child(egui::UiBuilder::new().max_rect(r));
            rui.set_clip_rect(r.intersect(ui.clip_rect()));
            rui.multiply_opacity(panel_vis * vis);
            match tab {
                NpTab::Lyrics => lyrics_panel(app, &mut rui, r, now, centered),
                NpTab::Comments => super::comments::panel(app, &mut rui),
                _ => super::shell::queue_list(app, &mut rui, "np", 14.0),
            }
        }
    }

    // Corner toggles, both bottom-right: up next in the corner, lyrics beside it. Each
    // lights up while its panel is the one showing; clicking the lit one returns to the
    // artwork alone — the same trip the ⋯ menu's rows and the L/Q keys make.
    let accent = app.accent_color();
    let ink = |h: f32| theme::lerp_color(theme::text_dim(), theme::text(), h);
    let corner = |ui: &mut Ui, center: Pos2, key: &str, name: &str| -> egui::Response {
        let r = Rect::from_center_size(center, Vec2::splat(34.0));
        let resp = ui.interact(r, egui::Id::unique(("np-corner", key)), Sense::click());
        named(resp, name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand)
    };
    let r = corner(ui, pos2(area.right() - 64.0, area.bottom() - 20.0), "lyrics", tr!("settings-lyrics"));
    let h = theme::anim_bool(ui.ctx(), r.id.with("h"), r.hovered(), 0.15);
    let on = app.np_tab == NpTab::Lyrics && !no_lyrics;
    ui.painter().circle_filled(r.rect.center(), 17.0, theme::glass(0.09 + 0.07 * h));
    glyphs::draw(ui, r.rect.center(), 18.0, if on { glyphs::LYRICS } else { glyphs::LYRICS_OFF }, if on { accent } else { ink(h) });
    if r.clicked() {
        app.np_tab = if on { NpTab::Art } else { NpTab::Lyrics };
    }
    let r = corner(ui, pos2(area.right() - 20.0, area.bottom() - 20.0), "queue", tr!("ui-up-next"));
    let h = theme::anim_bool(ui.ctx(), r.id.with("h"), r.hovered(), 0.15);
    let on = app.np_tab == NpTab::UpNext;
    ui.painter().circle_filled(r.rect.center(), 17.0, theme::glass(0.09 + 0.07 * h));
    glyphs::draw(ui, r.rect.center(), 18.0, glyphs::QUEUE, if on { accent } else { ink(h) });
    if r.clicked() {
        app.np_tab = if on { NpTab::Art } else { NpTab::UpNext };
    }

    edge_volume(app, ui, full, content);
}

/// The volume at Now playing's left edge, in whichever shape Settings › Appearance
/// asks for: the bar the view grew up with — the default — or the half disc on the
/// edge that came for it later.
fn edge_volume(app: &mut App, ui: &mut Ui, full: Rect, content: Rect) {
    if app.np_vol_dial { volume_dial(app, ui, full, content) } else { volume_bar(app, ui, full, content) }
}

/// The volume along the view's left edge: the margin stays empty until the pointer
/// comes into it, then a bar grows in — dragged or clicked like any slider, its foot
/// a mute, the wheel a nudge. The view keeps its breathing room; the edge only has
/// to be asked.
fn volume_bar(app: &mut App, ui: &mut Ui, full: Rect, content: Rect) {
    let open_id = egui::Id::unique("np-vol-open");
    let was = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    // The window's resize border owns the outermost sliver in a layer above this
    // one, so the hover is read from the pointer's position rather than egui's
    // `rect_contains_pointer`, which would report the border's verdict instead.
    let hover = |r: Rect| ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| r.contains(p));
    // The strip that wakes the bar starts past the resize border; once awake, the
    // bar's own ground holds it — and any press, so a drag past the track doesn't
    // leave the knob behind a closing bar.
    let strip = Rect::from_min_max(pos2(full.left() + 5.0, content.top()), pos2(full.left() + 38.0, content.bottom()));
    let h = (content.height() * 0.55).clamp(150.0, 320.0);
    let track = Rect::from_center_size(pos2(full.left() + 16.0, content.center().y), vec2(6.0, h));
    let ground = Rect::from_min_max(pos2(full.left(), track.top() - 6.0), pos2(full.left() + 34.0, track.bottom() + 42.0));
    let open = hover(strip) || (was && (hover(ground) || ui.input(|i| i.pointer.any_down())));
    ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
    let reveal = theme::anim_bool(ui.ctx(), "np-vol-reveal", open, 0.15);
    if reveal <= 0.001 {
        return;
    }
    let locked = app.volume_locked();
        let vol = super::shell::volume_now(app);
        let mut resp = ui.interact(
            track.expand2(vec2(5.0, 0.0)),
            egui::Id::unique("np-vol"),
            if locked { Sense::hover() } else { Sense::click_and_drag() },
        );
        if !locked {
            resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
        }
        let vh = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || (!locked && resp.dragged()), 0.15);
        resp.widget_info(|| egui::WidgetInfo::slider(!locked, vol as f64, tr!("ui-volume")));
        if !locked {
            if let Some(p) = resp.interact_pointer_pos() && (resp.dragged() || resp.clicked()) {
                super::shell::set_volume(app, ((track.bottom() - p.y) / track.height()).clamp(0.0, 1.0));
            }
            if resp.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    super::shell::set_volume(app, (vol + scroll * app.volume_per_px()).clamp(0.0, 1.0));
                }
            }
        }
  
    // The pill the bar sits in, glass over whatever cover the background carries.
    let pill = Rect::from_min_max(pos2(track.left() - 8.0, track.top() - 8.0), pos2(track.right() + 8.0, track.bottom() + 40.0));
    ui.painter().rect_filled(pill, pill.width() / 2.0, theme::shade(0.30 * reveal));
    let tw = 3.0 + 1.5 * vh;
    let tr = Rect::from_center_size(track.center(), vec2(tw, track.height()));
    ui.painter().rect_filled(tr, tw / 2.0, theme::with_alpha(Color32::WHITE, 0.22 * reveal));
    let now = super::shell::volume_now(app);
    let fill = Rect::from_min_size(pos2(tr.left(), tr.bottom() - tr.height() * now), vec2(tw, tr.height() * now));
    let (bar, knob) = if locked {
        (Color32::from_white_alpha(150), Color32::from_white_alpha(200))
    } else if app.accent_controls {
        let a = app.accent_color();
        (a, a)
    } else {
        (Color32::WHITE, Color32::WHITE)
    };
    ui.painter().rect_filled(fill, tw / 2.0, theme::with_alpha(bar, reveal));
    let knob_at = pos2(tr.center().x, tr.bottom() - tr.height() * now);
    ui.painter().circle_filled(knob_at, 4.5 + 1.5 * vh, theme::with_alpha(knob, reveal));
    if vh > 0.0 {
        // How loud it stands, said beside the knob only while the bar is being held.
        let at = pos2(pill.right() + 6.0, knob_at.y);
        let pct = if locked { "100% (Locked)".to_owned() } else { format!("{}%", (now * 100.0).round()) };
        ui.painter().text(at, egui::Align2::LEFT_CENTER, pct, theme::semibold(11.5), theme::with_alpha(theme::text(), vh * reveal));
    }
    // The mute at the pill's foot, the player bar's own trip.
    let m = Rect::from_center_size(pos2(pill.center().x, pill.bottom() - 15.0), Vec2::splat(26.0));
    let mut mresp = ui.interact(m, egui::Id::unique("np-vol-mute"), if locked { Sense::hover() } else { Sense::click() });
    if !locked {
        mresp = mresp.on_hover_cursor(egui::CursorIcon::PointingHand);
    } else {
        mresp = mresp.on_hover_text("Volume locked at 100%");
    }
    let mh = theme::anim_bool(ui.ctx(), mresp.id.with("h"), mresp.hovered(), 0.15);
    if mh > 0.0 && !locked {
        ui.painter().circle_filled(m.center(), 15.0, theme::glass(0.09 * mh));
    }
    let mute_ink = if locked { theme::text_faint() } else { theme::lerp_color(theme::text_dim(), theme::text(), mh.max(reveal)) };
    glyphs::draw(ui, m.center(), 15.0, glyphs::VOLUME[glyphs::volume_step(now)], mute_ink);
    if !locked && mresp.clicked() {
        super::shell::toggle_mute(app, ui.ctx());
    }
}

/// The volume at the screen's left edge: a half disc pressed flat against it, its rim
/// running the whole window edge with no spacing. The level is a neon arc round the
/// rim — the foot silence, the crown full — the number at its heart, the speaker a
/// mute. Dragged up and down along the rim like the arc reads it, the wheel a nudge.
/// Only its own ground wakes it: the edge stays empty until the pointer comes onto
/// the half disc, then the dial grows in.
fn volume_dial(app: &mut App, ui: &mut Ui, full: Rect, content: Rect) {
    let open_id = egui::Id::unique("np-vol-open");
    let was = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    // The window's resize border owns the outermost sliver in a layer above this
    // one, so the hover is read from the pointer's position rather than egui's
    // `rect_contains_pointer`, which would report the border's verdict instead.
    let hover_pos = ui.input(|i| i.pointer.hover_pos());
    let r = 74.0;
    // The flat side sits on the window's left edge, centred on the view: no spacing
    // anywhere, the dial hanging off the screen's border like the reference's.
    let at = pos2(full.left(), content.center().y);
    let dial = Rect::from_min_size(pos2(full.left(), at.y - r), vec2(r, r * 2.0));
    // Its own ground, and nothing else: on the half disc (the corners of its rect
    // are air), a touch past the rim so the edge is easy to catch.
    let over = |p: Pos2, pad: f32| dial.expand(pad).contains(p) && p.distance(at) <= r + pad;
    // Once awake, the dial's own ground holds it — and any press, so a drag off the
    // dial doesn't drop it mid-turn.
    let open = hover_pos.is_some_and(|p| over(p, 12.0)) || (was && (hover_pos.is_some_and(|p| over(p, 10.0)) || ui.input(|i| i.pointer.any_down())));
    ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
    let reveal = theme::anim_bool(ui.ctx(), "np-vol-reveal", open, 0.15);
    if reveal <= 0.001 {
        return;
    }
    let locked = app.volume_locked();
    let vol = super::shell::volume_now(app);
    let mut resp = ui.interact(
        dial,
        egui::Id::unique("np-vol"),
        if locked { Sense::hover() } else { Sense::click_and_drag() },
    );
    if !locked {
        resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
    }
    let vh = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || (!locked && resp.dragged()), 0.15);
    resp.widget_info(|| egui::WidgetInfo::slider(!locked, vol as f64, tr!("ui-volume")));
    // Round the rim the way the arc reads it: the foot silence, the crown full, a
    // drag up the half disc louder and down quieter.
    if !locked {
        if let Some(p) = resp.interact_pointer_pos()
            && (resp.dragged() || resp.clicked())
        {
            let a = (p.y - at.y).atan2(p.x - at.x);
            super::shell::set_volume(app, ((std::f32::consts::FRAC_PI_2 - a) / std::f32::consts::PI).clamp(0.0, 1.0));
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                super::shell::set_volume(app, (vol + scroll * app.volume_per_px()).clamp(0.0, 1.0));
            }
        }
    }
    // The disc: darker than the old pill, so the gauge reads over whatever the
    // background carries, with a rim to lift it off the art. The window clips its
    // half past the edge — the flat side is the screen's own border.
    let outer = ui.clip_rect();
    ui.set_clip_rect(Rect::from_min_max(pos2(outer.left().max(full.left()), (outer.top()).max(full.top())), pos2(outer.right(), outer.bottom())));
    ui.painter().circle_filled(at, r, theme::shade(0.60 * reveal));
    ui.painter().circle_stroke(at, r, egui::Stroke::new(1.0, theme::glass(0.10 * reveal)));
    // The level as a neon arc: from the dial's foot, round the rim and up to where
    // the volume puts it — a notch stays at the foot, as in the reference, so full
    // never closes. egui can't blur; layered strokes stand in for the glow, lit a
    // touch stronger while it has the pointer.
    let accent = if app.accent_controls { app.accent_color() } else { Color32::WHITE };
    let len = std::f32::consts::PI * vol.clamp(0.0, 1.0);
    let steps = 48;
    let arc_r = r - 9.0;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = std::f32::consts::FRAC_PI_2 - len * i as f32 / steps as f32;
            at + vec2(a.cos(), a.sin()) * arc_r
        })
        .collect();
    for (w, a) in [(9.0, 0.10), (5.5, 0.22), (2.8 + 0.6 * vh, 1.0)] {
        ui.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(pts.clone(), egui::epaint::PathStroke::new(w, theme::with_alpha(accent, a * reveal)))));
    }
    // Round caps: egui paths end square, the reference's glow doesn't.
    if len > 0.01 {
        for p in [pts[0], *pts.last().unwrap()] {
            ui.painter().circle_filled(p, 1.5, theme::with_alpha(accent, reveal));
        }
    }
    // The level, said the way the reference says it: MAX near the crown, the bare
    // number under way, both at the heart of the half disc.
    let label = if locked { "LOCK".to_owned() } else if vol >= 0.995 { "MAX".to_owned() } else { format!("{}", (vol * 100.0).round()) };
    ui.painter().text(pos2(at.x + r * 0.5, at.y - 24.0), egui::Align2::CENTER_CENTER, &label, theme::bold(if locked { 20.0 } else { 26.0 }), theme::with_alpha(Color32::WHITE, reveal));
    // The speaker in its puck under the number: a click mutes (the player bar's own
    // trip), a hover rings it in the accent, as the reference's hovered icon.
    let chip = Rect::from_center_size(pos2(at.x + r * 0.5, at.y + 26.0), Vec2::splat(34.0));
    let mut mresp = ui.interact(chip, egui::Id::unique("np-vol-mute"), if locked { Sense::hover() } else { Sense::click() });
    if !locked {
        mresp = mresp.on_hover_cursor(egui::CursorIcon::PointingHand);
    } else {
        mresp = mresp.on_hover_text("Volume locked at 100%");
    }
    let mh = theme::anim_bool(ui.ctx(), mresp.id.with("h"), mresp.hovered(), 0.15);
    ui.painter().circle_filled(chip.center(), 17.0, theme::glass(0.10 * reveal));
    if mh > 0.0 && !locked {
        ui.painter().circle_stroke(chip.center(), 19.0, egui::Stroke::new(2.0, theme::with_alpha(accent, mh * reveal)));
    }
    let chip_ink = if locked { theme::text_faint() } else { Color32::WHITE };
    glyphs::draw(ui, chip.center(), 17.0, glyphs::VOLUME[glyphs::volume_step(vol)], theme::with_alpha(chip_ink, reveal));
    ui.set_clip_rect(outer);
    if !locked {
        if mresp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                super::shell::set_volume(app, (vol + scroll * app.volume_per_px()).clamp(0.0, 1.0));
            }
        }
        if mresp.clicked() {
            super::shell::toggle_mute(app, ui.ctx());
        }
    }
}

/// What's heard while the sleeve shows `track`: a handoff's outgoing song stands in for
/// the queue's, otherwise it's whatever actually plays. The clone is for the menus,
/// which need `app` mutably beside it — so it's taken only where they're drawn, not for
/// the whole frame (the video stage has no use for it).
fn heard_track(app: &App, track: &crate::model::Track, hold: bool) -> crate::model::Track {
    if hold { track.clone() } else { app.playing_track().cloned().unwrap_or_else(|| track.clone()) }
}

/// Now playing's buttons in the notches: the close arrow in its own at the top left,
/// and the ⋯ — only when the cover column hides it beside the star — in the window
/// buttons', compact.
fn notch_header(app: &mut App, ui: &mut Ui, cover_hidden: bool, heard: &crate::model::Track, lyrics_menu: bool) {
    use super::titlebar::{NOTCH_BUTTON, Side, notch_button, notch_ui};
    // Now playing's first pass only measures it and draws nothing: the notch would show
    // room for buttons that aren't there.
    if ui.is_sizing_pass() {
        return;
    }
    // The player's own close, top left; the window buttons keep the top right.
    if let Some(mut n) = notch_ui(ui, Side::Start, NOTCH_BUTTON.x)
        && notch_button(&mut n, icon::CHEVRON_DOWN, 16.0, tr!("ui-close-now-playing"), false).clicked()
    {
        app.np_open = false;
    }
    if cover_hidden {
        let Some(mut n) = notch_ui(ui, Side::End, NOTCH_BUTTON.x) else { return };
        // Options interacts on the rect itself, as the header's round button did.
        let (r, _) = n.allocate_exact_size(NOTCH_BUTTON, Sense::hover());
        options_menu(app, &mut n, r, heard, lyrics_menu, true);
    }
}

/// Song or Video, in the middle of the header, as YouTube Music's own apps have it.
fn song_video_switch(app: &mut App, ui: &mut Ui, header: Rect) {
    let rect = Rect::from_center_size(header.center(), vec2(170.0, header.height()));
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    row.spacing_mut().item_spacing.x = 6.0;
    let picked = app.video_picked();
    let song = widgets::chip(&mut row, tr!("ui-song"), !picked).clicked();
    let video = widgets::chip(&mut row, tr!("ui-video"), picked).clicked();
    if (song && picked) || (video && !picked) {
        // The switch is this play's choice: the "Show music videos" setting stays as it is.
        app.actions.push(Action::SongVideo(!picked));
    }
}

/// The video as the whole view, with Up next or Comments beside it when that's open.
fn video_stage(app: &mut App, ui: &mut Ui, content: Rect, track: &crate::model::Track) {
    let frame = video_frame(app, ui.ctx(), track);
    // Up next or Comments: beside the video, or under it when there's no room.
    let comments = app.np_tab == NpTab::Comments && app.show_comments;
    let side = app.np_tab == NpTab::UpNext || comments;
    let queue_w = if side && content.width() > 900.0 { 360.0 } else { 0.0 };
    let queue_h = if side && queue_w == 0.0 { content.height() * 0.45 } else { 0.0 };
    let stage = Rect::from_min_max(content.min, pos2(content.right() - queue_w, content.bottom() - queue_h));
    let (w, h) = frame.as_ref().map_or((16.0, 9.0), |t| (t.size()[0] as f32, t.size()[1] as f32));
    let scale = (stage.width() / w.max(1.0)).min((stage.height() - 64.0).max(120.0) / h.max(1.0));
    let fit = vec2(w * scale, h * scale);
    // In the middle of what's left over, with the title under it (the 64 kept for it): a
    // window taller than the video is wide leaves room above and below, not all below.
    let top = stage.top() + ((stage.height() - 64.0 - fit.y) / 2.0).max(0.0);
    let picture = Rect::from_center_size(pos2(stage.center().x, top + fit.y / 2.0), fit);
    let radius = egui::CornerRadius::same(10);
    match &frame {
        Some(tex) => {
            egui::Image::from_texture((tex.id(), fit)).corner_radius(radius).paint_at(ui, picture);
        }
        None => video_placeholder(ui, picture, track, radius.nw as f32),
    }
    let cover = named(ui.interact(picture, ui.scope_id().with(("video-playback", &track.id)), Sense::click()), if playing(app) { "Pause" } else { "Play" }).on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), ("video-playback-hover", &track.id), cover.hovered(), 0.16);
    if hover > 0.0 {
        ui.painter().circle_filled(picture.center(), 38.0, theme::shade(0.58 * hover));
        widgets::icon_at(ui, picture.center(), if playing(app) || app.buffering { icon::PAUSE } else { icon::PLAY }, 37.0, theme::with_alpha(Color32::WHITE, hover));
    }
    if cover.double_clicked() {
        // The first of the two clicks paused it, or played it: back as it was.
        app.actions.push(Action::TogglePlay);
        app.set_video_fullscreen(ui.ctx(), true);
    } else if cover.clicked() {
        app.actions.push(Action::TogglePlay);
    }
    // Picture in picture at the video's top right while it's pointed at, full screen at
    // its bottom right.
    if ui.rect_contains_pointer(picture) || hover > 0.0 {
        let over = if ui.rect_contains_pointer(picture) { 1.0 } else { hover };
        let pip = pos2(picture.right() - 30.0, picture.top() + 30.0);
        if corner_button(ui, pip, icon::PICTURE_IN_PICTURE, "Picture in picture (Ctrl+M)", over).clicked() {
            app.actions.push(Action::Mini(true));
        }
        let full = pos2(picture.right() - 30.0, picture.bottom() - 30.0);
        if corner_button(ui, full, icon::EXPAND, "Full screen (F)", over).clicked() {
            app.set_video_fullscreen(ui.ctx(), true);
        }
    }
    let y = picture.bottom() + 12.0;
    widgets::title_at(ui, pos2(picture.left(), y), &track.title, track.explicit, theme::bold(20.0), Color32::WHITE, fit.x);
    let line = track.artist_line();
    widgets::linked_text(ui, pos2(picture.left(), y + 28.0), &line, &track.artists, theme::regular(14.0), theme::text_dim(), fit.x, &mut app.actions);
    if side {
        let r = if queue_w > 0.0 { Rect::from_min_max(pos2(stage.right() + 24.0, content.top()), content.max) } else { Rect::from_min_max(pos2(content.left(), stage.bottom() + 8.0), content.max) };
        let mut q = ui.new_child(egui::UiBuilder::new().max_rect(r));
        q.set_clip_rect(r.intersect(ui.clip_rect()));
        if comments {
            super::comments::panel(app, &mut q);
        } else {
            super::shell::queue_list(app, &mut q, "np", 14.0);
        }
    }
}

/// A round button over the video, as bright as `shown` (the pointer's on the video).
fn corner_button(ui: &Ui, c: egui::Pos2, glyph: char, name: &str, shown: f32) -> egui::Response {
    let b = Rect::from_center_size(c, Vec2::splat(40.0));
    let resp = named(ui.interact(b, ui.scope_id().with(("video-corner", name)), Sense::click()), name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let shown = if resp.hovered() { 1.0 } else { shown };
    ui.painter().circle_filled(c, 20.0, theme::shade(if resp.hovered() { 0.75 } else { 0.5 } * shown));
    widgets::icon_at(ui, c, glyph, 18.0, theme::with_alpha(Color32::WHITE, shown));
    resp
}

/// Since when the pointer has been still over the full-screen video.
fn still_since_id() -> egui::Id {
    egui::Id::unique("video-full-still-since")
}

/// Going into the video's full screen: its controls come up at first.
pub(super) fn wake_video_controls(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<f64>(still_since_id()));
}

/// Full screen with just the video, on black, as on YouTube: the song's title and the
/// controls come up while the pointer moves, and go, the pointer with them, once it has
/// been still a moment away from them. A click plays or pauses, a double-click leaves.
fn video_fullscreen(app: &mut App, ui: &mut Ui, rect: Rect, track: &crate::model::Track, now: f64) {
    let ctx = ui.ctx().clone();
    ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
    let frame = video_frame(app, &ctx, track);
    let (w, h) = frame.as_ref().map_or((16.0, 9.0), |t| (t.size()[0] as f32, t.size()[1] as f32));
    // Not while typing: into the command palette, say.
    if !ctx.egui_wants_keyboard_input() && ui.input(|i| i.key_pressed(egui::Key::Z) && !i.modifiers.any()) {
        set_video_fill(app, !app.video_fill);
    }
    // Filling: the picture inside its own bars, as large as covers the screen, its edges cut.
    let content = if app.video_fill { app.video_content.unwrap_or(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))) } else { Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)) };
    let (cw, ch) = ((w * content.width()).max(1.0), (h * content.height()).max(1.0));
    let scale = if app.video_fill { (rect.width() / cw).max(rect.height() / ch) } else { (rect.width() / cw).min(rect.height() / ch) };
    let uv = Rect::from_center_size(content.center(), vec2((rect.width() / scale / w).min(content.width()), (rect.height() / scale / h).min(content.height())));
    let picture = Rect::from_center_size(rect.center(), vec2(uv.width() * w * scale, uv.height() * h * scale));
    match &frame {
        Some(tex) => {
            ui.painter().image(tex.id(), picture, uv, Color32::WHITE);
        }
        None => video_placeholder(ui, picture, track, 0.0),
    }
    let stage = named(ui.interact(rect, ui.scope_id().with("video-full-stage"), Sense::click()), if app.playing() { "Pause" } else { "Play" });
    if stage.double_clicked() {
        // The first of the two clicks paused it, or played it: back as it was.
        app.actions.push(Action::TogglePlay);
        app.set_fullscreen(&ctx, false);
        return;
    } else if stage.clicked() {
        app.actions.push(Action::TogglePlay);
    }
    let bar_h = 104.0;
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let on_controls = pointer.is_some_and(|p| p.y >= rect.bottom() - bar_h || p.y <= rect.top() + 88.0);
    // A held button counts, and a wheel turned for the volume, as for the pointer.
    let moved = super::pointer_hide::stirred(&ctx) || ui.input(|i| !i.events.is_empty());
    let since = ctx.data(|d| d.get_temp::<f64>(still_since_id()));
    let since = match since {
        Some(t) if !moved => t,
        _ => {
            ctx.data_mut(|d| d.insert_temp(still_since_id(), now));
            now
        }
    };
    let busy = on_controls || app.seek_drag.is_some() || egui::Popup::is_any_open(&ctx) || !playing(app);
    let quiet = !busy && now - since > super::pointer_hide::STILL_SECS;
    let shown = theme::anim_bool(&ctx, "video-full-controls", !quiet, 0.25);
    if !quiet && !busy {
        // To see the pointer has been still long enough. Busy (paused, say), it never counts
        // as still, so there's nothing to wait for.
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    // Full screen hides the pointer once it's still, but not on the controls kept up for it.
    if on_controls {
        super::pointer_hide::keep(&ctx);
    }
    if shown <= 0.02 {
        return;
    }
    let painter = ui.painter();
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), 120.0));
    super::shell::vgradient(painter, top, theme::shade(0.6 * shown), Color32::TRANSPARENT);
    let bottom = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 160.0), rect.max);
    super::shell::vgradient(painter, bottom, Color32::TRANSPARENT, theme::shade(0.75 * shown));
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    cui.multiply_opacity(shown);
    let ui = &mut cui;
    let text_w = rect.width() - 56.0;
    widgets::title_at(ui, pos2(rect.left() + 28.0, rect.top() + 22.0), &track.title, track.explicit, theme::bold(20.0), Color32::WHITE, text_w);
    let line = track.artist_line();
    widgets::linked_text(ui, pos2(rect.left() + 28.0, rect.top() + 50.0), &line, &track.artists, theme::regular(15.0), theme::text_dim(), text_w, &mut app.actions);

    // The seek bar, thickening with a knob while pointed at or dragged.
    let status = app.audio.status.clone();
    let steer = app.steered();
    let total = steer.as_ref().map(|r| r.duration as f32).or_else(|| status.duration().map(|d| d.as_secs_f32()).or(track.duration.map(|d| d as f32))).unwrap_or(0.0);
    let pos = app.seek_drag.unwrap_or(if steer.is_some() { app.steer_position() as f32 } else { status.position_smooth().as_secs_f32() }).min(total.max(0.0));
    let line_y = rect.bottom() - 66.0;
    let hit = Rect::from_min_max(pos2(rect.left() + 20.0, line_y - 8.0), pos2(rect.right() - 20.0, line_y + 8.0));
    let seek = ui.interact(hit, ui.scope_id().with("video-full-seek"), Sense::click_and_drag());
    let seek = if total > 0.0 { seek.on_hover_cursor(egui::CursorIcon::PointingHand) } else { seek };
    seek.widget_info(|| egui::WidgetInfo::slider(total > 0.0, pos as f64, tr!("ui-seek")));
    app.seek_wheel.hover(&seek);
    let lit = theme::anim_bool(&ctx, "video-full-seek-h", seek.hovered() || seek.dragged(), 0.15);
    let thick = 3.0 + 2.0 * lit;
    let track_r = Rect::from_center_size(pos2(hit.center().x, line_y), vec2(hit.width(), thick));
    ui.painter().rect_filled(track_r, thick / 2.0, theme::with_alpha(Color32::WHITE, 0.25));
    let frac = if total > 0.0 { pos / total } else { 0.0 };
    let filled = Rect::from_min_size(track_r.min, vec2(track_r.width() * frac, thick));
    let accent = app.accent_color();
    ui.painter().rect_filled(filled, thick / 2.0, accent);
    if lit > 0.0 && total > 0.0 {
        ui.painter().circle_filled(pos2(filled.right(), line_y), 6.5 * lit, accent);
        if let Some(p) = seek.hover_pos() {
            let t = ((p.x - track_r.left()) / track_r.width()).clamp(0.0, 1.0) * total;
            let g = widgets::time_galley(ui, &super::fmt_time(t as u32), theme::semibold(12.0), Color32::WHITE);
            let tip = widgets::keep_in_window(ui, Rect::from_center_size(pos2(p.x, line_y - 22.0), g.size() + vec2(12.0, 6.0)));
            ui.painter().rect_filled(tip, theme::menu_radius(), theme::shade(0.75));
            ui.painter().galley(tip.min + vec2(6.0, 3.0), g, Color32::WHITE);
        }
    }
    if total > 0.0
        && let Some(p) = seek.interact_pointer_pos()
    {
        let t = ((p.x - track_r.left()) / track_r.width()).clamp(0.0, 1.0) * total;
        if seek.dragged() {
            app.seek_drag = Some(t);
        }
        if seek.drag_stopped() || seek.clicked() {
            app.seek_drag = None;
            app.actions.push(Action::Seek(t));
        }
    }

    // The buttons under it: playing and the volume on the left, the rest on the right.
    let row = Rect::from_min_max(pos2(rect.left() + 12.0, line_y + 10.0), pos2(rect.right() - 12.0, rect.bottom() - 6.0));
    let mut left = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::left_to_right(egui::Align::Center)));
    left.spacing_mut().item_spacing.x = 2.0;
    if widgets::icon_button(&mut left, icon::SKIP_BACK, 20.0, tr!("ui-previous"), false).clicked() {
        app.prev();
    }
    let playing = playing(app) || app.buffering;
    if widgets::icon_button(&mut left, if playing { icon::PAUSE } else { icon::PLAY }, 24.0, if playing { tr!("ui-pause") } else { tr!("ui-play") }, false).clicked() {
        app.actions.push(Action::TogglePlay);
    }
    if widgets::icon_button(&mut left, icon::SKIP_FORWARD, 20.0, tr!("ui-next"), false).clicked() {
        app.next();
    }
    let locked = app.volume_locked();
    let vol = app.audio.volume();
    let vglyph = if vol == 0.0 { icon::VOLUME_X } else if vol < 0.5 { icon::VOLUME_1 } else { icon::VOLUME_2 };
    let tip = if locked { "Volume locked at 100%" } else if vol > 0.0 { tr!("ui-mute") } else { tr!("ui-unmute") };
    if left.add_enabled_ui(!locked, |ui| widgets::icon_button(ui, vglyph, 19.0, tip, false)).inner.clicked() {
        super::shell::toggle_mute(app, left.ctx());
    }
    let (slider, _) = left.allocate_exact_size(vec2(90.0, 20.0), Sense::hover());
    super::shell::volume_slider(app, &mut left, slider, "video-full-vol");
    left.add_space(14.0);
    if total > 0.0 {
        let time = super::fmt_running(pos, total, app.time_left);
        let font = theme::regular(13.5);
        let g = widgets::time_galley(&left, &time, font.clone(), Color32::WHITE);
        let size = widgets::time_galley(&left, &super::fmt_running(0.0, total, true), font, Color32::WHITE).size().max(g.size());
        let (hit, _) = left.allocate_exact_size(size, Sense::hover());
        widgets::time_toggle(&left, hit, hit.min, g, [theme::text_dim(), Color32::WHITE], &mut app.time_left);
    }
    let mut right = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(egui::Layout::right_to_left(egui::Align::Center)));
    right.spacing_mut().item_spacing.x = 2.0;
    if widgets::icon_button(&mut right, icon::SHRINK, 20.0, "Exit full screen (Esc)", false).clicked() {
        app.set_fullscreen(&ctx, false);
    }
    if widgets::icon_button(&mut right, icon::PICTURE_IN_PICTURE, 19.0, "Picture in picture (Ctrl+M)", false).clicked() {
        app.actions.push(Action::Mini(true));
    }
    let fill_tip = if app.video_fill { "Fit to screen (Z)" } else { "Fill the screen (Z)" };
    if widgets::icon_button(&mut right, icon::MAXIMIZE_2, 18.0, fill_tip, app.video_fill).clicked() {
        set_video_fill(app, !app.video_fill);
    }
    right.add_space(6.0);
    // What it plays at: a video may not come as sharp as asked.
    let playing_at = app.video.as_ref().and_then(|(_, p)| p.as_ref()).map(crate::video::Player::height).filter(|&h| h > 0);
    quality_button(app, &mut right, playing_at);
}

/// Full screen fills the screen with the video, or fits it whole. Looks for its bars afresh.
fn set_video_fill(app: &mut App, on: bool) {
    app.video_fill = on;
    app.video_content = None;
    app.video_content_at = 0.0;
}

/// The video's quality, a menu of the others above it.
fn quality_button(app: &mut App, ui: &mut Ui, playing_at: Option<u32>) {
    let label = format!("{}p", playing_at.unwrap_or(app.video_quality));
    let g = widgets::galley(ui, &label, theme::semibold(13.0), Color32::WHITE, 80.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 44.0, 32.0), Sense::click());
    let resp = named(resp, tr!("settings-video-quality")).on_hover_text(tr!("settings-video-quality")).on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.12);
    ui.painter().rect_filled(rect, theme::corner(16.0), theme::glass(0.10 + 0.08 * h));
    widgets::icon_at(ui, pos2(rect.left() + 17.0, rect.center().y), icon::SETTINGS, 15.0, Color32::WHITE);
    ui.painter().galley(pos2(rect.left() + 30.0, rect.center().y - g.size().y / 2.0), g, Color32::WHITE);
    glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| {
        ui.set_width(170.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        ui.add_space(4.0);
        quality_rows(app, ui);
        ui.add_space(4.0);
    });
}

/// The video qualities to pick from, in a menu. Settings › Music videos has the same.
fn quality_rows(app: &mut App, ui: &mut Ui) {
    menu_caption(ui, "VIDEO QUALITY");
    for q in super::VIDEO_QUALITIES {
        if super::pages::option_row(ui, &format!("{q}p"), q == app.video_quality).clicked() {
            set_video_quality(app, q);
            ui.close();
        }
    }
}

/// While a video is on its way, or can't be shown: its own thumbnail in its place, the
/// whole 16:9 of it, sharp once YouTube's biggest one has loaded.
pub(super) fn video_placeholder(ui: &Ui, picture: Rect, track: &crate::model::Track, radius: f32) {
    ui.painter().rect_filled(picture, radius, Color32::BLACK);
    if let Some(t) = track.thumbs.iter().max_by_key(|t| t.width) {
        let ratio = t.width as f32 / t.height.max(1) as f32;
        // 16:9 inside a 4:3 frame, as the smaller ones are: the middle three quarters.
        let uv = if (1.2..1.6).contains(&ratio) { Rect::from_min_max(pos2(0.0, 0.125), pos2(1.0, 0.875)) } else { Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)) };
        // Offline, a downloaded one's cover from its file: the 16:9 of that.
        if let Some((texture, _)) = widgets::file_cover_for(ui, track, Some(&t.url), (picture.height() * ui.ctx().pixels_per_point()) as u32) {
            let wide = crate::model::Thumb::wide_uv_for(texture.size.x.round() as u32, texture.size.y.round() as u32);
            egui::Image::from_texture(texture).uv(wide).corner_radius(egui::CornerRadius::same(radius as u8)).paint_at(ui, picture);
            return;
        }
        widgets::paint_remote(ui, &t.url, picture, radius, uv, Color32::WHITE);
        if let Some(big) = crate::model::ytimg_max(&t.url) {
            widgets::paint_when_ready(ui, &big, picture, radius, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));
        }
    }
}

/// A new frame into a texture that's shown frame after frame. The same size, it's written
/// into the texture's storage; `set` would have the GPU driver make that anew for every
/// frame, which some keep the old storage of while frames in flight use it (#107, #324).
pub(super) fn overwrite(tex: &mut egui::TextureHandle, image: egui::ColorImage) {
    if tex.size() == image.size {
        tex.set_partial([0, 0], image, egui::TextureOptions::LINEAR);
    } else {
        tex.set(image, egui::TextureOptions::LINEAR);
    }
}

/// The video's colours, eased toward the latest frame's, across all of Now playing.
fn paint_glow(app: &mut App, ui: &mut Ui, rect: Rect) {
    let Some(Glow { current, target, tex }) = &mut app.glow else { return };
    let k = (ui.input(|i| i.stable_dt) * 2.5).clamp(0.0, 1.0);
    for (c, t) in current.iter_mut().zip(target.iter()) {
        for i in 0..3 {
            c[i] += (t[i] - c[i]) * k;
        }
    }
    let [w, h] = crate::video::GLOW_SIZE;
    let pixels = current.iter().map(|c| Color32::from_rgb(c[0] as u8, c[1] as u8, c[2] as u8)).collect();
    overwrite(tex, egui::ColorImage { size: [w, h], source_size: vec2(w as f32, h as f32), pixels });
    // Bigger than the view, so its coarse edges stay out of sight.
    let full = rect.expand2(rect.size() * 0.08);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let painter = ui.painter_at(rect);
    painter.image(tex.id(), full, uv, Color32::from_gray(150));
    painter.rect_filled(rect, 0.0, theme::shade(0.25));
}

/// The video's latest frame in a texture. Keeps the player, and the glow's colours, in
/// step with what's playing.
pub(super) fn video_frame(app: &mut App, ctx: &egui::Context, track: &crate::model::Track) -> Option<egui::TextureHandle> {
    if app.video.as_ref().is_none_or(|(id, _)| *id != track.id) {
        app.video = Some((track.id.clone(), None));
        app.video_frame = None;
        app.video_content = None;
        app.glow = None;
        app.backend.request(crate::backend::Req::VideoStream { video_id: track.id.clone(), max_height: app.video_quality });
    }
    // On its way at another quality: the last picture stays up meanwhile.
    let Some(player) = app.video.as_ref()?.1.as_ref() else { return app.video_frame.clone() };
    if player.failed() {
        return None;
    }
    if let Some(frame) = player.take_due() {
        if app.ambient_light {
            let colors = crate::video::glow_colors(&frame.image);
            match &mut app.glow {
                Some(glow) => glow.target = colors,
                None => {
                    let [w, h] = crate::video::GLOW_SIZE;
                    let image = egui::ColorImage { size: [w, h], source_size: vec2(w as f32, h as f32), pixels: vec![Color32::BLACK; w * h] };
                    let tex = ctx.load_texture("video-glow", image, egui::TextureOptions::LINEAR);
                    app.glow = Some(Glow { current: colors.clone(), target: colors, tex });
                }
            }
        }
        // Where its own black bars are, for filling the screen: a few times a second, the
        // picture widening as brighter frames show more of it.
        let now = ctx.input(|i| i.time);
        if app.video_fill && app.video_full && now - app.video_content_at > 0.5 {
            app.video_content_at = now;
            if let Some(seen) = crate::video::content_uv(&frame.image) {
                app.video_content = Some(app.video_content.map_or(seen, |c| c.union(seen)));
            }
        }
        match &mut app.video_frame {
            Some(tex) => overwrite(tex, frame.image),
            None => app.video_frame = Some(ctx.load_texture("music-video", frame.image, egui::TextureOptions::LINEAR)),
        }
    }
    if playing(app) {
        super::pace::repaint_after(ctx, std::time::Duration::from_millis(16));
    } else if app.video_frame.is_none() {
        // Paused or still loading: the first frame shows when it's here, or after a seek.
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    app.video_frame.clone()
}

/// Play videos at most `height` tall, the one on show too: it carries on from where the
/// song is, at the new quality, once that has loaded.
pub(super) fn set_video_quality(app: &mut App, height: u32) {
    if app.video_quality == height {
        return;
    }
    app.video_quality = height;
    if let Some((id, player)) = &mut app.video {
        *player = None;
        app.backend.request(crate::backend::Req::VideoStream { video_id: id.clone(), max_height: height });
    }
}

/// Size of the artwork laid out in `col`: what is left once the sleeve's information,
/// its bar and the transport underneath it have taken their room.
fn art_side(cs: &crate::preset::CoverStyle, col: Rect) -> f32 {
    (col.width() * 0.82 * cs.size.clamp(0.5, 1.35)).min(col.height() - 190.0).max(160.0)
}

/// The sleeve: art, title and artists, the seek line with its two times, then the
/// transport — the order the reference keeps them in. `heard`: what's heard (the song
/// version of the video on show, the outgoing song of a handoff), for its star and
/// menus. `px`: the size to fetch the image at (fixed while the column glides).
fn cover_column(app: &mut App, ui: &mut Ui, col: Rect, track: &crate::model::Track, heard: &crate::model::Track, no_lyrics: bool, now: f64, px: u32, flight: Option<Flight>) {
    use crate::preset::Shape;
    // A handoff's outgoing song is still what's heard: its seek is its own.
    let hold = app.mix_hold().map(|h| (h.total, h.mix, app.mix_hold_pos(h)));
    let look = app.look();
    let cs = &look.cover;
    let side = art_side(cs, col);
    let art = Rect::from_center_size(pos2(col.center().x, col.top() + side / 2.0 + (col.height() - side - 190.0).max(0.0) * 0.42), Vec2::splat(side));
    let round = cs.shape != Shape::Rounded;
    let radius = if round { side / 2.0 } else { cs.radius.clamp(0.0, side / 2.0) };
    let cr = egui::CornerRadius::same(radius.min(255.0) as u8);
    // BitChord-PC's artwork flight: while the sheet flies, the sleeve stands where
    // the pill's art is and grows into the column's place, its corner coming with it
    // from the pill's own 6 px to the sleeve's. It rides above the chrome fade — it
    // is the pill's art travelling, not a piece of the view settling in.
    let flying = flight.is_some();
    let drawn = flight.map_or(art, |f| Rect::from_min_max(f.pill_art.min.lerp(art.min, f.t), f.pill_art.max.lerp(art.max, f.t)));
    let drawn_radius = flight.map_or(radius, |f| 6.0 + (radius - 6.0) * f.t);
    let drawn_cr = egui::CornerRadius::same(drawn_radius.min(255.0) as u8);
    let saved = ui.opacity();
    if flying {
        ui.set_opacity(1.0);
    }
    // Settings › Appearance: the sleeve's shadow and glow can be left out entirely,
    // and stand down while the sleeve flies rather than travelling before it.
    if !flying && app.cover_fx && cs.glow > 0.0 {
        let s = egui::epaint::Shadow { offset: [0, 16], blur: 90, spread: 6, color: theme::with_alpha(app.accent_color(), cs.glow.min(1.0) * 0.7) };
        ui.painter().add(s.as_shape(art, cr));
    }
    if !flying && app.cover_fx && cs.shadow > 0.0 {
        widgets::soft_shadow(ui, art, radius.min(255.0), 60.0, cs.shadow.min(1.0));
    }
    let tint = Color32::from_gray((cs.brightness.clamp(0.1, 1.0) * 255.0) as u8);
    if round {
        // Reduce motion (Settings › Appearance) stops the spin, not the shape.
        if cs.shape == Shape::Record && playing(app) && !app.reduce_motion {
            let dt = ui.input(|i| i.stable_dt).min(0.1) as f64;
            app.record_angle = (app.record_angle + dt * std::f64::consts::TAU / cs.spin_secs.max(4.0) as f64) % std::f64::consts::TAU;
        }
        let angle = if cs.shape == Shape::Record { app.record_angle as f32 } else { 0.0 };
        widgets::paint_disc(ui, egui::Id::unique("np-art"), drawn.center(), drawn.width() / 2.0, track, angle, tint, px);
        if cs.shape == Shape::Record {
            // Vinyl: faint grooves and a spindle hole.
            let p = ui.painter();
            for i in 1..6 {
                p.circle_stroke(drawn.center(), drawn.width() / 2.0 * (0.42 + i as f32 * 0.1), egui::Stroke::new(1.0, theme::shade(0.18)));
            }
            p.circle_filled(drawn.center(), drawn.width() * 0.09, theme::shade(0.35));
            p.circle_filled(drawn.center(), drawn.width() * 0.022, Color32::from_rgb(10, 10, 12));
        }
    } else {
        widgets::paint_song_cover_xfade_px(ui, egui::Id::unique("np-art"), drawn, track, drawn_radius, 1.0, px);
        // The song's animated cover over the still until its first frame arrives:
        // Apple's clip for its release, or Spotify's canvas where Apple has none.
        if let Some(s) = app.animated_cover(ui.ctx(), track, px) {
            widgets::paint_motion(ui, drawn, drawn_radius, &s);
        }
        if cs.brightness < 0.99 {
            ui.painter().rect_filled(drawn, drawn_cr, theme::shade(1.0 - cs.brightness));
        }
    }
    ui.set_opacity(saved);
    // Stats for nerds, on the foot of the sleeve: what the decoder is being fed.
    nerd_stats(app, ui, art, round);
    // The wheel over the cover sets the volume.
    app.volume_wheel.cover(ui, art, round);
    // Title and artists: 17 semibold over 15 secondary, left-aligned to the art.
    let w = side;
    let x0 = art.left();
    let info_y = art.bottom() + 22.0;
    // The star and the ⋯ menu share the information line's right end.
    let text_w = w - 76.0;
    widgets::title_at(ui, pos2(x0, info_y), &track.title, track.explicit, theme::semibold(17.0), Color32::WHITE, text_w);
    // Each artist opens their own page (features included); the album follows the
    // artist behind an em dash, as the reference writes the line.
    let mut line = track.artist_line();
    if let Some(album) = &track.album
        && !album.name.is_empty()
    {
        line = format!("{line} — {}", album.name);
    }
    let line_w = text_w;
    let line_rect = widgets::linked_text(ui, pos2(x0, info_y + 21.0), &line, &track.artists, theme::regular(15.0), theme::text_dim(), line_w, &mut app.actions);
    // The album after the em dash opens its page too, underlined like the artists.
    if let Some(album) = track.album.as_ref().filter(|a| !a.name.is_empty())
        && let Some(id) = album.id.clone()
    {
        let g = widgets::galley(ui, &line, theme::regular(15.0), theme::text_dim(), line_w);
        if let Some(at) = g.job.text.rfind(album.name.as_str()) {
            let c0 = g.job.text[..at].chars().count();
            let c1 = c0 + album.name.chars().count();
            let a0 = g.pos_from_cursor(egui::text::CCursor::new(c0)).min.x;
            let a1 = g.pos_from_cursor(egui::text::CCursor::new(c1)).min.x;
            if a1 - a0 >= 2.0 {
                let r = Rect::from_min_max(pos2(line_rect.left() + a0, line_rect.top()), pos2(line_rect.left() + a1, line_rect.bottom()));
                let resp = ui.interact(r, ui.scope_id().with(("album-link", &album.name)), Sense::click());
                let resp = named(resp, &album.name).on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.hovered() {
                    ui.painter().hline(r.x_range(), r.bottom() - 1.0, egui::Stroke::new(1.0, theme::text_dim()));
                }
                if resp.clicked() {
                    app.actions.push(Action::Open(super::Target::Album(id)));
                }
            }
        }
    }
    // The star: a 30 px disc that washes under the pointer and fills in the accent
    // once liked. The ⋯ menu sits at the line's end, as on music.youtube.com.
    let steer = app.steered();
    // A phone's song is liked on the phone, so its star reads the state the
    // phone reported — not this computer's ratings for the same song.
    let liked = steer
        .as_ref()
        .filter(|r| r.song.as_ref().is_some_and(|s| s.id == heard.id))
        .map_or_else(|| app.song_is_liked(&heard.id), |r| r.liked);
    let star = Rect::from_center_size(pos2(art.right() - 55.0, info_y + 14.0), Vec2::splat(30.0));
    let sr = ui.interact(star, ui.scope_id().with(("np-like", &heard.id)), Sense::click());
    let sr = named(sr, if liked { "Remove from favourites" } else { "Add to favourites" }).on_hover_cursor(egui::CursorIcon::PointingHand);
    // Held, the star drains and the like goes only once the hold is done (see `ratings`).
    let gesture = super::ratings::like_gesture(ui, &sr, (&heard.id, app.generation), liked, None);
    let sh = theme::anim_bool(ui.ctx(), sr.id.with("h"), sr.hovered(), 0.1);
    let pop = theme::anim_bool(ui.ctx(), ("liked", &heard.id), liked, 0.3);
    // The same translucent disc as the ⋯ beside it, a little brighter once liked.
    let disc = (0.09 + 0.07 * sh + 0.05 * pop).min(0.30);
    if disc > 0.0 {
        ui.painter().circle_filled(star.center(), 15.0, theme::glass(disc));
    }
    let dim = 0.85 + 0.15 * sh;
    let tint = theme::lerp_color(theme::with_alpha(Color32::WHITE, dim), app.accent_color(), pop);
    super::glyphs::draw(ui, star.center(), 19.0, super::glyphs::STAR, tint);
    if pop > 0.0 {
        super::glyphs::draw(ui, star.center(), 19.0, super::glyphs::STAR_FILLED, theme::with_alpha(app.accent_color(), pop * (1.0 - gesture.progress)));
    }
    if gesture.hint {
        super::ratings::unlike_hint(ui, &sr);
    }
    if gesture.activate {
        app.actions.push(Action::Like(heard.clone(), !liked));
    }
    // The song's options, beside the star. The lyrics settings keep their place in it
    // even when the answer came back empty — the Search lyrics row inside them is the
    // recovery for a song nobody has lyrics for (the panel itself is closed then).
    let options = Rect::from_center_size(pos2(art.right() - 15.0, info_y + 14.0), Vec2::splat(34.0));
    options_menu(app, ui, options, heard, app.np_tab == NpTab::Lyrics && (!no_lyrics || app.lyrics.is_some()), false);

    // Seek: a 4 px line that grows under the pointer, its times below.
    let status = app.audio.status.clone();
    let held = hold.is_some();
    let (total, mix) = match &hold {
        Some((total, mix, _)) => (*total, *mix),
        None if steer.is_some() => (steer.as_ref().map(|r| r.duration as f32).unwrap_or(0.0), 0.0),
        None => {
            let total = status
                .duration()
                .map(|d| d.as_secs_f32())
                .or(track.duration.map(|d| d as f32))
                .unwrap_or(0.0);
            let next = app.queue.upcoming().is_some() || app.autoplay;
            let mix = match (total > 0.0, next, app.queue.repeat) {
                (true, true, repeat) if repeat != Repeat::One => {
                    status.mix_secs(status.duration().or_else(|| track.duration.map(|s| std::time::Duration::from_secs(s as u64)))).min(total * 0.5)
                }
                _ => 0.0,
            };
            (total, mix)
        }
    };
    let smooth = match &hold {
        Some((_, _, pos)) => *pos,
        None if steer.is_some() => app.steer_position() as f32,
        None => status.position_smooth().as_secs_f32(),
    };
    let pos = app.seek_drag.unwrap_or(smooth).min(total.max(0.0));
    // YouTube's "Most replayed" graph, risen over the seek line with Alt held over the
    // sleeve — the fork's Now Playing keeps a seek line of its own here, apart from the
    // bar at the foot, so it gets the graph too. Literal ids, so the state carries
    // across the sleeve's two layouts (lyrics-only and column).
    let heat_id = egui::Id::unique("np-heat-shown");
    let open_id = egui::Id::unique("np-heat-open");
    let heat = (total > 0.0).then(|| app.heatmap(total).cloned()).flatten();
    let heat_was = if heat.is_some() { ui.ctx().data(|d| d.get_temp::<f32>(heat_id)).unwrap_or(0.0) } else { 0.0 };
    let hit = Rect::from_min_size(pos2(x0, info_y + 55.0), vec2(w, 16.0));
    // Shown, the graph's strip over the line joins the seek's target: pointed at, it
    // stays up, and a click on it seeks there. The line itself is laid out from the
    // ungrown `hit` below, so it stays where it was as the target grows.
    let target = Rect::from_min_max(pos2(x0, hit.top() - super::shell::HEAT_H * heat_was), hit.right_bottom());
    // Held for the handoff's first half: its last stretch is where the pointer is,
    // and seeking the queue's song from here would cut the mix.
    let sresp = ui.interact(target, ui.scope_id().with("np-seek"), if held { Sense::hover() } else { Sense::click_and_drag() });
    let sresp = if total > 0.0 && !held { sresp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { sresp };
    sresp.widget_info(|| egui::WidgetInfo::slider(total > 0.0 && !held, pos as f64, tr!("ui-seek")));
    app.seek_wheel.hover(&sresp);
    let focus = theme::anim_bool(ui.ctx(), "np-seek-h", total > 0.0 && !held && (sresp.hovered() || sresp.dragged()), 0.18);
    // Alt over the sleeve brings the graph up; then pointing anywhere in the sleeve
    // keeps it, Alt let go or not.
    let on_sleeve = sresp.hovered() || sresp.dragged() || ui.rect_contains_pointer(col);
    let was_open = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    // Asked every frame: it keeps track of when Alt went down.
    let alt = super::shell::alt_alone(ui);
    let open = heat.is_some() && on_sleeve && (was_open || alt);
    ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
    let heat_shown = if heat.is_some() { theme::anim_bool(ui.ctx(), "np-heat", open, 0.2) } else { 0.0 };
    ui.ctx().data_mut(|d| d.insert_temp(heat_id, heat_shown));
    let thick = 4.0 + 4.0 * focus;
    let bar = Rect::from_min_max(pos2(x0, hit.center().y - thick / 2.0), pos2(x0 + w, hit.center().y + thick / 2.0));
    ui.painter().rect_filled(bar, thick / 2.0, Color32::from_white_alpha(38));
    // Automix: the handoff window tints to the song's colour with its start ticked, so
    // the blend has a place it visibly begins at.
    if mix > 0.5 {
        let edge = x0 + w * ((total - mix) / total);
        let band = Rect::from_min_max(pos2(edge, bar.top()), bar.max);
        ui.painter().rect_filled(band, thick / 2.0, theme::with_alpha(app.accent_color(), 0.32));
        let tick = Rect::from_min_size(pos2(edge - 1.0, bar.top()), vec2(2.0, thick));
        ui.painter().rect_filled(tick, 1.0, theme::with_alpha(app.accent_color(), 0.9));
    }
    let frac = if total > 0.0 { (pos / total).clamp(0.0, 1.0) } else { 0.0 };
    let fill = theme::lerp_color(Color32::from_white_alpha(163), Color32::from_white_alpha(240), focus);
    if frac > 0.0 {
        ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * frac, thick)), thick / 2.0, fill);
    }
    let at = |p: egui::Pos2| (((p.x - x0) / w.max(1.0)).clamp(0.0, 1.0) * total).max(0.0);
    let tc = theme::with_alpha(Color32::WHITE, 0.62);
    let g = widgets::time_galley(ui, &super::fmt_time(pos as u32), theme::semibold(11.0), tc);
    ui.painter().galley(pos2(x0, hit.bottom() + 2.0), g, tc);
    let g = widgets::time_galley(ui, &super::fmt_end(pos, total, app.time_left), theme::semibold(11.0), tc);
    let tat = pos2(x0 + w - g.size().x, hit.bottom() + 2.0);
    if total > 0.0 {
        // Wide as the time left gets (the whole song), so a second click lands on it too.
        let tw = widgets::time_galley(ui, &super::fmt_end(0.0, total, true), theme::semibold(11.0), tc).size().x;
        let hit_r = Rect::from_min_max(pos2(x0 + w - tw, tat.y), pos2(x0 + w, tat.y + g.size().y));
        let mut left = app.time_left;
        widgets::time_toggle(ui, hit_r, tat, g, [tc, Color32::WHITE], &mut left);
        app.time_left = left;
    } else {
        ui.painter().galley(tat, g, tc);
    }
    // The quality mark sits between the two times, as the reference draws it.
    let badge_w = audio_badge_width(ui, app, false);
    if badge_w > 0.0 {
        audio_badge(app, ui, pos2(x0 + (w - badge_w) / 2.0, hit.bottom() + 1.0), false);
    }
    if total > 0.0
        && let Some(p) = sresp.interact_pointer_pos()
    {
        if sresp.dragged() {
            app.seek_drag = Some(at(p));
        }
        if sresp.drag_stopped() || sresp.clicked() {
            app.seek_drag = None;
            app.actions.push(Action::Seek(at(p)));
        }
    }
    if let Some(heat) = &heat {
        // Over the sleeve's rows above the line (the artist line), so drawn after them.
        super::shell::paint_heat(ui.painter(), heat, bar, bar.left() + bar.width() * frac, heat_shown, fill);
    }

    // Transport: the reference's row — shuffle, previous, play, next, repeat — 52 tall,
    // no wider than 315, its buttons 36/48/56/48/36 with icons of 30/40/48/40/30.
    let ty = info_y + 99.0 + 26.0;
    let row_w = w.min(315.0);
    let sizes = [36.0f32, 48.0, 56.0, 48.0, 36.0];
    let icons = [30.0f32, 40.0, 48.0, 40.0, 30.0];
    let gap = ((row_w - sizes.iter().sum::<f32>()) / 4.0).max(4.0);
    let mut xs = [0.0f32; 5];
    let mut cx = art.center().x - row_w / 2.0;
    for (i, s) in sizes.iter().enumerate() {
        xs[i] = cx + s / 2.0;
        cx += s + gap;
    }
    // The marks are primary white, an off shuffle or repeat tertiary; a pressed button
    // shrinks to 90%, as the reference's does.
    let ink = |h: f32, base: f32, on: f32| theme::with_alpha(theme::lerp_color(theme::with_alpha(Color32::WHITE, base), Color32::WHITE, h), on);
    let enabled = app.current().is_some();
    let dim = if enabled { 1.0 } else { 0.4 };
    let btn = |ui: &mut Ui, i: usize, key: &str, name: &str, live: bool| -> (egui::Response, f32, f32) {
        let r = Rect::from_center_size(pos2(xs[i], ty), Vec2::splat(sizes[i]));
        let resp = ui.interact(r, ui.scope_id().with(("np-t", key)), if live { Sense::click() } else { Sense::hover() });
        let resp = named(resp, name);
        let resp = if live { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), live && resp.hovered(), 0.1);
        let p = theme::anim_bool(ui.ctx(), resp.id.with("p"), live && resp.is_pointer_button_down_on(), 0.1);
        if h > 0.0 {
            ui.painter().circle_filled(pos2(xs[i], ty), sizes[i] / 2.0 * (1.0 - 0.1 * p), Color32::from_white_alpha((0.1 * h * 255.0) as u8));
        }
        (resp, h, p)
    };
    let shuffled = app.steered().map(|r| r.shuffle).unwrap_or_else(|| app.queue.shuffled());
    let (r, h, p) = btn(ui, 0, "shuffle", if shuffled { "Restore original order" } else { "Shuffle up next" }, true);
    // On while shuffled, like the repeat button's, so the toggle has a visible state.
    super::glyphs::draw(ui, r.rect.center(), icons[0] * (1.0 - 0.1 * p), super::glyphs::SHUFFLE, if shuffled { app.accent_color() } else { ink(h, 0.55, 1.0) });
    if r.clicked() {
        app.shuffle_toggle();
    }
    let (r, h, p) = btn(ui, 1, "prev", tr!("ui-previous"), enabled);
    super::glyphs::draw(ui, r.rect.center(), icons[1] * (1.0 - 0.1 * p), super::glyphs::PREVIOUS, ink(h, 1.0, dim));
    if r.clicked() && enabled {
        app.prev();
    }
    // The play state is the steered phone's own, as the video controls read it:
    // local audio is paused under a phone, so app.playing() would show Play on
    // a phone that's playing and pause it on the first press.
    let steered_playing = playing(app) || app.buffering;
    let (r, h, p) = btn(ui, 2, "play", if steered_playing { tr!("ui-pause") } else { tr!("ui-play") }, enabled);
    let c = r.rect.center();
    let size = icons[2] * (1.0 - 0.1 * p);
    let mark = ink(h, 1.0, dim);
    let morph = theme::anim_bool(ui.ctx(), "np-play-morph", steered_playing, 0.18);
    if app.buffering {
        let a = now as f32 * 6.0;
        let pts: Vec<egui::Pos2> = (0..16).map(|i| c + vec2((a + i as f32 * 0.24).cos(), (a + i as f32 * 0.24).sin()) * 11.0).collect();
        ui.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(pts, egui::epaint::PathStroke::new(2.4, mark))));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    } else {
        // The two marks cross-fade: the reference keeps its pause up through a buffer,
        // and a hard cut between them flickers.
        if morph < 1.0 {
            super::glyphs::draw(ui, c, size, super::glyphs::PLAY, theme::with_alpha(mark, 1.0 - morph));
        }
        if morph > 0.0 {
            super::glyphs::draw(ui, c, size, super::glyphs::PAUSE, theme::with_alpha(mark, morph));
        }
    }
    if r.clicked() && enabled {
        app.toggle();
    }
    let (r, h, p) = btn(ui, 3, "next", tr!("ui-next"), enabled);
    super::glyphs::draw(ui, r.rect.center(), icons[3] * (1.0 - 0.1 * p), super::glyphs::NEXT, ink(h, 1.0, dim));
    if r.clicked() && enabled {
        app.next();
    }
    let (glyph, on) = match app.queue.repeat {
        Repeat::Off => (super::glyphs::REPEAT, false),
        Repeat::All => (super::glyphs::REPEAT, true),
        Repeat::One => (super::glyphs::REPEAT_ONE, true),
    };
    let (r, h, p) = btn(ui, 4, "repeat", tr!("ui-repeat"), true);
    super::glyphs::draw(ui, r.rect.center(), icons[4] * (1.0 - 0.1 * p), glyph, if on { app.accent_color() } else { ink(h, 0.55, 1.0) });
    if r.clicked() {
        app.repeat_toggle();
    }

    if no_lyrics && app.np_tab == NpTab::Lyrics {
        // A brief note, faded out after a few seconds.
        let since = ui.ctx().memory_mut(|m| *m.data.get_temp_mut_or_insert_with(egui::Id::unique(("no-lyrics", &track.id)), || now));
        let a = (1.0 - ((now - since - 3.0) / 1.0) as f32).clamp(0.0, 1.0);
        if a > 0.0 {
            let c = theme::with_alpha(theme::text_dim(), a * 0.8);
            text_at(ui, pos2(x0, ty + 40.0), tr!("player-no-lyrics"), theme::regular(14.0), c, w);
            // Frames only for the fade-out.
            let wait = (since + 3.0 - now).max(0.0);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(if wait > 0.0 { wait } else { 0.033 }));
        }
    }
}


/// The play state Now playing shows: the steered phone's when the player shows
/// one, this computer's own otherwise.
fn playing(app: &App) -> bool {
    app.steered().map(|r| r.playing).unwrap_or_else(|| app.playing())
}

// ------------------------------------------------------------------ lyrics

/// The playing song's Spotify canvas behind the lyrics (BitChord-PC's
/// CanvasBackdrop): a muted, looping clip, dimmed and frosted so the lines stay
/// legible — a quarter-size decode blurred in its own pixels and scaled up
/// four-fold, the way theirs keeps a blurred video cheap — with a 5% overscan so
/// the soft edges stay out of view, fading in over 0.6 s once its first frame is
/// in. The clip's clock follows the music (see `motion_sprite`), and its ask is
/// gated by the setting and Reduce motion ([`App::lyrics_canvas`]).
fn canvas_backdrop(app: &mut App, ui: &mut Ui, rect: Rect) {
    // The song the lyrics belong to: a handoff's first half still shows the
    // outgoing song, and the incoming clip must not paint behind its words.
    let Some(track) = app.shown().cloned() else { return };
    let Some(url) = app.lyrics_canvas(&track) else { return };
    // the quarter-size decode, its blur 3 px wide in the frame's own pixels: about
    // 12 px once scaled up four-fold
    let max_width = (rect.width() / 4.0).round().max(64.0) as u32;
    let key = format!("lyrics:{}", track.id);
    let Some(sprite) = app.motion_sprite(ui.ctx(), &key, &url, max_width, 3) else { return };
    let now = ui.input(|i| i.time);
    // `transition-opacity duration-600`: the fade-in runs from the first frame this
    // clip has shown, per clip
    let fid = egui::Id::unique(("canvas-fade", &url));
    let started = ui.ctx().data(|d| d.get_temp::<f64>(fid)).unwrap_or(now);
    ui.ctx().data_mut(|d| d.insert_temp(fid, started));
    let fade = cubic_bezier(0.25, 0.1, 0.25, 1.0, ((now - started) / 0.6).clamp(0.0, 1.0) as f32);
    if fade < 1.0 {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
    }
    // the 5% overscan each side, clipped to the panel by the caller's own clip
    let full = Rect::from_min_size(pos2(rect.left() - rect.width() * 0.05, rect.top() - rect.height() * 0.05), rect.size() * 1.10);
    // object-cover: the clip fills the panel, cropping what runs past
    let tex_aspect = sprite.size.x / sprite.size.y.max(1.0);
    let rect_aspect = full.width() / full.height().max(1.0);
    let uv = if rect_aspect > tex_aspect {
        Rect::from_center_size(pos2(0.5, 0.5), vec2(1.0, tex_aspect / rect_aspect))
    } else {
        Rect::from_center_size(pos2(0.5, 0.5), vec2(rect_aspect / tex_aspect, 1.0))
    };
    // opacity-85 with a vertical mask to 0.85 at the foot, as their video wears it
    let a = |y: f32| fade * 0.85 * (1.0 - 0.15 * y);
    let v = |pos: Pos2, uv: Pos2, a: f32| egui::epaint::Vertex {
        pos,
        uv,
        color: Color32::from_white_alpha((a * 255.0).round().clamp(0.0, 255.0) as u8),
    };
    // the clip's own texture, not the font atlas the default mesh samples
    let mut mesh = egui::epaint::Mesh::with_texture(sprite.id);
    let i0 = mesh.vertices.len() as u32;
    mesh.vertices.push(v(full.min, uv.min, a(0.0)));
    mesh.vertices.push(v(pos2(full.right(), full.top()), pos2(uv.right(), uv.top()), a(0.0)));
    mesh.vertices.push(v(full.max, uv.max, a(1.0)));
    mesh.vertices.push(v(pos2(full.left(), full.bottom()), pos2(uv.left(), uv.bottom()), a(1.0)));
    mesh.indices.extend([i0, i0 + 1, i0 + 2, i0, i0 + 2, i0 + 3]);
    ui.painter().add(egui::Shape::Mesh(std::sync::Arc::new(mesh)));
}

fn lyrics_panel(app: &mut App, ui: &mut Ui, rect: Rect, now: f64, centered: bool) {
    // The playing song's Spotify canvas first, behind whatever the panel shows.
    canvas_backdrop(app, ui, rect);
    // Lent out for the frame rather than cloned (the drawing needs `app` mutably).
    let Some((id, set)) = app.lyrics.take() else {
        ui.add_space(rect.height() * 0.35);
        ui.vertical_centered(|ui| {
            ui.spinner();
            ui.label(egui::RichText::new(tr!("player-loading-lyrics")).color(theme::text_dim()));
        });
        return;
    };
    let mut open_search = false;
    let chosen = app
        .lyric_prefs
        .choose(&id, &set)
        .and_then(|p| set.get(p))
        .or_else(|| app.lyrics_custom.then(|| set.sources.first()).flatten());
    if let Some(lyrics) = chosen {
        let panel = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 4.0));
        if lyrics.sync == Sync::None {
            plain_lyrics(app, ui, panel, &id, lyrics);
        } else {
            synced(app, ui, panel, &id, lyrics, now, centered);
        }
    } else {
        ui.add_space(rect.height() * 0.4);
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new("No lyrics found for this song").font(theme::semibold(20.0)).color(theme::text_dim()));
            ui.add_space(14.0);
            if widgets::pill(ui, tr!("player-search-lyrics"), Some(icon::SEARCH), false).clicked() {
                open_search = true;
            }
        });
    }
    app.lyrics = Some((id, set));
    if open_search {
        app.open_manual_lyrics_dialog();
    }
}

/// Romanization and translation for each line, the way the extension picks them: what
/// the lyrics ship (Apple-style TTML) first, then Unison/Google.
pub(super) fn decorations<'a>(
    show_roman: bool,
    show_trans: bool,
    target: &'a str,
    extras: Option<&'a (String, String, String, crate::translate::Extras)>,
    id: &str,
    lyrics: &'a Lyrics,
) -> (Vec<Option<karaoke::Roman<'a>>>, Vec<Option<&'a str>>) {
    let extras = matching_extras(extras, id, lyrics, target);
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    let roman = lyrics
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| if show_roman { roman_for(l, extras, i) } else { None })
        .collect();
    let trans = lyrics
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if !show_trans || l.instrumental {
                return None;
            }
            let t = super::lyric_prefs::shipped_translation(l, target).or_else(|| extras?.trans.get(i)?.as_deref())?;
            (!same(t, &l.text)).then_some(t)
        })
        .collect();
    (roman, trans)
}

fn matching_extras<'a>(
    extras: Option<&'a (String, String, String, crate::translate::Extras)>,
    id: &str,
    lyrics: &Lyrics,
    target: &str,
) -> Option<&'a crate::translate::Extras> {
    extras.filter(|(v, s, t, _)| v == id && s == lyrics.provider.key() && t == target).map(|(_, _, _, e)| e)
}

fn roman_for<'a>(line: &'a crate::lyrics::Line, extras: Option<&'a crate::translate::Extras>, i: usize) -> Option<karaoke::Roman<'a>> {
    if line.instrumental {
        return None;
    }
    // A blank romanization would draw an empty pill box with nothing inside it.
    let usable = |r: &&str| !r.trim().is_empty() && !r.trim().eq_ignore_ascii_case(line.text.trim());
    if let Some(r) = line.romanization.as_deref().filter(usable) {
        return Some(if line.timed_roman.is_empty() { karaoke::Roman::Text(r) } else { karaoke::Roman::Timed(&line.timed_roman, r) });
    }
    extras?.roman.get(i)?.as_deref().filter(usable).map(karaoke::Roman::Text)
}

/// Feeds the romanization into a lyrics view's key, so the view is laid out again when
/// it arrives or is switched off.
pub(super) fn hash_roman(roman: &[Option<karaoke::Roman<'_>>], h: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    for r in roman {
        match r {
            Some(karaoke::Roman::Timed(_, s)) | Some(karaoke::Roman::Text(s)) => s.hash(h),
            None => 0u8.hash(h),
        }
    }
}

fn synced(app: &mut App, ui: &mut Ui, rect: Rect, id: &str, lyrics: &Lyrics, now: f64, narrow: bool) {
    // Settings › Appearance › Lyrics renderer: the picked look's lyrics with the blur
    // and glow off, built once per look and kept on the App — the karaoke view caches
    // its layout by the style's address, so a fresh copy each frame would relayout
    // every frame.
    let (look, style) = crate::preset::lyric_look(&app.lyric_look);
    if !app.lyric_fx && app.plain_style.as_ref().is_none_or(|(picked, _)| *picked != look) {
        let mut plain = style.clone();
        plain.blur = 0.0;
        plain.glow = 0.0;
        if let Some(css) = &mut plain.css {
            css.past = css.past.map(|[opacity, _]| [opacity, 0.0]);
            css.upcoming = css.upcoming.map(|[opacity, _]| [opacity, 0.0]);
        }
        app.plain_style = Some((look, plain));
    }
    let style = if app.lyric_fx {
        style
    } else {
        &app.plain_style.as_ref().expect("just built").1
    };
    let accent = app.accent_color();
    let centered = narrow || style.align == crate::preset::Align::Center;
    // The steered phone runs the clock on its own timeline: its position and
    // play state, and the plain rate it plays at. Locally the audible position
    // and the speed come from the audio thread, with an Automix handoff's own say.
    let (pos, playing, speed) = if let Some(remote) = app.steered() {
        let playing = remote.playing;
        (app.steer_position(), playing, 1.0)
    } else {
        let playing = if app.mix_hold().is_some() { app.audio.status.outgoing_playing() } else { app.playing() };
        // Audible position: the device plays what the player hands it a buffer later. A
        // handoff's first half is still the outgoing song's tail, which lines up with it.
        let pos = match app.mix_hold() {
            Some(h) => app.mix_hold_pos(h) as f64 - app.audio.status.latency().as_secs_f64(),
            None => {
                let pos = app.audio.status.position_smooth().as_secs_f64();
                // A paused position already reflects the last heard audio or a seek target.
                if playing { pos - app.audio.status.latency().as_secs_f64() } else { pos }
            }
        };
        (pos, playing, app.audio.status.speed() as f64)
    };
    let pos = app.lyric_clock.tick(pos, playing, now, speed);
    let t = pos - app.lyric_prefs.offset(id, lyrics.provider, lyrics.sync == Sync::Word);
    let translate = app.show_trans && !app.lyric_prefs.skips_translation(lyrics.language.as_deref());
    let (roman, trans) = decorations(
        app.show_roman,
        translate,
        &app.lyric_prefs.target,
        app.lyrics_extras.as_deref(),
        id,
        lyrics,
    );
    // The decoration strings only change when the song, its source, the look or the
    // romanization/translation settings do; hashing all of them every frame of the
    // sweep was O(the lyrics' whole text). The identity is pointers and short strings.
    let identity = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::ptr::from_ref(lyrics).hash(&mut h);
        id.hash(&mut h);
        lyrics.provider.key().hash(&mut h);
        look.hash(&mut h);
        app.show_roman.hash(&mut h);
        // The effective flag, not the setting: a language added to (or taken out of) the
        // skip list changes what's decorated while the setting stands still.
        translate.hash(&mut h);
        app.roman_only.hash(&mut h);
        app.lyric_prefs.target.hash(&mut h);
        app.lyrics_extras
            .as_ref()
            .map(std::sync::Arc::as_ptr)
            .hash(&mut h);
        h.finish()
    };
    let key = match app.decorations_key {
        Some((seen, key)) if seen == identity => key,
        _ => {
            let key = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                id.hash(&mut h);
                lyrics.provider.key().hash(&mut h);
                lyrics.unison.hash(&mut h);
                look.hash(&mut h);
                app.roman_only.hash(&mut h);
                hash_roman(&roman, &mut h);
                trans.hash(&mut h);
                h.finish()
            };
            app.decorations_key = Some((identity, key));
            key
        }
    };
    let glow_boost = if app.lyric_prefs.glow_boost { app.lyric_prefs.glow_strength } else { 0.0 };
    let own = karaoke::Own { scale: app.lyric_prefs.text_scale, weight: None, size: None, anchor: None, padding: None, ink: None, follow: false, active_row: false, shadow: false };
    let frame = karaoke::Frame { lyrics, key, roman, trans, roman_only: app.roman_only, t, playing, now, rect, style, accent, centered, own, glow_boost, light: app.lyric_light, soft: false, copy_menu: true };
    // The view lives in `app`; the frame borrows `app` for decorations, so swap it out.
    let mut view = std::mem::take(&mut app.lyric_view);
    let out = if karaoke::dev_off("view") { karaoke::Out { seek: None, animating: true, user_scrolling: false, active_h: 0.0, copied: None } } else { view.show(ui, frame) };
    app.lyric_view = view;
    if let Some(s) = out.seek {
        app.actions.push(Action::Seek(s as f32));
    }
    if out.animating {
        if app.lyrics_full_rate {
            // As fast as the screen shows them: vsync, or `pace::frame`, sets the rate.
            ui.ctx().request_repaint();
        } else {
            // Smooth, without following a fast monitor: frame rate is the main CPU and GPU cost.
            super::pace::repaint_after(ui.ctx(), std::time::Duration::from_millis(16));
        }
    }
    // The extension's `.autoscroll-resume-button` (YouTube Music's rem is 10 px): a frosted
    // pill under the top edge in the lyrics font at 600, 1.75rem; padding .5rem 1rem;
    // white 5% fill, 1px white 10% border, radius 1rem, over a 5px backdrop blur (which
    // reads as about twice those on screen). It slides down from -3em to 2em as it fades
    // in, and its text glows on hover.
    let shown = theme::anim_bool(ui.ctx(), "lyr-resume", out.user_scrolling, 0.2);
    if shown > 0.0 {
        let font = theme::lyric_font(&style.font, crate::preset::Weight::Semibold, 17.5);
        let g = widgets::galley(ui, "Resume Autoscroll", font, Color32::WHITE, rect.width() - 40.0);
        let size = g.size() + vec2(20.0, 10.0) + Vec2::splat(2.0);
        let em = 17.5;
        let y = rect.top() + 8.0 + egui::lerp(-3.0 * em..=0.5 * em, theme::ease_out(shown));
        let r = Rect::from_min_size(pos2(rect.center().x - size.x / 2.0, y), size);
        let resp = ui.interact(r, ui.scope_id().with("lyr-resume-btn"), if out.user_scrolling { Sense::click() } else { Sense::hover() });
        let resp = named(resp, "Resume Autoscroll").on_hover_cursor(egui::CursorIcon::PointingHand);
        let hover = theme::anim_bool(ui.ctx(), "lyr-resume-h", resp.hovered() && out.user_scrolling, 0.25);
        let p = ui.painter().with_clip_rect(rect.expand2(vec2(0.0, 4.0)));
        p.rect_filled(r, 10.0, theme::with_alpha(Color32::WHITE, 0.10 * shown));
        p.rect_stroke(r, 10.0, egui::Stroke::new(1.0, theme::with_alpha(Color32::WHITE, 0.2 * shown)), egui::StrokeKind::Inside);
        let at = r.center() - g.size() / 2.0;
        if hover > 0.0
            && let Some((tex, glow_rect, uv)) = app.lyric_view.text_glow(ui.ctx(), g.clone(), at, 15.0)
        {
            // `text-shadow: 0 0 1.5rem var(--blyrics-glow-color)`: a real blur of the letters.
            let glow = crate::preset::paint(&style.glow_color, accent);
            p.image(tex, glow_rect, uv, theme::with_alpha(glow, hover * shown));
        }
        p.galley_with_override_text_color(at, g, theme::with_alpha(Color32::WHITE, shown));
        if shown < 1.0 {
            ui.ctx().request_repaint();
        }
        if resp.clicked() {
            app.lyric_view.resume();
        }
    }
    copied_toast(app, out.copied);
}

fn plain_lyrics(app: &mut App, ui: &mut Ui, rect: Rect, id: &str, lyrics: &Lyrics) {
    let extras = matching_extras(app.lyrics_extras.as_deref(), id, lyrics, &app.lyric_prefs.target);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let mut copied = None;
    egui::ScrollArea::vertical().id_salt("plain-lyrics").auto_shrink(false).show(&mut child, |ui| {
        ui.label(egui::RichText::new(tr!("player-lyrics-unsynced")).font(theme::regular(13.0)).color(theme::text_faint()));
        ui.add_space(14.0);
        let style = &app.look().lyrics;
        let size = (32.0 * style.size.clamp(0.6, 1.6)).min(rect.width() / 12.5).max(18.0);
        for (i, l) in lyrics.lines.iter().enumerate() {
            let weight = style.weight;
            let roman = if app.show_roman && app.roman_only { roman_for(l, extras, i) } else { None };
            let (text, font) = match roman.map(karaoke::Roman::text) {
                Some(t) => (t, theme::lyric_font_for(&style.font, weight, size, t)),
                None => (l.text.as_str(), theme::lyric_line_font_for(&style.font, weight, size, &l.text)),
            };
            let color = theme::with_alpha(Color32::WHITE, 0.85);
            let resp = if crate::bidi::has_rtl(text) {
                // Wrapped in reading order, each row in display order; RTL lines start on the right.
                let width = ui.available_width();
                let g = super::widgets::galley_wrapped(ui, text, font, color, width, usize::MAX);
                // Right-click only: no Tab stop, as there's nothing for a key to do.
                let (r, resp) = ui.allocate_exact_size(vec2(width, g.size().y), Sense::CLICK);
                let x = if crate::bidi::rtl_base(text) { r.right() - g.size().x } else { r.left() };
                ui.painter().galley(pos2(x, r.top()), g, color);
                resp
            } else {
                ui.add(egui::Label::new(egui::RichText::new(text).font(font).color(color)).sense(Sense::CLICK))
            };
            copied = karaoke::copy_menu(&resp, lyrics, i).or(copied);
            ui.add_space(size * 0.25);
        }
        if let Some(c) = &lyrics.unison {
            ui.add_space(14.0);
            let text = |t: String| egui::RichText::new(t).font(theme::regular(11.5)).color(theme::text_faint());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for (part, url) in karaoke::unison_parts(c) {
                    match url {
                        Some(url) => {
                            ui.add(egui::Hyperlink::from_label_and_url(text(part), url));
                        }
                        None => {
                            ui.label(text(part));
                        }
                    }
                }
            });
        }
        ui.add_space(80.0);
    });
    copied_toast(app, copied);
}

fn copied_toast(app: &mut App, copied: Option<karaoke::Copied>) {
    match copied {
        Some(karaoke::Copied::Line) => app.toast(crate::tr!("player-lyric-line-copied")),
        Some(karaoke::Copied::Lyrics) => app.toast(crate::tr!("player-lyrics-copied")),
        None => {}
    }
}

/// Sync-type colours from the extension's dock (syllable, word, line, unsynced).
pub(super) fn sync_color(k: SyncKind) -> Color32 {
    match k {
        SyncKind::Syllable => Color32::from_rgb(196, 160, 255),
        SyncKind::Word => Color32::from_rgb(130, 200, 255),
        SyncKind::Line => Color32::from_rgb(255, 205, 110),
        SyncKind::Unsynced => Color32::from_rgb(170, 170, 170),
    }
}

pub(super) fn sync_label(k: SyncKind) -> &'static str {
    match k {
        SyncKind::Syllable => tr!("player-sync-syllable"),
        SyncKind::Word => tr!("player-sync-word"),
        SyncKind::Line => tr!("player-sync-line"),
        SyncKind::Unsynced => tr!("player-sync-none"),
    }
}

/// The ⋯ menu: the song's actions, and with lyrics showing, the source picker,
/// translation and romanization toggles, and this song's timing offset above them.
fn options_menu(app: &mut App, ui: &mut Ui, rect: Rect, track: &crate::model::Track, lyrics: bool, compact: bool) {
    let resp = ui.interact(rect, ui.scope_id().with("np-options"), Sense::click());
    let resp = named(resp, tr!("ui-options")).on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.12);
    // A round button, or one that fits the window buttons' notch.
    if compact {
        super::titlebar::notch_highlight(ui, rect, h, resp.is_pointer_button_down_on() || open);
        if resp.has_focus() {
            ui.painter().rect_stroke(rect, super::titlebar::button_radius(), egui::Stroke::new(1.5, theme::text()), egui::StrokeKind::Inside);
        }
    } else {
        ui.painter().circle_filled(rect.center(), 17.0, theme::glass(0.09 + 0.07 * h));
    }
    let (gap, dot) = if compact { (5.0, 1.5) } else { (6.0, 1.9) };
    for dx in [-gap, 0.0, gap] {
        ui.painter().circle_filled(rect.center() + vec2(dx, 0.0), dot, theme::with_alpha(Color32::WHITE, 0.75 + 0.25 * h));
    }
    glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| {
        // Kept short: the song's first rows as icons, the lyrics settings under a
        // header, so it fits the window.
        widgets::menu_body(ui, 256.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        ui.add_space(4.0);
        // No Like here: the star under the cover does the liking, and this menu keeps
        // to what a playing song's ⋯ is for — its first rows as a row of icons.
        widgets::song_action_icons(ui, track, &mut app.actions);
        menu_divider(ui);
        // The source, translation and timing are what the menu is for while the lyrics
        // are up. Collapsed under a header by default, since these settings only matter
        // while the lyrics are up and the menu is tight.
        if lyrics {
            let key = ui.scope_id().with("np-lyrics-expanded");
            let mut expanded: bool = ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
            if lyrics_options_header(ui, expanded) {
                expanded = !expanded;
                ui.data_mut(|d| d.insert_temp(key, expanded));
            }
            if expanded {
                lyric_options(app, ui);
            }
            menu_divider(ui);
        }
        if app.shown_video().is_some() {
            quality_rows(app, ui);
            menu_divider(ui);
        }
        // Not in a jam: pausing would pause everyone in it.
        if !app.jam.active() {
            sleep_row(app, ui);
            menu_divider(ui);
        }
        // No "Play next" / "Add to queue" here: the song is already playing, and the
        // loop button on the player bar is the right tool for what comes next. Each
        // panel hides the way comments does — back to the artwork, the same trip the
        // L/Q keys make — and its glyph is the one the player bar's button carries.
        let lyrics = app.np_tab == NpTab::Lyrics;
        if widgets::menu_row(ui, if lyrics { "Hide lyrics" } else { "View lyrics" }, |ui, at, color| glyphs::draw(ui, at, 18.0, glyphs::LYRICS, color)) {
            app.np_tab = if lyrics { NpTab::Art } else { NpTab::Lyrics };
        }
        let queue = app.np_tab == NpTab::UpNext;
        if widgets::menu_row(ui, if queue { "Hide queue" } else { "View queue" }, |ui, at, color| glyphs::draw(ui, at, 18.0, glyphs::QUEUE, color)) {
            app.np_tab = if queue { NpTab::Art } else { NpTab::UpNext };
        }
        if app.show_comments {
            let tab = app.np_tab == NpTab::Comments;
            if widgets::menu_action(ui, Some(icon::USERS), if tab { "Hide comments" } else { "View comments" }) {
                app.np_tab = if tab { NpTab::Art } else { NpTab::Comments };
            }
        }
        if widgets::menu_action(ui, Some(icon::RADIO), tr!("player-start-radio")) {
            app.actions.push(Action::Radio(track.clone()));
        }
        // The playlist row the song was played from, when it can come out of your own
        // playlist: the playing song's own row, not one of its other copies.
        if let Some(row) = app.queue.current_row().filter(|r| r.video == track.id && app.own_row(r).is_some())
            && widgets::menu_action(ui, Some(icon::LIST_MINUS), tr!("ui-remove-playlist"))
        {
            app.actions.push(Action::RemoveQueuedFromPlaylist(row));
        }
        // The song's stream details, without a badge to click for them: a lossy
        // word or a Shared fallback carries its own click, but a stream with no
        // information at all draws none, a remote destination draws none, and a
        // blend hides the one showing mid-flight — the ⋯ menu keeps the details
        // themselves within reach.
        menu_divider(ui);
        submenu_row(ui, tr!("player-audio-details"), "", None, true, |ui| {
            playing_details_menu(ui, app);
        });
        // Quality toggle at the bottom: revert when hi-res is playing, upgrade when not.
        let hires_playing = app.audio_info.as_ref().is_some_and(|(_, i)| i.lossless() || i.atmos);
        // The upgrade button shows whenever an upgrade could come from somewhere —
        // any of the configured music sources, not just the custom addon URLs, since
        // JioSaavn swaps a YouTube stream in place the same way (see `try_upgrade_hires`).
        let addons_ready = app.addons_on && app.hires_sources.iter().enumerate().any(|(i, s)| {
            !s.trim().is_empty() && app.hires_enabled.get(i).copied().unwrap_or(true)
        });
        let any_upgrade_source = addons_ready || app.jiosaavn;
        let song_format = app.playing_id().is_some_and(|id| !crate::local::is_local(id)
            && (app.audio_info.as_ref().is_some_and(|(_, i)| i.dolby())
                || app.backend.song_choice(app.generation, id) != crate::backend::SongChoice::Follow));
        if hires_playing || any_upgrade_source || song_format {
            menu_divider(ui);
            // Also reachable while a pending upgrade hides the badge or a
            // fallback stream has no badge at all.
            if song_format {
                submenu_row(ui, tr!("player-format-menu"), "", None, true, |ui| {
                    ui.set_width(236.0);
                    song_format_rows(ui, app);
                });
            }
            if hires_playing {
                if widgets::menu_action(ui, Some(icon::MUSIC), "Revert quality") {
                    app.actions.push(Action::RevertQuality);
                }
            }
            // Upgrade stays visible even on a hi-res track: the listener may want to try
            // another source. Before, `Upgrade quality` was the else-branch of `hires_playing`,
            // so any song that already played in hi-res looked as if the option had gone
            // missing from the menu.
            if any_upgrade_source && widgets::menu_action(ui, Some(icon::MUSIC), "Upgrade quality") {
                app.actions.push(Action::UpgradeQuality);
            }
        }
        ui.add_space(4.0);
    });
}

/// The header row that opens [`lyric_options`]. Collapsed by default to save the
/// menu's vertical space — the source picker, translation toggle, romanization toggle
/// and timing nudge only matter while the lyrics are up, so they don't need to be on
/// the menu's first screen. Doesn't close the popup on click: expanding is a state
/// change, not an action, and the listener should see the rows appear in place.
fn lyrics_options_header(ui: &mut Ui, expanded: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    let resp = named(resp, "Lyrics options").on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.12 * h));
    }
    let color = if resp.hovered() { theme::text() } else { theme::text_dim() };
    widgets::icon_at(ui, pos2(rect.left() + 19.0, rect.center().y), icon::LIST_MUSIC, 16.0, color);
    ui.painter().text(pos2(rect.left() + 40.0, rect.center().y), egui::Align2::LEFT_CENTER, "Lyrics options", theme::regular(14.0), theme::text());
    let chevron = if expanded { icon::CHEVRON_DOWN } else { icon::CHEVRON_RIGHT };
    widgets::icon_at(ui, pos2(rect.right() - 19.0, rect.center().y), chevron, 16.0, color);
    resp.clicked()
}

/// The sleep timer on one row, with what's left on it; the choices open beside the menu.
fn sleep_row(app: &mut App, ui: &mut Ui) {
    let minutes = |m: u64| format!("{m} min");
    let left = match app.sleep {
        None => tr!("player-sleep-off").to_owned(),
        Some(Sleep::SongEnd) => tr!("player-sleep-song-end").to_owned(),
        Some(Sleep::At(at)) => minutes(at.saturating_duration_since(std::time::Instant::now()).as_secs().div_ceil(60)),
    };
    let mut pick = None;
    submenu_row(ui, tr!("player-sleep-timer"), &left, None, true, |ui| {
        widgets::menu_body(ui, 200.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        ui.add_space(4.0);
        if widgets::menu_choice(ui, tr!("player-sleep-off"), app.sleep.is_none()) {
            pick = Some(None);
        }
        for m in [15, 30, 45, 60] {
            if widgets::menu_choice(ui, &minutes(m), false) {
                pick = Some(Some(Sleep::At(std::time::Instant::now() + std::time::Duration::from_secs(m * 60))));
            }
        }
        if widgets::menu_choice(ui, "End of song", app.sleep == Some(Sleep::SongEnd)) {
            pick = Some(Some(Sleep::SongEnd));
        }
        ui.add_space(4.0);
    });
    if let Some(sleep) = pick {
        app.set_sleep(sleep);
    }
}

fn lyric_options(app: &mut App, ui: &mut Ui) {
    if let Some((id, set)) = app.lyrics.as_ref() {
        let id = id.clone();
        let available = app.lyric_prefs.available(set);
        let shown = app
            .lyric_prefs
            .choose(&id, set)
            .or_else(|| app.lyrics_custom.then(|| set.sources.first().map(|l| l.provider)).flatten());
        if let Some(shown) = shown {
            let n = available.len();
            let mut pick = None;
            // One row, the source shown on it; the others open beside the menu.
            let label = if n > 1 { "Lyrics source" } else { "Only lyrics source" };
            submenu_row(ui, label, shown.name(), Some(sync_color(shown.sync())), n > 1, |ui| {
                ui.set_width(300.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for p in &available {
                    if source_row(ui, p.name(), p.sync(), *p == shown) {
                        pick = Some(*p);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
            let tip = format!("Translation · {}", lang_name(&app.lyric_prefs.target));
            switch_row(ui, &tip, &mut app.show_trans);
            switch_row(ui, tr!("settings-romanization"), &mut app.show_roman);
            // This song's timing for the shown source: ‹ +0.0s ›
            let off = app.lyric_prefs.song_offset(&id, shown);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            ui.painter().text(pos2(row.left() + 12.0, row.center().y), egui::Align2::LEFT_CENTER, tr!("player-timing"), theme::regular(14.0), theme::text());
            let mut sub = ui.new_child(egui::UiBuilder::new().max_rect(row.shrink2(vec2(8.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
            sub.spacing_mut().item_spacing.x = 2.0;
            if mini_icon(&mut sub, icon::CHEVRON_RIGHT, tr!("player-lyrics-later"), true).clicked() {
                app.lyric_prefs.set_song_offset(&id, shown, off + 0.1);
            }
            let label = format!("{off:+.1}s").replace("+0.0", "0.0");
            if mini_text(&mut sub, &label, false, tr!("player-timing-reset")).double_clicked() {
                app.lyric_prefs.set_song_offset(&id, shown, 0.0);
            }
            if mini_icon(&mut sub, icon::CHEVRON_LEFT, tr!("player-lyrics-earlier"), true).clicked() {
                app.lyric_prefs.set_song_offset(&id, shown, off - 0.1);
            }
            if let Some(p) = pick.filter(|p| *p != shown) {
                app.lyric_prefs.pick(&id, set, p);
                log::info!("lyrics: showing {} ({}/{}) by choice", p.key(), available.iter().position(|x| *x == p).map_or(0, |i| i + 1), n);
                app.lyric_view.reset();
            }
        }
    }
    if widgets::menu_action(ui, Some(icon::SEARCH), tr!("player-search-lyrics")) {
        app.open_manual_lyrics_dialog();
    }
    if app.lyrics_custom && widgets::menu_action(ui, None, tr!("player-reset-lyrics"))
        && let Some(track) = app.playing_track().cloned()
    {
        app.lyrics = None;
        app.lyrics_custom = false;
        app.lyrics_extras = None;
        app.extras_asked = None;
        app.lyrics_extras_gen += 1;
        app.lyric_view.reset();
        // Its answer is the song's lyrics: not asked for again meanwhile.
        app.lyrics_ask.asked_elsewhere(&track.id, std::time::Instant::now());
        let edit = app.lyric_edits.begin(&track.id);
        app.backend.request(crate::backend::Req::ClearCustomLyrics { track, edit });
    }
}

/// A row naming something and what it's at (`value`, after `dot` when there is one); when
/// `opens`, an arrow, and `contents` beside the menu on hover or click.
fn submenu_row(ui: &mut Ui, label: &str, value: &str, dot: Option<Color32>, opens: bool, contents: impl FnOnce(&mut Ui)) {
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), if opens { Sense::click() } else { Sense::hover() });
    let resp = named(resp, label);
    let resp = if opens { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let open = opens && widgets::submenu_open(ui, &resp);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), opens && (resp.hovered() || open), 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(row, theme::menu_row_radius(), theme::glass(0.12 * h));
    }
    ui.painter().text(pos2(row.left() + 12.0, row.center().y), egui::Align2::LEFT_CENTER, label, theme::regular(14.0), theme::text());
    let arrow = if opens { 22.0 } else { 0.0 };
    let value_g = widgets::galley(ui, value, theme::regular(13.0), theme::text_dim(), row.width() * 0.5);
    let value_x = row.right() - 12.0 - arrow - value_g.size().x;
    if let Some(c) = dot {
        ui.painter().circle_filled(pos2(value_x - 9.0, row.center().y), 3.0, c);
    }
    let value_pos = pos2(value_x, row.center().y - value_g.size().y / 2.0);
    widgets::galley_tipped(ui, value_pos, value_g, theme::text_dim(), value);
    if opens {
        widgets::icon_at(ui, pos2(row.right() - 18.0, row.center().y), icon::CHEVRON_RIGHT, 14.0, theme::text_dim());
        glass::sub_menu(ui, &resp, contents);
    }
}

pub(super) fn menu_caption(ui: &mut Ui, text: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 12.0, r.center().y + 2.0), egui::Align2::LEFT_CENTER, text, theme::semibold(11.0), theme::text_faint());
}

pub(super) fn menu_divider(ui: &mut Ui) {
    ui.add_space(5.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r.shrink2(vec2(8.0, 0.0)), 0.0, theme::glass(0.08));
    ui.add_space(5.0);
}

// ------------------------------------------------------------------ audio quality

fn badge_font(small: bool) -> egui::FontId {
    theme::semibold(if small { 9.0 } else { 11.0 })
}

/// The glyphs' own sizes, the ones BitChord-PC's badge draws them at — the same mark
/// in the full badge and the compact one: the lossless wave 15×8, Dolby's double-D
/// 13×9, Bit-Perfect's waveform 17×11.
const WAVE_SIDE: f32 = 8.0;
const DOLBY_SIDE: f32 = 9.0;
const BITPERFECT_SIDE: f32 = 11.0;
/// The glyph-to-word gap (`gap-1`), and the extra room a morphing word asks while it
/// still carries its blur.
const BADGE_GAP: f32 = 4.0;

/// Whether the mark draws a glyph, the way the phone's badge filters (LosslessOrStats):
/// only a measured Lossless, Hi-Res Lossless or Dolby Atmos tier gets one. A lossy
/// stream, its codec names (AAC, MP3, a plain E-AC-3 bed) and its bitrate tiers are
/// not qualities the badge announces — the fork keeps their word, without the glyph.
fn has_quality_glyph(info: &crate::hires::Info) -> bool {
    info.atmos || info.lossless()
}

// ------------------------------------------------------------------ quality wave
//
// BitChord-PC's LosslessWave drawn live (QualityBadge.tsx): while a quality
// upgrade runs, three arches march around the wave silhouette, 1.6 s a lap with
// the arches staggered; when the upgrade lands they resolve, the solid wave
// seals in over them and the group blooms once — then the mark is the ordinary
// one again. The paths are the glyph's own 100 × 53.36 box.

/// The wave silhouette, path units (Apple's lossless glyph, traced).
const LOSSLESS_WAVE_D: &str = "M34.91,0.02 L35.64,0.00 L36.64,0.08 L37.74,0.28 L39.04,0.69 L40.34,1.30 L41.75,2.18 L42.90,3.12 L44.25,4.46 L45.37,5.82 L47.37,8.92 L48.16,10.32 L49.47,13.02 L50.67,15.82 L51.97,19.22 L53.27,22.93 L56.51,32.83 L58.03,37.23 L59.63,41.33 L60.93,44.03 L62.02,45.83 L62.63,46.63 L63.05,47.10 L63.55,47.57 L64.05,47.95 L64.65,48.27 L65.25,48.47 L65.85,48.53 L66.45,48.48 L67.35,48.18 L68.35,47.56 L69.15,46.86 L69.86,46.10 L69.96,46.15 L71.22,48.13 L72.32,49.63 L72.29,49.73 L71.36,50.68 L70.26,51.57 L69.45,52.07 L68.25,52.66 L67.35,52.96 L66.45,53.18 L65.05,53.34 L64.15,53.35 L63.05,53.26 L61.75,52.98 L60.85,52.67 L59.75,52.16 L58.75,51.56 L57.55,50.65 L56.66,49.83 L55.71,48.83 L54.81,47.73 L54.01,46.63 L52.62,44.43 L51.54,42.43 L50.42,40.13 L49.22,37.33 L48.02,34.23 L46.92,31.13 L43.07,19.32 L41.58,15.02 L40.08,11.32 L39.37,9.82 L38.47,8.22 L37.46,6.82 L36.54,5.89 L35.64,5.29 L34.74,4.98 L34.24,4.94 L33.64,4.98 L33.14,5.09 L32.64,5.28 L31.64,5.88 L31.04,6.37 L30.14,7.28 L30.04,7.25 L28.98,5.52 L27.71,3.82 L27.67,3.72 L27.83,3.52 L28.44,2.89 L29.14,2.29 L29.94,1.70 L30.94,1.11 L31.84,0.69 L32.74,0.38 L34.04,0.10 Z M54.04,0.02 L54.85,0.00 L55.85,0.08 L57.05,0.31 L58.45,0.78 L59.15,1.10 L60.05,1.60 L61.55,2.69 L62.76,3.82 L64.17,5.42 L65.48,7.22 L66.59,9.02 L67.89,11.42 L68.88,13.52 L70.19,16.62 L71.18,19.22 L72.48,22.93 L75.56,32.47 L75.69,32.23 L76.27,29.53 L76.77,26.73 L77.32,23.13 L77.64,22.03 L77.93,21.62 L78.26,21.41 L78.66,21.31 L79.16,21.29 L79.66,21.38 L79.96,21.50 L80.39,21.82 L80.68,22.23 L80.84,22.83 L80.80,23.53 L80.09,27.93 L78.89,33.93 L78.18,36.93 L77.71,38.63 L78.33,40.23 L79.12,42.03 L79.93,43.63 L80.63,44.83 L81.44,46.03 L82.26,46.99 L82.96,47.65 L83.86,48.25 L84.76,48.56 L85.46,48.60 L86.26,48.47 L86.96,48.15 L87.66,47.67 L88.46,46.89 L89.09,46.13 L89.89,44.93 L90.87,43.13 L91.90,40.83 L92.90,38.13 L93.79,35.33 L94.59,32.43 L95.40,29.03 L96.01,26.03 L96.52,22.73 L96.63,22.33 L96.86,21.92 L97.17,21.62 L97.56,21.40 L98.07,21.29 L98.47,21.30 L99.07,21.47 L99.45,21.72 L99.79,22.13 L99.99,22.63 L100.00,23.33 L99.11,28.73 L98.50,32.03 L97.80,35.23 L97.29,37.23 L96.69,39.33 L96.00,41.43 L95.39,43.03 L94.59,44.83 L93.98,46.03 L93.10,47.53 L92.18,48.83 L91.42,49.73 L90.26,50.87 L89.36,51.57 L88.26,52.24 L87.36,52.66 L86.46,52.97 L85.16,53.25 L84.06,53.35 L83.16,53.35 L82.06,53.25 L80.66,52.95 L79.76,52.66 L78.86,52.26 L77.96,51.76 L76.96,51.06 L75.89,50.13 L75.01,49.23 L74.33,48.43 L73.44,47.23 L72.23,45.33 L71.03,43.13 L69.72,40.43 L68.52,37.63 L67.43,34.83 L66.22,31.43 L62.49,20.02 L60.98,15.62 L59.98,13.02 L59.29,11.42 L58.47,9.72 L57.67,8.32 L56.67,6.92 L55.65,5.88 L54.75,5.29 L54.25,5.09 L53.75,4.98 L52.85,4.98 L52.35,5.09 L51.65,5.37 L50.65,6.00 L49.35,7.26 L49.25,7.27 L48.08,5.42 L46.84,3.72 L47.65,2.87 L48.45,2.18 L49.25,1.61 L50.15,1.09 L51.25,0.60 L52.25,0.29 L53.25,0.09 Z M15.00,0.12 L16.64,0.03 L17.54,0.09 L18.24,0.20 L19.04,0.38 L19.94,0.68 L21.44,1.40 L22.64,2.19 L24.14,3.48 L25.47,4.92 L26.76,6.62 L27.98,8.52 L29.19,10.72 L30.26,12.92 L31.67,16.22 L32.67,18.82 L33.78,21.92 L37.41,33.13 L39.01,37.83 L40.21,40.93 L40.92,42.53 L41.63,43.93 L42.72,45.73 L43.70,46.93 L44.25,47.45 L44.95,47.96 L45.35,48.16 L45.95,48.37 L46.45,48.46 L47.05,48.46 L47.65,48.35 L48.15,48.16 L48.85,47.78 L49.45,47.33 L50.75,46.10 L51.91,47.93 L53.17,49.63 L52.45,50.44 L51.25,51.45 L50.65,51.86 L49.55,52.46 L48.55,52.85 L47.75,53.08 L46.75,53.26 L45.55,53.36 L44.75,53.34 L43.45,53.18 L42.55,52.97 L41.65,52.66 L40.74,52.26 L39.84,51.75 L39.14,51.27 L38.24,50.56 L37.36,49.73 L36.42,48.73 L35.01,46.93 L33.41,44.43 L32.12,42.03 L30.82,39.23 L29.71,36.53 L28.41,33.03 L26.92,28.63 L24.44,20.90 L24.34,21.07 L24.20,21.62 L23.62,24.43 L23.01,27.93 L22.67,30.53 L22.45,31.23 L22.15,31.63 L21.84,31.87 L21.34,32.06 L21.04,32.09 L20.54,32.06 L20.04,31.88 L19.74,31.68 L19.41,31.33 L19.20,30.83 L19.15,30.33 L19.80,26.03 L20.41,22.73 L21.10,19.42 L22.29,14.72 L20.87,11.22 L20.15,9.72 L19.37,8.32 L18.46,7.02 L17.84,6.32 L17.14,5.70 L16.24,5.19 L15.54,4.98 L14.44,4.98 L13.64,5.18 L12.93,5.50 L11.93,6.20 L11.29,6.82 L10.52,7.72 L9.70,8.92 L8.70,10.72 L7.72,12.92 L6.90,15.12 L6.02,17.92 L5.30,20.62 L4.60,23.73 L3.99,27.03 L3.48,30.63 L3.37,31.03 L3.16,31.43 L2.83,31.76 L2.53,31.94 L2.13,32.07 L1.53,32.08 L1.03,31.96 L0.63,31.73 L0.32,31.43 L0.09,31.03 L0.00,30.73 L0.00,30.03 L0.89,24.33 L1.70,20.12 L2.41,17.12 L3.32,13.92 L4.11,11.62 L5.19,9.02 L6.10,7.22 L7.22,5.42 L8.20,4.12 L9.56,2.72 L10.83,1.71 L12.03,1.01 L13.34,0.48 L14.04,0.29 Z";

/// The arch centrelines the marching dashes run along.
const LOSSLESS_ARCHES: [&str; 3] = [
    "M1.7,30.5 C4.5,13.5 9.5,2.5 15.5,2.5 C22.5,2.5 28.5,20.0 33.5,34.5 C37.8,46.0 41.8,50.9 46.0,50.9 C48.8,50.9 50.5,49.4 51.8,48.2",
    "M28.9,5.5 C31.2,3.4 33.0,2.5 35.0,2.5 C41.8,2.5 47.2,21.0 52.0,35.5 C56.2,46.5 60.5,50.9 65.3,50.9 C68.0,50.9 69.8,49.5 71.0,48.2",
    "M48.1,5.5 C50.4,3.4 52.2,2.5 54.2,2.5 C61.2,2.5 66.8,21.5 71.8,36.0 C76.0,46.8 80.2,50.9 84.9,50.9 C92.0,50.9 95.8,38.0 98.3,23.0",
];

/// The wave's box, so the glyph draws as wide as the path is.
const WAVE_ASPECT: f32 = 100.0 / 53.36;

/// The phone's Dolby Atmos double-D (ic_dolby_atmos.xml) — BitChord-PC's `DolbyMark`,
/// not the lockup: the word beside it is the badge's own, so the glyph is the mark alone.
const DOLBY_D_D: &str = "M12.882,9.987 L25.264,9.987 C38.156,9.987 48.932,22.857 48.932,38.151 C48.935,53.883 38.156,66.612 25.264,66.612 L12.882,66.612 L12.882,9.987 z M83.688,9.987 L96.17,9.987 L96.17,66.612 L83.688,66.612 C70.79,66.612 60.017,53.883 60.017,38.151 C60.017,22.857 70.79,9.987 83.688,9.987 z";
/// The D's own box, off the glyph's origin: [x, y, width, height] in path units.
const DOLBY_VIEW: [f32; 4] = [12.882, 9.987, 83.288, 56.625];
const DOLBY_ASPECT: f32 = 83.288 / 56.625;

/// Bit-Perfect's monochrome bit-exact waveform (QualityBadge.tsx), in its 20 × 12 box.
const BITPERFECT_D: &str = "M1.5 6H4.2L6.3 1.7L9.5 10.3L12.7 1.7L14.8 6H18.5";
const BITPERFECT_ASPECT: f32 = 20.0 / 12.0;
/// The waveform's stroke weight, in its own 20 × 12 units.
const BITPERFECT_STROKE: f32 = 1.75;

/// CSS `cubic-bezier(x1, y1, x2, y2)` easing over a linear 0..1, solved by
/// bisection — the timing functions BitChord-PC's quality wave and menu morph run
/// under.
pub(super) fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let coord = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if coord(mid, x1, x2) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    coord((lo + hi) / 2.0, y1, y2)
}

/// BitChord-PC's `badge-pulse`: 0.9 s ease-in-out there and back, between the
/// label's full ink and 0.35 of it.
fn badge_pulse(now: f64) -> f32 {
    let k = (now / 0.9).floor();
    let u = (now / 0.9 - k) as f32;
    let e = cubic_bezier(0.42, 0.0, 0.58, 1.0, u);
    if (k as i64) % 2 == 0 { 1.0 - 0.65 * e } else { 0.35 + 0.65 * e }
}

static WAVE_SHAPE: std::sync::LazyLock<Vec<Vec<[f32; 2]>>> = std::sync::LazyLock::new(|| super::vector::polylines(LOSSLESS_WAVE_D));
static ARCH_SHAPES: std::sync::LazyLock<Vec<Vec<Vec<[f32; 2]>>>> =
    std::sync::LazyLock::new(|| LOSSLESS_ARCHES.iter().map(|d| super::vector::polylines(d)).collect());
static DOLBY_SHAPE: std::sync::LazyLock<Vec<Vec<[f32; 2]>>> = std::sync::LazyLock::new(|| super::vector::polylines(DOLBY_D_D));
static BITPERFECT_SHAPE: std::sync::LazyLock<Vec<Vec<[f32; 2]>>> = std::sync::LazyLock::new(|| super::vector::polylines(BITPERFECT_D));

/// A filled path's silhouette as an alpha mask, one byte per pixel, the path's own
/// `view` box mapped onto the w × h pixels, cached per size.
fn path_mask(name: &'static str, shapes: &[Vec<[f32; 2]>], view: [f32; 4], w: usize, h: usize) -> std::sync::Arc<Vec<u8>> {
    static MASKS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<(&'static str, usize, usize), std::sync::Arc<Vec<u8>>>>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut masks = MASKS.lock().unwrap();
    if let Some(m) = masks.get(&(name, w, h)) {
        return m.clone();
    }
    let sx = w as f32 / view[2];
    let sy = h as f32 / view[3];
    let inside = |x: f32, y: f32| {
        shapes.iter().any(|poly| {
            // ray cast: the path's own fill rule is a union of its shapes
            let mut hit = false;
            let n = poly.len();
            for i in 0..n {
                let (a, b) = (poly[i], poly[(i + 1) % n]);
                if (a[1] > y) != (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] {
                    hit = !hit;
                }
            }
            hit
        })
    };
    let mask: Vec<u8> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
            // the mask samples the path's own box, not the stretched canvas
            inside(view[0] + x / sx, view[1] + y / sy) as u8 * 255
        })
        .collect();
    let mask = std::sync::Arc::new(mask);
    masks.insert((name, w, h), mask.clone());
    mask
}

/// The wave's silhouette as an alpha mask, one byte per pixel, cached per size.
fn wave_mask(w: usize, h: usize) -> std::sync::Arc<Vec<u8>> {
    path_mask("wave", &WAVE_SHAPE, [0.0, 0.0, 100.0, 53.36], w, h)
}

/// Dolby's double-D as an alpha mask.
fn dolby_mask(w: usize, h: usize) -> std::sync::Arc<Vec<u8>> {
    path_mask("dolby", &DOLBY_SHAPE, DOLBY_VIEW, w, h)
}

/// The stretch of a unit-length path the dash covers at `offset` with dash `dash`,
/// over the 2.0 pattern the wave runs (the gap outlasts the path, so one dash at
/// most is on it at a time).
fn dash_windows(offset: f32, dash: f32) -> [(f32, f32); 3] {
    let mut out = [(0.0, 0.0); 3];
    for (i, k) in (-1..=1).enumerate() {
        // visible where (s + offset) mod 2 falls inside the dash
        let a = 2.0 * k as f32 - offset;
        out[i] = (a.max(0.0).min(1.0), (a + dash).max(0.0).min(1.0));
    }
    out
}

/// One dash window's coverage of a stroked straight piece: alpha 1 on the line,
/// falling to 0 at `hw` out (round caps come free of the distance).
fn paint_segment(alpha: &mut [f32], w: usize, h: usize, a: [f32; 2], b: [f32; 2], hw: f32) {
    let x0 = (a[0].min(b[0]) - hw).floor().max(0.0) as i32;
    let x1 = (a[0].max(b[0]) + hw).ceil().min(w as f32 - 1.0) as i32;
    let y0 = (a[1].min(b[1]) - hw).floor().max(0.0) as i32;
    let y1 = (a[1].max(b[1]) + hw).ceil().min(h as f32 - 1.0) as i32;
    if x1 < x0 || y1 < y0 {
        return;
    }
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = [x as f32 + 0.5 - a[0], y as f32 + 0.5 - a[1]];
            let t = if len2 > 0.0 { (p[0] * ab[0] + p[1] * ab[1]) / len2 } else { 0.0 }.clamp(0.0, 1.0);
            let d = ((p[0] - ab[0] * t).powi(2) + (p[1] - ab[1] * t).powi(2)).sqrt();
            let c = 1.0 - d / hw;
            if c > 0.0 {
                let i = y as usize * w + x as usize;
                if alpha[i] < c {
                    alpha[i] = c;
                }
            }
        }
    }
}

/// A stroked polyline with the dash windows an offset leaves open, painted into
/// `alpha` — the wave's arches and Bit-Perfect's waveform walk the same way.
fn paint_dashes(alpha: &mut [f32], w: usize, h: usize, pts: &[[f32; 2]], stroke: f32, windows: &[(f32, f32)]) {
    // walk the line by its own length, painting the dash windows the offset leaves open
    let mut lens = Vec::with_capacity(pts.len());
    let mut total = 0.0;
    lens.push(0.0);
    for pair in pts.windows(2) {
        total += ((pair[1][0] - pair[0][0]).powi(2) + (pair[1][1] - pair[0][1]).powi(2)).sqrt();
        lens.push(total);
    }
    if total <= 0.0 {
        return;
    }
    for j in 0..pts.len() - 1 {
        let (la, lb) = (lens[j] / total, lens[j + 1] / total);
        for &(a, b) in windows {
            let (a, b) = (a.max(la).min(lb), b.max(la).min(lb));
            if b <= a {
                continue;
            }
            let at = |l: f32| [pts[j][0] + (pts[j + 1][0] - pts[j][0]) * l, pts[j][1] + (pts[j + 1][1] - pts[j][1]) * l];
            paint_segment(alpha, w, h, at((a - la) / (lb - la)), at((b - la) / (lb - la)), stroke);
        }
    }
}

/// The wave's live phases: marching while the upgrade runs, then the 0.8 s
/// resolve-and-seal finale after it lands; the idle mark is the solid wave.
#[derive(Clone, Copy)]
enum WaveAnim {
    Idle,
    Upgrading,
    Settle(f64),
}

#[derive(Clone, Default)]
struct WaveState {
    upgrading: bool,
    track: Option<String>,
    settle: Option<f64>,
}

/// Records an upgrade start or landing in the shared wave state, so the finale
/// still plays when no badge draws during the upgrade (the window is hidden to
/// the tray, for one).
pub(super) fn record_upgrade(ctx: &egui::Context, now: f64, track: Option<String>, active: bool, landed: bool) {
    let id = egui::Id::unique("quality-wave");
    let mut s = ctx.data(|d| d.get_temp::<WaveState>(id)).unwrap_or_default();
    if active {
        s.upgrading = true;
        s.track = track;
        s.settle = None;
    } else if s.upgrading {
        // the finale only plays for the track whose upgrade landed
        if landed && s.track.is_some() && s.track == track {
            s.settle = Some(now);
        }
        s.upgrading = false;
    } else if landed && s.settle.is_none() && s.track.is_some() && s.track == track {
        // a hide arriving after a duplicate must not lose the landing
        s.settle = Some(now);
    } else {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id, s));
}

/// What the wave is doing this frame — `None` when the mark is the ordinary one.
/// Shared through the context so the mini player's glyph and the full badge's stay
/// in step.
fn wave_anim(app: &App, ui: &Ui) -> Option<WaveAnim> {
    let now = ui.input(|i| i.time);
    let track = app.current().map(|t| t.id.clone());
    let id = egui::Id::unique("quality-wave");
    let mut s = ui.ctx().data(|d| d.get_temp::<WaveState>(id)).unwrap_or_default();
    // A new song clears the indicator before any hide for the old one is read.
    if s.upgrading && !app.upgrading_quality {
        s.upgrading = false;
    }
    let anim = if s.upgrading {
        Some(WaveAnim::Upgrading)
    } else {
        let same = s.track.is_some() && s.track == track;
        s.settle = s.settle.filter(|t| same && now - t < 0.8);
        s.settle.map(WaveAnim::Settle)
    };
    ui.ctx().data_mut(|d| d.insert_temp(id, s));
    anim
}

/// Draws the wave glyph in its current phase at `height` tall, tinted `tint`.
fn draw_lossless_wave(ui: &Ui, center: Pos2, height: f32, anim: WaveAnim, now: f64, tint: Color32) {
    let ctx = ui.ctx();
    let ppp = ctx.pixels_per_point();
    let h_px = (height * ppp * 2.0).round().max(8.0) as usize;
    let w_px = (h_px as f32 * WAVE_ASPECT).round() as usize;
    let (sx, sy) = (w_px as f32 / 100.0, h_px as f32 / 53.36);
    let stroke = (8.5 * sx / 2.0).max(0.75);
    let mut alpha = vec![0.0f32; w_px * h_px];
    let (seal, bloom) = match anim {
        WaveAnim::Idle => (1.0, 1.0),
        WaveAnim::Upgrading => (0.0, 1.0),
        WaveAnim::Settle(t0) => {
            // `lossless-seal`: the solid wave fades in over 0.18 s from 0.44 s
            let u = ((now - t0 - 0.44) / 0.18).clamp(0.0, 1.0) as f32;
            // `lossless-bloom`: the group scales to 1.09 at the 45% mark and back
            let v = ((now - t0 - 0.36) / 0.42).clamp(0.0, 1.0) as f32;
            (cubic_bezier(0.0, 0.0, 0.58, 1.0, u), 1.0 + 0.09 * if v < 0.45 { v / 0.45 } else { 1.0 - (v - 0.45) / 0.55 })
        }
    };
    for (i, arch) in ARCH_SHAPES.iter().flatten().enumerate() {
        let (offset, dash) = match anim {
            WaveAnim::Idle => break,
            WaveAnim::Upgrading => {
                // `lossless-wave`: 1.6 s a lap, the arches staggered into it
                let delay = [0.0, -1.360, -1.120][i];
                let u = ((now + delay).rem_euclid(1.6) / 1.6) as f32;
                (0.96 - 2.0 * cubic_bezier(0.4, 0.0, 0.25, 1.0, u), 0.96)
            }
            WaveAnim::Settle(t0) => {
                // `lossless-resolve`: 0.48 s from a 0.52 offset to none, per arch
                let delay = [0.0, 0.075, 0.150][i];
                let u = ((now - t0 - delay) / 0.48).clamp(0.0, 1.0) as f32;
                (0.52 * (1.0 - cubic_bezier(0.22, 1.0, 0.36, 1.0, u)), 1.0)
            }
        };
        let pts: Vec<[f32; 2]> = arch.iter().map(|p| [p[0] * sx, p[1] * sy]).collect();
        paint_dashes(&mut alpha, w_px, h_px, &pts, stroke, &dash_windows(offset, dash));
    }
    let mask = wave_mask(w_px, h_px);
    let mut img = egui::ColorImage::new([w_px, h_px], vec![Color32::TRANSPARENT; w_px * h_px]);
    for i in 0..alpha.len() {
        let m = mask[i] as f32 / 255.0;
        let a = (alpha[i] * m).max(m * seal);
        img.pixels[i] = Color32::from_white_alpha((a * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    let id = egui::Id::unique("quality-wave-anim");
    // the fourth slot says whether the texture already stands at the resting
    // wave: a still image uploads nothing and asks for no frames while it rests
    let stored = ctx.data(|d| d.get_temp::<(egui::TextureHandle, usize, usize, bool)>(id));
    let solid = matches!(anim, WaveAnim::Idle);
    let (mut tex, rested) = match stored {
        Some((t, w, h, drawn)) if w == w_px && h == h_px && (drawn || !solid) => (t, drawn),
        _ => {
            let t = ctx.load_texture("quality-wave-anim", img.clone(), egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, (t.clone(), w_px, h_px, solid)));
            (t, solid)
        }
    };
    if solid {
        if !rested {
            // the handle held the animation's last frame: the resting wave takes it back
            tex.set(img, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, (tex.clone(), w_px, h_px, true)));
        }
    } else {
        // the marching and the resolve run on the frame's clock
        tex.set(img, egui::TextureOptions::LINEAR);
        if rested {
            ctx.data_mut(|d| d.insert_temp(id, (tex.clone(), w_px, h_px, false)));
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
    let side = height * bloom;
    let rect = Rect::from_center_size(center, vec2(side * WAVE_ASPECT, side));
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    ui.painter().image(tex.id(), rect, uv, tint);
}

/// Dolby's double-D, the solid mark of a confirmed Atmos tier, `height` tall.
fn draw_dolby(ui: &Ui, center: Pos2, height: f32, tint: Color32) {
    let ctx = ui.ctx();
    let ppp = ctx.pixels_per_point();
    let h_px = (height * ppp * 2.0).round().max(8.0) as usize;
    let w_px = (h_px as f32 * DOLBY_ASPECT).round() as usize;
    let mask = dolby_mask(w_px, h_px);
    let img = egui::ColorImage {
        size: [w_px, h_px],
        source_size: vec2(w_px as f32, h_px as f32),
        pixels: mask.iter().map(|&m| Color32::from_white_alpha(m)).collect(),
    };
    let id = egui::Id::unique("quality-dolby");
    let stored = ctx.data(|d| d.get_temp::<(egui::TextureHandle, usize, usize)>(id));
    let mut tex = match stored {
        Some((t, w, h)) if w == w_px && h == h_px => t,
        _ => {
            let t = ctx.load_texture("quality-dolby", img.clone(), egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, (t.clone(), w_px, h_px)));
            t
        }
    };
    tex.set(img, egui::TextureOptions::LINEAR);
    let rect = Rect::from_center_size(center, vec2(height * DOLBY_ASPECT, height));
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    ui.painter().image(tex.id(), rect, uv, tint);
}

/// Bit-Perfect's waveform phases: the 1.15 s `bitperfect-resolve` draws the line
/// in from its start once per song, with the 0.55 s bloom at its end; then the
/// solid stroke.
#[derive(Clone, Copy)]
enum BitPerfectAnim {
    Idle,
    Settle(f64),
}

/// Draws the Bit-Perfect waveform `height` tall, tinted `tint`.
fn draw_bitperfect(ui: &Ui, center: Pos2, height: f32, anim: BitPerfectAnim, now: f64, tint: Color32) {
    let ctx = ui.ctx();
    let ppp = ctx.pixels_per_point();
    // the svg fits its 20 × 12 box into 17 × 11: a uniform 0.85, centred
    let h_px = (height * ppp * 2.0).round().max(8.0) as usize;
    let w_px = (h_px as f32 * BITPERFECT_ASPECT).round() as usize;
    let (sx, sy) = (w_px as f32 / 20.0, h_px as f32 / 12.0);
    let stroke = (BITPERFECT_STROKE * sx / 2.0).max(0.75);
    let mut alpha = vec![0.0f32; w_px * h_px];
    let mut bloom = 1.0;
    let windows = match anim {
        BitPerfectAnim::Idle => vec![(0.0, 1.0)],
        BitPerfectAnim::Settle(t0) => {
            // `bitperfect-resolve`: 1.15 s from a 1.0 offset to none, 0.08 s in —
            // the waveform draws in from its start
            let u = ((now - t0 - 0.08) / 1.15).clamp(0.0, 1.0) as f32;
            // `bitperfect-bloom`: the group scales to 1.09 at the 45% mark and back, 1.08 s in
            let v = ((now - t0 - 1.08) / 0.55).clamp(0.0, 1.0) as f32;
            bloom = 1.0 + 0.09 * if v < 0.45 { v / 0.45 } else { 1.0 - (v - 0.45) / 0.55 };
            vec![(0.0, cubic_bezier(0.22, 1.0, 0.36, 1.0, u))]
        }
    };
    let pts: Vec<[f32; 2]> = BITPERFECT_SHAPE.iter().flatten().map(|p| [p[0] * sx, p[1] * sy]).collect();
    paint_dashes(&mut alpha, w_px, h_px, &pts, stroke, &windows);
    let mut img = egui::ColorImage::new([w_px, h_px], vec![Color32::TRANSPARENT; w_px * h_px]);
    for i in 0..alpha.len() {
        img.pixels[i] = Color32::from_white_alpha((alpha[i].min(1.0) * 255.0).round() as u8);
    }
    let id = egui::Id::unique("quality-bitperfect");
    // the fourth slot says whether the texture already stands at the resting
    // stroke: a still image uploads nothing and asks for no frames while it rests
    let stored = ctx.data(|d| d.get_temp::<(egui::TextureHandle, usize, usize, bool)>(id));
    let solid = matches!(anim, BitPerfectAnim::Idle);
    let (mut tex, rested) = match stored {
        Some((t, w, h, drawn)) if w == w_px && h == h_px && (drawn || !solid) => (t, drawn),
        _ => {
            let t = ctx.load_texture("quality-bitperfect", img.clone(), egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, (t.clone(), w_px, h_px, solid)));
            (t, solid)
        }
    };
    if solid {
        if !rested {
            // the handle held the resolve's last frame: the resting stroke takes it back
            tex.set(img, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, (tex.clone(), w_px, h_px, true)));
        }
    } else {
        // the resolve and its bloom run on the frame's clock
        tex.set(img, egui::TextureOptions::LINEAR);
        if rested {
            ctx.data_mut(|d| d.insert_temp(id, (tex.clone(), w_px, h_px, false)));
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
    let side = height * bloom;
    let rect = Rect::from_center_size(center, vec2(side * BITPERFECT_ASPECT, side));
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    ui.painter().image(tex.id(), rect, uv, tint);
}

// ------------------------------------------------------------------ badge fx
//
// BitChord-PC's badge mount and label re-mount: a mark coming in rides the 0.3 s
// `enter` (opacity 0, scale 1.02), and the word melting into the next tier rides
// the 0.32 s `morph` (opacity 0, scale 0.74, its blur clearing) — both on the
// panel's ease-out. The confirmed word wears the phone's ShimmerText: 55% white,
// with a soft white band sweeping it once every 3 s.

/// What one badge site drew last frame, so it can tell a mount from a word change.
#[derive(Clone, Default)]
struct BadgeSeen {
    drawn: bool,
    word: Option<String>,
    enter_at: Option<f64>,
    morph_at: Option<f64>,
}

/// The enter and morph a badge site runs this frame — each the eased progress it
/// rides, 1 settled. `drawn`/`word` are what the badge shows this frame; nothing
/// drawn resets both.
fn badge_fx(ui: &Ui, site: &str, drawn: bool, word: Option<&str>, now: f64) -> (f32, f32) {
    let id = egui::Id::unique(("badge-fx", site));
    let mut s = ui.ctx().data(|d| d.get_temp::<BadgeSeen>(id)).unwrap_or_default();
    let out;
    if theme::speed() <= 0.0 {
        // Reduce motion lands the mark and its word at once.
        s.drawn = drawn;
        s.word = word.map(str::to_owned);
        s.enter_at = None;
        s.morph_at = None;
        out = (1.0, 1.0);
    } else {
        if drawn && !s.drawn {
            s.enter_at = Some(now);
        }
        if drawn && s.drawn && s.word.as_deref() != word {
            s.morph_at = Some(now);
        }
        s.drawn = drawn;
        s.word = if drawn { word.map(str::to_owned) } else { None };
        let step = |t: Option<f64>, dur: f32| -> f32 {
            let Some(t0) = t else { return 1.0 };
            let u = ((now - t0) / (dur * theme::speed()) as f64).clamp(0.0, 1.0) as f32;
            if u < 1.0 {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
            }
            // `ease-out-panel`
            cubic_bezier(0.215, 0.61, 0.355, 1.0, u)
        };
        out = (step(s.enter_at, 0.3), step(s.morph_at, 0.32));
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, s));
    out
}

/// BitChord-PC's `badge-shine` (the phone's ShimmerText): the confirmed word sits
/// at 55% white, and a soft white band — full white at its crest, ramping back over
/// 20% of the word either side — sweeps it once every 3 s. The word's strips carry
/// the band's ramp; outside it the word is the resting ink.
fn paint_shine_word(ui: &Ui, at: Pos2, g: &std::sync::Arc<egui::Galley>, now: f64) {
    // Reduce motion: the resting word alone — no band crossing it, no frames spent
    // sweeping one.
    if theme::speed() <= 0.0 {
        ui.painter().galley_with_override_text_color(at, g.clone(), Color32::from_white_alpha(140));
        return;
    }
    let w = g.size().x;
    let h = g.size().y;
    // `background-position` 150% → −50%: the crest crosses left to right each lap
    let u = (now / 3.0).rem_euclid(1.0) as f32;
    let peak = w * (2.0 * u - 0.5);
    let ramp = 0.2 * w;
    let crest = |x: f32| 0.55 + 0.45 * (1.0 - ((x - peak) / ramp).abs().min(1.0));
    // the resting word, then the band's strips over it
    ui.painter().galley_with_override_text_color(at, g.clone(), Color32::from_white_alpha(140));
    if peak + ramp <= 0.0 || peak - ramp >= w {
        // the band is out of the word: with the resting glyphs asking for no frames
        // of their own, the next frame it owes is its return, and this is what
        // brings it back on time
        let wait = (if peak + ramp <= 0.0 { 0.15 - u } else { 1.15 - u }) * 3.0;
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(f64::from(wait.max(0.0))));
        return;
    }
    const STRIPS: usize = 12;
    for i in 0..STRIPS {
        let (a, b) = ((peak - ramp) + 2.0 * ramp * i as f32 / STRIPS as f32, (peak - ramp) + 2.0 * ramp * (i + 1) as f32 / STRIPS as f32);
        let (a, b) = (a.max(0.0).min(w), b.max(0.0).min(w));
        if b <= a {
            continue;
        }
        let p = ui.painter().with_clip_rect(Rect::from_min_max(pos2(at.x + a, at.y), pos2(at.x + b, at.y + h)));
        p.galley_with_override_text_color(at, g.clone(), Color32::from_white_alpha((crest((a + b) / 2.0) * 255.0) as u8));
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

/// The badge's word — the confirmed word in its shine, and when the tier changed,
/// the word melting in (their `morph`): 0.74 with its blur clearing behind the
/// crisp letters, on the panel's ease-out. The unconfirmed word (a lossy stream's
/// name, the Shared fallback) takes the same mount in its own flat register —
/// `text-white/45`, no band crossing it.
fn badge_word(app: &mut App, ui: &mut Ui, at: Pos2, g: &std::sync::Arc<egui::Galley>, morph: f32, now: f64, confirmed: bool) {
    let morphing = morph < 0.9995 && theme::speed() > 0.0;
    let prev = ui.opacity();
    if morphing {
        ui.multiply_opacity(morph);
        // its blur clearing: the word's own glow, fading as the letters arrive
        if let Some((tex, glow_rect, uv)) = app.lyric_view.text_glow(ui.ctx(), g.clone(), at, 5.0) {
            ui.painter().image(tex, glow_rect, uv, theme::with_alpha(Color32::WHITE, (1.0 - morph) * 0.55));
        }
    }
    let layer = ui.layer_id();
    let start = ui.painter().add(egui::Shape::Noop);
    if confirmed {
        paint_shine_word(ui, at, g, now);
    } else {
        // the unconfirmed register: the phone's `text-white/45`, flat
        ui.painter().galley_with_override_text_color(at, g.clone(), Color32::from_white_alpha(115));
    }
    if morphing {
        let s = 0.74 + 0.26 * morph;
        let o = at + g.size() / 2.0;
        ui.ctx().graphics_mut(|gfx| {
            let list = gfx.entry(layer);
            let end = list.next_idx();
            let t = egui::emath::TSTransform::from_translation(o.to_vec2()) * egui::emath::TSTransform::from_scaling(s) * egui::emath::TSTransform::from_translation(-o.to_vec2());
            list.transform_range(start, end, t);
        });
        ui.set_opacity(prev);
    }
}

// ------------------------------------------------------------------ mixing badge
//
// BitChord-PC's Automix clock (mixSync.ts): the cover ramps as the blend runs,
// the quality mark staging out (over the first 0.42 of it) before the "Mixing"
// label ripples in (over 0.45..1) so the two never sit on top of each other; the
// letters ride a centre-outward water ripple, 1.5 s a lap with no beat grid.

const COVER_SEC: f32 = 0.7;
const PULSE_FADE_SEC: f32 = 0.9;
const PULSE_REST: f32 = 0.1;
const BREATH_SEC: f32 = 1.8;
const RIPPLE_SEC: f32 = 1.5;

fn mix_ease(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

/// A breath on each beat: a raised cosine squared, peaking on the beat.
fn beat_shape(phase: f32) -> f32 {
    let c = 0.5 + 0.5 * (std::f32::consts::TAU * phase).cos();
    c * c
}

#[derive(Clone, Copy)]
struct MixPulse {
    cover: f32,
    depth: f32,
    phase: f32,
    ripple: f32,
    last: Option<f64>,
}

#[derive(Clone, Copy)]
struct MixFrame {
    cover: f32,
    depth: f32,
    alpha: f32,
    ripple: f32,
    active: bool,
    quality_fade: f32,
    mix_fade: f32,
}

/// Advances the shared pulse one frame and hands back what to draw. Any badge
/// site may call it; the time-based step keeps repeated calls in one frame even.
fn mix_frame(ctx: &egui::Context, mixing: bool, now: f64) -> MixFrame {
    let id = egui::Id::unique("np-mix-pulse");
    let mut p = ctx.data(|d| d.get_temp::<MixPulse>(id)).unwrap_or(MixPulse { cover: 0.0, depth: 0.0, phase: 0.0, ripple: 0.0, last: None });
    // Reduce motion lands the blend at once: no cover ramp, no pulse, no ripple.
    if theme::speed() <= 0.0 {
        p.cover = if mixing { 1.0 } else { 0.0 };
        p.depth = 0.0;
        p.phase = 0.0;
        p.ripple = 0.0;
        p.last = Some(now);
        ctx.data_mut(|d| d.insert_temp(id, p));
        let active = mixing;
        return MixFrame {
            cover: p.cover,
            depth: 0.0,
            alpha: 1.0,
            ripple: 0.0,
            active,
            quality_fade: if active { 0.0 } else { 1.0 },
            mix_fade: if active { 1.0 } else { 0.0 },
        };
    }
    let dt = p.last.map_or(0.0, |l| ((now - l) as f32).clamp(0.0, 0.1));
    p.last = Some(now);
    p.cover = (p.cover + dt * if mixing { 1.0 / COVER_SEC } else { -1.0 / COVER_SEC }).clamp(0.0, 1.0);
    p.depth = (p.depth + dt * if mixing { 1.0 / PULSE_FADE_SEC } else { -1.0 / PULSE_FADE_SEC }).clamp(0.0, 1.0);
    p.phase = (p.phase + dt / BREATH_SEC).rem_euclid(1.0);
    p.ripple = (p.ripple + dt / RIPPLE_SEC).rem_euclid(1.0);
    ctx.data_mut(|d| d.insert_temp(id, p));
    let cover = mix_ease(p.cover);
    let depth = mix_ease(p.depth);
    let pulsed = PULSE_REST + (1.0 - PULSE_REST) * beat_shape(p.phase);
    let active = p.cover > 0.0 || p.depth > 0.0;
    let quality_fade = if active { mix_ease((1.0 - cover / 0.42).clamp(0.0, 1.0)) } else { 1.0 };
    let mix_fade = if active { mix_ease(((cover - 0.45) / 0.55).clamp(0.0, 1.0)) } else { 0.0 };
    if active {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    MixFrame { cover, depth, alpha: 1.0 + (pulsed - 1.0) * depth, ripple: p.ripple, active, quality_fade, mix_fade }
}

/// The ripple curve the letters ride (RIPPLE_STOPS), cosine-eased between stops.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Ripple {
    y: f32,
    opacity: f32,
    glow: f32,
}

fn sample_mix_ripple(t: f32) -> Ripple {
    /// (t, y, opacity, glow): the letter's lift in px, its dim, and its glow.
    const STOPS: [(f32, f32, f32, f32); 5] = [
        (0.0, 0.6, 0.56, 0.0),
        (0.25, -1.9, 1.0, 1.0),
        (0.55, 0.9, 0.72, 0.0),
        (0.8, -0.3, 0.62, 0.0),
        (1.0, 0.6, 0.56, 0.0),
    ];
    let phase = t.rem_euclid(1.0);
    let mut i = 0;
    while i < STOPS.len() - 2 && phase >= STOPS[i + 1].0 {
        i += 1;
    }
    let (a, b) = (STOPS[i], STOPS[i + 1]);
    let u = 0.5 - 0.5 * (std::f32::consts::PI * (phase - a.0) / (b.0 - a.0)).cos();
    Ripple { y: a.1 + (b.1 - a.1) * u, opacity: a.2 + (b.2 - a.2) * u, glow: a.3 + (b.3 - a.3) * u }
}

/// The rippling "Mixing" label: each letter rides the ripple a step out from the
/// centre, dimming and glowing with the accent as its crest passes. Returns the
/// width it took.
fn mixing_label(app: &mut App, ui: &mut Ui, at: Pos2, ink: Color32, frame: MixFrame, compact: bool) -> f32 {
    let label = tr!("player-quality-mixing");
    let font = badge_font(compact);
    let lift = if compact { 0.72 } else { 1.0 };
    let accent = app.accent_color();
    let chars: Vec<char> = label.chars().collect();
    let n = chars.len().max(1);
    let mut x = at.x;
    for (i, ch) in chars.iter().enumerate() {
        let text = ch.to_string();
        let g = widgets::galley(ui, &text, font.clone(), Color32::WHITE, 200.0);
        // the centre-outward lags: 110 ms a step away from the middle letter
        let steps = ((i as f32 - (n - 1) as f32 / 2.0).round() as i32).unsigned_abs();
        let lag = steps as f32 * 110.0 / 1500.0;
        let s = sample_mix_ripple(frame.ripple - lag);
        let y = s.y * lift * frame.depth;
        let alpha = (1.0 + (s.opacity - 1.0) * frame.depth) * frame.mix_fade;
        let at_char = pos2(x, at.y + y);
        let glow = s.glow * frame.depth;
        if glow > 0.02 {
            // `text-shadow: 0 0 8px` of the accent, as each crest passes
            if let Some((tex, glow_rect, uv)) = app.lyric_view.text_glow(ui.ctx(), g.clone(), at_char, 8.0) {
                ui.painter().image(tex, glow_rect, uv, theme::with_alpha(accent, 0.48 * glow * frame.mix_fade));
            }
        }
        ui.painter().galley_with_override_text_color(at_char, g.clone(), theme::with_alpha(ink, alpha));
        x += g.size().x;
    }
    x - at.x
}

/// Bit-Perfect — the output mode's own state, not a stream tier: the exclusive
/// output running, the way BitChord-PC's badge reads its `exclusiveState`. A remote
/// destination or a fallback shares the mix, not the bits, so it is not the
/// badge's to say.
fn bit_perfect(active: &crate::audio::ActiveOutput) -> bool {
    !active.remote && active.fallback_reason.is_none() && active.mode.is_exclusive()
}

/// What the quality area shows: a verified upgrade in progress wins over an
/// already-shown mark, lossy or not, because that mark is about to change; Bit-Perfect
/// over the measured tiers; and of those only Lossless, Hi-Res Lossless and Dolby
/// Atmos wear a glyph. A lossy stream keeps the fork's own word — the phone's
/// filter drops it, the fork keeps its name — and the Shared fallback its own,
/// when no quality word takes the line.
enum QualityBadge<'a> {
    None,
    Upgrading,
    BitPerfect,
    Info(&'a crate::hires::Info),
    /// A lossy stream's own word (its codec's name or its bitrate tier), drawn
    /// without a glyph: the fork's own info, kept in the badge's new language.
    Lossy(&'a crate::hires::Info),
    /// The output's standalone Shared fallback word, with no quality word taking
    /// the line.
    Output(&'static str),
}

fn quality_badge<'a>(audio_info: Option<&'a crate::hires::Info>, upgrading: bool, bit_perfect: bool, output: Option<&'static str>) -> QualityBadge<'a> {
    if upgrading {
        QualityBadge::Upgrading
    } else if bit_perfect {
        QualityBadge::BitPerfect
    } else if let Some(info) = audio_info {
        if has_quality_glyph(info) {
            QualityBadge::Info(info)
        } else {
            QualityBadge::Lossy(info)
        }
    } else {
        output.map_or(QualityBadge::None, QualityBadge::Output)
    }
}

/// The output's standalone word, the fork's own label: the exclusive ask fell back
/// to the shared mixer, and with no quality word taking the line the fallback is
/// worth its say. A plain Shared mix never asked for exclusivity, so it keeps its
/// silence — and the exclusive ask is Bit-Perfect's to answer, not a label's.
fn output_only_label(active: &crate::audio::ActiveOutput) -> Option<&'static str> {
    (!active.remote && active.fallback_reason.is_some()).then_some("Shared")
}

/// How wide the quality mark is, so a line can leave room for it.
pub(super) fn audio_badge_width(ui: &Ui, app: &App, small: bool) -> f32 {
    let now = ui.input(|i| i.time);
    let frame = mix_frame(ui.ctx(), app.mixing(), now);
    let word = |ui: &Ui, text: &str| widgets::galley(ui, text, badge_font(small), Color32::WHITE, 200.0).size().x;
    let bitperfect = bit_perfect(&app.audio.active_output());
    let output = output_only_label(&app.audio.active_output());
    match quality_badge(app.audio_info.as_ref().map(|(_, i)| i), app.upgrading_quality, bitperfect, output) {
        QualityBadge::Upgrading => {
            let drawn = true;
            let text = word(ui, tr!("player-quality-upgrading"));
            let _ = badge_fx(ui, "np", drawn, Some(tr!("player-quality-upgrading")), now);
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            text + WAVE_SIDE * WAVE_ASPECT + BADGE_GAP
        }
        QualityBadge::BitPerfect => {
            // A mix in progress wears its own name in place of the mark: while the
            // cover ramps, each keeps the share of the line it still fills.
            let glyph = (BITPERFECT_SIDE * BITPERFECT_ASPECT + BADGE_GAP) * frame.quality_fade;
            let text = word(ui, "Bit-Perfect") * frame.quality_fade;
            let mixing = word(ui, tr!("player-quality-mixing")) * frame.mix_fade;
            let track = app.current().map(|t| t.id.clone());
            let _ = bitperfect_anim(ui.ctx(), track.as_deref(), true, now);
            let _ = badge_fx(ui, "np", !frame.active, Some("Bit-Perfect"), now);
            glyph + text + mixing
        }
        QualityBadge::Info(info) => {
            // A mix in progress wears its own name in place of the mark: while the
            // cover ramps, each keeps the share of the line it still fills.
            let glyph_w = if info.atmos { DOLBY_SIDE * DOLBY_ASPECT } else { WAVE_SIDE * WAVE_ASPECT };
            let glyph = (glyph_w + BADGE_GAP) * frame.quality_fade;
            let text = word(ui, info.badge()) * frame.quality_fade;
            let mixing = word(ui, tr!("player-quality-mixing")) * frame.mix_fade;
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            let _ = badge_fx(ui, "np", !frame.active, Some(info.badge()), now);
            glyph + text + mixing
        }
        QualityBadge::Lossy(info) => {
            // The word's own width is all the room it asks: no glyph dresses a
            // lossy stream, and a blend still takes its share of the line.
            let text = word(ui, info.badge()) * frame.quality_fade;
            let mixing = word(ui, tr!("player-quality-mixing")) * frame.mix_fade;
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            let _ = badge_fx(ui, "np", !frame.active, Some(info.badge()), now);
            text + mixing
        }
        QualityBadge::Output(out) => {
            let text = word(ui, out) * frame.quality_fade;
            let mixing = word(ui, tr!("player-quality-mixing")) * frame.mix_fade;
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            let _ = badge_fx(ui, "np", !frame.active, Some(out), now);
            text + mixing
        }
        QualityBadge::None => {
            let mixing = word(ui, tr!("player-quality-mixing")) * frame.mix_fade;
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            let _ = badge_fx(ui, "np", false, None, now);
            mixing
        }
    }
}

/// The quality mark — BitChord-PC's QualityBadge, 1:1: the tier's own glyph at its
/// own size, the confirmed word in white wearing the phone's ShimmerText, a mount
/// riding the 0.3 s enter and a word change the 0.32 s morph — drawn at `at`; a
/// click opens its details. Returns how much room it took.
pub(super) fn audio_badge(app: &mut App, ui: &mut Ui, at: egui::Pos2, small: bool) -> f32 {
    let now = ui.input(|i| i.time);
    match quality_badge(app.audio_info.as_ref().map(|(_, i)| i), app.upgrading_quality, bit_perfect(&app.audio.active_output()), output_only_label(&app.audio.active_output())) {
        QualityBadge::Upgrading => {
            // A verified upgrade at work: the wave's arches march while the copy is
            // prepared, and the label breathes with them.
            let font = badge_font(small);
            let pulse = badge_pulse(now);
            let accent = app.accent_color();
            let ink = theme::with_alpha(theme::lerp_color(accent, Color32::WHITE, 0.20), pulse);
            let mark = theme::with_alpha(accent, pulse);
            let g = widgets::galley(ui, tr!("player-quality-upgrading"), font, ink, 200.0);
            let w = audio_badge_width(ui, app, small);
            let h = g.size().y.max(WAVE_SIDE);
            let rect = Rect::from_min_size(at, vec2(w, h));
            // The details stay reachable while the copy is prepared: the click keeps
            // its target on what plays now — the stream's, or the output's without a
            // badge — rather than dropping it for the ⋯ menu.
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge-upgrading"), Sense::click());
            let resp = named(resp, tr!("player-audio-quality")).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr!("player-quality-preparing"));
            let mut x = at.x;
            let anim = wave_anim(app, ui).unwrap_or(WaveAnim::Upgrading);
            draw_lossless_wave(ui, pos2(x + WAVE_SIDE * WAVE_ASPECT / 2.0, at.y + h / 2.0), WAVE_SIDE, anim, now, mark);
            x += WAVE_SIDE * WAVE_ASPECT + BADGE_GAP;
            ui.painter().galley(pos2(x, at.y + (h - g.size().y) / 2.0), g, ink);
            glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| playing_details_menu(ui, app));
            w
        }
        QualityBadge::BitPerfect => {
            let font = badge_font(small);
            let frame = mix_frame(ui.ctx(), app.mixing(), now);
            let g = widgets::galley(ui, "Bit-Perfect", font.clone(), Color32::WHITE, 200.0);
            let gm = widgets::galley(ui, tr!("player-quality-mixing"), font, Color32::WHITE, 200.0);
            let w = audio_badge_width(ui, app, small);
            let (enter, morph) = badge_fx(ui, "np", !frame.active, Some("Bit-Perfect"), now);
            let h = g.size().y.max(BITPERFECT_SIDE);
            let rect = Rect::from_min_size(at, vec2(w, h));
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge"), Sense::click());
            let resp = named(resp, tr!("player-audio-output")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            // `hover:opacity-80`: the mark dips, never tints
            let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
            let prev = ui.opacity();
            ui.multiply_opacity((1.0 - 0.2 * hover) * enter);
            let track = app.current().map(|t| t.id.clone());
            let anim = bitperfect_anim(ui.ctx(), track.as_deref(), true, now);
            let qf = frame.quality_fade;
            // the confirmed mark: white at 75%, the word at 55% with its passing shine
            let glyph_ink = theme::with_alpha(Color32::WHITE, 0.75 * qf);
            let bp_w = BITPERFECT_SIDE * BITPERFECT_ASPECT;
            draw_bitperfect(ui, pos2(at.x + bp_w / 2.0, at.y + h / 2.0), BITPERFECT_SIDE, anim, now, glyph_ink);
            let mut x = at.x + (bp_w + BADGE_GAP) * qf;
            // The word fades with the mark: full-width and opaque it would outstay
            // the width the line still reserves for it, mid-handoff.
            let word_opacity = ui.opacity();
            ui.multiply_opacity(qf);
            if qf > 0.005 {
                badge_word(app, ui, pos2(x, at.y + (h - g.size().y) / 2.0), &g, morph, now, true);
            }
            ui.set_opacity(word_opacity);
            // While the two songs blend, the name ripples centre-outward over the mark.
            if frame.mix_fade > 0.001 {
                let ink = theme::lerp_color(app.accent_color(), Color32::WHITE, 0.10);
                mixing_label(app, ui, pos2(x, at.y + (h - gm.size().y) / 2.0), ink, frame, small);
            }
            ui.set_opacity(prev);
            // Stats carry their song's generation: one skipped past must not show for the next.
            let stats = app.stream_stats.as_ref().filter(|(g, _)| *g == app.generation).map(|(_, s)| s);
            let app_ref: &App = &*app;
            super::glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| output_only_menu(ui, app_ref, stats));
            w
        }
        QualityBadge::Info(info) => {
            let info = info.clone();
            let font = badge_font(small);
            let frame = mix_frame(ui.ctx(), app.mixing(), now);
            let g = widgets::galley(ui, info.badge(), font.clone(), Color32::WHITE, 200.0);
            let gm = widgets::galley(ui, tr!("player-quality-mixing"), font, Color32::WHITE, 200.0);
            let w = audio_badge_width(ui, app, small);
            let (enter, morph) = badge_fx(ui, "np", !frame.active, Some(info.badge()), now);
            let atmos = info.atmos;
            let side = if atmos { DOLBY_SIDE } else { WAVE_SIDE };
            let glyph_w = if atmos { DOLBY_SIDE * DOLBY_ASPECT } else { WAVE_SIDE * WAVE_ASPECT };
            let h = g.size().y.max(side);
            let rect = Rect::from_min_size(at, vec2(w, h));
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge"), Sense::click());
            let resp = named(resp, tr!("player-audio-quality")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            // `hover:opacity-80`: the mark dips, never tints
            let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
            let prev = ui.opacity();
            ui.multiply_opacity((1.0 - 0.2 * hover) * enter);
            let qf = frame.quality_fade;
            // the confirmed mark: white at 75%, the word at 55% with its passing shine
            let glyph_ink = theme::with_alpha(Color32::WHITE, 0.75 * qf);
            let mut x = at.x;
            // An upgrade just landed for this song: the arches resolve and the wave
            // seals in before the mark is the ordinary one again.
            if atmos {
                draw_dolby(ui, pos2(x + glyph_w / 2.0, at.y + h / 2.0), side, glyph_ink);
            } else if let Some(anim) = wave_anim(app, ui) {
                draw_lossless_wave(ui, pos2(x + glyph_w / 2.0, at.y + h / 2.0), side, anim, now, glyph_ink);
            } else {
                draw_lossless_wave(ui, pos2(x + glyph_w / 2.0, at.y + h / 2.0), side, WaveAnim::Idle, now, glyph_ink);
            }
            x += (glyph_w + BADGE_GAP) * qf;
            // The word fades with the mark: full-width and opaque it would outstay
            // the width the line still reserves for it, mid-handoff.
            let word_opacity = ui.opacity();
            ui.multiply_opacity(qf);
            if qf > 0.005 {
                badge_word(app, ui, pos2(x, at.y + (h - g.size().y) / 2.0), &g, morph, now, true);
            }
            ui.set_opacity(word_opacity);
            // While the two songs blend, the name ripples centre-outward over the mark.
            if frame.mix_fade > 0.001 {
                let ink = theme::lerp_color(app.accent_color(), Color32::WHITE, 0.10);
                mixing_label(app, ui, pos2(x, at.y + (h - gm.size().y) / 2.0), ink, frame, small);
            }
            ui.set_opacity(prev);
            glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| audio_info_menu(ui, &info, app));
            w
        }
        QualityBadge::Lossy(info) => {
            // The fork keeps a lossy stream's name where the phone's filter drops
            // it: the word alone in the badge's unconfirmed register — no glyph to
            // dress a lossy stream in, no shine to confirm it — its stream's
            // details the same click away the measured tiers' are.
            let info = info.clone();
            let font = badge_font(small);
            let frame = mix_frame(ui.ctx(), app.mixing(), now);
            let g = widgets::galley(ui, info.badge(), font.clone(), Color32::WHITE, 200.0);
            let gm = widgets::galley(ui, tr!("player-quality-mixing"), font, Color32::WHITE, 200.0);
            let w = audio_badge_width(ui, app, small);
            let (enter, morph) = badge_fx(ui, "np", !frame.active, Some(info.badge()), now);
            let h = g.size().y;
            let rect = Rect::from_min_size(at, vec2(w, h));
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge"), Sense::click());
            let resp = named(resp, tr!("player-audio-quality")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            // `hover:opacity-80`: the mark dips, never tints
            let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
            let prev = ui.opacity();
            ui.multiply_opacity((1.0 - 0.2 * hover) * enter);
            let qf = frame.quality_fade;
            // The word fades with the mark: full-width and opaque it would outstay
            // the width the line still reserves for it, mid-handoff.
            let word_opacity = ui.opacity();
            ui.multiply_opacity(qf);
            if qf > 0.005 {
                badge_word(app, ui, at, &g, morph, now, false);
            }
            ui.set_opacity(word_opacity);
            // While the two songs blend, the name ripples centre-outward over the mark.
            if frame.mix_fade > 0.001 {
                let ink = theme::lerp_color(app.accent_color(), Color32::WHITE, 0.10);
                mixing_label(app, ui, pos2(at.x, at.y + (h - gm.size().y) / 2.0), ink, frame, small);
            }
            ui.set_opacity(prev);
            glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| audio_info_menu(ui, &info, app));
            w
        }
        QualityBadge::Output(out) => {
            // The Shared fallback's own word, the last word on the line when no
            // quality word takes it — the output's details a click away, the same
            // mount and register the stream's words ride.
            let font = badge_font(small);
            let frame = mix_frame(ui.ctx(), app.mixing(), now);
            let g = widgets::galley(ui, out, font.clone(), Color32::WHITE, 200.0);
            let gm = widgets::galley(ui, tr!("player-quality-mixing"), font, Color32::WHITE, 200.0);
            let w = audio_badge_width(ui, app, small);
            let (enter, morph) = badge_fx(ui, "np", !frame.active, Some(out), now);
            let h = g.size().y;
            let rect = Rect::from_min_size(at, vec2(w, h));
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge-output"), Sense::click());
            let resp = named(resp, tr!("player-audio-output")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            // `hover:opacity-80`: the mark dips, never tints
            let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
            let prev = ui.opacity();
            ui.multiply_opacity((1.0 - 0.2 * hover) * enter);
            let qf = frame.quality_fade;
            // The word fades with the mark: full-width and opaque it would outstay
            // the width the line still reserves for it, mid-handoff.
            let word_opacity = ui.opacity();
            ui.multiply_opacity(qf);
            if qf > 0.005 {
                badge_word(app, ui, at, &g, morph, now, false);
            }
            ui.set_opacity(word_opacity);
            // While the two songs blend, the name ripples centre-outward over the mark.
            if frame.mix_fade > 0.001 {
                let ink = theme::lerp_color(app.accent_color(), Color32::WHITE, 0.10);
                mixing_label(app, ui, pos2(at.x, at.y + (h - gm.size().y) / 2.0), ink, frame, small);
            }
            ui.set_opacity(prev);
            // Stats carry their song's generation: one skipped past must not show for the next.
            let stats = app.stream_stats.as_ref().filter(|(g, _)| *g == app.generation).map(|(_, s)| s);
            let app_ref: &App = &*app;
            super::glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| output_only_menu(ui, app_ref, stats));
            w
        }
        QualityBadge::None => {
            // No mark of its own: only a blend in progress wears the line, until it ends.
            let frame = mix_frame(ui.ctx(), app.mixing(), now);
            if frame.mix_fade <= 0.001 {
                return 0.0;
            }
            let w = audio_badge_width(ui, app, small);
            let gm = widgets::galley(ui, tr!("player-quality-mixing"), badge_font(small), Color32::WHITE, 200.0);
            let ink = theme::lerp_color(app.accent_color(), Color32::WHITE, 0.10);
            let at = pos2(at.x + (w - gm.size().x * frame.mix_fade) / 2.0, at.y);
            mixing_label(app, ui, at, ink, frame, small);
            w
        }
    }
}

/// Just the quality glyph, centred on `center`, for the mini player's artist line —
/// while a blend runs, the compact rippling name in its place.
pub(super) fn audio_badge_icon_width(ui: &Ui, app: &App, small: bool) -> f32 {
    let now = ui.input(|i| i.time);
    let frame = mix_frame(ui.ctx(), app.mixing(), now);
    let mixing = widgets::galley(ui, tr!("player-quality-mixing"), badge_font(small), Color32::WHITE, 200.0).size().x;
    let bitperfect = bit_perfect(&app.audio.active_output());
    let output = output_only_label(&app.audio.active_output());
    match quality_badge(app.audio_info.as_ref().map(|(_, i)| i), app.upgrading_quality, bitperfect, output) {
        QualityBadge::Upgrading => {
            let _ = badge_fx(ui, "mini", true, None, now);
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            WAVE_SIDE * WAVE_ASPECT
        }
        QualityBadge::BitPerfect => {
            let _ = badge_fx(ui, "mini", !frame.active, None, now);
            let track = app.current().map(|t| t.id.clone());
            let _ = bitperfect_anim(ui.ctx(), track.as_deref(), true, now);
            BITPERFECT_SIDE * BITPERFECT_ASPECT * frame.quality_fade + mixing * frame.mix_fade
        }
        QualityBadge::Info(info) => {
            let _ = badge_fx(ui, "mini", !frame.active, None, now);
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            let glyph = if info.atmos { DOLBY_SIDE * DOLBY_ASPECT } else { WAVE_SIDE * WAVE_ASPECT };
            glyph * frame.quality_fade + mixing * frame.mix_fade
        }
        // A word without a glyph has no compact mark: the mini player keeps its
        // plain line, a blend's rippling name its only extra.
        QualityBadge::Lossy(_) | QualityBadge::Output(_) => {
            let _ = badge_fx(ui, "mini", false, None, now);
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            mixing * frame.mix_fade
        }
        QualityBadge::None => {
            let _ = badge_fx(ui, "mini", false, None, now);
            let _ = bitperfect_anim(ui.ctx(), None, false, now);
            mixing * frame.mix_fade
        }
    }
}

pub(super) fn audio_badge_icon(app: &mut App, ui: &mut Ui, center: egui::Pos2, small: bool) {
    let now = ui.input(|i| i.time);
    let frame = mix_frame(ui.ctx(), app.mixing(), now);
    let bitperfect = bit_perfect(&app.audio.active_output());
    let what = quality_badge(app.audio_info.as_ref().map(|(_, i)| i), app.upgrading_quality, bitperfect, output_only_label(&app.audio.active_output()));
    let (enter, _) = match &what {
        QualityBadge::Upgrading => badge_fx(ui, "mini", true, None, now),
        QualityBadge::BitPerfect | QualityBadge::Info(_) => badge_fx(ui, "mini", !frame.active, None, now),
        QualityBadge::Lossy(_) | QualityBadge::Output(_) | QualityBadge::None => badge_fx(ui, "mini", false, None, now),
    };
    match what {
        QualityBadge::Upgrading => {
            let accent = app.accent_color();
            let mark = theme::with_alpha(accent, badge_pulse(now));
            let rect = Rect::from_center_size(center, vec2(WAVE_SIDE * WAVE_ASPECT, WAVE_SIDE));
            // The glyph keeps its details target while the copy is prepared, the
            // same one the full badge's carries.
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge-upgrading"), Sense::click());
            let resp = named(resp, tr!("player-audio-quality")).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tr!("player-quality-preparing"));
            let anim = wave_anim(app, ui).unwrap_or(WaveAnim::Upgrading);
            draw_lossless_wave(ui, center, WAVE_SIDE, anim, now, mark);
            glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| playing_details_menu(ui, app));
            return;
        }
        QualityBadge::BitPerfect => {
            // The compact mark: the primary colour at 75% (`text-primary/75`), its
            // entry resolve once per song.
            let rect = Rect::from_center_size(center, vec2(audio_badge_icon_width(ui, app, small), BITPERFECT_SIDE));
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge"), Sense::click());
            let resp = named(resp, tr!("player-audio-output")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
            let prev = ui.opacity();
            ui.multiply_opacity((1.0 - 0.2 * hover) * enter);
            let track = app.current().map(|t| t.id.clone());
            let anim = bitperfect_anim(ui.ctx(), track.as_deref(), true, now);
            let tint = theme::with_alpha(app.accent_color(), 0.75 * frame.quality_fade);
            draw_bitperfect(ui, center, BITPERFECT_SIDE, anim, now, tint);
            if frame.mix_fade > 0.001 {
                compact_mixing(app, ui, center, frame, small);
            }
            ui.set_opacity(prev);
            // Stats carry their song's generation: one skipped past must not show for the next.
            let stats = app.stream_stats.as_ref().filter(|(g, _)| *g == app.generation).map(|(_, s)| s);
            let app_ref: &App = &*app;
            glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| output_only_menu(ui, app_ref, stats));
            return;
        }
        QualityBadge::Info(info) => {
            let info = info.clone();
            let rect = Rect::from_center_size(center, vec2(audio_badge_icon_width(ui, app, small), WAVE_SIDE));
            let resp = ui.interact(rect, ui.scope_id().with("audio-badge"), Sense::click());
            let resp = named(resp, tr!("player-audio-quality")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            let hover = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
            let prev = ui.opacity();
            ui.multiply_opacity((1.0 - 0.2 * hover) * enter);
            // The compact mark: the primary colour at 75% (`text-primary/75`) — the
            // accent the fork's own marks always wore, the phone's own compact read
            let tint = theme::with_alpha(app.accent_color(), 0.75 * frame.quality_fade);
            // An upgrade just landed for this song: the arches resolve and the wave seals
            // in before the mark is the ordinary one again.
            if info.atmos {
                draw_dolby(ui, center, DOLBY_SIDE, tint);
            } else if let Some(anim) = wave_anim(app, ui) {
                draw_lossless_wave(ui, center, WAVE_SIDE, anim, now, tint);
            } else {
                draw_lossless_wave(ui, center, WAVE_SIDE, WaveAnim::Idle, now, tint);
            }
            if frame.mix_fade > 0.001 {
                // The mark fades out as the name ripples in, over the same place.
                compact_mixing(app, ui, center, frame, small);
            }
            ui.set_opacity(prev);
            glass::popup(egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| audio_info_menu(ui, &info, app));
        }
        // A word without a glyph has no compact mark either: a blend's rippling
        // name is the mini player's only word then.
        QualityBadge::Lossy(_) | QualityBadge::Output(_) | QualityBadge::None => {
            if frame.mix_fade > 0.001 {
                // No mark of its own while a blend runs: the compact name ripples in its place.
                compact_mixing(app, ui, center, frame, small);
            }
        }
    }
}

/// The compact rippling name over the mini player's mark, while a blend runs.
fn compact_mixing(app: &mut App, ui: &mut Ui, center: egui::Pos2, frame: MixFrame, small: bool) {
    let gm = widgets::galley(ui, tr!("player-quality-mixing"), badge_font(small), Color32::WHITE, 200.0);
    let accent = app.accent_color();
    let ink = theme::lerp_color(accent, Color32::WHITE, 0.10);
    let at = pos2(center.x - gm.size().x * frame.mix_fade / 2.0, center.y - gm.size().y / 2.0);
    mixing_label(app, ui, at, ink, frame, true);
}

/// The Bit-Perfect entry's shared state — the song whose mark already played its
/// resolve-and-bloom draw (their `animatedBitPerfectKey`), so the mini player's
/// and the full badge's stay steady across each other.
#[derive(Clone, Default)]
struct BpState {
    track: Option<String>,
    start: Option<f64>,
}

/// What the Bit-Perfect mark does this frame: the 1.7 s entry once per song, then
/// the solid stroke. A frame the badge isn't Bit-Perfect resets it, so the same
/// song's exclusive coming back replays the draw.
fn bitperfect_anim(ctx: &egui::Context, track: Option<&str>, active: bool, now: f64) -> BitPerfectAnim {
    let id = egui::Id::unique("bitperfect-entry");
    let mut s = ctx.data(|d| d.get_temp::<BpState>(id)).unwrap_or_default();
    if active {
        if s.track.as_deref() != track {
            s.track = track.map(str::to_owned);
            s.start = Some(now);
        }
    } else {
        s.track = None;
        s.start = None;
    }
    let anim = match (s.start, theme::speed() > 0.0) {
        (Some(t0), true) if now - t0 < 1.7 => BitPerfectAnim::Settle(t0),
        _ => BitPerfectAnim::Idle,
    };
    ctx.data_mut(|d| d.insert_temp(id, s));
    anim
}

fn stream_stats_rows(
    ui: &mut Ui,
    codec: &str,
    bitrate_kbps: Option<u32>,
    sample_rate: Option<u32>,
    bit_depth: Option<u32>,
    channels: Option<u16>,
) {
    if !codec.is_empty() {
        info_row(ui, "Codec", codec);
    }
    if let Some(kbps) = bitrate_kbps.filter(|&k| k > 0) {
        info_row(ui, "Bitrate", &format!("{} kbps", thousands(kbps)));
    }
    if let Some(hz) = sample_rate.filter(|&r| r > 0) {
        info_row(ui, "Sample rate", &rate_text(hz));
    }
    if let Some(bits) = bit_depth.filter(|&b| b > 0) {
        info_row(ui, "Bit depth", &format!("{bits}-bit"));
    }
    if let Some(n) = channels.filter(|&c| c > 0) {
        info_row(ui, "Channels", &channels_text(n));
    }
}

/// Output path details (plus decoded stream specs) when the current stream carries no hi-res track badge.
fn output_only_menu(ui: &mut Ui, app: &App, stats: Option<&crate::stream::Stats>) {
    let active = app.audio.active_output();
    let dsp_bypassed = app.audio.status.bit_perfect();
    #[cfg(windows)]
    let status = &app.audio.status;
    #[cfg(windows)]
    let receiver_enabled = {
        let endpoint = status.windows_endpoint();
        app.windows_receiver_enabled(&endpoint.id)
    };
    // Windows shows the endpoint rows below too, so it takes the same modestly wider card.
    #[cfg(windows)]
    ui.set_width((ui.ctx().content_rect().width() - 32.0).clamp(220.0, 348.0));
    #[cfg(not(windows))]
    ui.set_width(300.0);
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    // With every Windows endpoint row showing, the menu can outgrow the smallest
    // window it opens in; the rows below the cut stay reachable by scroll, the
    // way the quality menu's do.
    let height = (ui.ctx().content_rect().height() - 32.0).max(60.0);
    ui.set_max_height(height);
    egui::ScrollArea::vertical().max_height(height).show(ui, |ui| {
        ui.add_space(4.0);
        if let Some(s) = stats {
            menu_caption(ui, "AUDIO STREAM");
            let channels = Some(s.channels);
            #[cfg(windows)]
            let channels = s.encoded_channels.or(channels);
            stream_stats_rows(ui, &s.codec, s.bitrate_kbps, Some(s.sample_rate), s.bit_depth, channels);
            output_path_section(ui, &active, dsp_bypassed, true);
            #[cfg(windows)]
            {
                match windows_stats(status, app.generation, s) {
                    Some(NativeStats::Windows(route)) => windows_route_rows(ui, route),
                    None if s.native_id.is_some() && status.started(app.generation) => {
                        info_row(ui, tr!("player-output-route"), tr!("player-output-downmix"));
                        if let Some(reason) = windows_dolby_fallback(status) {
                            info_row(ui, tr!("player-output-dolby-fallback"), reason);
                        }
                    }
                    _ => {}
                }
                windows_endpoint_rows(ui, status, receiver_enabled);
            }
        } else {
            output_path_section(ui, &active, dsp_bypassed, false);
            #[cfg(windows)]
            windows_endpoint_rows(ui, status, receiver_enabled);
        }
        ui.add_space(6.0);
    });
}

fn output_path_section(ui: &mut Ui, active: &crate::audio::ActiveOutput, dsp_bypassed: bool, with_divider: bool) {
    if with_divider {
        menu_divider(ui);
    }
    menu_caption(ui, tr!("player-output-path"));
    // The full labels name Windows' ways in; this row is read next to the device
    // name, which already says whose hardware it is.
    info_row(ui, tr!("settings-mode"), if active.remote { "Network speaker" } else { active.mode.short_label() });
    if !active.device_name.is_empty() {
        info_row(ui, tr!("player-output-device"), &active.device_name);
    }
    if !active.remote && active.sample_rate > 0 {
        let mut fmt = rate_text(active.sample_rate);
        if !active.format_label.is_empty() {
            fmt.push_str(&format!(" · {}", active.format_label));
        }
        if active.channels > 0 {
            fmt.push_str(&format!(" · {}", output_channels_text(active)));
        }
        info_row(ui, "Hardware format", &fmt);
        if active.buffer_ms > 0 {
            info_row(ui, "Buffer", &format!("{} ms", active.buffer_ms));
        }
    }
    if !active.remote && active.mode.is_exclusive() {
        let signal = if active.bit_perfect {
            "Bit-perfect".to_owned()
        } else if dsp_bypassed {
            match &active.bit_perfect_block {
                Some(why) => format!("DSP bypassed ({why})"),
                None => "DSP bypassed".to_owned(),
            }
        } else {
            "DSP active".to_owned()
        };
        info_row(ui, "Signal path", &signal);
    }
    if !active.remote
        && let Some(reason) = &active.fallback_reason
    {
        info_row(ui, "Fallback", reason);
    }
}

/// Shared by the quality badge and the song's options menu.
fn song_format_rows(ui: &mut Ui, app: &App) {
    use crate::backend::SongChoice;
    let (Some(track), Some(listed)) = (app.playing_track(), app.current_id()) else { return };
    let current = app.backend.song_choice(app.generation, &track.id);
    for (choice, label) in [
        (SongChoice::Once, tr!("player-format-once")),
        (SongChoice::Always, tr!("player-format-always")),
        (SongChoice::Follow, tr!("player-format-default")),
    ] {
        if widgets::menu_choice(ui, label, current == choice) {
            app.backend.choose_song_quality(app.generation, track, listed, choice);
        }
    }
}

fn audio_info_menu(ui: &mut Ui, info: &crate::hires::Info, app: &App) {
    // Windows' common endpoint names need a few more points at 125% DPI; the clamp still
    // keeps it inside small windows.
    #[cfg(windows)]
    let max_width = 348.0;
    #[cfg(not(windows))]
    let max_width = 336.0;
    ui.set_width((ui.ctx().content_rect().width() - 32.0).clamp(220.0, max_width));
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let height = (ui.ctx().content_rect().height() - 32.0).max(60.0);
    ui.set_max_height(height);
    egui::ScrollArea::vertical().max_height(height).show(ui, |ui| {
        audio_info_contents(ui, info, app);
    });
}

/// The details of what plays now — the stream's when its information is in, the
/// output's otherwise — so the click target never falls away: the upgrading
/// badge's while the copy is prepared, the ⋯ menu's own row when no badge
/// carries one.
fn playing_details_menu(ui: &mut Ui, app: &App) {
    match app.audio_info.as_ref().map(|(_, i)| i) {
        Some(info) => audio_info_menu(ui, info, app),
        None => {
            let stats = app.stream_stats.as_ref().filter(|(g, _)| *g == app.generation).map(|(_, s)| s);
            output_only_menu(ui, app, stats)
        }
    }
}

/// The Windows output path and the format it accepted, as shown beside that path.
#[cfg(windows)]
fn windows_route_labels(route: crate::native_atmos::Route) -> (&'static str, String) {
    use crate::native_atmos::Route;
    let output = match route {
        Route::Objects => tr!("player-output-route-objects").to_owned(),
        Route::Surround51 => tr!("player-output-route-51").to_owned(),
        Route::Surround71 => tr!("player-output-route-71").to_owned(),
        Route::Channels(n) => tr!("player-output-route-channels", channels = n),
        Route::Passthrough => return (tr!("player-output-wasapi-exclusive"), tr!("player-output-route-passthrough").to_owned()),
    };
    (tr!("player-output-media-foundation"), output)
}

#[cfg(windows)]
fn windows_stats(status: &crate::audio::AudioStatus, generation: u64, stats: &crate::stream::Stats) -> Option<NativeStats> {
    stats.native_id?;
    // Pausing releases the renderer. Only the source layout still applies.
    if !status.started(generation) {
        return Some(NativeStats::Layout(stats.encoded_channels));
    }
    status.windows_route(generation, stats.native_id).map(NativeStats::Windows)
}

#[cfg(windows)]
fn windows_route_rows(ui: &mut Ui, route: crate::native_atmos::Route) {
    let (path, output) = windows_route_labels(route);
    info_row(ui, tr!("player-output-playback"), path);
    info_row(ui, tr!("player-output-route"), &output);
    if route == crate::native_atmos::Route::Passthrough {
        info_row(ui, tr!("ui-volume"), tr!("player-output-receiver-volume"));
    }
}

#[cfg(windows)]
fn windows_endpoint_rows(ui: &mut Ui, status: &crate::audio::AudioStatus, receiver_enabled: bool) {
    let endpoint = status.windows_endpoint();
    let immersive = status.windows_immersive();
    let effects_clear = status.windows_effects_clear();
    let spatial = endpoint.spatial.as_deref().map(str::trim).filter(|s| !s.is_empty());
    info_row(ui, tr!("player-output-spatial-format"), spatial.unwrap_or(tr!("player-output-not-set")));
    info_row(ui, tr!("player-output-immersive-route"), if immersive { tr!("player-output-available") } else { tr!("player-output-unavailable") });
    info_row(ui, tr!("player-output-effects"), if effects_clear { tr!("player-output-clear") } else { tr!("player-output-active") });
    if endpoint.display {
        info_row(ui, tr!("player-output-display-audio"), tr!("player-output-detected"));
        info_row(ui, tr!("player-output-ddplus-support"), if endpoint.ddplus { tr!("player-output-supported") } else { tr!("player-output-not-reported") });
        info_row(ui, tr!("player-output-receiver-passthrough"), if receiver_enabled { tr!("player-output-on") } else { tr!("player-output-off") });
    }
}

#[cfg(windows)]
fn windows_dolby_fallback(status: &crate::audio::AudioStatus) -> Option<&'static str> {
    if !status.windows_effects_clear() {
        Some(tr!("player-output-fallback-effects"))
    } else if !status.windows_immersive() {
        Some(tr!("player-output-fallback-spatial"))
    } else {
        None
    }
}

fn audio_info_contents(ui: &mut Ui, info: &crate::hires::Info, app: &App) {
    let audio = &app.audio;
    let dsp_bypassed = app.audio.status.bit_perfect();
    let active = &audio.active_output();
    #[cfg(not(windows))]
    let native = info.atmos && audio.status.native_dolby.load(std::sync::atomic::Ordering::Acquire);
    #[cfg(windows)]
    let source = app.stream_stats.as_ref().filter(|(g, s)| *g == app.generation && s.native_id.is_some() && info.dolby()).map(|(_, s)| s);
    #[cfg(windows)]
    let report = source.and_then(|s| windows_stats(&audio.status, app.generation, s));
    #[cfg(windows)]
    let native = matches!(report, Some(NativeStats::Windows(_)));
    #[cfg(windows)]
    let receiver_enabled = {
        let endpoint = audio.status.windows_endpoint();
        app.windows_receiver_enabled(&endpoint.id)
    };
    ui.add_space(4.0);
    menu_caption(ui, &tr!("player-audio-quality").to_uppercase());
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    let g = widgets::galley(ui, info.badge(), theme::semibold(17.0), theme::text(), 200.0);
    let now = ui.input(|i| i.time);
    let mut x = r.left() + 12.0;
    // The mark and the word, the badge's own pair, a step larger for this row.
    if info.atmos {
        let side = DOLBY_SIDE * 1.25;
        draw_dolby(ui, pos2(x + side * DOLBY_ASPECT / 2.0, r.center().y), side, theme::text());
        x += side * DOLBY_ASPECT + 8.0;
    } else if has_quality_glyph(info) {
        let side = WAVE_SIDE * 1.5;
        draw_lossless_wave(ui, pos2(x + side * WAVE_ASPECT / 2.0, r.center().y), side, WaveAnim::Idle, now, theme::text());
        x += side * WAVE_ASPECT + 8.0;
    }
    ui.painter().galley(pos2(x, r.center().y - g.size().y / 2.0), g.clone(), theme::text());
    menu_divider(ui);
    if let Some(id) = app.playing_id()
        && !crate::local::is_local(id)
        && (info.dolby() || app.backend.song_choice(app.generation, id) != crate::backend::SongChoice::Follow)
    {
        menu_caption(ui, tr!("player-format-song"));
        song_format_rows(ui, app);
        menu_divider(ui);
    }
    info_row(ui, "Source", if info.source.is_empty() { &info.host } else { &info.source });
    #[cfg(windows)]
    menu_caption(ui, tr!("player-output-recording"));
    // The fallback decoder downmixes to stereo even for a six-channel source.
    #[cfg(not(windows))]
    let channels = if info.atmos && !native {
        Some(2)
    } else {
        info.channels.map(u16::from)
    };
    #[cfg(windows)]
    let channels = source.and_then(|s| s.encoded_channels).or_else(|| info.channels.map(u16::from)).or_else(|| source.map(|s| s.channels));
    stream_stats_rows(
        ui,
        &info.codec.to_ascii_uppercase(),
        bitrate(info),
        info.sample_rate,
        info.bit_depth,
        channels,
    );
    if info.size > 0 {
        info_row(ui, "Size", &size_text(info.size));
    }
    if info.duration_ms > 0 {
        info_row(ui, "Duration", &super::fmt_time((info.duration_ms / 1000) as u32));
    }
    #[cfg(windows)]
    if matches!(report, Some(NativeStats::Layout(_))) {
        ui.add_space(6.0);
        return;
    }
    if native {
        menu_divider(ui);
        menu_caption(ui, tr!("player-output-path"));
        #[cfg(windows)]
        if let Some(NativeStats::Windows(route)) = report {
            windows_route_rows(ui, route);
            windows_endpoint_rows(ui, &audio.status, receiver_enabled);
        }
        #[cfg(not(windows))]
        {
            info_row(ui, tr!("player-output-playback"), tr!("player-output-native"));
            info_row(ui, tr!("player-output-spatial"), tr!("player-output-managed"));
        }
        info_row(ui, tr!("player-output-device"), &active.device_name);
    } else if active.remote || active.sample_rate > 0 || active.mode.is_exclusive() || active.fallback_reason.is_some() {
        output_path_section(ui, active, dsp_bypassed, true);
        #[cfg(windows)]
        {
            if info.dolby() {
                info_row(ui, tr!("player-output-route"), tr!("player-output-downmix"));
                if let Some(reason) = windows_dolby_fallback(&audio.status) {
                    info_row(ui, tr!("player-output-dolby-fallback"), reason);
                }
            }
            windows_endpoint_rows(ui, &audio.status, receiver_enabled);
        }
        #[cfg(not(windows))]
        if info.dolby() {
            info_row(ui, tr!("player-output-playback"), tr!("player-output-downmix"));
        }
    }
    ui.add_space(6.0);
}

fn info_row(ui: &mut Ui, label: &str, value: &str) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    let key = ui.painter().text(pos2(r.left() + 12.0, r.center().y), egui::Align2::LEFT_CENTER, label, theme::regular(13.0), theme::text_dim());
    // Windows' spatial format and device names need the row's full value width; the
    // other platforms keep the shorter cap. The 22 pt keeps the gap and right padding.
    #[cfg(windows)]
    let width = (r.right() - key.right() - 22.0).max(1.0);
    #[cfg(not(windows))]
    let width = (r.right() - key.right() - 22.0).clamp(1.0, 190.0);
    let g = widgets::galley(ui, value, theme::semibold(13.0), theme::text(), width);
    widgets::galley_tipped(ui, pos2(r.right() - 12.0 - g.size().x, r.center().y - g.size().y / 2.0), g, theme::text(), value);
}

/// The stated bitrate, or the one the file's size and length imply.
fn bitrate(info: &crate::hires::Info) -> Option<u32> {
    info.bitrate_kbps
        .or_else(|| (info.duration_ms > 0 && info.size > 0).then(|| (info.size * 8 / info.duration_ms) as u32))
        .filter(|k| *k > 0)
}

fn thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn rate_text(hz: u32) -> String {
    if hz % 1000 == 0 { format!("{} kHz", hz / 1000) } else { format!("{:.1} kHz", hz as f64 / 1000.0) }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 { format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)) } else { format!("{:.0} KB", bytes as f64 / 1024.0) }
}

pub(super) fn output_channels_text(active: &crate::audio::ActiveOutput) -> String {
    if active.program_channels.is_some() {
        tr!("player-output-carrier-channels", channels = active.channels)
    } else {
        channels_text(active.channels)
    }
}

fn channels_text(n: u16) -> String {
    match n {
        1 => "Mono".to_owned(),
        2 => "Stereo".to_owned(),
        _ => format!("{n} channels"),
    }
}

/// Stats for nerds, on the foot of the sleeve: what the decoder is being fed, from
/// whichever source. Nothing while the setting is off.
fn nerd_stats(app: &App, ui: &Ui, art: Rect, round: bool) {
    let Some((_, stats)) = app.stream_stats.as_ref().filter(|(g, _)| *g == app.generation).filter(|_| app.show_nerd_stats) else { return };
    // AVPlayer owns the encoded Atmos stream, not the stereo decoder the stats came from.
    #[cfg(not(windows))]
    let native = app.audio.status.native_dolby.load(std::sync::atomic::Ordering::Acquire).then(|| {
        app.audio_info
            .as_ref()
            .filter(|(g, _)| *g == app.generation)
            .and_then(|(_, info)| info.atmos.then_some(info.channels).flatten())
            .map(u16::from)
    }).map(NativeStats::Layout);
    #[cfg(windows)]
    let native = windows_stats(&app.audio.status, app.generation, stats);
    let ink = theme::with_alpha(Color32::WHITE, 0.65);
    let g = widgets::galley(ui, &stats_line(stats, &app.audio.active_output(), native), theme::semibold(11.0), ink, art.width() - 20.0);
    // A disc narrows toward its foot: the line rises until it fits across.
    let foot = if round {
        let r = art.width() / 2.0;
        let half = (g.size().x / 2.0 + 10.0).min(r);
        art.center().y + (r * r - half * half).sqrt() - 8.0
    } else {
        art.bottom() - 8.0
    };
    let at = pos2(art.center().x - g.size().x / 2.0, foot - g.size().y);
    // Plain white washes out over a pale cover; the shadow under it keeps it legible.
    ui.painter().galley_with_override_text_color(at + vec2(0.0, 1.0), g.clone(), Color32::from_black_alpha(140));
    ui.painter().galley(at, g, ink);
}

enum NativeStats {
    Layout(Option<u16>),
    #[cfg(windows)]
    Windows(crate::native_atmos::Route),
}

/// A native renderer overrides the stereo transport and any IEC carrier format.
fn stats_line(s: &crate::stream::Stats, active: &crate::audio::ActiveOutput, native: Option<NativeStats>) -> String {
    let mut parts = vec![s.codec.clone()];
    if let Some(bits) = s.bit_depth {
        parts.push(format!("{bits}-bit"));
    }
    parts.push(rate_text(s.sample_rate));
    if let Some(kbps) = s.bitrate_kbps {
        parts.push(format!("{} kbps", thousands(kbps)));
    }
    match native {
        Some(NativeStats::Layout(channels)) => {
            parts.extend(channels.map(channels_text));
            #[cfg(windows)]
            return parts.join(" · ");
        }
        #[cfg(windows)]
        Some(NativeStats::Windows(route)) => {
            if route == crate::native_atmos::Route::Passthrough {
                parts.extend(s.encoded_channels.map(channels_text));
            }
            return format!("{} → {}", parts.join(" · "), windows_route_labels(route).1);
        }
        None => parts.push(channels_text(s.channels)),
    }
    if !active.remote && (active.mode.is_exclusive() || active.fallback_reason.is_some()) {
        let mut out = if active.fallback_reason.is_some() {
            "Shared (fallback)".to_owned()
        } else {
            active.mode.short_label().to_owned()
        };
        if active.sample_rate > 0 {
            out.push_str(&format!(" {}", rate_text(active.sample_rate)));
        }
        if !active.format_label.is_empty() {
            out.push_str(&format!(" {}", active.format_label));
        }
        if active.channels > 0 {
            out.push_str(&format!(" {}", output_channels_text(active)));
        }
        if active.bit_perfect {
            out.push_str(" (Bit-perfect)");
        }
        format!("{} → {out}", parts.join(" · "))
    } else {
        parts.join(" · ")
    }
}

/// A lyrics source on one line: its sync type's dot, name and sync type, with a check
/// on the one shown.
fn source_row(ui: &mut Ui, name: &str, sync: SyncKind, current: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let resp = named(resp, &format!("Lyrics source {name}")).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 || current {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.05 * current as u8 as f32 + 0.08 * h));
    }
    ui.painter().circle_filled(pos2(rect.left() + 16.0, rect.center().y), 3.0, sync_color(sync));
    let kind = widgets::galley(ui, sync_label(sync), theme::regular(12.0), theme::text_faint(), 90.0);
    let kind_x = rect.right() - 34.0 - kind.size().x;
    ui.painter().galley(pos2(kind_x, rect.center().y - kind.size().y / 2.0), kind, theme::text_faint());
    let x = rect.left() + 30.0;
    text_at(ui, pos2(x, rect.center().y - 9.0), name, theme::regular(13.5), theme::text(), kind_x - x - 8.0);
    if current {
        widgets::icon_at(ui, pos2(rect.right() - 16.0, rect.center().y), icon::CHECK, 14.0, theme::text());
    }
    resp.clicked()
}

/// The height of the menu's lyrics rows.
const ROW: f32 = 32.0;

/// A label with an on/off switch; the whole row toggles.
fn switch_row(ui: &mut Ui, label: &str, on: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.08 * h));
    }
    ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), egui::Align2::LEFT_CENTER, label, theme::regular(14.0), theme::text());
    let t = theme::anim_bool(ui.ctx(), resp.id.with("t"), *on, 0.16);
    let track = Rect::from_center_size(pos2(rect.right() - 27.0, rect.center().y), vec2(32.0, 18.0));
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    ui.painter().rect_filled(track, 9.0, theme::lerp_color(theme::glass(0.16 + 0.06 * h), accent, t));
    let knob = pos2(egui::lerp(track.left() + 9.0..=track.right() - 9.0, t), track.center().y);
    ui.painter().circle_filled(knob, 7.0, Color32::WHITE);
}

/// A small icon button (24 × 24).
fn mini_icon(ui: &mut Ui, glyph: char, tip: &str, enabled: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 24.0), if enabled { Sense::click() } else { Sense::hover() });
    let resp = named(resp, tip).on_hover_text(tip);
    let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() && enabled, 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect, theme::corner(7.0), theme::glass(0.12 * h));
    }
    let a = if enabled { 0.6 + 0.35 * h } else { 0.25 };
    widgets::icon_at(ui, rect.center(), glyph, 14.0, theme::with_alpha(Color32::WHITE, a));
    resp
}

/// A small text toggle or label (24 px tall), highlighted when `on`.
fn mini_text(ui: &mut Ui, text: &str, on: bool, tip: &str) -> egui::Response {
    let font = theme::semibold(12.0);
    let g = ui.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font, Color32::WHITE));
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 24.0), Sense::click());
    let resp = named(resp, tip).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    let gold = Color32::from_rgb(255, 214, 120);
    let fill = if on { theme::with_alpha(Color32::from_rgb(255, 196, 64), 0.16 + 0.06 * h) } else { theme::glass(0.12 * h) };
    if fill.a() > 0 {
        ui.painter().rect_filled(rect, theme::corner(7.0), fill);
    }
    let color = if on { gold } else { theme::with_alpha(Color32::WHITE, 0.6 + 0.35 * h) };
    ui.painter().galley_with_override_text_color(rect.center() - g.size() / 2.0, g, color);
    resp
}

fn lang_name(code: &str) -> std::borrow::Cow<'_, str> {
    crate::i18n::lyrics_name(code)
}

#[cfg(test)]
mod tests {
    use super::{QualityBadge, bit_perfect, lyrics_panel_wanted, overwrite, quality_badge, stats_line};

    /// A verified upgrade wins over every mark, and Bit-Perfect over the tiers; of
    /// those only the lossless ones and Atmos wear a glyph — a lossy stream keeps the
    /// fork's own word without one, and the Shared fallback its own when no quality
    /// word takes the line.
    #[test]
    fn the_badge_filters_the_way_bit_chord_pc_does() {
        let info = |codec: &str, atmos: bool| crate::hires::Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps: None,
            sample_rate: None,
            bit_depth: None,
            channels: None,
            atmos,
            size: 1,
            duration_ms: 1,
        };
        let lossy = info("MP3", false);
        let dolby_bed = info("E-AC-3", false);
        let flac = info("FLAC", false);
        let atmos = info("E-AC-3", true);
        assert!(matches!(quality_badge(Some(&lossy), true, false, None), QualityBadge::Upgrading));
        assert!(matches!(quality_badge(None, true, false, None), QualityBadge::Upgrading));
        // lossy streams keep their word — the fork's own, no glyph for it — but a
        // quality word wins the line over the output's
        assert!(matches!(quality_badge(Some(&lossy), false, false, Some("Shared")), QualityBadge::Lossy(_)));
        assert!(matches!(quality_badge(Some(&dolby_bed), false, false, None), QualityBadge::Lossy(_)));
        assert!(matches!(quality_badge(None, false, false, Some("Shared")), QualityBadge::Output(_)));
        assert!(matches!(quality_badge(None, false, false, None), QualityBadge::None));
        // the measured tiers, and Bit-Perfect above them — and the fallback is not
        // the badge's to say while the bits are the output's own
        assert!(matches!(quality_badge(Some(&flac), false, false, Some("Shared")), QualityBadge::Info(_)));
        assert!(matches!(quality_badge(Some(&atmos), false, false, None), QualityBadge::Info(_)));
        assert!(matches!(quality_badge(Some(&flac), false, true, Some("Shared")), QualityBadge::BitPerfect));
        assert!(matches!(quality_badge(None, false, true, Some("Shared")), QualityBadge::BitPerfect));
    }

    /// Bit-Perfect is the exclusive output running — not a remote destination, not
    /// one that fell back to the shared mixer.
    #[test]
    fn bit_perfect_is_the_exclusive_output_running() {
        use crate::audio::OutputMode;
        let output = |mode: OutputMode, remote: bool, fallback: Option<&str>| crate::audio::ActiveOutput {
            mode,
            device_name: String::new(),
            sample_rate: 48_000,
            channels: 2,
            program_channels: None,
            format_label: String::new(),
            buffer_ms: 0,
            bit_perfect: false,
            bit_perfect_block: None,
            remote,
            fallback_reason: fallback.map(str::to_owned),
        };
        assert!(bit_perfect(&output(OutputMode::WasapiExclusive, false, None)));
        assert!(bit_perfect(&output(OutputMode::Asio, false, None)));
        assert!(!bit_perfect(&output(OutputMode::Shared, false, None)));
        assert!(!bit_perfect(&output(OutputMode::WasapiExclusive, true, None)));
        assert!(!bit_perfect(&output(OutputMode::WasapiExclusive, false, Some("device busy"))));
    }

    /// A frame the texture's size is written into it; another size makes it anew.
    #[test]
    fn a_same_size_frame_overwrites_its_texture() {
        let ctx = egui::Context::default();
        let img = |w, h| egui::ColorImage::filled([w, h], egui::Color32::RED);
        let mut tex = ctx.load_texture("t", img(4, 4), egui::TextureOptions::LINEAR);
        let id = tex.id();
        let pos = |ctx: &egui::Context| {
            let mut delta = ctx.tex_manager().write().take_delta();
            let pos = delta.set.get(&id).and_then(|d| d.last()).map(|d| d.pos);
            delta.clear();
            pos
        };
        pos(&ctx);
        overwrite(&mut tex, img(4, 4));
        assert_eq!(pos(&ctx), Some(Some([0, 0])));
        overwrite(&mut tex, img(8, 8));
        assert_eq!(pos(&ctx), Some(None));
    }

    #[test]
    fn lyrics_panel_holds_state_while_loading_and_tracks_lyrics_availability() {
        // Switching between two songs without lyrics stays centered while loading.
        assert!(!lyrics_panel_wanted(None, false));
        assert!(!lyrics_panel_wanted(Some(false), false));
        // Once lyrics arrive, the panel opens.
        assert!(lyrics_panel_wanted(Some(true), false));
        // Switching away from a song with lyrics keeps the panel open while loading, then closes.
        assert!(lyrics_panel_wanted(None, true));
        assert!(!lyrics_panel_wanted(Some(false), true));
    }

    #[test]
    fn native_atmos_stats_report_the_encoded_channels() {
        let stats = crate::stream::Stats {
            #[cfg(windows)]
            native_id: None,
            #[cfg(windows)]
            encoded_channels: None,
            codec: "E-AC-3".into(),
            bit_depth: None,
            sample_rate: 48_000,
            channels: 2,
            bitrate_kbps: Some(768),
        };
        let active = crate::audio::ActiveOutput::default();
        assert!(stats_line(&stats, &active, None).contains("Stereo"));
        let native = stats_line(&stats, &active, Some(super::NativeStats::Layout(Some(6))));
        assert!(native.contains("6 channels"), "{native}");
        assert!(!native.contains("Stereo"), "{native}");
        // Native playback with an unknown layout omits channels instead of claiming Stereo.
        assert!(!stats_line(&stats, &active, Some(super::NativeStats::Layout(None))).contains("Stereo"));
        #[cfg(windows)]
        {
            use crate::native_atmos::Route;
            let line = |route| stats_line(&stats, &active, Some(super::NativeStats::Windows(route)));
            assert!(line(Route::Surround51).ends_with(tr!("player-output-route-51")));
            assert!(!line(Route::Surround51).contains(tr!("player-output-route-objects")));
            assert!(!line(Route::Passthrough).contains(tr!("player-output-route-objects")));
            assert!(line(Route::Objects).ends_with(tr!("player-output-route-objects")));
            assert!(line(Route::Channels(6)).ends_with(&tr!("player-output-route-channels", channels = 6)));
            assert!(!line(Route::Channels(6)).contains("5.1"));
            let stats = crate::stream::Stats { encoded_channels: Some(6), ..stats };
            let pass = stats_line(&stats, &active, Some(super::NativeStats::Windows(Route::Passthrough)));
            assert!(pass.contains("6 channels") && !pass.contains("Stereo"), "{pass}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn paused_dolby_shows_the_source_without_an_output_route() {
        let status = crate::audio::AudioStatus::default();
        let mut stats = crate::stream::Stats {
            native_id: Some(42), encoded_channels: Some(6), codec: "E-AC-3".into(),
            bit_depth: None, sample_rate: 48_000, channels: 2, bitrate_kbps: Some(768),
        };
        let output = crate::audio::ActiveOutput {
            mode: crate::audio::OutputMode::WasapiExclusive, channels: 2, ..Default::default()
        };
        let line = |s: &crate::stream::Stats| stats_line(s, &output, super::windows_stats(&status, 7, s));
        assert_eq!(line(&stats), "E-AC-3 · 48 kHz · 768 kbps · 6 channels");
        stats.encoded_channels = None;
        assert_eq!(line(&stats), "E-AC-3 · 48 kHz · 768 kbps");
        stats.native_id = None;
        assert!(line(&stats).contains("Stereo"));
    }

    /// BitChord-PC's open spring: critically damped, so it never passes the value
    /// it settles on, and it rises smoothly toward it.
    #[test]
    fn the_open_spring_settles_without_overshoot() {
        assert_eq!(super::spring(0.0), 0.0);
        assert_eq!(super::spring(1.0), 1.0);
        let mut last = 0.0;
        for i in 0..=100 {
            let v = super::spring(i as f32 / 100.0);
            assert!(v >= last, "the spring rises monotonically");
            assert!(v <= 1.0, "critical damping never overshoots");
            last = v;
        }
    }

    /// The timing functions the quality wave runs under: in at 0, out at 1, and
    /// never outside on the way.
    #[test]
    fn css_bezier_easing_reaches_both_ends_and_stays_inside() {
        for &(x1, y1, x2, y2) in &[(0.4, 0.0, 0.25, 1.0), (0.22, 1.0, 0.36, 1.0), (0.42, 0.0, 0.58, 1.0), (0.0, 0.0, 0.58, 1.0)] {
            assert_eq!(super::cubic_bezier(x1, y1, x2, y2, 0.0), 0.0);
            assert_eq!(super::cubic_bezier(x1, y1, x2, y2, 1.0), 1.0);
            assert!((0.0..=1.0).contains(&super::cubic_bezier(x1, y1, x2, y2, 0.5)), "mid stays in range");
        }
    }

    /// The upgrading label's pulse: 0.9 s each way between its full ink and 0.35
    /// of it, over a 1.8 s lap.
    #[test]
    fn the_badge_pulse_alternates_over_1_8_s() {
        assert_eq!(super::badge_pulse(0.0), 1.0);
        assert!((super::badge_pulse(0.9) - 0.35).abs() < 1e-9);
        assert!((super::badge_pulse(1.8) - 1.0).abs() < 1e-9);
        assert!((super::badge_pulse(0.45) - 0.675).abs() < 0.02, "midway is midway");
    }

    /// The ripple the "Mixing" letters ride: it loops on itself, peaks at its
    /// quarter, and rests unlit.
    #[test]
    fn the_mix_ripple_loops_and_peaks_at_its_quarter() {
        assert_eq!(super::sample_mix_ripple(0.0), super::sample_mix_ripple(1.0));
        assert_eq!(super::sample_mix_ripple(0.0), super::Ripple { y: 0.6, opacity: 0.56, glow: 0.0 });
        assert_eq!(super::sample_mix_ripple(0.25), super::Ripple { y: -1.9, opacity: 1.0, glow: 1.0 });
    }

    /// The Automix staging: the quality mark is all the way out before the
    /// rippling name is in, so the two never sit on top of each other.
    #[test]
    fn the_quality_mark_stages_out_before_mixing_fades_in() {
        let ctx = egui::Context::default();
        for i in 0..=50 {
            let f = super::mix_frame(&ctx, true, i as f64 / 60.0);
            assert!(!(f.quality_fade > 0.0 && f.mix_fade > 0.0), "the staging windows never overlap");
        }
        let full = super::mix_frame(&ctx, true, 0.75);
        assert!((full.cover - 1.0).abs() < 1e-6);
        assert!(full.quality_fade < 1e-6);
        assert!(full.mix_fade > 0.999);
    }

    /// The marching dash: the lap begins with the dash before the path, sweeps it
    /// the whole way along, and ends past it — the resolve growing in from its start.
    #[test]
    fn the_dash_marches_in_from_the_start_and_exits_the_end() {
        let start = super::dash_windows(0.96, 0.96);
        assert_eq!(start[0], (0.0, 0.0));
        assert_eq!(start[1], (0.0, 0.0));
        assert_eq!(super::dash_windows(0.0, 0.96)[1], (0.0, 0.96));
        let end = super::dash_windows(-1.04, 0.96);
        assert_eq!(end[1], (1.0, 1.0));
        assert!((super::dash_windows(0.52, 1.0)[1].1 - 0.48).abs() < 1e-6, "the resolve draws in from the start");
    }

    /// The wave's silhouette flattens to its three bumps, with the arches inside
    /// its box.
    #[test]
    fn the_lossless_wave_flattens_with_its_arches_inside() {
        assert_eq!(super::WAVE_SHAPE.len(), 3, "the wave is three interlocked bumps");
        assert!(super::WAVE_SHAPE.iter().flatten().count() > 100);
        assert_eq!(super::ARCH_SHAPES.len(), 3);
        assert!(super::ARCH_SHAPES.iter().flatten().flatten().count() > 30);
        for p in super::ARCH_SHAPES.iter().flatten().flatten() {
            assert!((0.0..=100.0).contains(&p[0]), "arch x inside the wave's box");
            assert!((0.0..=53.36).contains(&p[1]), "arch y inside the wave's box");
        }
    }
}
