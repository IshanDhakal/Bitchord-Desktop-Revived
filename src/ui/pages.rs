//! Page bodies. Every page fades and slides in when navigated to.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use egui::{Align2, Color32, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};

use super::arrive;
use super::row_drag;
use super::widgets::{self, RowOpts, card, card_sized, chip, h_scroll, h_scroll_widths, named, paint_cover, pill, shelf_header, shelf_header_ext, track_row, video_card};
use super::{Action, App, Dialog, HomeRows, LibTab, Page, ProviderVerdicts, Selection, glass};
use crate::backend::{PlaylistSort, SearchSection};
use crate::model::{Card, Link, ShelfKind, Target, Track};
use crate::theme::{self, icon};
use crate::ytm::Spelling;

const CARD: f32 = 180.0;

/// The central panel's left inset (its frame, in `mod.rs`), which full-bleed art —
/// the artist's banner, home's hero — paints across to reach the sidebar's edge.
pub(crate) const PAGE_INSET: i8 = 28;

/// How many tiles Apple fits across a feed row at this content width. The site
/// measures from its own viewport, which includes the navigation column this page
/// already sits past.
fn feed_columns(width: f32, square: bool) -> usize {
    let viewport = width + 260.0;
    match square {
        true if viewport < 1260.0 => 4,
        true if viewport < 1580.0 => 5,
        true => 6,
        false if viewport < 1260.0 => 2,
        false if viewport < 1580.0 => 3,
        false => 4,
    }
}

/// One tile of an Apple feed row: a share of the content on wide windows (the
/// site's own breakpoints), and below them as many whole tiles as the width
/// holds. The site's fixed narrow tile left a stub of the next card hanging off
/// the edge, with room for a whole one beside it; tiling leaves neither.
fn feed_tile(ui: &Ui, square: bool) -> f32 {
    let width = ui.available_width();
    let min = if square { 144.0 } else { 240.0 };
    if width >= 1024.0 {
        let cols = feed_columns(width, square);
        return ((width - 20.0 * (cols - 1) as f32) / cols as f32).max(min);
    }
    let cols = (((width + 20.0) / (min + 20.0)).floor() as usize).max(1);
    (width - 20.0 * (cols - 1) as f32) / cols as f32
}

pub fn page(app: &mut App, ui: &mut Ui, now: f64) {
    arrive::page(ui.ctx(), app.page_changed);
    let t = theme::ease_out(((now - app.page_changed) / 0.32) as f32);
    if t < 1.0 {
        // The fade-in finishes even when nothing else is drawing frames.
        ui.ctx().request_repaint();
    }
    ui.set_opacity(0.15 + 0.85 * t);
    let page = app.page.clone();
    // Each page (each album, each search) has its own scroll area.
    // A search's Show all too, so closing it goes back to where the results were.
    let mut area = egui::ScrollArea::vertical().id_salt(("page", &page, app.search_all_shown())).auto_shrink(false);
    // At the window's right edge: clear of where it resizes the window.
    ui.spacing_mut().scroll.bar_outer_margin += super::titlebar::edge_inset();
    // And below the window buttons at the top right, which its strip would cross.
    let outer = ui.max_rect();
    let bar_top = super::titlebar::buttons_rect(ui.ctx()).map_or(0.0, |b| b.height());
    area = area.scroll_bar_rect(Rect::from_min_max(pos2(outer.left(), outer.top() + bar_top), outer.max));
    // A page come back to opens at its top: egui keeps a scroll area's offset by its
    // id for the whole session, so it would land where it was left. The reset rides
    // only the frame the page changes — set every frame, it would pin the scroll in
    // place — and the search's Show all keeps its back-position: it changes the id,
    // not the page.
    if app.page_at_top.as_ref() != Some(&page) {
        app.page_at_top = Some(page.clone());
        area = area.vertical_scroll_offset(0.0);
    }
    // Dev hook: YTM_SCROLL=<px> pins the page scroll, for screenshots of lower sections.
    if let Some(y) = super::dev_var("YTM_SCROLL").and_then(|v| v.parse::<f32>().ok()) {
        area = area.vertical_scroll_offset(y);
    }
    let out = area.show(ui, |ui| {
        ui.set_max_width((ui.available_width() - 20.0).max(0.0));
        ui.add_space(18.0 * (1.0 - t));
        // Choosing a match for a transferred song follows onto every page but the
        // transfer's own, so hunting the right version never looks like it lost the pick.
        if page != Page::Transfer {
            super::transfer::pick_banner(app, ui);
        }
        match &page {
            Page::Home => home(app, ui, now),
            Page::New => new(app, ui, now),
            Page::NewReleases => new_releases(app, ui, now),
            Page::Mood(p) => mood(app, ui, p, now),
            Page::Search(q) => search(app, ui, q, now),
            Page::Album(id) | Page::Playlist(id) => collection(app, ui, id, now),
            Page::Artist(id) => artist(app, ui, id, now),
            Page::ArtistShelf { artist, title } => artist_shelf(app, ui, artist, title, now),
            Page::Library(tab) => library(app, ui, *tab, now),
            Page::Downloads => downloads(app, ui, now),
            Page::Settings => {}
            Page::Transfer => super::transfer::page(app, ui, now),
            Page::Jam => super::jam::page(app, ui),
            Page::Connect => super::connect::page(app, ui),
            Page::PhoneConnect => super::connect::phone_page(app, ui),
        }
        // Room to scroll the last rows clear of the player's frosted strip.
        ui.add_space(96.0);
    });
    selection_bar(app, ui.ctx(), &page, out.inner_rect);
    // Infinite scroll on home: fetch the next shelves when nearing the bottom.
    if page == Page::Home {
        let remaining = out.content_size.y - (out.state.clamped_offset().y + out.inner_rect.height());
        if let Some(h) = &mut app.home {
            // A failed fetch reports nothing (it's a quiet request): allow a retry later.
            if h.loading_more.is_some_and(|t| now - t > 20.0) {
                h.loading_more = None;
            }
            if remaining < 700.0 && h.loading_more.is_none()
                && let Some(token) = h.continuation.clone()
            {
                h.loading_more = Some(now);
                app.backend.request(crate::backend::Req::HomeMore(token, app.home_videos, app.home_gen));
            }
        }
    }
}

/// What every song row needs from the app, gathered once per frame.
pub(super) struct Rows {
    current: widgets::PlayingSong,
    playing: bool,
    accent: Color32,
    now: f64,
    hide_explicit: bool,
    replays: bool,
    /// A match for a transferred song is being chosen: a song row picks its song.
    pub(super) transfer_pick: bool,
    /// Settings › Appearance › Artist column in song lists: on a wide list, the artists in a
    /// column of their own.
    pub(super) artist_column: bool,
}

impl Rows {
    pub(super) fn new(app: &App, now: f64) -> Self {
        Self {
            current: app.playing_song(),
            playing: app.audio.status.playing.load(Ordering::Relaxed),
            accent: app.accent_color(),
            now,
            hide_explicit: app.hide_explicit,
            replays: app.click_replays(),
            transfer_pick: app.xfer.picking.is_some(),
            artist_column: app.artist_column,
        }
    }

    /// What a song row's click does: plays, or picks its song while a transfer match is
    /// being chosen (that follows onto every page, its banner above).
    pub(super) fn play(&self, a: Action) -> Action {
        match super::actions::picked_track(&a) {
            Some(t) if self.transfer_pick => Action::TransferPick(t),
            _ => a,
        }
    }

    /// What a click on a song grid's row (Home, Explore) does: starts its radio,
    /// or picks its song while a transfer match is being chosen, as a list's row does.
    pub(super) fn open_song(&self, t: Track) -> Action {
        if self.transfer_pick { Action::TransferPick(t) } else { Action::Radio(t) }
    }

    /// Rows a click doesn't play from as a list (the queue's own): the song playing keeps its bars.
    pub(super) fn without_replay(mut self) -> Self {
        self.replays = false;
        self
    }

    /// `t` is listed: it isn't an explicit song while those are hidden.
    pub(super) fn shows(&self, t: &Track) -> bool {
        !(self.hide_explicit && t.explicit)
    }

    pub(super) fn opts(&self, liked: &HashSet<String>, t: &Track, number: Option<usize>, show_album: bool) -> RowOpts {
        RowOpts {
            number,
            rank: false,
            show_album,
            current: self.current.is(&t.id),
            playing: self.playing,
            accent: self.accent,
            time: self.now,
            liked: liked.contains(&t.id),
            added_by: None,
            pick: false,
            selected: None,
            remove: None,
            queue_remove: None,
            dur_w: widgets::list_dur_w([t]),
            hide_duration_hover: false,
            album_artists: false,
            hidden: false,
            replays: self.replays && self.current.is(&t.id),
            artist_col: false,
        }
    }
}

/// A page's data hasn't arrived: shimmering placeholders while it loads, a retry if the
/// request failed.
fn placeholder(app: &mut App, ui: &mut Ui, now: f64, rows: usize, card: f32) {
    if app.load_failed {
        ui.add_space(40.0);
        ui.label(RichText::new(tr!("nav-load-failed")).color(theme::text_dim()));
        ui.add_space(12.0);
        if pill(ui, tr!("ui-try-again"), None, false).clicked() {
            app.refresh();
        }
    } else {
        widgets::skeleton(ui, now, rows, card);
    }
}

/// What a collection header's round buttons draw: a font glyph, or the three dots.
enum CircleGlyph {
    Char(char),
    More,
}

/// A round glass action on a collection header (shuffle, search, more).
fn circle_action(ui: &mut Ui, glyph: CircleGlyph, name: &str, active: bool) -> egui::Response {
    // Same 38 px height as the Play pill beside it, so the row shares one centre line.
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::click());
    let resp = named(resp, name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.15);
    let press = if resp.is_pointer_button_down_on() { 18.3 } else { 19.0 };
    ui.painter().circle_filled(rect.center(), press, theme::glass(0.10 + 0.09 * h));
    let color = theme::lerp_color(theme::text_dim(), theme::text(), h.max(active as u8 as f32));
    match glyph {
        CircleGlyph::Char(g) => widgets::icon_at(ui, rect.center(), g, 16.0, color),
        CircleGlyph::More => {
            for i in -1..=1 {
                ui.painter().circle_filled(rect.center() + vec2(i as f32 * 5.2, 0.0), 1.8, color);
            }
        }
    }
    resp
}

/// A page's main Play button. Shows Pause while this page's album / playlist / artist
/// is playing, and toggles instead of restarting when it's already loaded.
fn play_pill(ui: &mut Ui, acts: &mut Vec<Action>, target: &Target, tracks: &[Track], order: Option<&[usize]>, rows: Option<(&str, &[Option<String>])>) {
    let active = widgets::active_state(ui, target);
    let (label, glyph) = if active == Some(true) { ("Pause", icon::PAUSE) } else { ("Play", icon::PLAY) };
    if pill(ui, label, Some(glyph), true).clicked() {
        if active.is_some() {
            acts.push(Action::TogglePlay);
        } else if !tracks.is_empty() {
            // All of it from the top, in the order it's sorted.
            match (order, rows) {
                (Some(o), Some((list, set_ids))) => {
                    let entries: Vec<super::queue::Entry> = o.iter().map(|&i| super::queue::Entry::listed(tracks[i].clone(), list, set_ids.get(i).cloned().flatten())).collect();
                    acts.push(Action::PlayRows(entries, 0, None));
                }
                (order, _) => {
                    let plays = match order {
                        Some(o) => o.iter().map(|&i| tracks[i].clone()).collect(),
                        None => tracks.to_vec(),
                    };
                    acts.push(Action::Play(plays, 0));
                }
            }
        }
    }
}

fn card_row(ui: &mut Ui, id: &str, title: &str, cards: &[Card], acts: &mut Vec<Action>) {
    if cards.is_empty() {
        return;
    }
    let g = arrive::group(ui, id);
    let (l, r) = arrive::item(ui, g, 0, 10.0, |ui| shelf_header(ui, title, None, None, Some(widgets::shelf_arrows(ui, id, false))));
    let nudge = r as i32 - l as i32;
    let tile = feed_tile(ui, true);
    h_scroll(ui, id, nudge, cards.len(), tile, 20.0, |ui| {
        ui.spacing_mut().item_spacing.x = 20.0;
        for (i, c) in cards.iter().enumerate() {
            arrive::item(ui, g, 1 + i, 16.0, |ui| card(ui, c, tile, false, None, acts));
        }
    });
}

/// A shelf of Mochy's concert cards: video frames a little wider than tall, the
/// title and who it's by over a scrim at the top. Empty shelves leave no gap.
fn video_row(ui: &mut Ui, id: &str, title: &str, cards: &[Card], acts: &mut Vec<Action>) {
    if cards.is_empty() {
        return;
    }
    let g = arrive::group(ui, id);
    let (l, r) = arrive::item(ui, g, 0, 10.0, |ui| shelf_header(ui, title, None, None, Some(widgets::shelf_arrows(ui, id, false))));
    let nudge = r as i32 - l as i32;
    // four across a wide window, the frames keeping the phone card's proportions;
    // on a narrower one, fewer and wider rather than a frame cut off at the edge
    let width = ui.available_width();
    let mut cols = 4.0;
    while cols > 1.0 && (width - 20.0 * (cols - 1.0)) / cols < 240.0 {
        cols -= 1.0;
    }
    let tile = ((width - 20.0 * (cols - 1.0)) / cols).min(330.0).min(width - 40.0);
    h_scroll(ui, id, nudge, cards.len(), tile, 20.0, |ui| {
        ui.spacing_mut().item_spacing.x = 20.0;
        for (i, c) in cards.iter().enumerate() {
            arrive::item(ui, g, 1 + i, 16.0, |ui| video_card(ui, c, tile, acts));
        }
    });
}

/// A card shelf with a Show all on its header (`all`: there is more where this came
/// from, and `open` asks for it). The arrows stay: the shelf still scrolls sideways.
fn card_row_all(ui: &mut Ui, id: &str, title: &str, cards: &[Card], all: bool, acts: &mut Vec<Action>, open: impl FnOnce() -> Action) {
    if cards.is_empty() {
        return;
    }
    let g = arrive::group(ui, id);
    let (l, r, show_all, _) = arrive::item(ui, g, 0, 10.0, |ui| widgets::shelf_header_ext(ui, title, None, None, Some(widgets::shelf_arrows(ui, id, false)), all, None, None));
    if show_all {
        acts.push(open());
    }
    let nudge = r as i32 - l as i32;
    let tile = feed_tile(ui, true);
    h_scroll(ui, id, nudge, cards.len(), tile, 20.0, |ui| {
        ui.spacing_mut().item_spacing.x = 20.0;
        for (i, c) in cards.iter().enumerate() {
            arrive::item(ui, g, 1 + i, 16.0, |ui| card(ui, c, tile, false, None, acts));
        }
    });
}

/// Songs laid out in columns of `rows`, scrolling sideways (Quick picks). Clicking a
/// song starts its radio. Returns whether the arrows reached the end, where there can be
/// `more` to bring in.
#[allow(clippy::too_many_arguments)]
fn song_grid(ui: &mut Ui, rows_ctx: &Rows, liked: &HashSet<String>, acts: &mut Vec<Action>, id: &str, title: &str, strap: Option<&str>, tracks: &[Track], rows: usize, play_all: bool, more: bool, hide: Option<&mut bool>) -> bool {
    let tracks: Vec<&Track> = tracks.iter().filter(|t| rows_ctx.shows(t)).collect();
    let dur_w = widgets::list_dur_w(tracks.iter().copied());
    let g = arrive::group(ui, id);
    let action = (play_all && !tracks.is_empty()).then_some(tr!("ui-play-all"));
    let (l, r, _, play) = arrive::item(ui, g, 0, 10.0, |ui| shelf_header_ext(ui, title, strap, None, Some(widgets::shelf_arrows(ui, id, more)), false, action, hide));
    if play {
        acts.push(Action::PlayAll(tracks.iter().copied().cloned().collect()));
    }
    let nudge = r as i32 - l as i32;
    let col_w = feed_tile(ui, false);
    let mut picked = None;
    let (_, reached_end) = h_scroll(ui, id, nudge, tracks.len().div_ceil(rows.max(1)), col_w, 20.0, |ui| {
        ui.spacing_mut().item_spacing.x = 20.0;
        for (c, col) in tracks.chunks(rows.max(1)).enumerate() {
            ui.allocate_ui(vec2(col_w, rows as f32 * 60.0), |ui| {
                ui.set_width(col_w);
                ui.vertical(|ui| {
                    for (i, t) in col.iter().enumerate() {
                        let o = RowOpts { dur_w, ..rows_ctx.opts(liked, t, None, false) };
                        let resp = arrive::item(ui, g, 1 + c + i, 10.0, |ui| track_row(ui, t, &o, acts));
                        if widgets::row_activated(ui, &resp, rows_ctx.transfer_pick) {
                            picked = Some(c * rows + i);
                        }
                    }
                });
            });
        }
    });
    if let Some(i) = picked {
        acts.push(rows_ctx.open_song(Track::clone(tracks[i])));
    }
    reached_end
}

/// Where a song list lives: the page its selection belongs to, and whether it's your own
/// playlist (so songs can be taken out of it).
struct ListCtx<'a> {
    sel: &'a mut Selection,
    page: &'a Page,
    own: bool,
    /// An album's own artists: rows by just them leave their artist line out.
    album_artists: &'a [Link],
}

/// A song is by the album's own artists (in any order), so its row needn't name them:
/// only features, compilations and the like show who's on each song. The same artist is
/// the same profile where both are linked, else the same name (in any case).
fn by_album_artists(song: &[Link], album: &[Link]) -> bool {
    let same = |a: &Link, b: &Link| match (&a.id, &b.id) {
        (Some(x), Some(y)) => x == y,
        _ => a.name.to_lowercase() == b.name.to_lowercase(),
    };
    !album.is_empty() && song.len() == album.len() && song.iter().all(|a| album.iter().any(|b| same(a, b)))
}

/// A row's artists: whether they're just the album's own (`album_artists`), and whether
/// they get a column of their own (`artist_col`). The column is for lists of many artists'
/// songs; an album's rows all keep them on the line under the title, features and
/// compilations too, the same on every row.
fn row_artists(song: &[Link], album: &[Link], column: bool) -> (bool, bool) {
    (by_album_artists(song, album), column && album.is_empty())
}

/// A long song list; only the rows on screen are built. Clicking one plays `tracks` from it,
/// or picks it while selecting: Ctrl-click picks one song, Shift-click a run of them.
#[allow(clippy::too_many_arguments)]
fn list(ui: &mut Ui, rows: &Rows, liked: &HashSet<String>, tracks: &[Track], order: Option<&[usize]>, show_album: bool, number: impl Fn(usize, &Track) -> Option<usize>, cx: ListCtx, drag: &mut Option<row_drag::RowDrag>, drag_list: egui::Id, acts: &mut Vec<Action>) {
    let ListCtx { sel, page, own, album_artists } = cx;
    let selecting = sel.on(page);
    let count = order.map_or(tracks.len(), |o| o.len());
    let dur_w = widgets::list_dur_w(tracks);
    let height = count as f32 * widgets::ROW_H + count.saturating_sub(1) as f32 * ui.spacing().item_spacing.y;
    let g = arrive::group_in(ui, ("list", page), height);
    widgets::visible_rows(ui, count, |ui, k| {
        let i = order.map_or(k, |o| o[k]);
        let t = &tracks[i];
        // Keyed on the song as well as the place: a song's open menu closes when the order
        // changes under it, instead of turning into another song's.
        ui.push_id(&t.id, |ui| {
            // Any song can be dragged onto a playlist in the sidebar.
            row_drag::grip(ui, drag, drag_list, i, t);
            let (album_artists, artist_col) = row_artists(&t.artists, album_artists, rows.artist_column);
            let o = RowOpts {
                dur_w,
                selected: selecting.then(|| sel.rows.contains(&i)),
                remove: own.then_some(widgets::PlaylistRemove::PageRow(i)),
                album_artists,
                artist_col,
                ..rows.opts(liked, t, number(i, t), show_album)
            };
            let resp = arrive::item(ui, g, k, 10.0, |ui| track_row(ui, t, &o, acts));
            // A run of picks is of the rows on show, in their order on screen.
            let click = widgets::row_click(ui, &resp, rows.transfer_pick, selecting, sel.active);
            if sel.click(page, i, order, click) {
                if let Some(o) = order {
                    // What's on show plays, in its order.
                    let plays: Vec<Track> = o.iter().map(|&r| tracks[r].clone()).collect();
                    acts.push(rows.play(Action::Play(plays, k)));
                } else {
                    acts.push(rows.play(Action::Play(tracks.to_vec(), i)));
                }
            }
        });
    });
    // These lists don't change order: a picked-up song is only carried out, onto a
    // playlist in the sidebar.
    row_drag::carry(ui, drag, drag_list);
}

/// A list page's "Select" button: turns select mode on and off.
fn select_pill(ui: &mut Ui, sel: &mut Selection, page: &Page) {
    let on = sel.on(page);
    if pill(ui, if on { tr!("ui-done") } else { tr!("ui-select") }, Some(icon::LIST_CHECKS), false).clicked() {
        if on { sel.clear() } else { sel.start(page) }
    }
}

/// A list's Sort button, with its orders in a menu. Away while the list is still coming in.
fn sort_pill(ui: &mut Ui, sorts: &mut super::sorts::ListSorts, page: &Page, held: bool) {
    if let Some(list) = super::sorts::list_id(page) {
        sort_pill_list(ui, sorts, page, &list, held);
    }
}

/// The same Sort button for a list that isn't the page's only one (the Uploads page's
/// local music): the page's orders, kept under the list's own id.
fn sort_pill_list(ui: &mut Ui, sorts: &mut super::sorts::ListSorts, page: &Page, list: &str, held: bool) {
    if held {
        return;
    }
    let options = super::sorts::options(page);
    let now = sorts.sort(list);
    let label = match options.iter().find(|(s, _)| *s == now && now != super::sorts::Sort::Default) {
        Some((_, name)) => format!("Sort: {name}"),
        None => tr!("ui-sort").to_owned(),
    };
    let resp = pill(ui, &label, None, false);
    glass::popup(egui::Popup::menu(&resp), |ui| {
        widgets::menu_body(ui, 190.0);
        ui.add_space(3.0);
        for (s, name) in options {
            if widgets::menu_choice(ui, name, s == now) {
                sorts.set_sort(list, s);
            }
        }
        ui.add_space(3.0);
    });
}

/// Your own playlist's Sort button: YouTube Music's orders, saved to the playlist as there,
/// which then loads again in the new order. Away while the list is still coming in.
fn saved_sort_pill(ui: &mut Ui, sorts: &mut super::sorts::ListSorts, id: &str, saved: &[PlaylistSort], busy: bool, sorting: bool, acts: &mut Vec<Action>) {
    // It comes in the order picked here: none of the app's own sorts on top.
    if sorts.sort(id) != super::sorts::Sort::Default {
        sorts.set_sort(id, super::sorts::Sort::Default);
    }
    // One sort at a time: what's ticked is stale until the playlist has loaded again.
    let label = match saved.iter().find(|s| s.on && !s.manual) {
        _ if sorting => tr!("ui-sorting").to_owned(),
        Some(s) => format!("Sort: {}", s.name),
        None => tr!("ui-sort").to_owned(),
    };
    let resp = ui.add_enabled_ui(!busy, |ui| pill(ui, &label, None, false)).inner;
    glass::popup(egui::Popup::menu(&resp), |ui| {
        widgets::menu_body(ui, 190.0);
        ui.add_space(3.0);
        for s in saved {
            if widgets::menu_choice(ui, &s.name, s.on) && !s.on {
                acts.push(Action::SortPlaylist(id.to_owned(), s.actions.clone()));
            }
        }
        ui.add_space(3.0);
    });
}

/// The songs a page lists, and whether they're your own playlist's.
fn selectable<'a>(app: &'a App, page: &Page) -> Option<(&'a [Track], bool)> {
    match page {
        Page::Album(id) | Page::Playlist(id) => {
            app.opened(id).map(|o| &o.c).map(|c| (c.tracks.as_slice(), app.logged_in && c.owned && !c.is_album))
        }
        Page::Library(LibTab::Songs) => app.opened(super::LIKED_MUSIC).map(|o| (o.c.tracks.as_slice(), false)),
        Page::Library(LibTab::Saved) => app.opened(super::LIBRARY_SONGS).map(|o| (o.c.tracks.as_slice(), false)),
        Page::Library(LibTab::History) => app.history.as_deref().map(|h| (h, false)),
        Page::Library(LibTab::Uploads) => app.uploads.as_deref().map(|u| (u, false)),
        _ => None,
    }
}

/// While selecting: a bar floating over the bottom of the page with what to do with the picks.
fn selection_bar(app: &mut App, ctx: &egui::Context, page: &Page, area: Rect) {
    // This bar sits in Foreground, above the settings sheet's Middle, so no layer of the
    // sheet covers it: while the sheet is up the bar steps aside instead, selection kept
    // for when the sheet is gone.
    if theme::anim_bool_linear(ctx, "settings-sheet", app.settings_open, 0.16) > 0.001 || !app.selection.on(page) {
        return;
    }
    let Some((tracks, own)) = selectable(app, page) else { return };
    let n = tracks.len();
    // In the order on screen.
    let order = super::sorts::list_id(page).and_then(|l| app.sorts.order(&l, tracks));
    let picked: Vec<Track> = match &order {
        Some(s) => s.iter().filter(|i| app.selection.rows.contains(i)).map(|&i| tracks[i].clone()).collect(),
        None => app.selection.rows.iter().filter_map(|&i| tracks.get(i).cloned()).collect(),
    };
    let all = !picked.is_empty() && picked.len() == n;
    let all_liked = !picked.is_empty() && picked.iter().all(|t| app.liked.contains(&t.id));
    // Labelled buttons when there's room, icons with tooltips when the window is narrow.
    let wide = area.width() > 820.0;
    let button = |ui: &mut Ui, label: &str, glyph: char, primary: bool| {
        if wide { pill(ui, label, Some(glyph), primary) } else { widgets::icon_button(ui, glyph, 18.0, label, false) }
    };
    let mut acts = Vec::new();
    let mut toggle_all = false;
    let mut done = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    egui::Area::new(egui::Id::unique("selection-bar"))
        .order(egui::Order::Foreground)
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(pos2(area.center().x, area.bottom() - 18.0))
        .show(ctx, |ui| {
            glass::framed(ui, egui::Margin { left: 20, right: 10, top: 8, bottom: 8 }, &glass::Material::card(glass::ambient(ctx)), |ui| {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let count = if picked.is_empty() { tr!("ui-select-songs").to_owned() } else { tr!("ui-selected-count", count = picked.len()) };
                        ui.label(RichText::new(count).font(theme::semibold(14.0)).color(theme::text()));
                        ui.add_space(10.0);
                        if !picked.is_empty() {
                            if button(ui, tr!("ui-add-playlist"), icon::LIST_PLUS, true).clicked() {
                                acts.push(Action::AddToPlaylist(picked.clone()));
                            }
                            if own && button(ui, tr!("ui-remove-playlist"), icon::LIST_MINUS, false).clicked() {
                                acts.push(Action::RemoveFromPlaylist(app.selection.rows.iter().copied().collect()));
                            }
                            if button(ui, if all_liked { tr!("ui-unlike") } else { tr!("ui-like") }, icon::HEART, false).clicked() {
                                acts.push(Action::LikeMany(picked.clone(), !all_liked));
                            }
                            if button(ui, tr!("ui-add-queue"), icon::LIST_MUSIC, false).clicked() {
                                acts.extend(picked.iter().cloned().map(Action::Enqueue));
                            }
                            // Local songs have nothing to download: their file is already here.
                            let downloadable: Vec<Track> = picked.iter().filter(|t| !crate::local::is_local(&t.id)).cloned().collect();
                            if !downloadable.is_empty() && !matches!(page, Page::Downloads) && button(ui, tr!("settings-download"), icon::DOWNLOAD, false).clicked() {
                                acts.push(Action::DownloadMany(None, String::new(), Some(downloadable)));
                            }
                        }
                        toggle_all = button(ui, if all { tr!("ui-select-none") } else { tr!("ui-select-all") }, icon::LIST_CHECKS, false).clicked();
                        done |= widgets::icon_button(ui, icon::X, 18.0, tr!("ui-done-selecting"), false).clicked();
                    });
                });
        });
    if toggle_all {
        let page = page.clone();
        app.selection.start(&page);
        if !all {
            app.selection.rows = (0..n).collect();
        }
    }
    if done || !acts.is_empty() {
        app.selection.clear();
    }
    app.actions.extend(acts);
}

// ------------------------------------------------------------------ home

fn home(app: &mut App, ui: &mut Ui, now: f64) {
    // No title of its own: the hero opens the page, the way Mochy's phone and TV
    // homes both do — the stage is the greeting.
    // A refresh keeps showing the current feed; the skeleton is only for an empty one.
    if app.home.as_ref().is_none_or(|h| app.home_loading && h.shelves.is_empty()) {
        placeholder(app, ui, now, 3, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    // The hero that opens the page: what's playing, a roll, discoveries, playlists.
    super::hero::draw(app, ui, now);
    // The local rows and the recommendation rows, grown from what you play here,
    // dealt one against the other the way Mochy's home deals its categories between
    // its own rows — two of its own first, the releases after the first round of
    // recommendation rows.
    let reco: Vec<crate::recommend::Row> = app.reco.rows.clone();
    let new_from = app.reco.new_from.clone();
    if app.home.as_ref().is_none_or(|h| h.shelves.is_empty()) && reco.is_empty() && new_from.is_empty() && app.home_rows.is_empty() {
        ui.add_space(40.0);
        ui.label(RichText::new(tr!("nav-empty")).color(theme::text_dim()));
    }
    // Which local row is next: recently played and most played open the page, keep
    // listening and the forgotten favourites follow against the recommendation rows.
    let mut local = 0usize;
    for (i, r) in reco.iter().enumerate() {
        while local < if i == 0 { 2 } else { 1 } {
            local = draw_local_row(&app.home_rows, local, ui, &rows, &app.liked, &mut app.actions);
        }
        if i == 3 && !new_from.is_empty() {
            card_row(ui, "reco-new", "New from your artists", &new_from, &mut app.actions);
        }
        let id = format!("reco-{i}-{}", r.title);
        reco_grid(ui, &rows, &app.liked, &mut app.actions, &id, r);
    }
    while local < 4 {
        local = draw_local_row(&app.home_rows, local, ui, &rows, &app.liked, &mut app.actions);
    }
    if reco.len() < 3 && !new_from.is_empty() {
        card_row(ui, "reco-new", "New from your artists", &new_from, &mut app.actions);
    }
    // From the community — playlists off the artists you play that aren't YouTube's
    // own — and the live shows and music videos of theirs, as Mochy's concert cards:
    // wide frames with the words laid over the top
    video_row(ui, "local-community", "From the community", &app.community, &mut app.actions);
    video_row(ui, "local-live", "Live shows", &app.live_shows, &mut app.actions);
    video_row(ui, "local-videos", "Music videos for you", &app.videos_for_you, &mut app.actions);
    let Some(h) = &app.home else { return };
    // The video cards' 16:9 shape follows the Home video settings, both the speed
    // dial's and the ordinary shelves' rows reading it below.
    let widescreen = app.home_videos && app.home_video_widescreen;
    let mut more_picks = None;
    let mut hide_title = None;
    for (i, s) in h.shelves.iter().enumerate() {
        // "All time hits" after the first feed shelf, the way Mochy slots the charts in
        if i == 1 {
            card_row(ui, "local-hits", "All time hits", &app.all_time_hits, &mut app.actions);
        }
        if app.hidden_home.contains(&s.title) {
            continue;
        }
        let mut hide = false;
        let id = format!("home-{i}-{}", s.title);
        match &s.kind {
            ShelfKind::Cards(cards) => {
                let cards: Vec<&Card> = cards.iter().filter(|c| !matches!(&c.target, Target::Song(t) if !rows.shows(t))).collect();
                if cards.is_empty() {
                    continue;
                }
                // Told by its link to Listen again, not its translated title (#815).
                let (strap, thumb) = if s.speed_dial { (None, None) } else { (s.strapline.as_deref(), s.strap_thumb.as_deref()) };
                let g = arrive::group(ui, &id);
                if s.speed_dial {
                    // The speed dial: the same cards in two rows, so a page shows twice
                    // as many, paging whole columns so both rows fill together. Its History
                    // opens Library › History; its ⋮ hides the section like any other shelf.
                    // On a page too wide for two rows to reach its edge the cards go in one
                    // row instead.
                    let (l, r, _, history) = arrive::item(ui, g, 0, 10.0, |ui| shelf_header_ext(ui, &s.title, strap, thumb, Some(widgets::shelf_arrows(ui, &id, false)), false, Some(tr!("nav-history")), Some(&mut hide)));
                    if history {
                        app.actions.push(Action::Go(Page::Library(LibTab::History)));
                    }
                    let nudge = r as i32 - l as i32;
                    let tile = feed_tile(ui, true);
                    if speed_dial_wide(&cards, widescreen, tile) {
                        // Widescreen video cards mixed with square ones: both rows share
                        // one scroll, and every page stop is a whole column.
                        let acts = &mut app.actions;
                        let liked = &app.liked;
                        let columns = speed_dial_columns(&cards, widescreen, tile);
                        let widths: Vec<f32> = columns.iter().map(|(w, _)| *w).collect();
                        if speed_dial_two_rows(&widths, ui.available_width(), tile, 20.0) {
                            h_scroll_widths(ui, &id, nudge, &widths, 20.0, |ui| {
                                ui.spacing_mut().item_spacing.x = 20.0;
                                for (w, stack) in &columns {
                                    ui.vertical(|ui| {
                                        ui.set_width(*w);
                                        ui.spacing_mut().item_spacing.y = 20.0;
                                        for &i in stack {
                                            let c = cards[i];
                                            let is_liked = matches!(&c.target, Target::Song(t) if liked.contains(&t.id));
                                            arrive::item(ui, g, 1 + i, 16.0, |ui| card_sized(ui, c, vec2(*w, tile), *w > tile, is_liked, None, acts));
                                        }
                                    });
                                }
                            });
                        } else {
                            // A page too wide for two rows to reach its edge: one row.
                            let single: Vec<(usize, &Card, f32)> = cards.iter().enumerate().map(|(i, &c)| (i, c, card_width(c, widescreen, tile))).collect();
                            let widths: Vec<f32> = single.iter().map(|(_, _, w)| *w).collect();
                            h_scroll_widths(ui, &id, nudge, &widths, 20.0, |ui| draw_card_row(ui, liked, acts, g, &single, tile));
                        }
                    } else {
                        let rows = speed_dial_rows(cards.len(), widgets::shelf_visible(ui.available_width(), tile, 20.0));
                        let acts = &mut app.actions;
                        let liked = &app.liked;
                        h_scroll(ui, &id, nudge, cards.len().div_ceil(rows), tile, 20.0, |ui| {
                            ui.spacing_mut().item_spacing.x = 20.0;
                            for (col, stack) in cards.chunks(rows).enumerate() {
                                ui.vertical(|ui| {
                                    ui.set_width(tile);
                                    ui.spacing_mut().item_spacing.y = 20.0;
                                    for (row, c) in stack.iter().enumerate() {
                                        let is_liked = matches!(&c.target, Target::Song(t) if liked.contains(&t.id));
                                        arrive::item(ui, g, 1 + col * rows + row, 16.0, |ui| card(ui, c, tile, is_liked, None, acts));
                                    }
                                });
                            }
                        });
                    }
                } else {
                    let (l, r, _, _) = arrive::item(ui, g, 0, 10.0, |ui| shelf_header_ext(ui, &s.title, strap, thumb, Some(widgets::shelf_arrows(ui, &id, false)), false, None, Some(&mut hide)));
                    let nudge = r as i32 - l as i32;
                    let tile = feed_tile(ui, true);
                    let acts = &mut app.actions;
                    let liked = &app.liked;
                    // A video card goes 16:9 widescreen among the square ones: the shelf
                    // pages whole cards of mixed widths instead of equal tiles.
                    let row: Vec<(usize, &Card, f32)> = cards.iter().enumerate().map(|(i, &c)| (i, c, card_width(c, widescreen, tile))).collect();
                    let widths: Vec<f32> = row.iter().map(|(_, _, w)| *w).collect();
                    h_scroll_widths(ui, &id, nudge, &widths, 20.0, |ui| draw_card_row(ui, liked, acts, g, &row, tile));
                }
            }
            ShelfKind::Songs { tracks, rows: n, episodes } => {
                let more = s.title == "Quick picks" && !h.picks_loading && !h.picks_expanded;
                if song_grid(ui, &rows, &app.liked, &mut app.actions, &id, &s.title, s.strapline.as_deref(), tracks, *n, !*episodes, more, Some(&mut hide)) && more {
                    more_picks = tracks.last().map(|t| t.id.clone());
                }
            }
        }
        if hide {
            hide_title = Some(s.title.clone());
        }
    }
    if let Some(t) = hide_title {
        app.hidden_home.push(t);
    }
    let loading_more = h.loading_more.is_some();
    if let Some(seed) = more_picks
        && let Some(h) = &mut app.home
    {
        h.picks_loading = true;
        app.backend.request(crate::backend::Req::MoreQuickPicks(seed));
    }
    if loading_more {
        widgets::skeleton(ui, now, 1, CARD);
    }
}

/// The speed dial's rows: two, its columns of two cards (the last alone when the cards are
/// odd) paged whole, while those columns reach the page's edge. Where `visible` columns
/// would leave it short, one row, which does reach it or shows every card.
fn speed_dial_rows(cards: usize, visible: usize) -> usize {
    if cards.div_ceil(2) >= visible { 2 } else { 1 }
}

/// Card width for a shelf entry: 16:9 widescreen (`tile` wide and tall) for videos when
/// enabled, otherwise the square `tile`.
fn card_width(c: &Card, widescreen: bool, tile: f32) -> f32 {
    if widescreen && matches!(&c.target, Target::Song(t) if t.has_video()) { tile * 16.0 / 9.0 } else { tile }
}

/// The cards of one row of a shelf, at their own widths (`tile` tall each).
fn draw_card_row(ui: &mut Ui, liked: &HashSet<String>, acts: &mut Vec<Action>, g: Option<f64>, row: &[(usize, &Card, f32)], tile: f32) {
    ui.spacing_mut().item_spacing.x = 20.0;
    for &(i, c, w) in row {
        let is_liked = matches!(&c.target, Target::Song(t) if liked.contains(&t.id));
        arrive::item(ui, g, 1 + i, 16.0, |ui| card_sized(ui, c, vec2(w, tile), w > tile, is_liked, None, acts));
    }
}

/// Whether the speed dial needs the widescreen layout: only with widescreen cards on and
/// a video among its cards. Otherwise it keeps its square columns.
fn speed_dial_wide(cards: &[&Card], widescreen: bool, tile: f32) -> bool {
    cards.iter().any(|c| card_width(c, widescreen, tile) > tile)
}

/// The widescreen speed dial's columns, as `(width, card indices)`: two videos stacked in
/// a wide column, two square cards in a square one, each column where its first card
/// falls. A card left without a partner of its shape goes in a column of its own at the
/// end, so no column mid-shelf has an empty half.
fn speed_dial_columns(cards: &[&Card], widescreen: bool, tile: f32) -> Vec<(f32, Vec<usize>)> {
    let mut columns: Vec<(f32, Vec<usize>)> = Vec::new();
    // The column waiting for a second card, square and wide.
    let mut open: [Option<usize>; 2] = [None, None];
    for (i, c) in cards.iter().enumerate() {
        let w = card_width(c, widescreen, tile);
        let kind = usize::from(w > tile);
        match open[kind].take() {
            Some(col) => columns[col].1.push(i),
            None => {
                open[kind] = Some(columns.len());
                columns.push((w, vec![i]));
            }
        }
    }
    let (pairs, lone): (Vec<_>, Vec<_>) = columns.into_iter().partition(|(_, stack)| stack.len() == 2);
    pairs.into_iter().chain(lone).collect()
}

/// Whether the widescreen speed dial's columns (`widths`) reach the page's edge (`full`
/// wide); on a wide page where two rows would end short, one row goes instead.
fn speed_dial_two_rows(widths: &[f32], full: f32, tile: f32, gap: f32) -> bool {
    let visible = widgets::shelf_visible(full, tile, gap);
    let edge = visible as f32 * (tile + gap) - gap;
    let row = if widths.is_empty() { 0.0 } else { widths.iter().sum::<f32>() + gap * (widths.len() - 1) as f32 };
    row + 1e-3 >= edge
}

/// One of Home's local rows (the listening-history half): `which` — recently
/// played (0), most played (1), keep listening (2), the forgotten favourites (3).
/// Empty rows leave no gap: the count moves on either way. Returns the next row.
fn draw_local_row(hr: &HomeRows, which: usize, ui: &mut Ui, rows_ctx: &Rows, liked: &HashSet<String>, acts: &mut Vec<Action>) -> usize {
    match which {
        0 => card_row(ui, "local-recent", tr!("ui-recently-played"), &hr.recently_played, acts),
        1 => {
            if !hr.most_played.is_empty() {
                ranked_grid(ui, rows_ctx, liked, acts, "local-most", "Most played", &hr.most_played);
            }
        }
        2 => card_row(ui, "local-keep", "Keep listening", &hr.keep, acts),
        _ => {
            if !hr.forgotten.is_empty() {
                song_grid(ui, rows_ctx, liked, acts, "local-forgotten", "Don't forget these songs", None, &hr.forgotten, 3, false, false, None);
            }
        }
    }
    which + 1
}

/// "Most played", each song with its rank in front of it — Mochy's HomeTrackGrid.
fn ranked_grid(ui: &mut Ui, rows_ctx: &Rows, liked: &HashSet<String>, acts: &mut Vec<Action>, id: &str, title: &str, tracks: &[Track]) {
    let g = arrive::group(ui, id);
    let (l, r) = arrive::item(ui, g, 0, 10.0, |ui| shelf_header(ui, title, None, None, Some(widgets::shelf_arrows(ui, id, false))));
    let nudge = r as i32 - l as i32;
    let col_w = feed_tile(ui, false);
    let tracks: Vec<&Track> = tracks.iter().filter(|t| rows_ctx.shows(t)).collect();
    let dur_w = widgets::list_dur_w(tracks.iter().copied());
    let mut picked = None;
    h_scroll(ui, id, nudge, tracks.len().div_ceil(3), col_w, 20.0, |ui| {
        ui.spacing_mut().item_spacing.x = 20.0;
        for (c, col) in tracks.chunks(3).enumerate() {
            ui.allocate_ui(vec2(col_w, 3.0 * 60.0), |ui| {
                ui.set_width(col_w);
                ui.vertical(|ui| {
                    for (i, t) in col.iter().enumerate() {
                        // the rank, not a track number: 1 to 20 in front of each song
                        let o = RowOpts { rank: true, dur_w, ..rows_ctx.opts(liked, t, Some(c * 3 + i + 1), false) };
                        let resp = arrive::item(ui, g, 1 + c + i, 10.0, |ui| track_row(ui, t, &o, acts));
                        if widgets::row_activated(ui, &resp, rows_ctx.transfer_pick) {
                            picked = Some(c * 3 + i);
                        }
                    }
                });
            });
        }
    });
    if let Some(i) = picked {
        acts.push(rows_ctx.open_song(Track::clone(tracks[i])));
    }
}

/// One of Home's recommendation rows (the HomeRecommender port): its songs with a
/// few playlists mixed in — a playlist after every three songs, the rest at the end
/// (Mochy's `mix`) — a header for what the row grew from, the seed's cover beside
/// the title, a Show all onto the artist or genre, and clicking a song starts its
/// radio, as the feed's do. A row with nowhere to send a Show all (a "Because you
/// like" one) is a handful of songs rather than a grid's worth: it lays out as big
/// covers, the way Listen again does.
fn reco_grid(ui: &mut Ui, rows_ctx: &Rows, liked: &HashSet<String>, acts: &mut Vec<Action>, id: &str, r: &crate::recommend::Row) {
    let strap = match r.kind {
        crate::recommend::Kind::BecauseYouLike => "Because you like",
        crate::recommend::Kind::MoreLike => "More like",
        crate::recommend::Kind::YourGenre => "Because you listen to",
        crate::recommend::Kind::NewGenre => "Try something new",
    };
    let g = arrive::group(ui, id);
    let (l, right, show_all, _) = arrive::item(ui, g, 0, 10.0, |ui| shelf_header_ext(ui, &r.title, Some(strap), r.thumb.as_deref(), Some(widgets::shelf_arrows(ui, id, false)), r.endpoint.is_some(), None, None));
    if show_all {
        match r.endpoint.as_ref() {
            Some(crate::recommend::Endpoint::Artist(id)) => acts.push(Action::Go(Page::Artist(id.clone()))),
            Some(crate::recommend::Endpoint::Mood(params)) => acts.push(Action::Go(Page::Mood(params.clone()))),
            None => {}
        }
    }
    let tracks: Vec<&Track> = r.tracks.iter().filter(|t| rows_ctx.shows(t)).collect();
    // a row carries playlists beside its songs (Mochy's rows do): a playlist after
    // every three songs, the rest at the end — the drawing maps each place to the
    // row's own tiles
    let mixed = crate::recommend::mix(tracks.len(), r.playlists.len());
    if mixed.is_empty() {
        return;
    }
    let nudge = right as i32 - l as i32;
    if r.endpoint.is_none() {
        // Nothing behind a Show all: the songs are the row's whole worth, and
        // covers say more than thin rows do at that size.
        let tile = feed_tile(ui, true);
        h_scroll(ui, id, nudge, mixed.len(), tile, 20.0, |ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            for (i, m) in mixed.iter().enumerate() {
                let tile_card = match m {
                    crate::recommend::Mixed::Song(t) => super::responses::song_card(tracks[*t]),
                    crate::recommend::Mixed::Playlist(p) => r.playlists[*p].clone(),
                };
                let is_liked = matches!(m, crate::recommend::Mixed::Song(t) if liked.contains(&tracks[*t].id));
                arrive::item(ui, g, 1 + i, 16.0, |ui| card(ui, &tile_card, tile, is_liked, None, acts));
            }
        });
        return;
    }
    let col_w = feed_tile(ui, false);
    // Rows only here (the covers above are cards): the shelf's own songs say whether
    // the duration column stays.
    let dur_w = widgets::list_dur_w(mixed.iter().filter_map(|m| match m {
        crate::recommend::Mixed::Song(s) => Some(tracks[*s]),
        _ => None,
    }));
    let mut picked = None;
    h_scroll(ui, id, nudge, mixed.len().div_ceil(3), col_w, 20.0, |ui| {
        ui.spacing_mut().item_spacing.x = 20.0;
        for (c, col) in mixed.chunks(3).enumerate() {
            ui.allocate_ui(vec2(col_w, 3.0 * 60.0), |ui| {
                ui.set_width(col_w);
                ui.vertical(|ui| {
                    for (i, m) in col.iter().enumerate() {
                        match m {
                            crate::recommend::Mixed::Song(song) => {
                                let t = tracks[*song];
                                let o = RowOpts { dur_w, ..rows_ctx.opts(liked, t, None, false) };
                                let resp = arrive::item(ui, g, 1 + c + i, 10.0, |ui| track_row(ui, t, &o, acts));
                                if widgets::row_activated(ui, &resp, rows_ctx.transfer_pick) {
                                    picked = Some(*song);
                                }
                            }
                            crate::recommend::Mixed::Playlist(p) => {
                                arrive::item(ui, g, 1 + c + i, 10.0, |ui| widgets::playlist_row(ui, &r.playlists[*p], acts));
                            }
                        }
                    }
                });
            });
        }
    });
    if let Some(i) = picked {
        acts.push(rows_ctx.open_song(Track::clone(tracks[i])));
    }
}

// ------------------------------------------------------------------ new

fn new(app: &mut App, ui: &mut Ui, now: f64) {
    page_title(ui, "New");
    if app.explore.is_none() {
        placeholder(app, ui, now, 2, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    let Some(e) = &app.explore else { return };
    let new = if app.logged_in { tr!("nav-new-releases-for-you") } else { tr!("nav-new-releases") };
    // Show all where YouTube Music lists more than the row's pick of them.
    card_row_all(ui, "ex-new", new, &e.new_albums, e.new_all.len() > e.new_albums.len(), &mut app.actions, || Action::Go(Page::NewReleases));
    if !e.top.is_empty() {
        song_grid(ui, &rows, &app.liked, &mut app.actions, "ex-top", tr!("nav-top-songs"), None, &e.top, 4, true, false, None);
    }
    card_row(ui, "ex-charts", tr!("nav-charts"), &e.charts, &mut app.actions);
    for g in &e.moods {
        mood_grid(ui, g, &mut app.actions);
    }
}

/// Explore's Show all for new releases: every new album and single YouTube Music lists,
/// in a grid.
fn new_releases(app: &mut App, ui: &mut Ui, now: f64) {
    page_title(ui, tr!("nav-new-albums-singles"));
    if app.explore.is_none() {
        placeholder(app, ui, now, 3, CARD);
        return;
    }
    let Some(e) = &app.explore else { return };
    let acts = &mut app.actions;
    ui.add_space(14.0);
    let g = arrive::group(ui, "new-releases");
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(20.0, 22.0);
        for (i, c) in e.new_all.iter().enumerate() {
            arrive::item(ui, g, i, 16.0, |ui| card(ui, c, CARD, false, None, acts));
        }
    });
}

/// A group of Moods & genres: its categories in as many columns as fit, each opening its page.
fn mood_grid(ui: &mut Ui, g: &crate::ytm::MoodGroup, acts: &mut Vec<Action>) {
    let arr = arrive::group(ui, ("moods", &g.title));
    arrive::item(ui, arr, 0, 10.0, |ui| shelf_header(ui, &g.title, None, None, None));
    let gap = 14.0;
    let w = ui.available_width();
    let cols = ((w + gap) / (190.0 + gap)).floor().max(1.0);
    // A little under the exact share, so rounding never pushes the last one to a new line.
    let bw = ((w - gap * (cols - 1.0)) / cols - 0.5).max(60.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(gap, gap);
        for (i, m) in g.moods.iter().enumerate() {
            if arrive::item(ui, arr, 1 + i / 2, 10.0, |ui| mood_button(ui, m, bw)).clicked() {
                acts.push(Action::Go(Page::Mood(m.params.clone())));
            }
        }
    });
}

/// A category's button: its name, and the stripe of its own colour down the left edge.
fn mood_button(ui: &mut Ui, m: &crate::ytm::Mood, w: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 48.0), Sense::click());
    let resp = named(resp, &m.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    let radius = (crate::preset::active().chrome.radius * 0.4).clamp(4.0, 12.0) as u8;
    let p = ui.painter();
    p.rect_filled(rect, radius, theme::glass(0.08 + 0.06 * h));
    let [_, r, g, b] = m.color.to_be_bytes();
    let stripe = Rect::from_min_size(rect.min, vec2(6.0, rect.height()));
    p.rect_filled(stripe, egui::CornerRadius { nw: radius, sw: radius, ne: 0, se: 0 }, Color32::from_rgb(r, g, b));
    let font = theme::semibold(14.5);
    let y = rect.center().y - ui.fonts_mut(|f| f.row_height(&font)) / 2.0;
    widgets::text_at(ui, pos2(rect.left() + 20.0, y), &m.title, font, theme::text(), w - 28.0);
    resp
}

/// A Moods & genres category: its shelves of playlists.
fn mood(app: &mut App, ui: &mut Ui, params: &str, now: f64) {
    let Some(m) = app.mood.as_ref().filter(|m| m.params == params) else {
        placeholder(app, ui, now, 3, CARD);
        return;
    };
    page_title(ui, &m.title);
    let rows = Rows::new(app, now);
    for (i, s) in m.shelves.iter().enumerate() {
        let id = format!("{:?}", ("mood", i, &s.title, params));
        match &s.kind {
            ShelfKind::Cards(cards) => {
                let cards: Vec<Card> = cards.iter().filter(|c| !matches!(&c.target, Target::Song(t) if !rows.shows(t))).cloned().collect();
                if !cards.is_empty() {
                    card_row(ui, &id, &s.title, &cards, &mut app.actions);
                }
            }
            ShelfKind::Songs { tracks, rows: n, episodes } => {
                song_grid(ui, &rows, &app.liked, &mut app.actions, &id, &s.title, s.strapline.as_deref(), tracks, *n, !*episodes, false, None);
            }
        }
    }
}

pub(super) fn page_title(ui: &mut Ui, title: &str) {
    // Left-aligned with the page's content, a little below the top edge.
    ui.add_space(18.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::hover());
    ui.painter().text(pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER, title, theme::bold(34.0), theme::text());
}

// ------------------------------------------------------------------ search

fn search(app: &mut App, ui: &mut Ui, q: &str, now: f64) {
    // The pick banner draws above the page, in `page`; this page's rows pick for the match.
    let pick = app.xfer.picking.is_some();
    if let Some(section) = app.search_all_shown() {
        search_all(app, ui, q, section, pick, now);
        return;
    }
    page_title(ui, tr!("settings-search"));
    ui.add_space(10.0);
    // Coming from a suggestion, the sidebar or a link, the field says what's shown.
    // Only when the route changed: clearing the box leaves the route alone until Enter.
    if app.search_synced != q {
        app.search_synced = q.to_owned();
        app.search_text = q.trim().to_owned();
    }
    super::shell::search_field(app, ui, ui.available_width().min(560.0));
    // Where the search looks, as on the website: everywhere, or your own music.
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for (scope, label) in [(crate::ytm::Scope::Everywhere, "YT Music"), (crate::ytm::Scope::Library, "Library"), (crate::ytm::Scope::Uploads, "Uploads")] {
            if widgets::chip(ui, label, app.search_scope == scope).clicked() && app.search_scope != scope {
                app.search_scope = scope;
                app.search = None;
            }
        }
    });
    if q.trim().is_empty() {
        ui.add_space(26.0);
        // The suggestions dropdown shows the same searches; both at once read as stray
        // rows hanging out of the panel, so the list stands down while it's open.
        if !super::shell::suggestions_showing(app) {
            recent_searches(ui, app);
        }
        return;
    }
    if app.search.as_ref().is_none_or(|r| r.query != q) {
        ui.add_space(14.0);
        placeholder(app, ui, now, 2, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    // A song played from here starts its radio, as in YouTube Music, rather than the other
    // results queued after it; the one playing pauses or resumes.
    let current = app.playing_song();
    let play = |t: &Track| search_play(t, pick, &current);
    let Some(r) = &app.search else { return };
    // Songs, Videos and the shelves of YouTube Music's own picks open in full from their
    // Show all.
    let mut show_all: Option<SearchSection> = None;
    let acts = &mut app.actions;
    let liked = &app.liked;
    // Songs here can be dragged onto a playlist in the sidebar, but not into another order.
    let drag = &mut app.row_drag;
    let ids = |section: &str| egui::Id::unique(("search", section));
    // Each search's shelves scroll on their own: one scrolled for an earlier query
    // doesn't open scrolled here.
    let scope = app.search_scope;
    let shelf = |name: &str| format!("s-{name}-{scope:?}-{q}");
    let tracks: Vec<&Track> = r.tracks.iter().filter(|t| rows.shows(t)).collect();
    let videos: Vec<&Track> = r.videos.iter().filter(|t| rows.shows(t)).collect();
    let episodes: Vec<&Track> = r.episodes.iter().filter(|t| rows.shows(t)).collect();
    // A list whose rows are all hidden (explicit ones, say) can still have more to show.
    let more = r.tracks_more.is_some() || r.videos_more.is_some();
    // The spelling the answer went by, as it says so — before the empty return, so a
    // correction for a search that found nothing can still be taken: the backend reads
    // the lead whatever the collections came to.
    match &r.spelling {
        Some(Spelling::ShowingFor(words)) => {
            ui.add_space(6.0);
            ui.label(RichText::new(tr!("nav-showing-results-for", query = words.as_str())).font(theme::regular(14.0)).color(theme::text_dim()));
        }
        Some(Spelling::DidYouMean(words)) => {
            ui.add_space(6.0);
            let text = RichText::new(tr!("nav-did-you-mean", query = words.as_str())).font(theme::regular(14.0)).color(theme::text_dim());
            if ui.add(egui::Label::new(text).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                acts.push(Action::Go(Page::Search(words.clone())));
            }
        }
        None => {}
    }
    if !more && tracks.is_empty() && videos.is_empty() && r.artists.is_empty() && r.albums.is_empty() && r.playlists.is_empty() && r.community.is_empty() && r.podcasts.is_empty() && episodes.is_empty() {
        ui.add_space(18.0);
        ui.label(RichText::new(tr!("nav-no-results")).font(theme::bold(20.0)).color(theme::text()));
        return;
    }
    ui.add_space(14.0);
    // YouTube Music's own Top result, unless it's a song or video that's hidden here.
    let hide_videos = app.hide_search_videos;
    let own_top = r.top.as_ref().filter(|c| match &c.target {
        Target::Song(t) => rows.shows(t) && !(hide_videos && t.video),
        _ => true,
    });
    // Without one (your library, your uploads): the first artist when the query names
    // one, otherwise the first song.
    ui.horizontal_top(|ui| {
        if let Some(top) = own_top {
            let liked_top = matches!(&top.target, Target::Song(t) if liked.contains(&t.id));
            top_result(ui, top, pick, liked_top, acts);
        } else if let Some(top) = r.artists.first().filter(|a| a.title.eq_ignore_ascii_case(q.trim())) {
            top_result(ui, top, false, false, acts);
        } else if let Some(t) = tracks.first().copied() {
            let c = Card {
                title: t.title.clone(),
                subtitle: format!("{} • {}", if t.music_video { tr!("ui-video") } else { tr!("ui-song") }, t.artist_line()),
                thumbs: t.thumbs.clone(),
                target: Target::Song(t.clone()),
                round: false,
                links: t.artists.clone(),
                album: None,
            };
            let liked_it = liked.contains(&t.id);
            top_result(ui, &c, pick, liked_it, acts);
        }
        ui.add_space(24.0);
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                // The pill's height from the start, so the heading is centred beside it.
                if !pick && !tracks.is_empty() {
                    ui.set_min_height(38.0);
                }
                ui.label(RichText::new(tr!("nav-songs")).font(theme::bold(24.0)));
                // A song played alone starts its radio; this plays the songs found, in order
                // (these and More songs), as a list does.
                if !pick && !tracks.is_empty() && widgets::pill(ui, tr!("ui-play"), Some(icon::PLAY), true).clicked() {
                    acts.push(Action::PlayFound(tracks.iter().map(|&t| t.clone()).collect()));
                }
                // Here when there's no More songs to put it on.
                if tracks.len() <= 4 && r.tracks_more.is_some() && show_all_pill(ui) {
                    show_all = Some(SearchSection::Songs);
                }
            });
            ui.add_space(8.0);
            let g = arrive::group(ui, "search-songs");
            let dur_w = widgets::list_dur_w(tracks.iter().copied().take(4));
            for (i, t) in tracks.iter().copied().take(4).enumerate() {
                // Its own scope, so a picked-up row dims alone.
                ui.push_id(i, |ui| {
                    row_drag::grip(ui, drag, ids("songs"), i, t);
                    // The album beside the artist, as every other song row shows it.
                    let o = RowOpts { pick, dur_w, ..rows.opts(liked, t, None, true) };
                    let resp = arrive::item(ui, g, i, 10.0, |ui| track_row(ui, t, &o, acts));
                    if widgets::row_activated(ui, &resp, pick) {
                        acts.push(play(t));
                    }
                });
            }
            row_drag::carry(ui, drag, ids("songs"));
        });
    });
    if found_cards(ui, &shelf("artists"), tr!("nav-artists"), &r.artists, &r.all_artists, acts) {
        show_all = Some(SearchSection::Artists);
    }
    if found_cards(ui, &shelf("albums"), tr!("nav-albums"), &r.albums, &r.all_albums, acts) {
        show_all = Some(SearchSection::Albums);
    }
    if (!videos.is_empty() || r.videos_more.is_some()) && !app.hide_search_videos {
        ui.add_space(26.0);
        if search_heading(ui, tr!("nav-videos"), videos.len() > VIDEOS_SHOWN || r.videos_more.is_some()) {
            show_all = Some(SearchSection::Videos);
        }
        ui.add_space(10.0);
        let g = arrive::group(ui, "search-videos");
        let dur_w = widgets::list_dur_w(videos.iter().copied().take(VIDEOS_SHOWN));
        for (i, t) in videos.iter().copied().take(VIDEOS_SHOWN).enumerate() {
            ui.push_id(("videos", i), |ui| {
                row_drag::grip(ui, drag, ids("videos"), i, t);
                let o = RowOpts { pick, dur_w, ..rows.opts(liked, t, None, false) };
                let resp = arrive::item(ui, g, i, 10.0, |ui| track_row(ui, t, &o, acts));
                if widgets::row_activated(ui, &resp, pick) {
                    acts.push(play(t));
                }
            });
        }
        row_drag::carry(ui, drag, ids("videos"));
    }
    if tracks.len() > 4 {
        ui.add_space(26.0);
        if search_heading(ui, tr!("nav-more-songs"), r.tracks_more.is_some()) {
            show_all = Some(SearchSection::Songs);
        }
        ui.add_space(10.0);
        let g = arrive::group(ui, "search-more");
        let dur_w = widgets::list_dur_w(tracks.iter().copied().skip(4));
        for (i, t) in tracks.iter().copied().skip(4).enumerate() {
            ui.push_id(("more", i), |ui| {
                row_drag::grip(ui, drag, ids("more"), i, t);
                let o = RowOpts { pick, dur_w, ..rows.opts(liked, t, None, true) };
                let resp = arrive::item(ui, g, i, 10.0, |ui| track_row(ui, t, &o, acts));
                if widgets::row_activated(ui, &resp, pick) {
                    acts.push(play(t));
                }
            });
        }
        row_drag::carry(ui, drag, ids("more"));
    }
    if found_cards(ui, &shelf("pl"), tr!("nav-playlists"), &r.playlists, &r.all_playlists, acts) {
        show_all = Some(SearchSection::Playlists);
    }
    card_row(ui, &shelf("community"), tr!("nav-community-playlists"), &r.community, acts);
    card_row(ui, &shelf("podcasts"), tr!("nav-podcasts"), &r.podcasts, acts);
    if !episodes.is_empty() {
        ui.add_space(26.0);
        ui.label(RichText::new(tr!("nav-episodes")).font(theme::bold(24.0)));
        ui.add_space(10.0);
        let g = arrive::group(ui, "search-episodes");
        let dur_w = widgets::list_dur_w(episodes.iter().copied().take(6));
        for (i, t) in episodes.iter().copied().take(6).enumerate() {
            ui.push_id(("episodes", i), |ui| {
                row_drag::grip(ui, drag, ids("episodes"), i, t);
                let o = RowOpts { pick, dur_w, ..rows.opts(liked, t, None, false) };
                let resp = arrive::item(ui, g, i, 10.0, |ui| track_row(ui, t, &o, acts));
                if widgets::row_activated(ui, &resp, pick) {
                    // An episode plays alone: a radio from it would queue songs after it.
                    acts.push(match play(t) {
                        Action::Radio(t) => Action::Play(vec![t], 0),
                        other => other,
                    });
                }
            });
        }
        row_drag::carry(ui, drag, ids("episodes"));
    }
    if show_all.is_some() {
        app.show_search_all(show_all);
    }
}

/// The videos the search page shows: Show all has the rest.
const VIDEOS_SHOWN: usize = 10;

/// What clicking a found song does: picking a transfer match picks it, the one playing
/// pauses or resumes, any other starts its radio.
fn search_play(t: &Track, pick: bool, current: &widgets::PlayingSong) -> Action {
    if pick {
        Action::TransferPick(t.clone())
    } else if current.is(&t.id) {
        Action::TogglePlay
    } else {
        Action::Radio(t.clone())
    }
}

fn show_all_pill(ui: &mut Ui) -> bool {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| pill(ui, tr!("nav-show-all"), None, false).clicked()).inner
}

/// A search section's heading, with Show all at its end when there's more than it shows.
fn search_heading(ui: &mut Ui, title: &str, show_all: bool) -> bool {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(theme::bold(24.0)));
        show_all && show_all_pill(ui)
    })
    .inner
}

/// A search shelf of artists, albums or playlists. With `all` (every one found), `cards`
/// are the few YouTube Music's own answer ranked and the heading has a Show all: whether
/// it was clicked.
fn found_cards(ui: &mut Ui, id: &str, title: &str, cards: &[Card], all: &[Card], acts: &mut Vec<Action>) -> bool {
    if all.is_empty() || cards.is_empty() {
        card_row(ui, id, title, cards, acts);
        return false;
    }
    ui.add_space(26.0);
    let show_all = search_heading(ui, title, true);
    ui.add_space(12.0);
    let g = arrive::group(ui, id);
    h_scroll(ui, id, 0, cards.len(), CARD, 18.0, |ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        for (i, c) in cards.iter().enumerate() {
            arrive::item(ui, g, i, 16.0, |ui| card(ui, c, CARD, false, None, acts));
        }
    });
    show_all
}

/// A search's Show all for artists, albums or playlists: every one found, in a grid.
fn search_all_cards(app: &mut App, ui: &mut Ui, q: &str, section: SearchSection) {
    let Some(r) = app.search.as_ref().filter(|r| r.query == q) else { return };
    let (title, cards) = match section {
        SearchSection::Artists => (tr!("nav-artists"), &r.all_artists),
        SearchSection::Albums => (tr!("nav-albums"), &r.all_albums),
        SearchSection::Playlists => (tr!("nav-playlists"), &r.all_playlists),
        SearchSection::Songs | SearchSection::Videos => return,
    };
    let acts = &mut app.actions;
    let mut close = false;
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        close = widgets::icon_button(ui, icon::CHEVRON_LEFT, 20.0, tr!("nav-back"), false).clicked();
        ui.label(RichText::new(title).font(theme::bold(24.0)));
    });
    ui.add_space(14.0);
    let g = arrive::group(ui, ("search-all", section));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(20.0, 22.0);
        for (i, c) in cards.iter().enumerate() {
            arrive::item(ui, g, i, 16.0, |ui| card(ui, c, CARD, false, None, acts));
        }
    });
    if close {
        app.show_search_all(None);
    }
}

/// A search's Show all: every song or video found, the next page loading as the end of
/// the list comes near, until YouTube Music has no more.
fn search_all(app: &mut App, ui: &mut Ui, q: &str, section: SearchSection, pick: bool, now: f64) {
    let scope = app.search_scope;
    if app.search.as_ref().is_none_or(|r| r.query != q) {
        placeholder(app, ui, now, 2, CARD);
        return;
    }
    if matches!(section, SearchSection::Artists | SearchSection::Albums | SearchSection::Playlists) {
        search_all_cards(app, ui, q, section);
        return;
    }
    let rows = Rows::new(app, now);
    let current = app.playing_song();
    let Some(r) = &app.search else { return };
    let (title, found, more, loading) = match section {
        SearchSection::Songs => (tr!("nav-songs"), &r.tracks, r.tracks_more.is_some(), r.tracks_more_loading),
        SearchSection::Videos => (tr!("nav-videos"), &r.videos, r.videos_more.is_some(), r.videos_more_loading),
        SearchSection::Artists | SearchSection::Albums | SearchSection::Playlists => return,
    };
    let found: Vec<&Track> = found.iter().filter(|t| rows.shows(t)).collect();
    let acts = &mut app.actions;
    let liked = &app.liked;
    let drag = &mut app.row_drag;
    let mut close = false;
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        if widgets::icon_button(ui, icon::CHEVRON_LEFT, 20.0, tr!("nav-back"), false).clicked() {
            close = true;
        }
        ui.label(RichText::new(title).font(theme::bold(24.0)));
        if !pick && section == SearchSection::Songs && !found.is_empty() && pill(ui, "Play", Some(icon::PLAY), true).clicked() {
            acts.push(Action::PlayFound(found.iter().map(|&t| t.clone()).collect()));
        }
    });
    ui.add_space(10.0);
    let list = egui::Id::unique(("search-all", section));
    let dur_w = widgets::list_dur_w(found.iter().copied());
    let g = arrive::group(ui, ("search-all", section));
    for (i, t) in found.iter().copied().enumerate() {
        ui.push_id(i, |ui| {
            row_drag::grip(ui, drag, list, i, t);
            let o = RowOpts { pick, dur_w, ..rows.opts(liked, t, None, section == SearchSection::Songs) };
            let resp = arrive::item(ui, g, i, 10.0, |ui| track_row(ui, t, &o, acts));
            if widgets::row_activated(ui, &resp, pick) {
                acts.push(search_play(t, pick, &current));
            }
        });
    }
    row_drag::carry(ui, drag, list);
    // While there's another page, rows still to come end the list; the next page is
    // asked for once they're less than a screen away, one page at a time.
    let mut load = false;
    if more {
        let top = ui.cursor().top();
        widgets::skeleton_rows(ui, now, 2);
        let near = Rect::from_x_y_ranges(ui.max_rect().x_range(), top - 600.0..=ui.cursor().top());
        load = !loading && ui.is_rect_visible(near);
    }
    if close {
        app.show_search_all(None);
    } else if load {
        search_more(app, q, scope, section);
    }
}

/// Ask for the next page of a search's songs or videos, while there is one and none is
/// on its way.
fn search_more(app: &mut App, q: &str, scope: crate::ytm::Scope, section: SearchSection) {
    // Only YouTube Music's own results come in pages.
    if scope != crate::ytm::Scope::Everywhere {
        return;
    }
    let Some(r) = app.search.as_mut().filter(|r| r.query == q) else { return };
    let (more, loading) = match section {
        SearchSection::Songs => (&r.tracks_more, &mut r.tracks_more_loading),
        SearchSection::Videos => (&r.videos_more, &mut r.videos_more_loading),
        // These arrive whole.
        SearchSection::Artists | SearchSection::Albums | SearchSection::Playlists => return,
    };
    if let Some(token) = more.clone().filter(|_| !*loading) {
        *loading = true;
        app.backend.request(crate::backend::Req::SearchMore { query: q.to_owned(), scope, section, token });
    }
}

/// Apple's search landing: what was opened from the last few searches, with its artwork.
fn recent_searches(ui: &mut Ui, app: &mut App) {
    if app.recent_searches.is_empty() {
        ui.label(RichText::new("Search for artists, songs, albums and playlists.").font(theme::regular(15.0)).color(theme::text_dim()));
        return;
    }
    ui.label(RichText::new("Recently Searched").font(theme::bold(22.0)).color(theme::text()));
    ui.add_space(12.0);
    let w = ui.available_width().min(620.0);
    // The rows are cloned so a removal can be applied after the list is drawn.
    let recents = app.recent_searches.clone();
    let mut remove = None;
    for (i, r) in recents.iter().enumerate() {
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 64.0), Sense::click());
        let resp = named(resp, &r.title).on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), widgets::pointer_on(&resp), 0.12);
        ui.painter().rect_filled(rect, 10.0, theme::glass(0.05 + 0.06 * h));
        let art = Rect::from_min_size(rect.left_top() + vec2(8.0, 8.0), Vec2::splat(48.0));
        let radius = if r.round { 24.0 } else { 6.0 };
        match r.thumb.as_deref().filter(|u| !u.is_empty()) {
            Some(url) => {
                let thumbs = [crate::model::Thumb { url: url.to_owned(), width: 300, height: 300 }];
                paint_cover(ui, art, &thumbs, radius, 1.0);
            }
            None => {
                ui.painter().rect_filled(art, radius, theme::glass(0.1));
            }
        }
        let x = art.right() + 14.0;
        widgets::text_at(ui, pos2(x, rect.center().y - 17.0), &r.title, theme::semibold(15.0), theme::text(), rect.right() - x - 12.0);
        widgets::text_at(ui, pos2(x, rect.center().y + 4.0), &r.subtitle, theme::regular(13.0), theme::text_dim(), rect.right() - x - 12.0);
        glass::popup(egui::Popup::context_menu(&resp), |ui| {
            ui.set_min_width(200.0);
            if ui.button("Remove from Recently Searched").clicked() {
                remove = Some(i);
                ui.close();
            }
        });
        if resp.clicked() {
            app.actions.push(match &r.target {
                Some(t) => Action::Open(t.clone()),
                // An entry from an earlier version kept only the search.
                None => Action::Go(Page::Search(r.query.clone())),
            });
        }
        ui.add_space(6.0);
    }
    if let Some(i) = remove {
        app.recent_searches.remove(i);
    }
}

/// `pick`: choosing a transfer match, so clicking a song picks it.
fn top_result(ui: &mut Ui, c: &Card, pick: bool, liked: bool, acts: &mut Vec<Action>) {    ui.vertical(|ui| {
        ui.label(RichText::new(tr!("nav-top-result")).font(theme::bold(24.0)));
        ui.add_space(8.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(420.0, 236.0), Sense::click());
        let resp = named(resp, &c.title).on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), widgets::pointer_on(&resp), 0.2);
        ui.painter().rect_filled(rect, theme::corner(14.0), theme::glass(0.07 + 0.05 * h));
        let img = Rect::from_min_size(rect.min + vec2(20.0, 20.0), Vec2::splat(110.0));
        paint_cover(ui, img, &c.thumbs, if c.round { 55.0 } else { theme::card_radius() }, 1.0);
        let x = rect.left() + 20.0;
        widgets::text_at(ui, pos2(x, img.bottom() + 16.0), &c.title, theme::bold(26.0), theme::text(), rect.width() - 40.0);
        widgets::linked_text(ui, pos2(x, img.bottom() + 52.0), &c.subtitle, &c.links, theme::regular(14.0), theme::text_dim(), rect.width() - 40.0, acts);
        // Floating play button
        let pc = rect.right_bottom() + vec2(-44.0, -44.0 + 6.0 * (1.0 - h));
        let pr = Rect::from_center_size(pc, Vec2::splat(52.0));
        let active = widgets::active_state(ui, &c.target);
        let playing = active == Some(true);
        let label = format!("{} {}", if playing { tr!("ui-pause") } else { tr!("ui-play") }, c.title);
        let p = named(ui.interact(pr, resp.id.with("play"), Sense::click()), &label).on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().circle_filled(pc, 26.0, theme::with_alpha(Color32::WHITE, 0.4 + 0.6 * h));
        widgets::play_pause_glyph(ui, pc, 10.0, Color32::from_gray(15), playing);
        if p.clicked() {
            acts.push(match &c.target {
                _ if active.is_some() => Action::TogglePlay,
                Target::Song(t) => Action::Radio(t.clone()),
                t => Action::PlayCollection(t.clone(), false),
            });
        } else if resp.clicked() {
            acts.push(match &c.target {
                Target::Song(t) if pick => Action::TransferPick(t.clone()),
                t => Action::Open(t.clone()),
            });
        }
        // Right-click the box for the same menu the tile's ⋮ carries, anywhere on it —
        // over the play button and linked names too, which take the click themselves.
        let behavior = if matches!(c.target, Target::Song(_)) { egui::PopupCloseBehavior::CloseOnClickOutside } else { egui::PopupCloseBehavior::CloseOnClick };
        glass::popup(widgets::right_click_menu(&resp).close_behavior(behavior), |ui| widgets::card_menu_contents(ui, c, liked, None, acts));
    });
}

// ------------------------------------------------------------------ album / playlist

/// A collection's total length in its largest unit plus the next one down when
/// that is nonzero ("1 day, 3 hr"); smaller units are dropped, so seconds go
/// from an hour up and minutes from a day up.
fn collection_duration(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = seconds / 3_600 % 24;
    let minutes = seconds / 60 % 60;
    let remaining_seconds = seconds % 60;
    if days > 0 {
        if hours > 0 { tr!("ui-duration-days-hours", days = days, hours = hours) } else { tr!("ui-duration-days", days = days) }
    } else if seconds >= 3_600 {
        if minutes > 0 { tr!("ui-duration-hours-minutes", hours = hours, minutes = minutes) } else { tr!("ui-duration-hours", hours = hours) }
    } else if seconds >= 60 {
        if remaining_seconds > 0 { tr!("ui-duration-minutes-seconds", minutes = seconds / 60, seconds = remaining_seconds) } else { tr!("ui-duration-minutes", minutes = seconds / 60) }
    } else {
        tr!("ui-duration-seconds", seconds = seconds)
    }
}

fn collection(app: &mut App, ui: &mut Ui, id: &str, now: f64) {
    if app.opened(id).is_none() {
        placeholder(app, ui, now, 1, 232.0);
        return;
    }
    let rows = Rows::new(app, now);
    // Whether every song of it is on this computer, and how far a download of it is.
    let downloaded = all_downloaded(app, id);
    let run = app.download_runs.iter().find(|r| r.key == id).map(|r| (r.done, r.total, r.cancelled));
    // The header's animated cover: the release's first song stands in for the album —
    // Apple files the release's clip with its songs, and the canvas finds it there.
    let px = (232.0 * ui.ctx().pixels_per_point()).round().max(256.0) as u32;
    let proxy = app.opened(id).and_then(|o| o.c.tracks.first().cloned());
    let sprite = proxy.and_then(|t| app.animated_cover(ui.ctx(), &t, px));
    let Some(o) = app.lists.get(id) else { return };
    let more = app.receiving(id);
    // Sorted once all of it is here: until then it plays as it arrives.
    app.sorts.hold(id, more);
    // A sort of it is under way. None starts while it loads (what's ticked may be stale).
    let sorting = app.sorting.contains_key(id);
    let busy = sorting || app.lists.loading(id);
    let (c, more) = (&o.c, more);
    // Kept in sync with a Spotify playlist: said by its title.
    let synced = if c.owned && !c.is_album { app.transfer.row_for_playlist(id, &app.backend.api()) } else { None };
    let acts = &mut app.actions;
    let tracks = &c.tracks;
    let play_order = super::sorts::list_id(&app.page).and_then(|l| app.sorts.sorted(&l, tracks));
    let is_album = c.is_album;
    let filter_on = app.coll_search.as_ref().is_some_and(|(fid, _)| fid == id);
    let selecting = app.selection.on(&app.page);
    let mut toggle_search = false;
    let mut start_select = false;
    let mut stop_select = false;
    ui.add_space(18.0);
    // Your own playlist's cover opens Edit playlist, where its picture changes too.
    let editable = app.logged_in && !is_album && c.owned && !matches!(id, "LM" | "SE");
    let preview = is_album && !c.thumbs.is_empty();
    ui.horizontal_top(|ui| {
        let (img, img_resp) = ui.allocate_exact_size(Vec2::splat(232.0), if editable || preview { Sense::click() } else { Sense::hover() });
        widgets::soft_shadow(ui, img, 10.0, 40.0, 0.5);
        paint_cover(ui, img, &c.thumbs, theme::card_radius() + 2.0, 1.0);
        if let Some(s) = &sprite {
            widgets::paint_motion(ui, img, theme::card_radius() + 2.0, s);
        }
        widgets::download_veil(ui, img, theme::card_radius() + 2.0, id);
        // Over the download's veil, so the pencil isn't split by it.
        if editable {
            let resp = widgets::named(img_resp, tr!("dialog-edit-playlist")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let h = theme::anim_bool(ui.ctx(), resp.id.with("edit"), resp.hovered() || resp.has_focus(), 0.15);
            if h > 0.0 {
                ui.painter().rect_filled(img, theme::card_radius() + 2.0, theme::shade(0.45 * h));
                super::vector::pencil(ui, img.center(), 36.0, theme::with_alpha(Color32::WHITE, h));
            }
            if resp.clicked() {
                acts.push(Action::EditPlaylist);
            }
        } else if preview {
            let label = tr!("ui-preview-album-cover");
            let resp = widgets::named(img_resp, label).on_hover_cursor(egui::CursorIcon::ZoomIn);
            widgets::focus_ring(ui, &resp, img, theme::card_radius() + 2.0);
            if resp.on_hover_text(label).clicked() {
                acts.push(Action::PreviewAlbumCover(c.thumbs.clone()));
            }
        }
        ui.add_space(26.0);
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width().min(760.0));
            ui.add_space(24.0);
            ui.label(RichText::new(if is_album { "ALBUM" } else if c.is_show() { "PODCAST" } else { "PLAYLIST" }).font(theme::semibold(12.0)).color(theme::text_dim()));
            match &synced {
                Some(link) => {
                    ui.add_space(4.0);
                    super::transfer::synced_tag(&app.transfer, &app.backend, ui, link, acts);
                }
                None => {}
            }
            ui.label(RichText::new(&c.title).font(theme::bold(40.0)).color(theme::text()));
            ui.add_space(2.0);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            widgets::linked_text(ui, r.min, &c.byline(), &c.artists, theme::regular(15.0), theme::text_dim(), r.width(), acts);
            let total_seconds: u64 = tracks.iter().filter_map(|t| t.duration).map(u64::from).sum();
            if total_seconds > 0 {
                ui.label(
                    RichText::new(format!("{} {} • {}", tracks.len(), c.things(), collection_duration(total_seconds))).font(theme::regular(13.5)).color(theme::text_faint()),
                );
            }
            if let Some(d) = c.description.as_deref().filter(|d| !d.trim().is_empty()) {
                ui.add_space(6.0);
                // Without Wikipedia's credit line, which shows under it with its links.
                let (body, credit) = widgets::split_credit(d.trim());
                let trimmed = d.trim();
                let g = widgets::galley_wrapped(ui, body, theme::regular(13.5), theme::text_dim(), ui.available_width(), 2);
                let resp = ui.label(g.clone());
                if widgets::is_elided(&g, body) {
                    resp.on_hover_text(trimmed);
                }
                widgets::credit_line(ui, &credit);
            }
            ui.add_space(16.0);
            let target = if is_album { Target::Album(id.to_owned()) } else { Target::Playlist(id.to_owned()) };
            // Liked Music, Episodes for later and an artist's songs in the library are the
            // account's own lists: they can't be saved, removed, edited or deleted.
            let auto = matches!(id, "LM" | "SE") || crate::ytm::library_artist(id);
            let saved = app.library.as_ref().is_some_and(|l| {
                let cards = if is_album { &l.albums } else { &l.playlists };
                cards.iter().any(|card| card.target == target)
            });
            // Saving only applies to someone else's playlist or an album — an automatic
            // list isn't savable even though it isn't owned either.
            let save_id = if is_album { c.save_id.clone() } else { (!c.owned && !auto).then(|| id.to_owned()) };
            let owned = !is_album && c.owned;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(10.0, 0.0);
                play_pill(ui, acts, &target, tracks, play_order.as_deref(), (!c.is_album).then_some((id, c.set_ids.as_slice())));
                // Played partway and left for something else: on from the song it got
                // to. Not from its first, which is Play's. Looked up in the order on
                // show, the one Play plays (the list's sorts).
                let left_at = app.left_lists.at(id).and_then(|at| {
                    play_order.as_deref().map_or_else(|| (0..tracks.len()).find(|&p| tracks[p].id == at), |o| o.iter().position(|&p| tracks[p].id == at))
                });
                if !is_album
                    && widgets::active_state(ui, &target).is_none()
                    && let Some(i) = left_at.filter(|&i| i > 0)
                    && pill(ui, crate::tr!("ui-resume"), Some(icon::HISTORY), false)
                        .on_hover_text(tr!("ui-resume-from", title = tracks[play_order.as_deref().map_or(i, |o| o[i])].title.as_str()))
                        .clicked()
                {
                    match (play_order.as_deref(), c.is_album) {
                        (Some(o), false) => {
                            let entries: Vec<super::queue::Entry> = o.iter().map(|&p| super::queue::Entry::listed(tracks[p].clone(), id, c.set_ids.get(p).cloned().flatten())).collect();
                            acts.push(Action::PlayRows(entries, i, None));
                        }
                        (order, _) => {
                            let plays: Vec<Track> = order.map_or_else(|| tracks.to_vec(), |o| o.iter().map(|&p| tracks[p].clone()).collect());
                            acts.push(Action::Play(plays, i));
                        }
                    }
                }
                if circle_action(ui, CircleGlyph::Char(icon::SHUFFLE), tr!("ui-shuffle"), false).clicked() && !tracks.is_empty() {
                    let mut entries: Vec<super::queue::Entry> = tracks.iter().enumerate().map(|(p, t)| super::queue::Entry::listed(t.clone(), id, c.set_ids.get(p).cloned().flatten())).collect();
                    let original: Vec<Track> = entries.iter().map(|e| e.track.clone()).collect();
                    super::shuffle(&mut entries);
                    acts.push(Action::PlayRows(entries, 0, Some(original)));
                }
                if !c.sorts.is_empty() && !more {
                    saved_sort_pill(ui, &mut app.sorts, id, &c.sorts, busy, sorting, acts);
                } else if !more {
                    sort_pill(ui, &mut app.sorts, &app.page, false);
                }
                if let Some((.., true)) = run {
                    // Cancelled: the songs on their way finish first.
                    pill(ui, "Stopping\u{2026}", None, false);
                } else if let Some((done, total, _)) = run {
                    if pill(ui, &format!("Downloading {done} of {total}"), Some(icon::X), false).on_hover_text(tr!("ui-cancel-download")).clicked() {
                        acts.push(Action::CancelDownload(id.to_owned()));
                    }
                } else if downloaded {
                    pill(ui, tr!("ui-downloaded"), Some(icon::CHECK), false).on_hover_text(format!("All {} are on this computer", c.things()));
                } else if !tracks.is_empty() && pill(ui, tr!("settings-download"), Some(icon::DOWNLOAD), false).clicked() {
                    // A whole list goes as it is; a partial one is fetched in full by the backend.
                    let complete = !more && !app.lists.loading(id);
                    acts.push(Action::DownloadMany(Some(target.clone()), c.title.clone(), complete.then(|| tracks.clone())));
                }
                if circle_action(ui, CircleGlyph::Char(icon::SEARCH), "Search in this list", filter_on).clicked() {
                    toggle_search = true;
                }
                let more = circle_action(ui, CircleGlyph::More, tr!("player-more"), false);
                glass::popup(egui::Popup::menu(&more), |ui| {
                    widgets::menu_body(ui, 226.0);
                    ui.add_space(3.0);
                    if let Some(first) = tracks.first()
                        && widgets::menu_action(ui, Some(icon::RADIO), tr!("player-start-radio"))
                    {
                        acts.push(Action::Radio(first.clone()));
                    }
                    if !tracks.is_empty() {
                        if widgets::menu_action(ui, Some(icon::SKIP_FORWARD), tr!("player-play-next")) {
                            acts.push(Action::QueueCollection(target.clone(), true));
                        }
                        if widgets::menu_action(ui, Some(icon::LIST_MUSIC), tr!("ui-add-queue")) {
                            acts.push(Action::QueueCollection(target.clone(), false));
                        }
                    }
                    if let Some(save_id) = save_id.clone()
                        && widgets::menu_action(ui, Some(icon::LIBRARY), if saved { tr!("ui-remove-library") } else { tr!("ui-save-library") })
                    {
                        acts.push(Action::SaveToLibrary(Target::Playlist(save_id), !saved));
                    }
                    if app.logged_in && !auto && !tracks.is_empty() {
                        if widgets::menu_action(ui, Some(icon::LIST_CHECKS), if selecting { tr!("ui-done-selecting") } else { tr!("ui-select") }) {
                            if selecting { stop_select = true } else { start_select = true }
                        }
                    }
                    if app.logged_in && !auto && (save_id.is_some() || owned) {
                        ui.separator();
                    }
                    if owned {
                        if widgets::menu_action(ui, Some(icon::MUSIC), tr!("dialog-edit-playlist")) {
                            acts.push(Action::EditPlaylist);
                        }
                        if widgets::menu_action(ui, Some(icon::USERS), tr!("ui-collaborate")) {
                            acts.push(Action::Collaborate);
                        }
                        if widgets::menu_action(ui, Some(icon::TRASH_2), tr!("dialog-delete-playlist")) {
                            acts.push(Action::DeletePlaylist);
                        }
                    }
                    if app.logged_in && !auto && !owned && save_id.is_none() {
                        ui.separator();
                    }
                    if !is_album && !c.is_show() {
                        widgets::menu_submenu(ui, tr!("ui-export-playlist"), |ui| {
                            widgets::menu_body(ui, 170.0);
                            use crate::playlist_export::Format;
                            for (format, label) in [(Format::Csv, tr!("dialog-export-csv")), (Format::Json, tr!("dialog-export-json"))] {
                                if widgets::menu_plain(ui, label) {
                                    acts.push(Action::ExportPlaylist { id: id.to_owned(), title: c.title.clone(), format });
                                }
                            }
                        });
                    }
                    if widgets::menu_action(ui, Some(icon::LINK), tr!("ui-share")) {
                        acts.push(Action::Share(target.clone()));
                    }
                    ui.add_space(3.0);
                });
            });
            if toggle_search {
                let closing = app.coll_search.as_ref().is_some_and(|(fid, _)| fid == id);
                app.coll_search = (!closing).then(|| (id.to_owned(), String::new()));
            }
            if start_select {
                app.selection.start(&app.page);
            }
            if stop_select {
                app.selection.clear();
            }

        });
    });
    let mut dismiss_search = false;
    if let Some((fid, query)) = &mut app.coll_search
        && fid == id
    {
        ui.add_space(14.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().min(420.0), 40.0), Sense::hover());
        ui.painter().rect_filled(rect, 20.0, theme::glass(0.09));
        widgets::icon_at(ui, pos2(rect.left() + 20.0, rect.center().y), icon::SEARCH, 16.0, theme::text_dim());
        let clearable = !query.is_empty();
        let inner = Rect::from_min_max(pos2(rect.left() + 40.0, rect.top() + 4.0), pos2(rect.right() - if clearable { 40.0 } else { 16.0 }, rect.bottom() - 4.0));
        let edit = ui.put(
            inner,
            egui::TextEdit::singleline(query)
                .hint_text(egui::RichText::new("Search in this list").color(theme::text_faint()))
                .font(theme::regular(14.0))
                .align(egui::Align2::LEFT_CENTER)
                .frame(egui::Frame::NONE)
                .desired_width(inner.width()),
        );
        if toggle_search {
            edit.request_focus();
        } else if !edit.has_focus() && query.is_empty() {
            // Left alone empty, the field goes away instead of sitting over the list.
            dismiss_search = true;
        }
        if clearable {
            let x = Rect::from_center_size(pos2(rect.right() - 20.0, rect.center().y), Vec2::splat(26.0));
            let resp = named(ui.interact(x, ui.scope_id().with("coll-clear"), Sense::click()), "Clear search").on_hover_cursor(egui::CursorIcon::PointingHand);
            widgets::icon_at(ui, x.center(), icon::X, 14.0, theme::text_dim());
            if resp.clicked() {
                query.clear();
            }
        }
        ui.add_space(18.0);
    } else {
        ui.add_space(26.0);
    }
    if dismiss_search {
        app.coll_search = None;
    }
    let needle = app.coll_search.as_ref().filter(|(fid, _)| fid == id).map(|(_, q)| q.trim().to_lowercase()).unwrap_or_default();
    let filtered: Vec<Track> = if needle.is_empty() {
        Vec::new()
    } else {
        c.tracks
            .iter()
            .filter(|t| {
                t.title.to_lowercase().contains(&needle)
                    || t.artist_line().to_lowercase().contains(&needle)
                    || t.album.as_ref().is_some_and(|a| a.name.to_lowercase().contains(&needle))
            })
            .cloned()
            .collect()
    };
    let shown: &[Track] = if needle.is_empty() { tracks } else { &filtered };
    let order = super::sorts::list_id(&app.page).and_then(|l| app.sorts.order(&l, shown));
    let number = |i: usize, t: &Track| is_album.then(|| t.track_nr.map_or(i + 1, |n| n as usize));
    let own = app.logged_in && c.owned && !is_album;
    let suggest = own && o.complete && !matches!(id, "LM" | "SE");
    list(ui, &rows, &app.liked, shown, order.as_deref(), !is_album, number, ListCtx { sel: &mut app.selection, page: &app.page, own, album_artists: if is_album { &c.artists } else { &[] } }, &mut app.row_drag, egui::Id::unique(("list", id)), acts);
    if more {
        widgets::skeleton_rows(ui, now, 3);
    }
    // Only your whole playlists: Liked Music and Episodes for later aren't ones to add to.
    if app.playlist_suggestions && suggest {
        super::suggested::section(app, ui, id, now);
    }
}

/// Whether every song of a fully loaded album or playlist is downloaded; worked out once
/// per list (its songs and the downloads folder) and kept until a download changes it.
fn all_downloaded(app: &mut App, id: &str) -> bool {
    use std::hash::{Hash, Hasher};
    let Some(o) = app.lists.get(id) else { return false };
    // Not while it loads or downloads: its files land one by one, and the run says how far it is.
    if app.lists.receiving(id) || app.lists.loading(id) || app.download_runs.iter().any(|r| r.key == id) {
        return false;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    crate::downloads::folder().hash(&mut h);
    crate::downloads::looks().hash(&mut h);
    o.c.tracks.iter().for_each(|t| t.id.hash(&mut h));
    let seen = h.finish();
    if let Some(&(s, all)) = app.all_downloaded.get(id)
        && s == seen
    {
        return all;
    }
    let all = !o.c.tracks.is_empty() && crate::downloads::all_listed(&o.c.tracks);
    app.all_downloaded.insert(id.to_owned(), (seen, all));
    all
}

/// The cover of an album or playlist being downloaded, from its kept copy or its card.
fn run_thumbs<'a>(app: &'a App, key: &str) -> &'a [crate::model::Thumb] {
    if let Some(o) = app.opened(key) {
        return &o.c.thumbs;
    }
    let lib = app.library.iter().flat_map(|l| l.playlists.iter().chain(&l.albums));
    lib.chain(app.sidebar_cache.iter().flatten())
        .find(|c| matches!(&c.target, Target::Album(id) | Target::Playlist(id) if id == key))
        .map_or(&[], |c| &c.thumbs)
}

/// A download of many songs in the Downloads page: its cover (veiled as it goes), its
/// name, how far it's got, and a button to cancel it. True when cancelled.
fn download_run(ui: &mut Ui, r: &crate::backend::DownloadRun, thumbs: &[crate::model::Thumb], width: f32) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 64.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, theme::corner(10.0), theme::glass(0.04));
    let img = Rect::from_min_size(rect.min + vec2(10.0, 10.0), Vec2::splat(44.0));
    if r.title.is_empty() {
        p.rect_filled(img, theme::thumb_radius(), theme::glass(0.07));
        widgets::icon_at(ui, img.center(), icon::DOWNLOAD, 20.0, theme::text_dim());
    } else {
        paint_cover(ui, img, thumbs, theme::thumb_radius(), 1.0);
        widgets::download_veil(ui, img, theme::thumb_radius(), &r.key);
    }
    let close = Rect::from_center_size(pos2(rect.right() - 26.0, rect.center().y), Vec2::splat(32.0));
    let x = img.right() + 14.0;
    let w = close.left() - 14.0 - x;
    let title = if r.title.is_empty() { tr!("ui-selected-songs") } else { &r.title };
    widgets::text_at(ui, pos2(x, rect.top() + 11.0), title, theme::semibold(14.0), theme::text(), w);
    widgets::text_at(ui, pos2(x, rect.top() + 30.0), &if r.cancelled { "Stopping\u{2026}".to_owned() } else { format!("{} of {} songs", r.done, r.total) }, theme::regular(12.5), theme::text_dim(), w);
    let bar = Rect::from_min_size(pos2(x, rect.bottom() - 12.0), vec2(w, 3.0));
    let f = theme::anim(ui.ctx(), ("download-run-bar", &r.key), r.done as f32 / r.total.max(1) as f32, 0.4);
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    p.rect_filled(bar, 1.5, theme::glass(0.1));
    p.rect_filled(Rect::from_min_size(bar.min, vec2(w * f, bar.height())), 1.5, accent);
    if r.cancelled {
        return false;
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(close));
    widgets::icon_button(&mut child, icon::X, 16.0, tr!("ui-cancel-download"), false).clicked()
}

// ------------------------------------------------------------------ artist

fn artist(app: &mut App, ui: &mut Ui, id: &str, now: f64) {
    if app.artist.as_ref().is_none_or(|a| a.id != id) {
        placeholder(app, ui, now, 2, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    let accent = app.accent_color();
    let subscribing = app.subscriptions.busy();
    let name = app.artist.as_ref().map(|a| a.name.clone()).unwrap_or_default();
    // The listener's signature service stands in for the name where it has one.
    let signature = app.signature_texture(ui.ctx(), &name);
    let Some(a) = &app.artist else { return };
    let top: Vec<&Track> = a.top.iter().filter(|t| rows.shows(t)).collect();
    // Videos stand in for Top songs on a channel with none shown (a user channel, a cover
    // artist), whose page would be empty without them; an artist's page has its songs.
    let videos: Vec<Card> = if top.is_empty() {
        a.videos.iter().filter(|c| !matches!(&c.target, Target::Song(t) if !rows.shows(t))).cloned().collect()
    } else {
        Vec::new()
    };
    // Only a click needs an owned queue. Radio just needs the first playable song.
    let songs = || top.iter().copied().chain(videos.iter().filter_map(|c| match &c.target {
        Target::Song(t) => Some(t),
        _ => None,
    }));
    let queue = || songs().cloned().collect::<Vec<_>>();
    // The hero, full-bleed at the header aspect the artist pages use (about 1.93:1),
    // fading into the page at the bottom. YouTube's banner draws it — out to the
    // window's own edges: no gutter against the sidebar, none above or right.
    let w = ui.available_width();
    let screen = ui.ctx().input(|i| i.raw.screen_rect.unwrap_or(ui.clip_rect()));
    let screen_h = screen.height();
    let hero_h = (w / 1.93).clamp(240.0, (screen_h * 0.7).max(380.0));
    let (hero, _) = ui.allocate_exact_size(vec2(w, hero_h), Sense::hover());
    let clip = ui.clip_rect();
    // The scroll's clip already spans the panel — its left is the sidebar's own edge,
    // so crossing a page gutter again would paint over the sidebar — and on the
    // right the content's gutter (the set_max_width in `page`) sits inside it. The
    // title strip above is crossed.
    let bleed = Rect::from_min_max(pos2(clip.left(), hero.top() - (clip.top() - screen.top())), pos2(clip.right(), hero.bottom()));
    let outer = ui.clip_rect();
    ui.set_clip_rect(Rect::from_min_max(pos2(bleed.left(), screen.top()), pos2(bleed.right(), clip.bottom())));
    if let Some(t) = a.banner.iter().max_by_key(|t| t.width) {
        let img_ratio = if t.height > 0 { t.width as f32 / t.height as f32 } else { 16.0 / 9.0 };
        // Cover-fit: preserve aspect ratio without stretching; wider banners crop
        // symmetrically at the sides, taller ones keep the top band.
        let uv = banner_cover_uv(img_ratio, bleed.width() / bleed.height().max(1.0));
        ui.painter().rect_filled(bleed, 0.0, theme::glass(0.07));
        widgets::paint_remote(ui, &t.url, bleed, 0.0, uv, Color32::WHITE);
    } else {
        ui.painter().rect_filled(bleed, 0.0, theme::with_alpha(accent, 0.25));
    }
    // The banner melts into the page on every side — a header wash, not a photograph
    // pasted over it — and the name sits in the foot ramp's dark, where the old shade
    // used to cut the image off hard. The ramp takes the page's own colour at the
    // banner's foot: the playing cover's, so the blend follows the background's art
    // instead of sitting as a black band over it.
    let fy = ((bleed.bottom() - screen.top()) / screen_h).clamp(0.0, 1.0);
    widgets::melt_edges(ui, bleed, super::shell::page_line_color(app, fy), 110.0, 64.0, bleed.height() * 0.55);
    // The melt's own ramp lands a shade short of the page, leaving the banner's foot to
    // read as a line. A tight second pass takes the last stretch the rest of the way,
    // and a wash of the same colour bleeds below the edge, so the header marries the
    // background under it instead of ending against it.
    let foot = super::shell::page_line_color(app, fy);
    super::shell::vgradient(ui.painter(), Rect::from_min_max(pos2(bleed.left(), bleed.bottom() - 72.0), pos2(bleed.right(), bleed.bottom())), theme::with_alpha(foot, 0.0), foot);
    super::shell::vgradient(ui.painter(), Rect::from_min_max(pos2(bleed.left(), bleed.bottom()), pos2(bleed.right(), bleed.bottom() + 110.0)), foot, theme::with_alpha(foot, 0.0));
    let x = bleed.left() + PAGE_INSET as f32;
    // The buttons ride the banner's foot, centred on the page and cut exactly in half
    // by its bottom edge — half over the art, half over the melt — which leaves the art
    // above them to the name. The website's play circle in the accent, with the shuffle
    // and the subscribe at its sides as the player's own transparent circles — the
    // subscribe wearing the songs' star.
    let acts = &mut app.actions;
    let play_r = 32.0;
    let side_r = 22.0;
    let cy = bleed.bottom();
    let gap = play_r + side_r + 12.0;
    let cx = bleed.center().x;
    // The transparent discs take their colour from the art they sit on; the glyphs stay
    // white on the dark pages, the theme's own ink on light ones.
    let ink = if theme::light() { theme::text() } else { Color32::WHITE };
    let active = widgets::active_state(ui, &Target::Artist(id.to_owned()));
    let (play_glyph, play_name) = if active == Some(true) { (icon::PAUSE, "Pause") } else { (icon::PLAY, "Play") };
    let first = songs().next();
    let prect = Rect::from_center_size(pos2(cx, cy), Vec2::splat(play_r * 2.0));
    let presp = ui.interact(prect, egui::Id::unique(("artist-play", id)), Sense::click());
    let presp = widgets::named(presp, play_name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), presp.id.with("h"), presp.hovered(), 0.15);
    let pr = prect.shrink(if presp.is_pointer_button_down_on() { 1.0 } else { 0.0 });
    ui.painter().circle_filled(pr.center(), pr.width() / 2.0, theme::lerp_color(accent, Color32::WHITE, 0.1 * h));
    widgets::icon_at(ui, pr.center(), play_glyph, 26.0, Color32::WHITE);
    if presp.clicked() {
        if active.is_some() {
            acts.push(Action::TogglePlay);
        } else if first.is_some() {
            // All of it from the top.
            acts.push(Action::Play(queue(), 0));
        }
    }
    let srect = Rect::from_center_size(pos2(cx - gap, cy), Vec2::splat(side_r * 2.0));
    let sresp = ui.interact(srect, egui::Id::unique(("artist-shuffle", id)), Sense::click());
    let sresp = widgets::named(sresp, tr!("ui-shuffle")).on_hover_cursor(egui::CursorIcon::PointingHand);
    let sh = theme::anim_bool(ui.ctx(), sresp.id.with("h"), sresp.hovered(), 0.15);
    let sr = srect.shrink(if sresp.is_pointer_button_down_on() { 1.0 } else { 0.0 });
    if sh > 0.0 {
        ui.painter().circle_filled(sr.center(), sr.width() / 2.0 + 1.5 * sh, theme::glass(0.1 * sh));
    }
    widgets::icon_at(ui, sr.center(), icon::SHUFFLE, 17.0, ink);
    if sresp.clicked() && first.is_some() {
        let mut t = queue();
        super::shuffle(&mut t);
        acts.push(Action::Play(t, 0));
    }
    // The subscribe, the songs' star over the transparent disc: filled in the cover's
    // accent while subscribed, with the little pop the player bar's star turns with.
    if a.channel_id.is_some() {
        let rect = Rect::from_center_size(pos2(cx + gap, cy), Vec2::splat(side_r * 2.0));
        ui.add_enabled_ui(!subscribing, |ui| {
            let resp = ui.interact(rect, egui::Id::unique(("artist-sub", id)), Sense::click());
            let resp = widgets::named(resp, if a.subscribed { tr!("ui-subscribed") } else { tr!("ui-subscribe") }).on_hover_cursor(egui::CursorIcon::PointingHand);
            let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
            let pop = theme::anim_bool(ui.ctx(), egui::Id::unique(("artist-subbed", id)), a.subscribed, 0.3);
            let r = rect.shrink(if resp.is_pointer_button_down_on() { 1.0 } else { 0.0 });
            if h > 0.0 {
                ui.painter().circle_filled(r.center(), r.width() / 2.0 + 1.5 * h, theme::glass(0.1 * h));
            }
            let size = 16.0 * (1.0 + 0.25 * (pop * std::f32::consts::PI).sin());
            super::glyphs::draw(ui, r.center(), size, super::glyphs::STAR, ink);
            if pop > 0.0 {
                super::glyphs::draw(ui, r.center(), size, super::glyphs::STAR_FILLED, theme::with_alpha(accent, pop));
            }
            if resp.clicked() {
                acts.push(Action::Subscribe(!a.subscribed));
            }
        });
    }
    // With the buttons out of the art, the name and its subscriber count settle toward
    // the foot's own inset, clear of the circles riding the edge.
    let base = pos2(x, bleed.bottom() - 26.0);
    match &signature {
        // The artist's own hand, credited above it the way a page signs itself off.
        Some(tex) => {
            let tex_size = tex.size_vec2();
            let aspect = tex_size.x / tex_size.y.max(1.0);
            let mut size = vec2(96.0 * aspect, 96.0);
            let max_w = (w * 0.42).min(340.0);
            if size.x > max_w {
                size = vec2(max_w, max_w / aspect);
            }
            let rect = Rect::from_min_size(pos2(base.x, base.y - 40.0 - size.y), size);
            ui.painter().text(pos2(base.x, rect.top() - 8.0), Align2::LEFT_BOTTOM, format!("Signed by {name}"), theme::regular(12.0), Color32::from_white_alpha(199));
            let tex = egui::load::SizedTexture::from_handle(tex);
            egui::Image::from_texture(tex).uv(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))).paint_at(ui, rect);
        }
        None => {
            ui.painter().text(base - vec2(0.0, 44.0), Align2::LEFT_BOTTOM, &name, theme::bold(58.0), Color32::WHITE);
        }
    }
    let numbers: Vec<String> = [
        a.subscribers.map(|s| tr!("status-subscribers", count = s, shown = crate::i18n::count(s))),
        a.monthly_audience.map(|m| tr!("status-monthly-audience", count = m, shown = crate::i18n::count(m))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !numbers.is_empty() {
        ui.painter().text(base - vec2(0.0, 18.0), Align2::LEFT_BOTTOM, numbers.join(" • "), theme::regular(14.0), theme::text_dim());
    }
    // The radio, pinned to the image's bottom-right edge where the website keeps its
    // corner button. The About card stacks above it, ending short of it.
    let mut radio_top = None;
    if let Some(first) = first {
        let text = ui.painter().layout_no_wrap(tr!("ui-radio").to_owned(), theme::semibold(14.0), Color32::PLACEHOLDER);
        let rw = text.size().x + 24.0 + 36.0;
        let rect = Rect::from_min_size(pos2(bleed.right() - PAGE_INSET as f32 - rw, bleed.bottom() - 24.0 - 38.0), vec2(rw, 38.0));
        if widgets::pill_at(ui, rect, "artist-radio", tr!("ui-radio"), Some(icon::RADIO), false).clicked() {
            acts.push(Action::Radio(first.clone()));
        }
        radio_top = Some(rect.top());
    }
    // The About, stacked over the radio in the banner's bottom-right corner: a few rows
    // ending in an ellipsis, the whole card — sized to its text, no pane above the rows
    // for the hover to light up — a click into the full text (with the channel's
    // picture) that used to close the page.
    if let Some(d) = a.description.as_deref().filter(|d| !d.trim().is_empty())
        && bleed.width() >= 640.0
    {
        let aw = (bleed.width() * 0.26).clamp(220.0, 340.0);
        // Without Wikipedia's credit line, whose addresses opening the card would cut
        // mid-way; the dialog the card opens shows it with its links.
        let (about, _) = widgets::split_credit(d.trim());
        let full = widgets::galley_wrapped(ui, about, theme::regular(14.0), theme::with_alpha(Color32::WHITE, 0.88), aw, usize::MAX);
        let g = widgets::galley_wrapped(ui, about, theme::regular(14.0), theme::with_alpha(Color32::WHITE, 0.88), aw, 4);
        let g_size = g.size().y;
        // "More" only says something when rows were actually cut.
        let cut = full.size().y > g_size + 1.0;
        let block_h = 24.0 + g_size + if cut { 30.0 } else { 0.0 };
        // The card sits on the radio's head (the foot ramp's own inset where the radio
        // isn't), right-flush with it, and stays clear of the name running the left
        // flank at the same height.
        let abottom = radio_top.map_or(bleed.bottom() - 24.0, |t| t - 12.0);
        let aright = bleed.right() - PAGE_INSET as f32;
        let aleft = aright - aw;
        let name_w = ui.painter().layout_no_wrap(name.clone(), theme::bold(58.0), Color32::PLACEHOLDER).size().x;
        if aleft > x + name_w + 30.0 {
            let arect = Rect::from_min_max(pos2(aleft, (abottom - block_h).max(bleed.top() + 56.0)), pos2(aright, abottom));
            let resp = widgets::named(ui.interact(arect, egui::Id::unique(("artist-about", id)), Sense::click()), "About this artist")
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
            if h > 0.0 {
                ui.painter().rect_filled(arect, 14.0, theme::glass(0.12 * h));
            }
            // The card is its text: the ABOUT header at the top, the rows under it, the
            // More that opens it all at the foot.
            let ty = (arect.bottom() - block_h).max(arect.top());
            ui.painter().text(pos2(arect.left(), ty), Align2::LEFT_TOP, "ABOUT", theme::semibold(11.5), theme::with_alpha(Color32::WHITE, 0.72));
            ui.painter().galley(pos2(arect.left(), ty + 24.0), g, Color32::PLACEHOLDER);
            if cut {
                ui.painter().text(pos2(arect.left(), ty + 24.0 + g_size + 12.0), Align2::LEFT_TOP, tr!("player-more"), theme::semibold(13.5), theme::with_alpha(Color32::WHITE, 0.85));
            }
            if resp.clicked() {
                // The picture rides along when the channel has one (the microformat's);
                // without it the card still opens — the description is the point.
                let avatar = crate::model::pick(&a.avatar, 120).map(str::to_owned);
                app.dialog = Some(Dialog::ArtistAbout { name: name.clone(), description: d.trim().to_owned(), avatar, subscribers: a.subscribers });
            }
        }
    }
    ui.set_clip_rect(outer);
    // An artist of your uploads: all your songs by them, as on the website.
    let uploaded = crate::ytm::uploaded(id);
    if !top.is_empty() {
        ui.add_space(26.0);
        ui.horizontal(|ui| {
            // The website's heading: the arrow after the title opens what the Show all
            // pill listed, and the title clicks with it. With a "Top songs" playlist
            // behind the shelf it opens; without one, the shelf page stands in and
            // lists everything the page holds.
            if widgets::heading_link(ui, if uploaded { tr!("nav-songs") } else { tr!("nav-top-songs") }, theme::bold(24.0)) {
                match a.top_playlist.clone() {
                    Some(pl) => acts.push(Action::Open(Target::Playlist(pl))),
                    None => acts.push(Action::Go(Page::ArtistShelf { artist: id.to_owned(), title: super::SONGS_SHELF.to_owned() })),
                }
            }
        });
        ui.add_space(12.0);
        // They can be dragged onto a playlist in the sidebar.
        let drag = &mut app.row_drag;
        let list = egui::Id::unique(("artist-top", id));
        let dur_w = widgets::list_dur_w(top.iter().copied().take(if uploaded { top.len() } else { 5 }));
        for (i, t) in top.iter().enumerate().take(if uploaded { top.len() } else { 5 }) {
            // Its own scope, so a picked-up row dims alone.
            ui.push_id(i, |ui| {
                row_drag::grip(ui, drag, list, i, t);
                let o = RowOpts { dur_w, ..rows.opts(&app.liked, t, None, true) };
                let resp = track_row(ui, t, &o, acts);
                if widgets::row_activated(ui, &resp, rows.transfer_pick) {
                    acts.push(rows.play(Action::Play(queue(), i)));
                }
            });
        }
        row_drag::carry(ui, drag, list);
    }
    // Albums and singles keep their own shelves now, each with its Show all into the
    // artist's full discography for that kind of release.
    card_row_all(ui, &format!("a-albums-{id}"), tr!("nav-albums"), &a.albums, a.albums_more.is_some(), acts, || Action::Go(Page::ArtistShelf { artist: id.to_owned(), title: tr!("nav-albums").to_owned() }));
    card_row_all(ui, &format!("a-singles-{id}"), "Singles", &a.singles, a.singles_more.is_some(), acts, || Action::Go(Page::ArtistShelf { artist: id.to_owned(), title: super::SINGLES_SHELF.to_owned() }));
    if !videos.is_empty() {
        card_row(ui, &format!("a-videos-{id}"), tr!("nav-videos"), &videos, acts);
    }
    // Their songs you've saved, less those hidden as explicit.
    let library: Vec<Card> = a.library.iter().filter(|c| !matches!(&c.target, Target::Song(t) if !rows.shows(t))).cloned().collect();
    if !library.is_empty() {
        card_row(ui, &format!("a-lib-{id}"), tr!("nav-from-library"), &library, acts);
        // All of them as one queue: the cards only play one each, and the shelf only has
        // some of them. Without the list they're on, the shelf's.
        let songs: Vec<Track> = library.iter().filter_map(|c| if let Target::Song(t) = &c.target { Some(t.clone()) } else { None }).collect();
        if !songs.is_empty() {
            ui.push_id(("a-lib-play", id), |ui| ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let list = a.library_list.clone().map(Target::Playlist);
                if pill(ui, tr!("ui-play"), Some(icon::PLAY), false).clicked() {
                    acts.push(list.clone().map_or_else(|| Action::Play(songs.clone(), 0), |l| Action::PlayCollection(l, false)));
                }
                if pill(ui, tr!("ui-shuffle"), Some(icon::SHUFFLE), false).clicked() {
                    // The fork has no Shuffle action: its shuffle is the shuffled queue.
                    acts.push(list.clone().map_or_else(
                        || {
                            let mut t = songs.clone();
                            super::shuffle(&mut t);
                            Action::Play(t, 0)
                        },
                        |l| Action::PlayCollection(l, true),
                    ));
                }
                if let Some(list) = list
                    && pill(ui, tr!("nav-show-all"), None, false).clicked()
                {
                    acts.push(Action::Open(list));
                }
            }));
        }
    }
    card_row(ui, &format!("a-pl-{id}"), tr!("nav-featured-on"), &a.playlists, acts);
    card_row(ui, &format!("a-sim-{id}"), tr!("nav-similar-artists"), &a.similar, acts);
}

/// An artist shelf with everything on it (a Show all): the artist's releases for one
/// kind (`cards`), or every song the page listed (`tracks`). The cards open like any
/// shelf's; the songs play in order, like a playlist's rows do.
fn artist_shelf(app: &mut App, ui: &mut Ui, artist: &str, title: &str, now: f64) {
    let Some(s) = app.shelf.as_ref().filter(|s| s.key == (artist.to_owned(), title.to_owned())) else {
        placeholder(app, ui, now, 1, CARD);
        return;
    };
    if s.loading && s.cards.is_empty() && s.tracks.is_none() {
        placeholder(app, ui, now, 1, CARD);
        return;
    }
    let rows = Rows::new(app, now);
    let acts = &mut app.actions;
    ui.add_space(6.0);
    // The header: the shelf's name over the artist, whose name goes back to their page.
    ui.label(RichText::new(s.title.to_uppercase()).font(theme::semibold(12.0)).color(theme::text_dim()));
    let (name_rect, name_r) = ui.allocate_exact_size(vec2(ui.available_width().min(560.0), 46.0), Sense::click());
    ui.painter().text(name_rect.left_center(), Align2::LEFT_CENTER, &s.artist_name, theme::bold(40.0), theme::text());
    if name_r.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if name_r.clicked() {
        acts.push(Action::Go(Page::Artist(artist.to_owned())));
    }
    let (count, songs) = match &s.tracks {
        Some(t) => (format!("{} songs", t.len()), true),
        None => (format!("{} releases", s.cards.len()), false),
    };
    ui.label(RichText::new(count).font(theme::regular(13.5)).color(theme::text_faint()));
    ui.add_space(16.0);
    if songs {
        let Some(tracks) = &s.tracks else { return };
        if !tracks.is_empty() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if pill(ui, tr!("ui-play"), Some(icon::PLAY), true).clicked() {
                    acts.push(Action::Play(tracks.clone(), 0));
                }
                if pill(ui, tr!("ui-shuffle"), Some(icon::SHUFFLE), false).clicked() {
                    let mut t = tracks.clone();
                    super::shuffle(&mut t);
                    acts.push(Action::Play(t, 0));
                }
            });
            ui.add_space(14.0);
        }
        let liked = &app.liked;
        let plain = |_: usize, _: &Track| None;
        let mut sel = std::mem::take(&mut app.selection);
        let page = app.page.clone();
        let cx = ListCtx { sel: &mut sel, page: &page, own: false, album_artists: &[] };
        let clicked = list(ui, &rows, liked, tracks, None, true, plain, cx, &mut app.row_drag, egui::Id::unique(("shelf", app.page.clone())), acts);
        app.selection = sel;
        let _ = clicked;
    } else if !s.cards.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(20.0, 22.0);
            for c in &s.cards {
                card(ui, c, CARD, false, None, acts);
            }
        });
    }
    if s.loading {
        ui.add_space(10.0);
        ui.spinner();
    }
}

// ------------------------------------------------------------------ library

fn library(app: &mut App, ui: &mut Ui, tab: LibTab, now: f64) {
    page_title(ui, tr!("nav-library"));
    // The Uploads tab holds this computer's songs too, below the account's: it opens
    // signed out, with its upload half asking for a sign-in.
    if !app.logged_in && tab != LibTab::Uploads {
        ui.add_space(10.0);
        ui.label(RichText::new(tr!("nav-library-sign-in")).color(theme::text_dim()));
        ui.add_space(12.0);
        if pill(ui, tr!("settings-sign-in-with-google"), Some(icon::CIRCLE_USER), true).clicked() {
            app.start_sign_in(ui.ctx());
        }
        return;
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let podcasts = app.show_podcasts;
        for (t, label) in [(LibTab::Playlists, "Playlists"), (LibTab::Saved, "Songs"), (LibTab::Songs, "Liked songs"), (LibTab::Albums, "Albums"), (LibTab::Artists, "Artists"), (LibTab::Podcasts, "Podcasts"), (LibTab::History, "History"), (LibTab::Uploads, "Uploads")].into_iter().filter(|(t, _)| podcasts || *t != LibTab::Podcasts) {
            if chip(ui, label, tab == t).clicked() {
                // Tabs swap in place (no history entry); the current one refreshes.
                if tab == t {
                    app.refresh();
                } else {
                    app.page = Page::Library(t);
                    app.page_loaded();
                }
            }
        }
    });
    ui.add_space(12.0);
    // `pinned`: on Library › Playlists, where playlists are pinned.
    let grid = |ui: &mut Ui, cards: &[Card], order: &[usize], pinned: Option<&[String]>, acts: &mut Vec<Action>| {
        let g = arrive::group(ui, "library-grid");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(20.0, 22.0);
            for (k, &i) in order.iter().enumerate() {
                let pin = pinned.map(|p| matches!(&cards[i].target, Target::Playlist(id) if p.contains(id)));
                arrive::item(ui, g, k, 16.0, |ui| card(ui, &cards[i], CARD, false, pin, acts));
            }
        });
    };
    let rows = Rows::new(app, now);
    let plain = |_: usize, _: &Track| None;
    match tab {
        LibTab::History => {
            if app.history.is_none() {
                placeholder(app, ui, now, 1, 48.0);
                return;
            }
            let Some(h) = &app.history else { return };
            ui.horizontal(|ui| {
                sort_pill(ui, &mut app.sorts, &app.page, false);
            });
            ui.add_space(10.0);
            let order = app.sorts.order("history", h);
            list(ui, &rows, &app.liked, h, order.as_deref(), true, plain, ListCtx { sel: &mut app.selection, page: &app.page, own: false, album_artists: &[] }, &mut app.row_drag, egui::Id::unique("history"), &mut app.actions);
        }
        LibTab::Uploads => uploads_tab(app, ui, now, &rows),
        // Liked Music, and the songs saved to the library: kept like any playlist.
        LibTab::Songs | LibTab::Saved => {
            let id = if tab == LibTab::Songs { super::LIKED_MUSIC } else { super::LIBRARY_SONGS };
            if app.opened(id).is_none() {
                placeholder(app, ui, now, 1, 48.0);
                return;
            }
            let more = app.receiving(id);
            // Play in arrival order until all the songs are here.
            app.sorts.hold(id, more);
            let Some(o) = app.lists.get(id) else { return };
            let liked = &o.c.tracks;
            if liked.is_empty() && !more {
                ui.add_space(20.0);
                ui.label(RichText::new("Nothing saved yet").color(theme::text_dim()));
            }
            if !liked.is_empty() {
                ui.horizontal(|ui| {
                    if pill(ui, tr!("ui-play"), Some(icon::PLAY), true).clicked() {
                        // All of it from the top, in the order it's sorted.
                        let plays = match app.sorts.sorted(id, liked) {
                            Some(o) => o.iter().map(|&i| liked[i].clone()).collect(),
                            None => liked.clone(),
                        };
                        app.actions.push(Action::Play(plays, 0));
                    }
                    if pill(ui, tr!("ui-shuffle"), Some(icon::SHUFFLE), false).clicked() {
                        let mut t = liked.clone();
                        super::shuffle(&mut t);
                        app.actions.push(Action::Play(t, 0));
                    }
                    select_pill(ui, &mut app.selection, &app.page);
                    sort_pill(ui, &mut app.sorts, &app.page, more);
                });
                ui.add_space(10.0);
            }
            let order = app.sorts.order(id, liked);
            list(ui, &rows, &app.liked, liked, order.as_deref(), true, plain, ListCtx { sel: &mut app.selection, page: &app.page, own: false, album_artists: &[] }, &mut app.row_drag, egui::Id::unique("liked"), &mut app.actions);
            if more {
                widgets::skeleton_rows(ui, now, 3);
            }
        }
        _ => {
            if app.library.is_none() {
                placeholder(app, ui, now, 2, CARD);
                return;
            }
            let Some(lib) = &app.library else { return };
            if matches!(tab, LibTab::Playlists | LibTab::Albums | LibTab::Artists | LibTab::Podcasts) {
                ui.horizontal(|ui| {
                    sort_pill(ui, &mut app.sorts, &app.page, false);
                });
                ui.add_space(10.0);
            }
            match tab {
                LibTab::Playlists => {
                    if pill(ui, tr!("ui-new-playlist"), None, false).clicked() {
                        app.actions.push(Action::NewPlaylist(Vec::new()));
                    }
                    ui.add_space(14.0);
                    let pinned = app.pinned.as_slice();
                    let order = super::collections::pinned_first(pinned, &lib.playlists, app.sorts.cards("playlists", &lib.playlists));
                    grid(ui, &lib.playlists, &order, Some(pinned), &mut app.actions)
                }
                LibTab::Albums => {
                    // A part that didn't load is empty only for now, so it gets no message.
                    if lib.albums.is_empty() && !lib.albums_failed {
                        ui.add_space(20.0);
                        ui.label(RichText::new(tr!("nav-empty")).color(theme::text_dim()));
                    }
                    grid(ui, &lib.albums, &app.sorts.cards("albums", &lib.albums), None, &mut app.actions)
                }
                LibTab::Artists => {
                    if lib.artists.is_empty() && !lib.artists_failed {
                        ui.add_space(20.0);
                        ui.label(RichText::new(tr!("nav-empty")).color(theme::text_dim()));
                    }
                    grid(ui, &lib.artists, &app.sorts.cards("artists", &lib.artists), None, &mut app.actions)
                }
                LibTab::Podcasts => {
                    if lib.podcasts.is_empty() {
                        ui.add_space(20.0);
                        ui.label(RichText::new(tr!("nav-empty")).color(theme::text_dim()));
                    }
                    grid(ui, &lib.podcasts, &app.sorts.cards("podcasts", &lib.podcasts), None, &mut app.actions)
                }
                LibTab::Songs | LibTab::Saved | LibTab::History | LibTab::Uploads => unreachable!(),
            }
        }
    }
}

// ------------------------------------------------------------------ downloads

/// Library › Uploads: two ways to have songs of your own. Uploading puts them in the
/// account's cloud library — playable on any device, but YouTube Music converts what it
/// takes, so a FLAC doesn't stay lossless. Local music plays straight from this
/// computer, each file as it is.
fn uploads_tab(app: &mut App, ui: &mut Ui, now: f64, rows: &Rows) {
    let plain = |_: usize, _: &Track| None;
    ui.label(RichText::new("Upload to YouTube Music").font(theme::bold(15.0)).color(theme::text()));
    ui.add_space(4.0);
    ui.label(RichText::new("Songs go into the account's cloud library, playable on any device. YouTube Music converts what it takes — MP3, M4A, FLAC, OGG and WMA — so a FLAC doesn't stay lossless.").font(theme::regular(13.0)).color(theme::text_dim()));
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        if pill(ui, "Upload to YouTube Music", Some(icon::UPLOAD), true).clicked() {
            app.pick_uploads(ui.ctx());
        }
        if app.uploads.as_ref().is_some_and(|u| !u.is_empty()) {
            if pill(ui, tr!("ui-shuffle"), Some(icon::SHUFFLE), false).clicked() {
                let mut t = app.uploads.clone().unwrap_or_default();
                super::shuffle(&mut t);
                app.actions.push(Action::Play(t, 0));
            }
            // Picked songs download together from the selection bar.
            select_pill(ui, &mut app.selection, &app.page);
        }
    });
    ui.add_space(12.0);
    if !app.logged_in {
        ui.label(RichText::new("Sign in to upload. Local music below works without an account.").font(theme::regular(13.0)).color(theme::text_dim()));
    } else if app.uploads.is_none() {
        placeholder(app, ui, now, 1, 48.0);
    } else if let Some(up) = &app.uploads {
        if up.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(tr!("nav-no-uploads")).color(theme::text_dim()));
        } else {
            ui.horizontal(|ui| {
                sort_pill(ui, &mut app.sorts, &app.page, false);
            });
            ui.add_space(10.0);
        }
        let order = app.sorts.order("uploads", up);
        list(ui, rows, &app.liked, up, order.as_deref(), true, plain, ListCtx { sel: &mut app.selection, page: &app.page, own: false, album_artists: &[] }, &mut app.row_drag, egui::Id::unique("uploads"), &mut app.actions);
    }
    ui.add_space(30.0);
    ui.label(RichText::new("Local music").font(theme::bold(15.0)).color(theme::text()));
    ui.add_space(4.0);
    ui.label(RichText::new("Songs from this computer, played straight from their files: nothing is uploaded, and a FLAC plays as the FLAC it is. Add files or a folder, or drop them anywhere on the window.").font(theme::regular(13.0)).color(theme::text_dim()));
    ui.add_space(10.0);
    let empty = app.local.is_empty();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        if pill(ui, "Add music", Some(icon::MUSIC), false).clicked() {
            app.pick_local(ui.ctx());
        }
        if pill(ui, "Add folder", Some(icon::FOLDER_OPEN), false).clicked() {
            app.pick_local_folder(ui.ctx());
        }
        if !empty {
            if pill(ui, tr!("ui-play"), Some(icon::PLAY), true).clicked() {
                // All of them from the top, in the order it's sorted.
                let plays = match app.sorts.sorted("local", &app.local) {
                    Some(o) => o.iter().map(|&i| app.local[i].clone()).collect(),
                    None => app.local.clone(),
                };
                app.actions.push(Action::Play(plays, 0));
            }
            if pill(ui, tr!("ui-shuffle"), Some(icon::SHUFFLE), false).clicked() {
                let mut t = app.local.clone();
                super::shuffle(&mut t);
                app.actions.push(Action::Play(t, 0));
            }
            sort_pill_list(ui, &mut app.sorts, &app.page, "local", false);
        }
    });
    ui.add_space(12.0);
    if empty {
        ui.label(RichText::new("No local music yet").color(theme::text_dim()));
        return;
    }
    let order = app.sorts.order("local", &app.local);
    // Its rows pick nothing: the Select bar belongs to the uploads above, whose rows
    // are a different list.
    let mut no_sel = Selection::default();
    list(ui, rows, &app.liked, &app.local, order.as_deref(), true, plain, ListCtx { sel: &mut no_sel, page: &app.page, own: false, album_artists: &[] }, &mut app.row_drag, egui::Id::unique("local"), &mut app.actions);
}

fn downloads(app: &mut App, ui: &mut Ui, now: f64) {
    page_title(ui, tr!("settings-downloads"));
    let Some(songs) = &app.downloads else { return };
    ui.add_space(4.0);
    ui.label(
        RichText::new(format!("{} songs \u{2022} {}", songs.len(), crate::downloads::folder().display()))
            .font(theme::regular(13.0))
            .color(theme::text_dim()),
    );
    // Runs side by side, as many to a line as fit at 280 wide or more.
    let mut cancel = None;
    let (gap, full) = (8.0, ui.available_width());
    let cols = (((full + gap) / (280.0 + gap)).floor() as usize).max(1);
    let w = (full - gap * (cols - 1) as f32) / cols as f32;
    for line in app.download_runs.chunks(cols) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for r in line {
                if download_run(ui, r, run_thumbs(app, &r.key), w) {
                    cancel = Some(r.key.clone());
                }
            }
        });
    }
    if let Some(key) = cancel {
        app.actions.push(Action::CancelDownload(key));
    }
    ui.add_space(12.0);
    if songs.is_empty() {
        ui.label(RichText::new("No downloads yet").font(theme::semibold(16.0)).color(theme::text()));
        ui.add_space(4.0);
        ui.label(
            RichText::new("Right-click a song and choose Download, or a whole album or playlist from its page, to keep it on this computer, playable offline.")
                .font(theme::regular(13.0))
                .color(theme::text_dim()),
        );
        ui.add_space(10.0);
        if pill(ui, tr!("nav-open-folder"), Some(icon::FOLDER_OPEN), false).clicked() {
            crate::downloads::open_folder();
        }
        return;
    }
    ui.horizontal(|ui| {
        if pill(ui, tr!("ui-play"), Some(icon::PLAY), true).clicked() {
            // All of them from the top, in the order they're sorted.
            let plays = match app.sorts.sorted("downloads", songs) {
                Some(o) => o.iter().map(|&i| songs[i].clone()).collect(),
                None => songs.clone(),
            };
            app.actions.push(Action::Play(plays, 0));
        }
        if pill(ui, tr!("ui-shuffle"), Some(icon::SHUFFLE), false).clicked() {
            let mut t = songs.clone();
            super::shuffle(&mut t);
            app.actions.push(Action::Play(t, 0));
        }
        if pill(ui, tr!("nav-open-folder"), Some(icon::FOLDER_OPEN), false).clicked() {
            crate::downloads::open_folder();
        }
        sort_pill(ui, &mut app.sorts, &app.page, false);
    });
    ui.add_space(12.0);
    let rows = Rows::new(app, now);
    let order = app.sorts.order("downloads", songs);
    list(ui, &rows, &app.liked, songs, order.as_deref(), true, |_, _| None, ListCtx { sel: &mut app.selection, page: &app.page, own: false, album_artists: &[] }, &mut app.row_drag, egui::Id::unique("downloads"), &mut app.actions);
}

// ------------------------------------------------------------------ settings

// ── Settings ─────────────────────────────────────────────────────────────

/// Settings' categories, listed in groups down the side of its sheet.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SettingsTab {
    Playback,
    Sources,
    Lyrics,
    Appearance,
    Mini,
    #[default]
    Account,
    PhoneConnect,
    Devices,
    Connections,
    Discord,
    General,
    Downloads,
    Shortcuts,
    Advanced,
    About,
}

/// What a category's row shows beside its name: one of the icon font's glyphs, or a Lucide
/// outline the font hasn't got.
enum TabIcon {
    Glyph(char),
    Path(&'static str),
}

/// Lucide 0.460's outlines (ISC, as the icon font), as path data in its 24-unit box.
mod tab_icons {
    pub const PAINTBRUSH: &str = "M14.622 17.897l-10.68-2.913M18.376 2.622a1 1 0 1 1 3.002 3.002L17.36 9.643a.5.5 0 0 0 0 .707l.944.944a2.41 2.41 0 0 1 0 3.408l-.944.944a.5.5 0 0 1-.707 0L8.354 7.348a.5.5 0 0 1 0-.707l.944-.944a2.41 2.41 0 0 1 3.408 0l.944.944a.5.5 0 0 0 .707 0zM9 8c-1.804 2.71-3.97 3.46-6.583 3.948a.507.507 0 0 0-.302.819l7.32 8.883a1 1 0 0 0 1.185.204C12.735 20.405 16 16.792 16 15";
    pub const GAMEPAD: &str = "M6 11h4M8 9v4M15 12h.01M18 10h.01M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z";
    pub const KEYBOARD: &str = "M10 8h.01M12 12h.01M14 8h.01M16 12h.01M18 8h.01M6 8h.01M7 16h10M8 12h.01M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2z";
    pub const WRENCH: &str = "M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z";
    pub const SMARTPHONE: &str = "M7 2h10a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2zM12 18h.01";
    pub const INFO: &str = "M2 12a10 10 0 1 0 20 0a10 10 0 1 0-20 0M12 16v-4M12 8h.01";
}

impl SettingsTab {
    /// In the order they're listed.
    pub(super) const ALL: [Self; 15] = [
        Self::Playback,
        Self::Sources,
        Self::Lyrics,
        Self::Appearance,
        Self::Mini,
        Self::Account,
        Self::PhoneConnect,
        Self::Devices,
        Self::Connections,
        Self::Discord,
        Self::General,
        Self::Downloads,
        Self::Shortcuts,
        Self::Advanced,
        Self::About,
    ];

    /// The categories under their group's heading.
    /// `PhoneConnect` and `Devices` stay inside the Settings modal as sub-pages opened from `Account`.
    fn groups() -> [(&'static str, &'static [Self]); 4] {
        use SettingsTab::*;
        [
            (tr!("settings-group-listening"), &[Playback, Sources, Lyrics]),
            (tr!("settings-group-look"), &[Appearance, Mini]),
            (tr!("settings-group-accounts"), &[Account, Connections, Discord]),
            (tr!("settings-group-app"), &[General, Downloads, Shortcuts, Advanced, About]),
        ]
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Playback => tr!("settings-playback"),
            Self::Sources => "Music sources",
            Self::Lyrics => tr!("settings-lyrics"),
            Self::Appearance => tr!("settings-appearance"),
            Self::Mini => tr!("settings-mini-player"),
            Self::Account => tr!("settings-account"),
            Self::PhoneConnect => "Connect to Phone",
            Self::Devices => "Device integration",
            Self::Connections => tr!("settings-connections"),
            // A name, as its own section has it.
            Self::Discord => "Discord",
            Self::General => tr!("settings-general"),
            Self::Downloads => tr!("settings-downloads"),
            Self::Shortcuts => tr!("settings-keyboard-shortcuts"),
            Self::Advanced => tr!("settings-advanced"),
            Self::About => tr!("settings-about"),
        }
    }

    fn icon(self) -> TabIcon {
        use TabIcon::{Glyph, Path};
        match self {
            Self::Playback => Glyph(icon::PLAY),
            Self::Sources => Glyph(icon::LIST_MUSIC),
            Self::Lyrics => Glyph(icon::MIC_VOCAL),
            Self::Appearance => Path(tab_icons::PAINTBRUSH),
            Self::Mini => Glyph(icon::PICTURE_IN_PICTURE),
            Self::Account => Glyph(icon::CIRCLE_USER),
            Self::PhoneConnect => Path(tab_icons::SMARTPHONE),
            Self::Devices => Glyph(icon::LINK),
            Self::Connections => Glyph(icon::LINK),
            Self::Discord => Path(tab_icons::GAMEPAD),
            Self::General => Glyph(icon::SETTINGS),
            Self::Downloads => Glyph(icon::DOWNLOAD),
            Self::Shortcuts => Path(tab_icons::KEYBOARD),
            Self::Advanced => Path(tab_icons::WRENCH),
            Self::About => Path(tab_icons::INFO),
        }
    }

    fn paint_icon(self, ui: &Ui, center: egui::Pos2, size: f32, color: Color32) {
        match self.icon() {
            TabIcon::Glyph(g) => widgets::icon_at(ui, center, g, size, color),
            TabIcon::Path(d) => super::vector::lucide(ui, d, center, size, color),
        }
    }
}

/// What Settings' search box is looking for, for the frame being drawn. Only Settings
/// sets it, so the rows and cards other pages borrow stay as they are.
#[derive(Default)]
struct SettingsFilter {
    words: Vec<String>,
    /// The section and category being drawn, which count as part of each row's text.
    section: String,
    tab: &'static str,
    /// What's shown so far, in this section and on the whole page.
    in_section: usize,
    total: usize,
}

thread_local! {
    static FILTER: std::cell::RefCell<SettingsFilter> = std::cell::RefCell::default();
}

fn settings_words(query: &str) -> Vec<String> {
    super::sorts::fold(query).split_whitespace().map(str::to_owned).collect()
}

/// Every word is in the text or section name, ignoring case and accents.
fn words_match(words: &[String], section: &str, text: &str) -> bool {
    let (section, text) = (super::sorts::fold(section), super::sorts::fold(text));
    words.iter().all(|w| section.contains(w.as_str()) || text.contains(w.as_str()))
}

pub(super) fn filtering() -> bool {
    FILTER.with_borrow(|f| !f.words.is_empty())
}

/// Whether what's looked for is in `text`, and it isn't counted as shown.
fn filter_hit(text: &str) -> bool {
    FILTER.with_borrow(|f| f.words.is_empty() || words_match(&f.words, &f.section, text))
}

/// Whether something described by `text` is shown. In a search it's counted, and set off
/// from what's above it, as the rows that would have gone between aren't there.
pub(super) fn filter_show(ui: &mut Ui, text: &str) -> bool {
    if !filtering() {
        return true;
    }
    if !filter_hit(text) {
        return false;
    }
    let first = FILTER.with_borrow_mut(|f| {
        f.in_section += 1;
        f.total += 1;
        f.in_section == 1
    });
    if !first {
        divider_line(ui);
    }
    true
}

/// A window narrower than this has Settings fill it, its categories a page of their own.
pub(super) const SETTINGS_NARROW: f32 = 860.0;
/// The sheet's largest size, for a big monitor.
const SETTINGS_MAX: Vec2 = vec2(1180.0, 860.0);
const SETTINGS_NAV: f32 = 236.0;
const SETTINGS_HEAD: f32 = 56.0;
const SETTINGS_COLUMN: f32 = 760.0;
const SETTINGS_SEARCH_H: f32 = 34.0;

/// Settings, as a sheet over the app: its categories down the side and the one picked
/// beside them. `region`: the window above the player bar, which stays usable under it.
pub(super) fn settings_sheet(app: &mut App, ctx: &egui::Context, region: Rect) {
    // Faded linearly: eased, it would hang on screen most of the way out.
    let e = theme::anim_bool_linear(ctx, "settings-sheet", app.settings_open, 0.16);
    if e <= 0.001 {
        // Shut, a narrow window starts at the list of categories again — but a request
        // still pending keeps the category it came with: clearing here would take it
        // before the sheet ever showed it.
        if !app.settings_open {
            app.settings_page = false;
        }
        return;
    }
    let words = settings_words(&app.settings_search);
    FILTER.set(SettingsFilter { words, ..Default::default() });
    let narrow = region.width() < SETTINGS_NARROW;
    // Clear of the window's own buttons, which stay over it.
    let top = if super::titlebar::custom() || cfg!(target_os = "macos") { 44.0 } else { 16.0 };
    let sheet = if narrow {
        region.with_min_y(region.top() + top)
    } else {
        let room = Rect::from_min_max(pos2(region.left() + 32.0, region.top() + top), pos2(region.right() - 32.0, region.bottom() - 20.0));
        Rect::from_center_size(room.center(), room.size().min(SETTINGS_MAX))
    };
    let sheet = sheet.translate(vec2(0.0, (1.0 - theme::ease_out(e)) * 14.0));
    // Over the queue, when it floats over the page too.
    let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("settings-sheet"));
    ctx.move_to_top(layer);
    // The sheet stops above the player bar so the bar stays usable, but its scrim covers the
    // whole window so the bar does not remain visually bright under Settings.
    ctx.layer_painter(layer).rect_filled(ctx.content_rect(), 0.0, theme::shade(0.45 * e));
    egui::Area::new(egui::Id::unique("settings-sheet")).order(egui::Order::Middle).fixed_pos(region.min).constrain(false).show(ctx, |ui| {
        ui.set_clip_rect(region);
        // The app shows through, dimmed, and a click on it closes Settings.
        let scrim = ui.allocate_rect(region, Sense::click());
        super::titlebar::drag_area(ui, Rect::from_min_size(region.min, vec2(region.width(), top)), "settings-scrim");
        ui.multiply_opacity(e);
        // Frosted glass, the dialogs' and palette's material: the dimmed app behind the
        // sheet reads through it as coloured light, and the fade rides ui.opacity() into
        // both the GPU composite and the fallback film.
        let radius = (crate::theme::panel_radius() as f32 + 2.0).min(20.0);
        glass::paint(ui, sheet, &glass::Material::dialog(glass::ambient(ctx)));
        // Clicks on the sheet are its own.
        ui.interact(sheet, ui.scope_id().with("sheet"), Sense::click());
        let line = egui::Stroke::new(1.0, theme::glass(0.07));
        if narrow {
            settings_header(app, ui, Rect::from_min_size(sheet.min, vec2(sheet.width(), SETTINGS_HEAD)), true);
            ui.painter().hline(sheet.x_range(), sheet.top() + SETTINGS_HEAD, line);
            let below = sheet.with_min_y(sheet.top() + SETTINGS_HEAD + 1.0);
            if app.settings_page && !filtering() {
                settings_body(app, ui, below);
            } else {
                let mut search = ui.new_child(egui::UiBuilder::new().max_rect(below.shrink2(vec2(16.0, 12.0))).layout(egui::Layout::top_down(egui::Align::Min)));
                settings_search(app, &mut search);
                let rest = below.with_min_y(search.min_rect().bottom() + 6.0);
                if filtering() {
                    settings_body(app, ui, rest);
                } else {
                    settings_nav(app, &mut ui.new_child(egui::UiBuilder::new().max_rect(rest.shrink2(vec2(10.0, 0.0)))), true);
                }
            }
        } else {
            let nav = sheet.with_max_x(sheet.left() + SETTINGS_NAV);
            let rr = egui::CornerRadius { nw: radius as u8, sw: radius as u8, ne: 0, se: 0 };
            ui.painter().rect_filled(nav, rr, theme::glass(0.03));
            ui.painter().vline(nav.right(), nav.y_range(), line);
            let mut side = ui.new_child(egui::UiBuilder::new().max_rect(nav.shrink2(vec2(12.0, 14.0))).layout(egui::Layout::top_down(egui::Align::Min)));
            settings_search(app, &mut side);
            side.add_space(6.0);
            settings_nav(app, &mut side, false);
            let main = sheet.with_min_x(nav.right() + 1.0);
            settings_header(app, ui, Rect::from_min_size(main.min, vec2(main.width(), SETTINGS_HEAD)), false);
            ui.painter().hline(main.x_range(), main.top() + SETTINGS_HEAD, line);
            settings_body(app, ui, main.with_min_y(main.top() + SETTINGS_HEAD + 1.0));
        }
        if scrim.clicked() {
            app.settings_open = false;
        }
    });
    FILTER.take();
}

/// Above what's on show: where it is, and what closes it. A restart that settings changed
/// here are waiting on is a button in it, so nothing on the page moves for it.
fn settings_header(app: &mut App, ui: &mut Ui, rect: Rect, narrow: bool) {
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(if narrow { 10.0 } else { 24.0 }, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let page = if filtering() { tr!("settings-search-results") } else { app.settings_tab.label() };
    if !narrow {
        row.label(RichText::new(tr!("settings-title")).font(theme::regular(14.5)).color(theme::text_dim()));
        widgets::icon_at(&row, pos2(row.cursor().left() + 11.0, rect.center().y), icon::CHEVRON_RIGHT, 14.0, theme::text_faint());
        row.add_space(22.0);
        row.label(RichText::new(page).font(theme::semibold(14.5)).color(theme::text()));
    } else if app.settings_page && !filtering() {
        if widgets::icon_button(&mut row, icon::CHEVRON_LEFT, 18.0, tr!("nav-back"), false).clicked() {
            app.settings_page = false;
        }
        row.label(RichText::new(page).font(theme::bold(17.0)).color(theme::text()));
    } else {
        row.add_space(6.0);
        row.label(RichText::new(tr!("settings-title")).font(theme::bold(19.0)).color(theme::text()));
    }
    row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if widgets::icon_button(ui, icon::X, 16.0, tr!("ui-close"), false).clicked() {
            app.settings_open = false;
        }
        let why = restart_reasons(app);
        if !why.is_empty() {
            ui.add_space(6.0);
            if pill(ui, tr!("settings-restart-to-apply"), None, true).on_hover_text(why.join("\n\n")).clicked() {
                app.restart(ui.ctx());
            }
        }
    });
}

/// What's been changed that only takes effect from the next start, as each one says it.
fn restart_reasons(app: &App) -> Vec<&'static str> {
    use super::mini;
    use crate::renderer::{self, Renderer};
    let dir = app.backend.data_dir();
    let opengl = renderer::active() == Renderer::OpenGl;
    let mut why = Vec::new();
    if crate::i18n::resolve(app.language.as_deref()) != crate::i18n::current() {
        why.push(tr!("settings-language-restart-desc"));
    }
    // A Wayland window can only be minimized, and can't bring itself back: from the next
    // start the app opens an X11 window instead while this is on.
    if app.close_to_tray && crate::wayland_window() {
        why.push("On Wayland the window can only hide in the tray and come back after a restart. Until then × minimizes it.");
    }
    if cfg!(target_os = "linux") && super::titlebar::Choice::load(dir).own_here() != super::titlebar::custom() && std::env::var_os("YTM_NATIVE_TITLEBAR").is_none() {
        why.push(tr!("settings-title-bar-restart-desc"));
    }
    if app.wgpu_renderer != (renderer::active() == Renderer::Wgpu) {
        why.push(tr!("settings-renderer-restart-desc"));
    }
    // The window type follows from the next start (Close to tray's covers it on).
    if crate::wayland_session() && app.mini_x11 == crate::wayland_window() && !app.close_to_tray {
        why.push(tr!("settings-keep-on-top-wayland-restart-desc"));
    }
    if opengl && mini::pill_saved(dir) != mini::pill_active() {
        why.push(tr!("settings-pill-mini-player-restart-desc"));
    }
    if app.proxy_saved != *crate::proxy::active() {
        why.push(tr!("settings-proxy-restart-desc"));
    }
    why
}

/// The settings on show, in a column down the middle of `rect`; in a search, every one
/// that matches.
fn settings_body(app: &mut App, ui: &mut Ui, rect: Rect) {
    let mut area = egui::ScrollArea::vertical().id_salt(("settings", if filtering() { None } else { Some(app.settings_tab.label()) })).auto_shrink(false);
    // Dev hook: YTM_SCROLL=<px> pins the page scroll, for screenshots of lower sections.
    if let Some(y) = super::dev_var("YTM_SCROLL").and_then(|v| v.parse::<f32>().ok()) {
        area = area.vertical_scroll_offset(y);
    }
    let mut column = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    column.set_clip_rect(rect.intersect(ui.clip_rect()));
    area.show_viewport(&mut column, |ui, viewport| {
        let w = ui.available_width();
        let col = (w - 48.0).clamp(0.0, SETTINGS_COLUMN);
        let side = ((w - col) / 2.0).min(127.0) as i8;
        egui::Frame::new().inner_margin(egui::Margin { left: side, right: side, top: 0, bottom: 0 }).show(ui, |ui| {
            ui.set_width(col);
            if filtering() {
                // A search looks in every category, and what each one finds is drawn
                // without the rows that don't match.
                for tab in SettingsTab::ALL {
                    FILTER.with_borrow_mut(|f| f.tab = tab.label());
                    settings_tab(app, ui, tab);
                }
                if FILTER.with_borrow(|f| f.total == 0) {
                    ui.add_space(40.0);
                    ui.label(RichText::new(format!("No settings match \u{201c}{}\u{201d}.", app.settings_search.trim())).font(theme::regular(14.0)).color(theme::text_dim()));
                }
            } else {
                FILTER.with_borrow_mut(|f| f.tab = app.settings_tab.label());
                settings_tab(app, ui, app.settings_tab);
            }
            ui.add_space(32.0);
        });
        // A search's results follow what's typed.
        if !filtering() {
            // The space the room's own spacing takes counts too: a short page doesn't scroll.
            let h = ui.min_rect().height() + ui.spacing().item_spacing.y;
            let room = settle_room(ui.ctx(), viewport.bottom() - h, (viewport.height() - h).max(0.0), h);
            if room > 0.0 {
                ui.add_space(room);
            }
        }
    });
}

/// Empty room under the settings, `h` tall now, when a section folds away (Discord's,
/// switched off) while scrolled down: while the page shrinks, all the room it takes to
/// stay where it's scrolled to (`needed`), so the section folds up under the pointer
/// rather than pull the page down; then less and less, so the page glides to its end.
/// `fill`: what only fills out a page shorter than the window, which moves nothing, so
/// it isn't part of the glide.
fn settle_room(ctx: &egui::Context, needed: f32, fill: f32, h: f32) -> f32 {
    #[derive(Clone, Copy, Default)]
    struct Settle {
        h: f32,
        /// The room that keeps the page where it was, past `fill`.
        scroll: f32,
        since: f64,
    }
    const SECS: f64 = 0.45;
    let id = egui::Id::unique("settings-settle");
    let now = ctx.input(|i| i.time);
    let mut s = ctx.data(|d| d.get_temp::<Settle>(id)).unwrap_or_default();
    let needed = needed.max(0.0);
    if h < s.h - 0.5 {
        s.scroll = (needed - fill).max(0.0);
        s.since = now;
    }
    s.h = h;
    ctx.data_mut(|d| d.insert_temp(id, s));
    // Reduce motion lands every transition at once (theme's `speed` runs to zero), and
    // this glide runs on its own clock, so it does the same by hand: the settled padding.
    if theme::motion() <= 0.0 {
        return fill.min(needed);
    }
    let t = ((now - s.since) / SECS) as f32;
    // Scrolling back up meanwhile gives it back sooner.
    let room = (fill + s.scroll * (1.0 - theme::ease_in_out(t.clamp(0.0, 1.0)))).min(needed);
    if t < 1.0 && s.scroll > 0.0 {
        ctx.request_repaint();
    }
    room
}

/// Picking a category ends a search: it's where you were looking to go.
pub(super) fn settings_open(app: &mut App, tab: SettingsTab) {
    if tab == SettingsTab::PhoneConnect {
        app.connect.on_open_phone_page();
    }
    app.settings_tab = tab;
    app.settings_search.clear();
    app.settings_page = true;
}

fn settings_tab(app: &mut App, ui: &mut Ui, tab: SettingsTab) {
    match tab {
        SettingsTab::Playback => settings_playback(app, ui),
        SettingsTab::Sources => settings_sources(app, ui),
        SettingsTab::Lyrics => settings_lyrics(app, ui),
        SettingsTab::Appearance => {
            settings_appearance(app, ui);
            settings_artists(app, ui);
        }
        SettingsTab::Mini => settings_mini(app, ui),
        SettingsTab::Account => {
            settings_account(app, ui);
            settings_connections(app, ui);
            // Spotify, with the accounts it signs into: its transfer card and its
            // account row belong with the Google account above them.
            if filter_show(ui, "Import Spotify transfer Liked Songs playlists account") {
                super::transfer::settings_section(app, ui);
            }
        }
        SettingsTab::PhoneConnect if !filtering() => super::connect::phone_settings(app, ui),
        SettingsTab::PhoneConnect => {},
        SettingsTab::Devices if !filtering() => super::connect::devices_settings(app, ui),
        SettingsTab::Devices => {},
        // A Settings search already sees these controls under Account.
        SettingsTab::Connections if !filtering() => settings_connections(app, ui),
        SettingsTab::Connections => {},
        SettingsTab::Discord => super::presence::settings(app, ui),
        SettingsTab::General => {
            settings_language(app, ui);
            settings_community(ui);
            settings_home(app, ui);
            settings_window(app, ui);
        }
        SettingsTab::Downloads => settings_downloads(ui),
        SettingsTab::Shortcuts => {
            if filter_show(ui, "Keyboard shortcuts keys hotkeys shortcuts combo open settings") {
                super::keybinds::settings_section(app, ui);
            }
        }
        SettingsTab::Advanced => {
            settings_advanced(app, ui);
            settings_section(ui, tr!("settings-network"), None, None, |ui| network(app, ui));
            super::storage::settings_section(app, ui);
        }
        SettingsTab::About => {
            settings_updates(app, ui);
            // Last, as most apps keep it.
            settings_about(ui);
        }
    }
}

/// The categories under their groups' headings. `chevrons`: a narrow window's list, where
/// each one opens as a page of its own.
fn settings_nav(app: &mut App, ui: &mut Ui, chevrons: bool) {
    let accent = app.accent_color();
    let mut pick = None;
    egui::ScrollArea::vertical().id_salt("settings-nav").auto_shrink(false).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for (i, (group, tabs)) in SettingsTab::groups().into_iter().enumerate() {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), if i == 0 { 24.0 } else { 34.0 }), Sense::hover());
            ui.painter().text(pos2(rect.left() + 10.0, rect.bottom() - 7.0), Align2::LEFT_BOTTOM, group, theme::semibold(12.0), theme::text_faint());
            for &tab in tabs {
                let selected = !chevrons
                    && !filtering()
                    && (tab == app.settings_tab
                        || (tab == SettingsTab::Account
                            && matches!(app.settings_tab, SettingsTab::PhoneConnect | SettingsTab::Devices)));
                if settings_nav_row(ui, tab, selected, chevrons, accent).clicked() {
                    pick = Some(tab);
                }
            }
        }
        ui.add_space(10.0);
    });
    if let Some(t) = pick {
        settings_open(app, t);
    }
}

fn settings_nav_row(ui: &mut Ui, tab: SettingsTab, selected: bool, chevron: bool, accent: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), if chevron { 44.0 } else { 32.0 }), Sense::click());
    let resp = widgets::named(resp, tab.label()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    let s = theme::anim_bool(ui.ctx(), resp.id.with("s"), selected, 0.15);
    if h + s > 0.0 {
        ui.painter().rect_filled(rect, theme::corner(8.0), theme::glass(0.05 * h + 0.09 * s));
    }
    let color = theme::lerp_color(theme::text_dim(), theme::text(), h.max(s));
    tab.paint_icon(ui, pos2(rect.left() + 20.0, rect.center().y), 16.0, theme::lerp_color(color, accent, s));
    let label = ui.painter().with_clip_rect(rect.shrink(2.0).intersect(ui.clip_rect()));
    label.text(pos2(rect.left() + 40.0, rect.center().y), Align2::LEFT_CENTER, tab.label(), theme::semibold(13.5), color);
    if chevron {
        widgets::icon_at(ui, pos2(rect.right() - 16.0, rect.center().y), icon::CHEVRON_RIGHT, 15.0, theme::text_faint());
    }
    resp
}

/// The search box: while it has words, only the rows they match stay up.
fn settings_search(app: &mut App, ui: &mut Ui) {
    let (rect, field) = ui.allocate_exact_size(vec2(ui.available_width(), SETTINGS_SEARCH_H), Sense::click());
    let field = field.on_hover_cursor(egui::CursorIcon::Text);
    ui.painter().rect_filled(rect, theme::corner(9.0), theme::glass(0.07));
    widgets::icon_at(ui, pos2(rect.left() + 16.0, rect.center().y), icon::SEARCH, 14.0, theme::text_dim());
    let clearable = !app.settings_search.is_empty();
    let end = rect.right() - if clearable { 32.0 } else { 34.0 };
    let inner = Rect::from_min_max(pos2(rect.left() + 31.0, rect.top() + 3.0), pos2(end, rect.bottom() - 3.0));
    let edit = ui.put(
        inner,
        egui::TextEdit::singleline(&mut app.settings_search)
            .id(egui::Id::unique("settings-search"))
            .hint_text(widgets::ui_text(tr!("settings-search-box"), theme::regular(13.5), theme::text_faint()))
            .font(theme::regular(13.5))
            .frame(egui::Frame::NONE)
            .align(Align2::LEFT_CENTER)
            .desired_width(inner.width()),
    );
    if clearable {
        let x = Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), Vec2::splat(24.0));
        let resp = widgets::named(ui.interact(x, ui.scope_id().with("settings-clear"), Sense::click()), "Clear").on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
        if h > 0.0 {
            ui.painter().circle_filled(x.center(), 12.0, theme::glass(0.10 * h));
        }
        widgets::icon_at(ui, x.center(), icon::X, 13.0, theme::lerp_color(theme::text_dim(), theme::text(), h));
        if resp.clicked() {
            app.settings_search.clear();
            edit.request_focus();
        }
    } else if !edit.has_focus() {
        // `/` goes to the search box, as on the web.
        let key = Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), vec2(18.0, 18.0));
        ui.painter().rect_stroke(key, theme::corner(4.0), egui::Stroke::new(1.0, theme::glass(0.16)), egui::StrokeKind::Inside);
        ui.painter().text(key.center(), Align2::CENTER_CENTER, "/", theme::semibold(11.0), theme::text_faint());
    }
    if field.clicked() || (!ui.ctx().egui_wants_keyboard_input() && ui.input(|i| i.key_pressed(egui::Key::Slash))) {
        edit.request_focus();
    }
    // Esc takes the focus from a text box: it clears this one too.
    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.settings_search.clear();
    }
}

/// Settings › Account: signing in and out, and which channel to use.
fn settings_account(app: &mut App, ui: &mut Ui) {
    let busy = app.signing_in.load(Ordering::Relaxed);
    let (mut sign_in, mut sign_out) = (false, false);
    // Asked again now and then while Settings shows: a failed ask, or a channel made since.
    let now = ui.input(|i| i.time);
    if app.logged_in && app.channels_asked.is_none_or(|at| now - at > 60.0) {
        app.channels_asked = Some(now);
        app.backend.request(crate::backend::Req::Channels);
    }
    settings_section(ui, tr!("settings-account"), None, None, |ui| {
        if app.logged_in {
            let name = app.account_name.clone().unwrap_or_else(|| "YouTube Music".to_owned());
            setting_row(ui, &name, Some(&format!("Signed in with Google. Your home feed, library and likes come from this account. Saved encrypted in {}.", super::secret_store())), |ui| {
                sign_out = pill(ui, tr!("settings-sign-out"), Some(icon::LOG_OUT), false).clicked();
            });
            // Also with one, when the one in use isn't it (a brand channel since deleted).
            if app.channels.as_ref().is_some_and(|c| c.list.len() > 1 || !c.list.iter().any(|l| l.page_id == c.current)) {
                divider(ui);
                setting_row(ui, tr!("settings-channel"), Some("Your Google account and each YouTube channel it manages have their own library, likes, history and recommendations."), |ui| {
                    channel_picker(app, ui);
                });
            }
        } else {
            setting_row(ui, tr!("settings-not-signed-in"), Some(tr!("settings-not-signed-in-desc")), |ui| {
                if busy {
                    ui.spinner();
                } else {
                    sign_in = pill(ui, tr!("settings-sign-in-with-google"), Some(icon::CIRCLE_USER), true).clicked();
                }
            });
            divider(ui);
            setting_row(ui, tr!("settings-sign-in-with-cookies"), Some(tr!("settings-sign-in-with-cookies-desc")), |ui| {
                if pill(ui, tr!("settings-paste-cookies"), None, false).clicked() {
                    app.cookie_import_open = !app.cookie_import_open;
                }
            });
            if app.cookie_import_open {
                ui.add_space(4.0);
                if super::account::cookie_paste_box(
                    ui,
                    &mut app.cookie_input,
                    tr!("settings-cookie-instructions"),
                    tr!("settings-cookie-hint"),
                    "https://www.youtube.com/",
                    busy,
                ) {
                    let cookie = super::account::normalize_cookie_header(&app.cookie_input);
                    if !cookie.is_empty() {
                        if super::account::valid_google_cookie_header(&cookie) {
                            app.backend.request(crate::backend::Req::SetCookie(cookie));
                            app.cookie_input.clear();
                            app.cookie_import_open = false;
                        } else {
                            app.toast("Paste the full Google cookie header (for example: SAPISID=…; SID=…).");
                        }
                    }
                }
            }
        }
        divider(ui);
        // Listen together, under the account it borrows its name from: the page holds
        // both room kinds, the relay jam and the web app's Listen Together.
        if open_row(ui, tr!("nav-listen-together"), &format!("Play the same music at the same moment, on up to {} devices.", crate::jam::DEFAULT_MEMBERS)) {
            app.go(Page::Jam);
        }
        divider(ui);
        let phone_desc = match app.connect.active_remote_name() {
            Some(phone) => format!("Connected to {phone} · play on BitChord for Android over Wi-Fi, hotspot, or USB tethering."),
            None => "Play on BitChord for Android over the same Wi-Fi, hotspot, or USB tethering.".to_owned(),
        };
        if open_row(ui, "Connect to Phone", &phone_desc) {
            settings_open(app, SettingsTab::PhoneConnect);
        }
        divider(ui);
        let connect_desc = match app.connect.link.state().devices.first() {
            Some(phone) => format!("Paired with {} · steer each other, swap likes and stream files over Wi-Fi.", phone.name),
            None => "Pair a Mochy phone over local Wi-Fi to steer playback, swap likes and stream files.".to_owned(),
        };
        if open_row(ui, "Device integration", &connect_desc) {
            settings_open(app, SettingsTab::Devices);
        }
    });
    if busy && filter_show(ui, "finish signing in in the window that opened") {
        ui.add_space(6.0);
        ui.label(RichText::new(tr!("settings-sign-in-finish")).font(theme::regular(12.5)).color(theme::text_dim()));
    }
    if sign_in {
        app.start_sign_in(ui.ctx());
    }
    if sign_out {
        app.settle_now();
        app.backend.request(crate::backend::Req::Logout);
    }
}

fn channel_picker(app: &mut App, ui: &mut Ui) {
    let Some(crate::backend::Channels { list, current, epoch }) = &app.channels else { return };
    // A brand channel often has the account's name: the handle, or "No channel" (as
    // YouTube's switcher says), tells them apart.
    let label = |c: &crate::ytm::Channel| match (&c.handle, c.has_channel) {
        (Some(h), _) => format!("{} ({h})", c.name),
        (None, false) => format!("{} (No channel)", c.name),
        (None, true) => c.name.clone(),
    };
    // The button is narrower: a handle alone is enough there.
    let shown = match list.iter().find(|c| c.page_id == *current) {
        Some(c) => c.handle.clone().unwrap_or_else(|| label(c)),
        None => tr!("settings-another-channel").to_owned(),
    };
    // A transfer would go on as the new channel.
    if app.transfer.running() {
        ui.label(RichText::new(tr!("settings-channel-not-during-transfer")).font(theme::regular(13.0)).color(theme::text_dim()));
        return;
    }
    let switching = app.switching_to.is_some();
    let btn = dropdown_button(ui, if switching { tr!("settings-switching") } else { &shown }, 220.0, tr!("settings-channel"));
    let mut pick = None;
    glass::popup(egui::Popup::menu(&btn), |ui| {
        ui.set_width(300.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            ui.add_space(4.0);
            for c in list {
                if option_row(ui, &label(c), c.page_id == *current).clicked() {
                    pick = Some(c.clone());
                    ui.close();
                }
            }
            ui.add_space(4.0);
        });
    });
    if let Some(c) = pick.filter(|c| c.page_id != *current && !switching) {
        app.switching_to = Some(label(&c));
        let epoch = *epoch;
        app.settle_now();
        app.backend.request(crate::backend::Req::SwitchChannel { page_id: c.page_id, epoch });
    }
}

/// Settings › Playback: the Transition section (how songs run into each other, and how
/// pausing, playing and skipping fade), and below it the playback rows and the equalizer
/// in its own section.
fn settings_playback(app: &mut App, ui: &mut Ui) {
    super::transition::settings(app, ui);
    settings_section(ui, tr!("settings-playback"), None, None, |ui| {
        setting_row(ui, tr!("settings-autoplay"), Some(tr!("settings-autoplay-desc")), |ui| {
            toggle(ui, &mut app.autoplay, tr!("settings-autoplay"));
        });
        divider(ui);
        setting_row(ui, tr!("settings-resume-on-open"), Some(tr!("settings-resume-on-open-desc")), |ui| {
            toggle(ui, &mut app.resume_on_open, tr!("settings-resume-on-open"));
        });
        divider(ui);
        setting_row(ui, tr!("settings-double-click-play"), Some(tr!("settings-double-click-play-desc")), |ui| {
            toggle(ui, &mut app.double_click_to_play, tr!("settings-double-click-play"));
        });
        divider(ui);
        let bp = app.bit_perfect_active();
        let desc = if bp { BIT_PERFECT_BYPASS.to_owned() } else { normalization_desc(app) };
        ui.add_enabled_ui(!bp, |ui| {
            setting_row(ui, tr!("settings-volume-normalization"), Some(&desc), |ui| {
                use crate::audio::Normalize;
                let btn = dropdown_button(ui, app.normalize.label(), 120.0, tr!("settings-volume-normalization"));
                glass::popup(egui::Popup::menu(&btn), |ui| {
                    ui.set_width(120.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.add_space(4.0);
                    for level in Normalize::ALL {
                        if option_row(ui, level.label(), level == app.normalize).clicked() {
                            app.normalize = level;
                            app.audio.set_normalize(level);
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                });
            });
        });
        divider(ui);
        setting_row(ui, tr!("settings-logarithmic-volume"), Some("Space the volume slider out the way ears hear loudness, so quiet levels aren't squeezed into its first few pixels."), |ui| {
            if toggle(ui, &mut app.log_volume, tr!("settings-logarithmic-volume")).changed() {
                app.audio.set_log_volume(app.log_volume);
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-volume-step"), Some(tr!("settings-volume-step-desc")), |ui| {
            let pct = |s: u32| format!("{s}%");
            let btn = dropdown_button(ui, &pct(app.volume_step), 120.0, tr!("settings-volume-step"));
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(120.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for step in super::volume_wheel::STEPS {
                    if option_row(ui, &pct(step), step == app.volume_step).clicked() {
                        app.volume_step = step;
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
        });
        divider(ui);
        setting_row(ui, tr!("settings-songs-not-videos"), Some("An official music video plays as its song, the album recording, when YouTube Music has one: no intros, skits or video-only edits. Lists still show what they hold."), |ui| {
            toggle(ui, &mut app.play_songs, tr!("settings-songs-not-videos"));
        });
        divider(ui);
        setting_row(ui, tr!("settings-output-device"), Some("Where the music plays: this computer's speakers or headphones, or speakers on your network. A speaker picked shows what it's doing as it connects, and a device that isn't there leaves it to the system's default until it's back."), |ui| {
            play_on_picker(app, ui);
        });
        divider(ui);
        setting_row(ui, tr!("settings-pinned-devices"), Some(tr!("settings-pinned-devices-desc")), |ui| {
            pinned_device_picker(app, ui, Slot::A);
            ui.add_space(8.0);
            pinned_device_picker(app, ui, Slot::B);
        });
        divider(ui);
        let label = tr!("settings-local-network");
        setting_row(ui, label, Some("Look for speakers to play on, so Play on can list them. Your firewall may ask to let the app through."), |ui| {
            if toggle(ui, &mut app.local_network, label).changed() {
                app.set_local_network();
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-show-music-videos"), Some("Music videos play as moving video, with their own sound and no lyrics. Turned off while songs play in their place, songs have no Song and Video switch in Now playing; music videos keep theirs."), |ui| {
            let mut on = app.show_video;
            if toggle(ui, &mut on, tr!("settings-show-music-videos")).changed() {
                app.actions.push(Action::ToggleVideo);
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-video-quality"), Some("Music videos play this sharp, or as close below it as the video comes. 1080p takes about three times the work of 720p, which a slower computer may not keep up with."), |ui| {
            let label = |h: u32| format!("{h}p");
            let btn = dropdown_button(ui, &label(app.video_quality), 120.0, tr!("settings-video-quality"));
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(120.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for h in super::VIDEO_QUALITIES {
                    if option_row(ui, &label(h), h == app.video_quality).clicked() {
                        super::nowplaying::set_video_quality(app, h);
                        ui.close();
                    }
                }
            });
        });
        divider(ui);
        setting_row(ui, tr!("settings-hide-videos-in-search"), Some(tr!("settings-hide-videos-in-search-desc")), |ui| {
            toggle(ui, &mut app.hide_search_videos, tr!("settings-hide-videos-in-search"));
        });
        divider(ui);
        setting_row(ui, tr!("settings-home-music-videos"), Some(tr!("settings-home-music-videos-desc")), |ui| {
            if toggle(ui, &mut app.home_videos, tr!("settings-home-music-videos")).changed() {
                app.set_home_videos();
            }
        });
        divider(ui);
        ui.add_enabled_ui(app.home_videos, |ui| {
            setting_row(ui, tr!("settings-widescreen-home-videos"), Some(tr!("settings-widescreen-home-videos-desc")), |ui| {
                let mut on = app.home_videos && app.home_video_widescreen;
                if toggle(ui, &mut on, tr!("settings-widescreen-home-videos")).changed() {
                    app.home_video_widescreen = on;
                }
            });
        });
        divider(ui);
        setting_row(ui, tr!("settings-show-comments"), Some("A Comments tab in now playing, beside Up next and Lyrics: what people say about the song, Top or Newest, with replies. Signed in, you can comment, reply and like too."), |ui| {
            if toggle(ui, &mut app.show_comments, "Show comments").changed() && !app.show_comments && app.np_tab == super::NpTab::Comments {
                app.np_tab = super::NpTab::Art;
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-skip-silence"), Some("When a song goes quiet for a few seconds in its second half, go on to the next one. Skips long silent endings and the hidden tracks after them."), |ui| {
            if toggle(ui, &mut app.skip_silence, tr!("settings-skip-silence")).changed() {
                app.audio.set_skip_silence(app.skip_silence);
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-skip-non-music-parts"), Some("Jump over talking, skits and sponsor breaks in music videos, as marked by the SponsorBlock community. Album songs don't have any."), |ui| {
            if toggle(ui, &mut app.sponsorblock, tr!("settings-skip-non-music-parts")).changed() {
                app.request_segments();
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-hide-explicit-songs"), Some("Leave songs marked E out of lists, search, the queue and autoplay. Ones already playing finish."), |ui| {
            if toggle(ui, &mut app.hide_explicit, tr!("settings-hide-explicit-songs")).changed() {
                app.set_hide_explicit();
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-playlist-suggestions"), Some("Under your own playlists, songs YouTube Music suggests for them, each with a button to add it."), |ui| {
            toggle(ui, &mut app.playlist_suggestions, tr!("settings-playlist-suggestions"));
        });
        divider(ui);
        setting_row(ui, tr!("settings-show-podcasts"), Some("Podcast shows and episodes: a Podcasts filter on Home, in search results, and the ones you've saved in your library."), |ui| {
            if toggle(ui, &mut app.show_podcasts, tr!("settings-show-podcasts")).changed() {
                app.set_show_podcasts();
            }
        });
        divider(ui);
        // Only with hiding on: it's off (and shown off) until then.
        ui.add_enabled_ui(app.hide_explicit, |ui| {
            setting_row(ui, tr!("settings-use-youtubes-restricted-mode"), Some("Stricter: YouTube also leaves out whatever else it finds mature, not just explicit songs. Applies to pages loaded from now on."), |ui| {
                let mut on = app.hide_explicit && app.restricted_mode;
                if toggle(ui, &mut on, tr!("settings-use-youtubes-restricted-mode")).changed() {
                    app.restricted_mode = on;
                    app.set_hide_explicit();
                }
            });
        });
    });
    settings_audio_output(app, ui);
    settings_equalizer(app, ui);
    settings_tempo(app, ui);
    settings_ratings(app, ui);
}

pub(super) const BIT_PERFECT_BYPASS: &str = "Bypassed while Bit-perfect mode is active.";

pub(super) fn format_rate_khz(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{} kHz", hz / 1000)
    } else {
        format!("{:.1} kHz", hz as f32 / 1000.0)
    }
}

#[cfg(windows)]
fn open_windows_sound_settings() {
    unsafe {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, w};
        ShellExecuteW(None, w!("open"), &HSTRING::from("ms-settings:sound"), None, None, SW_SHOWNORMAL);
    }
}

#[cfg(windows)]
fn settings_windows_audio_extras(app: &mut App, ui: &mut Ui) {
    let endpoint = app.audio.status.windows_endpoint();
    if endpoint.display {
        divider(ui);
        let enabled = endpoint.ddplus;
        let currently_on = app.windows_receiver_enabled(&endpoint.id);
        let mut on = currently_on;
        let can_toggle = enabled || currently_on;
        let title = tr!("settings-windows-receiver-passthrough");
        let mut desc = tr!("settings-windows-receiver-passthrough-desc").to_owned();
        if !enabled {
            desc.push(' ');
            desc.push_str(tr!("settings-windows-receiver-no-ddplus"));
        }
        setting_row(ui, title, Some(&desc), |ui| {
            ui.add_enabled_ui(can_toggle, |ui| {
                if toggle(ui, &mut on, title).changed() {
                    app.set_windows_receiver_endpoint(&endpoint.id, on);
                }
            });
        });
    }
    divider(ui);
    setting_row(ui, tr!("settings-windows-sound-settings"), Some(tr!("settings-windows-sound-settings-desc")), |ui| {
        if pill(ui, tr!("settings-windows-open-sound-settings"), None, false).clicked() {
            open_windows_sound_settings();
        }
    });
}

fn settings_audio_output(app: &mut App, ui: &mut Ui) {
    if !cfg!(windows) {
        return;
    }
    use crate::audio::OutputMode;
    let live = app.audio.active_output();
    let header_value = if live.sample_rate > 0 {
        let mut parts = vec![live.mode.short_label().to_owned(), format_rate_khz(live.sample_rate)];
        if !live.format_label.is_empty() {
            parts.push(live.format_label.clone());
        }
        parts.join(" · ")
    } else {
        app.output_mode.short_label().to_owned()
    };
    let note = live.fallback_reason.as_deref();
    settings_section(ui, "Audio output", Some(&header_value), note, |ui| {
        setting_row(ui, "Output mode", Some("Shared goes through Windows' mixer so other apps mix with it. WASAPI Exclusive and ASIO take direct control of the DAC and switch sample rates to match each track."), |ui| {
            let btn = dropdown_button(ui, app.output_mode.label(), 210.0, "Output mode");
            if btn.clicked() && app.asio_devices.is_empty() {
                app.asio_devices = crate::audio::asio_devices();
            }
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(220.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for mode in OutputMode::ALL {
                    if option_row(ui, mode.label(), mode == app.output_mode).clicked() {
                        app.output_mode = mode;
                        if mode == OutputMode::Asio {
                            app.asio_devices = crate::audio::asio_devices();
                            if app.asio_device.is_none() && let Some(first) = app.asio_devices.first() {
                                app.asio_device = Some(first.id.clone());
                                app.asio_device_name = first.name.clone();
                            }
                        }
                        if mode.is_exclusive() && app.destination.is_remote() {
                            app.destination = crate::destination::Destination::Local(None);
                            app.destination_name.clear();
                            app.apply_output();
                        } else {
                            app.apply_output_mode();
                        }
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
        });
        if app.output_mode == OutputMode::Asio {
            if !app.asio_enumerated && filter_show(ui, "ASIO driver") {
                app.asio_devices = crate::audio::asio_devices();
                app.asio_enumerated = true;
            }
            divider(ui);
            let current_asio = app
                .asio_device
                .as_deref()
                .and_then(|id| app.asio_devices.iter().find(|d| d.id == id).map(|d| d.name.clone()))
                .filter(|n| !n.is_empty())
                .or_else(|| (!app.asio_device_name.is_empty()).then(|| app.asio_device_name.clone()))
                .or_else(|| app.asio_devices.first().map(|d| d.name.clone()))
                .unwrap_or_else(|| "No ASIO driver".to_owned());
            setting_row_wide(ui, "ASIO driver", Some("Registered 64-bit ASIO driver used for direct low-latency output."), 320.0, |ui| {
                if pill(ui, "Panel", None, false).clicked() {
                    app.audio.open_asio_panel();
                }
                ui.add_space(6.0);
                let btn = dropdown_button(ui, &current_asio, 210.0, "ASIO driver");
                if btn.clicked() {
                    app.asio_devices = crate::audio::asio_devices();
                }
                glass::popup(egui::Popup::menu(&btn), |ui| {
                    ui.set_width(240.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.add_space(4.0);
                    if app.asio_devices.is_empty() {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
                        widgets::text_at(ui, pos2(r.left() + 12.0, r.center().y - 8.0), "No ASIO drivers registered", theme::regular(13.0), theme::text_faint(), r.width() - 24.0);
                    } else {
                        let drivers = app.asio_devices.clone();
                        for d in drivers {
                            let selected = app.asio_device.as_ref() == Some(&d.id);
                            if option_row(ui, &d.name, selected).clicked() {
                                app.asio_device = Some(d.id);
                                app.asio_device_name = d.name;
                                app.apply_output_mode();
                                ui.close();
                            }
                        }
                    }
                    ui.add_space(4.0);
                });
            });
        }
        divider(ui);
        ui.add_enabled_ui(app.output_mode.is_exclusive(), |ui| {
            let mut bp = app.output_mode.is_exclusive() && app.bit_perfect;
            setting_row(ui, "Bit-perfect mode", Some("Bypass equalizer, volume normalization, limiter, crossfade, Automix, and playback speed. Use Lock volume at 100% for unity gain; unaltered output also requires a hardware format compatible with the track."), |ui| {
                if toggle(ui, &mut bp, "Bit-perfect mode").changed() {
                    app.bit_perfect = bp;
                    app.set_bit_perfect();
                }
            });
            divider(ui);
            let mut locked = app.output_mode.is_exclusive() && app.lock_volume;
            setting_row(ui, "Lock volume at 100%", Some("Fix digital output at 0 dB unity gain and control listening volume on your external DAC or amplifier."), |ui| {
                if toggle(ui, &mut locked, "Lock volume at 100%").changed() {
                    app.lock_volume = locked;
                    app.set_lock_volume();
                }
            });
        });
        divider(ui);
        let dsp_bypassed = app.audio.status.bit_perfect();
        let status_text = if live.sample_rate > 0 {
            format!("{} · {}", live.device_name, output_format_summary(&live, dsp_bypassed))
        } else {
            format!("{} (opens on playback)", live.device_name)
        };
        setting_row(ui, "Active output", Some(&status_text), |_ui| {});
        #[cfg(windows)]
        settings_windows_audio_extras(app, ui);
    });
}

fn output_format_summary(live: &crate::audio::ActiveOutput, dsp_bypassed: bool) -> String {
    let mut parts = vec![format_rate_khz(live.sample_rate)];
    if !live.format_label.is_empty() {
        parts.push(live.format_label.clone());
    }
    if live.channels > 0 {
        parts.push(super::nowplaying::output_channels_text(live));
    }
    if let Some(channels) = live.program_channels {
        parts.push(tr!("player-output-program-channels", channels = channels));
    }
    if live.bit_perfect {
        parts.push("Bit-perfect".to_owned());
    } else if live.mode.is_exclusive() && dsp_bypassed {
        parts.push(match &live.bit_perfect_block {
            Some(why) => format!("DSP bypassed ({why})"),
            None => "DSP bypassed".to_owned(),
        });
    }
    parts.join(" · ")
}

fn settings_tempo(app: &mut App, ui: &mut Ui) {
    let jam = app.jam.active();
    let bp = app.bit_perfect_active();
    let note = if jam { Some(tempo_in_jam()) } else if bp { Some(BIT_PERFECT_BYPASS) } else { None };
    settings_section(ui, "Playback speed", None, note, |ui| {
        ui.add_enabled_ui(!bp, |ui| {
            setting_row(ui, "Playback speed", Some("Play songs faster or slower, also from a button in the player bar. Lyrics stay in time. Back to 1× each time BitChord starts."), |ui| {
                toggle(ui, &mut app.tempo_on, "Playback speed");
            });
            ui.add_enabled_ui(app.tempo_on && !jam, |ui| {
                use crate::audio::tempo::{MAX_SPEED, MIN_SPEED};
                divider(ui);
                setting_row(ui, tr!("settings-speed"), None, |ui| {
                    step_slider(ui, &mut app.speed, (MIN_SPEED, MAX_SPEED, 0.05), Some(1.0), times, tr!("settings-speed"));
                });
                divider(ui);
                setting_row(ui, tr!("settings-keep-pitch"), Some("Faster or slower without sounding higher or lower. Off, the pitch changes with the speed, like a record."), |ui| {
                    toggle(ui, &mut app.keep_pitch, tr!("settings-keep-pitch"));
                });
                divider(ui);
                setting_row(ui, tr!("settings-reverb"), Some(tr!("settings-reverb-desc")), |ui| {
                    let mut v = app.reverb as f32;
                    step_slider(ui, &mut v, (0.0, 100.0, 5.0), Some(0.0), |v| reverb_amount(v.round() as u8), tr!("settings-reverb"));
                    app.reverb = v.round() as u8;
                });
                divider(ui);
                setting_row(ui, tr!("settings-reverb-room-size"), None, |ui| {
                    let rooms = crate::audio::reverb::RoomSize::ALL;
                    let gap = 6.0;
                    ui.spacing_mut().item_spacing.x = gap;
                    let each = (ui.available_width() - gap * (rooms.len() - 1) as f32) / rooms.len() as f32;
                    for room in rooms {
                        if widgets::chip_at_least(ui, room.label(), room == app.reverb_room, each).clicked() {
                            app.reverb_room = room;
                        }
                    }
                });
            });
        });
    });
}

/// Settings › Playback › Song ratings: the like half of YouTube Music's ratings, read
/// and shown without the fork's removed dislikes.
fn settings_ratings(app: &mut App, ui: &mut Ui) {
    settings_section(ui, tr!("settings-song-ratings"), None, None, |ui| {
        let ratings = &mut app.rating_settings;
        for (i, (title, description, value)) in [
            ("Rating stars in song lists", "Show the like star beside the duration. Hover over an unrated song to reveal it.", &mut ratings.list_icons),
            (tr!("settings-ratings-safe-likes"), "Hold the star to remove a like.", &mut ratings.confirm_unlike),
            (tr!("settings-ratings-unlike-notices"), tr!("settings-ratings-unlike-notices-desc"), &mut ratings.unlike_notices),
        ].into_iter().enumerate() {
            if i != 0 {
                divider(ui);
            }
            setting_row(ui, title, Some(description), |ui| {
                toggle(ui, value, title);
            });
        }
        divider(ui);
        setting_row(ui, tr!("settings-ratings-hold-to-remove"), None, |ui| {
            ui.add_enabled_ui(ratings.confirm_unlike, |ui| {
                use super::ratings::{DEFAULT_UNLIKE_MS, MAX_UNLIKE_MS, MIN_UNLIKE_MS};
                let font = egui::TextStyle::Body.resolve(ui.style());
                let width = ui.painter().layout_no_wrap("8888 ms".to_owned(), font, theme::text()).size().x;
                ui.add_sized(vec2(width, 26.0), egui::Label::new(format!("{:.0} ms", ratings.unlike_hold_ms)).halign(egui::Align::RIGHT));
                slider_track(ui, &mut ratings.unlike_hold_ms, (MIN_UNLIKE_MS, MAX_UNLIKE_MS, 50.0), Some(DEFAULT_UNLIKE_MS), 112.0, tr!("settings-ratings-hold-to-remove"));
            });
        });
    });
}

pub(super) fn tempo_in_jam() -> &'static str {
    tr!("settings-playback-speed-jam-note")
}

/// A speed as it's shown: 1×, 1.5×, 1.25×.
pub(super) fn times(v: f32) -> String {
    format!("{}×", (v * 100.0).round() / 100.0)
}

/// A reverb amount as it's shown: Off, 40%.
pub(super) fn reverb_amount(n: u8) -> String {
    if n == 0 { tr!("ui-off").to_owned() } else { format!("{n}%") }
}

/// Settings › Playback › Equalizer: ten bands, presets, and the curve they make drawn
/// behind the sliders. Shapes only what you hear: not downloads, or what others in a jam
/// hear.
fn settings_equalizer(app: &mut App, ui: &mut Ui) {
    use crate::audio::eq;
    let bp = app.bit_perfect_active();
    settings_section(ui, tr!("settings-equalizer"), None, bp.then_some(BIT_PERFECT_BYPASS), |ui| {
        ui.add_enabled_ui(!bp, |ui| {
            setting_row(ui, tr!("settings-equalizer"), Some("Shape the sound from deep bass to treble, on everything BitChord plays. Only what you hear changes: not downloads, or what others in a jam hear."), |ui| {
                if toggle(ui, &mut app.eq_on, tr!("settings-equalizer")).changed() {
                    app.set_eq();
                }
            });
            ui.add_enabled_ui(app.eq_on, |ui| {
                divider(ui);
                setting_row(ui, tr!("settings-preset"), None, |ui| {
                    let btn = dropdown_button(ui, eq::preset_name(&app.eq_gains).unwrap_or(tr!("settings-custom")), 180.0, tr!("settings-equalizer-preset"));
                    let mut pick = None;
                    glass::popup(egui::Popup::menu(&btn), |ui| {
                        ui.set_width(200.0);
                        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                        ui.add_space(4.0);
                        for (name, gains) in &eq::PRESETS {
                            if option_row(ui, name, app.eq_gains == *gains).clicked() {
                                pick = Some(*gains);
                                ui.close();
                            }
                        }
                    });
                    if let Some(g) = pick {
                        app.eq_gains = g;
                        app.set_eq();
                    }
                });
                if filter_show(ui, "Equalizer bands bass mids treble frequency slider") {
                    divider(ui);
                    if eq_bands(ui, &mut app.eq_gains) {
                        app.set_eq();
                    }
                }
                divider(ui);
                setting_row(ui, tr!("settings-prevent-clipping"), Some("Turn everything down by as much as the bands boost, so loud songs are less likely to crackle."), |ui| {
                    if toggle(ui, &mut app.eq_no_clip, tr!("settings-prevent-clipping")).changed() {
                        app.set_eq();
                    }
                });
            });
        });
    });
}

/// The equalizer's bands as vertical sliders, over the curve they make together.
/// Drag or click to set one, or double-click for 0 dB. True if one changed.
fn eq_bands(ui: &mut Ui, gains: &mut crate::audio::eq::Gains) -> bool {
    use crate::audio::eq::{BANDS, MAX_DB, response};
    const LABELS: [&str; 10] = ["31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
    const NAMES: [&str; 10] = ["31 Hz", "62 Hz", "125 Hz", "250 Hz", "500 Hz", "1 kHz", "2 kHz", "4 kHz", "8 kHz", "16 kHz"];
    const GUTTER: f32 = 34.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 210.0), Sense::hover());
    let fade = if ui.is_enabled() { 1.0 } else { 0.45 };
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    let p = ui.painter();
    let top = rect.top() + 26.0;
    let bottom = rect.bottom() - 30.0;
    let mid = (top + bottom) / 2.0;
    let y_of = |db: f32| mid - db / MAX_DB * (bottom - top) / 2.0;
    let col_w = (rect.width() - GUTTER) / BANDS.len() as f32;
    let x_of = |i: f32| rect.left() + GUTTER + col_w * (i + 0.5);
    for (db, text) in [(MAX_DB, "+12"), (0.0, "0"), (-MAX_DB, "\u{2212}12")] {
        p.text(pos2(rect.left(), y_of(db)), Align2::LEFT_CENTER, text, theme::regular(11.5), theme::with_alpha(theme::text_dim(), fade));
    }
    p.line_segment([pos2(x_of(-0.5), mid), pos2(x_of(9.5), mid)], egui::Stroke::new(1.0, theme::glass(0.10 * fade)));
    // Bands are an octave apart, so evenly spaced columns sit on a log frequency axis.
    // The curve can go a little past ±12 between bands; it runs off the top rather than
    // flattening there and hiding it. It's drawn from the first band to the last: past
    // them it only shows the filters' tails, which the sliders don't set.
    let db_at = response(gains);
    let curve: Vec<egui::Pos2> = (0..=180)
        .map(|k| {
            let i = 9.0 * k as f32 / 180.0;
            pos2(x_of(i), y_of(db_at(BANDS[0] * 2f32.powf(i))))
        })
        .collect();
    ui.painter_at(rect).add(egui::Shape::line(curve, egui::Stroke::new(2.0, theme::with_alpha(accent, 0.55 * fade))));
    let mut changed = false;
    for (i, g) in gains.iter_mut().enumerate() {
        let x = x_of(i as f32);
        // Just the track and a knob's reach past its ends, so clicking a label doesn't
        // send the band to the bottom.
        let col = Rect::from_min_max(pos2(x - col_w / 2.0, top - 8.0), pos2(x + col_w / 2.0, bottom + 8.0));
        let mut resp = ui.interact(col, ui.scope_id().with(("eq-band", i)), Sense::click_and_drag());
        let name = NAMES[i];
        let old = *g;
        if resp.double_clicked() {
            *g = 0.0;
        } else if let Some(pos) = resp.interact_pointer_pos()
            && (resp.dragged() || resp.clicked())
        {
            *g = (((mid - pos.y) / ((bottom - top) / 2.0) * MAX_DB * 2.0).round() / 2.0).clamp(-MAX_DB, MAX_DB);
        }
        if *g != old {
            changed = true;
            resp.mark_changed();
        }
        let value = *g;
        resp.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), value as f64, name));
        let resp = resp.on_hover_cursor(egui::CursorIcon::ResizeVertical);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || resp.dragged() || resp.has_focus(), 0.12);
        let track = Rect::from_center_size(pos2(x, mid), vec2(4.0, bottom - top));
        p.rect_filled(track, 2.0, theme::glass(0.15 * fade));
        let knob = pos2(x, y_of(value));
        p.rect_filled(Rect::from_two_pos(pos2(x - 2.0, mid), pos2(x + 2.0, knob.y)), 2.0, theme::with_alpha(accent, fade));
        p.circle_filled(knob + vec2(0.0, 1.0), 7.0 + h, theme::shade(0.25 * fade));
        p.circle_filled(knob, 7.0 + h, theme::with_alpha(Color32::WHITE, fade));
        if h > 0.0 {
            let text = match value {
                0.0 => "0 dB".to_owned(),
                v if v > 0.0 => format!("+{v} dB"),
                v => format!("\u{2212}{} dB", -v),
            };
            p.text(pos2(x, rect.top() + 9.0), Align2::CENTER_CENTER, text, theme::semibold(12.0), theme::with_alpha(theme::text(), h * fade));
        }
        p.text(pos2(x, rect.bottom() - 12.0), Align2::CENTER_CENTER, LABELS[i], theme::regular(12.0), theme::with_alpha(theme::text_dim(), fade));
    }
    changed
}

/// The addon list: one line per addon with its on/off switch and its Test, and
/// "+ Add a source" below it that opens a fresh line for the next one. Test
/// health-checks the link (BitChord's source editor's Test, [`crate::hires::Client::probe`]),
/// whether or not it's saved. A switched-off addon stays in the list, but no song
/// is looked up on it.
fn bitchord_addons_editor(app: &mut App, ui: &mut Ui) {
    let mut edited = false;
    let mut remove = None;
    // ↑/↓ through the list: the song asks the addons in this order, so an addon moved
    // up is asked first (the same priority the sources list above orders by).
    let mut swap = None;
    let row_w = ui.available_width();
    for i in 0..app.hires_sources.len() {
        let link = app.hires_sources[i].trim().to_owned();
        // One addon: switch, field, Test and × are one unit in a search.
        if !filter_show(ui, &format!("Bitchord addon {link} test")) {
            continue;
        }
        ui.allocate_ui_with_layout(vec2(row_w, 42.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let mut on = app.hires_enabled.get(i).copied().unwrap_or(true);
            if toggle(ui, &mut on, "Addon on").changed() {
                if let Some(slot) = app.hires_enabled.get_mut(i) {
                    *slot = on;
                }
                app.backend.set_hires_source(&live_sources(app));
            }
            ui.add_space(6.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::icon_button(ui, icon::X, 14.0, "Remove source", false).clicked() {
                    remove = Some(i);
                }
                // Priority: up and down through the addon list.
                if widgets::icon_button(ui, icon::CHEVRON_DOWN, 11.0, "Move this addon down", false).clicked()
                    && i + 1 < app.hires_sources.len()
                {
                    swap = Some((i, i + 1));
                }
                if widgets::icon_button(ui, icon::CHEVRON_UP, 11.0, "Move this addon up", false).clicked()
                    && i > 0
                {
                    swap = Some((i - 1, i));
                }
                hires_test_button(app, ui, &link);
                let field_w = ui.available_width().max(0.0);
                ui.allocate_ui_with_layout(vec2(field_w, 42.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(field_w);
                    ui.set_max_width(field_w);
                    if super::text_field(ui, "", &mut app.hires_sources[i], false, "https://your-addon.example").changed() {
                        edited = true;
                    }
                });
            });
        });
        hires_test_line(app, ui, &link);
        ui.add_space(6.0);
    }
    if let Some((a, b)) = swap {
        // The tests' verdicts are keyed by the links themselves, so they follow their
        // link to its new place; only the list order and the switches move.
        app.hires_sources.swap(a, b);
        if a < app.hires_enabled.len() && b < app.hires_enabled.len() {
            app.hires_enabled.swap(a, b);
        }
        edited = true;
    }
    if let Some(i) = remove {
        let gone = app.hires_sources.remove(i);
        if i < app.hires_enabled.len() {
            app.hires_enabled.remove(i);
        }
        app.hires_tests.remove(gone.trim());
        edited = true;
    }
    if edited {
        // One row per distinct link: an exact repeat of one already listed is dropped
        // (it would fire duplicate searches and streams at one server, which is how a
        // working source starts answering 502). A different link on the same host is a
        // separate source the user asked for and stays.
        let mut seen = std::collections::HashSet::new();
        let mut i = 0;
        while i < app.hires_sources.len() {
            let key = app.hires_sources[i].trim().to_owned();
            if !key.is_empty() && !seen.insert(key) {
                app.hires_sources.remove(i);
                if i < app.hires_enabled.len() {
                    app.hires_enabled.remove(i);
                }
            } else {
                i += 1;
            }
        }
        app.backend.set_hires_source(&live_sources(app));
    }
    if app.hires_adding {
        if filter_show(ui, "Bitchord addon add a source link test") {
            let resp = super::text_field(ui, "", &mut app.hires_draft, false, "https://your-addon.example");
            if app.hires_focus {
                resp.request_focus();
                app.hires_focus = false;
            }
            // Test before the link is even saved: finding out here beats finding out the
            // first time a song would have used it (the editor's Test beside Save).
            let typed = app.hires_draft.trim().to_owned();
            ui.horizontal(|ui| {
                hires_test_button(app, ui, &typed);
                if typed.is_empty() {
                    ui.label(RichText::new("Enter a link, then Test it or press Enter to add it.").font(theme::regular(12.5)).color(theme::text_faint()));
                }
            });
            hires_test_line(app, ui, &typed);
            // Enter commits without needing to click away; clicking elsewhere does too.
            let enter = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if resp.lost_focus() || enter {
                let link = app.hires_draft.trim().to_owned();
                if !link.is_empty() && !app.hires_sources.iter().any(|s| s.trim() == link) {
                    app.hires_sources.push(link);
                    app.hires_enabled.push(true);
                    app.backend.set_hires_source(&live_sources(app));
                }
                app.hires_draft.clear();
                app.hires_adding = false;
            }
            ui.add_space(6.0);
        }
    } else if filter_show(ui, "Bitchord addon add a source") && pill(ui, "+  Add a source", None, false).clicked() {
        app.hires_adding = true;
        app.hires_focus = true;
        app.hires_draft.clear();
    }
}

/// The Test pill for one source link (saved or still being typed): empty links can't be
/// probed, a running probe spins, and a re-Test asks again.
fn hires_test_button(app: &mut App, ui: &mut Ui, link: &str) {
    let empty = link.is_empty();
    if empty {
        ui.allocate_exact_size(vec2(64.0, 34.0), Sense::hover());
        return;
    }
    let slot = app.hires_tests.entry(link.to_owned()).or_default().clone();
    let state = slot.lock().unwrap().clone();
    if matches!(state, Some(None)) {
        ui.allocate_ui_with_layout(vec2(64.0, 34.0), egui::Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
            ui.spinner();
        });
        return;
    }
    if pill(ui, tr!("settings-test"), None, false).clicked() {
        *slot.lock().unwrap() = Some(None);
        let (slot, http, link) = (slot, app.backend.http(), link.to_owned());
        app.backend.spawn(async move {
            let health = crate::hires::probe_link(&link, &http).await;
            *slot.lock().unwrap() = Some(Some((health.good(), health.message().to_owned())));
        });
    }
}

/// The verdict line under one source's row, colored like the sources list's status line:
/// green when the probe reached a working addon, red when the addon (or the link) is
/// wrong, dimmed gray while it asks.
fn hires_test_line(app: &App, ui: &mut Ui, link: &str) {
    let Some(state) = app.hires_tests.get(link).and_then(|s| s.lock().unwrap().clone()) else { return };
    let Some((good, msg)) = state else { return };
    let color = if good { theme::GREEN } else { theme::RED };
    let label = if good { format!("{msg}") } else { format!("Didn't work: {msg}") };
    ui.label(RichText::new(label).font(theme::regular(12.5)).color(color));
}

/// The non-empty, switched-on links as one newline-separated list, the way the backend
/// reads them. A row's link edits are saved whether its switch is on or not; only the
/// on ones reach the backend.
fn live_sources(app: &App) -> String {
    app.hires_sources.iter().enumerate().filter(|(i, s)| {
        let on = app.hires_enabled.get(*i).copied().unwrap_or(true);
        on && !s.trim().is_empty()
    }).map(|(_, s)| s.trim()).collect::<Vec<_>>().join("\n")
}

/// The three Windows source-quality choices, labelled for the existing settings row.
#[cfg(windows)]
fn windows_quality_label(quality: crate::backend::WindowsQuality) -> &'static str {
    use crate::backend::WindowsQuality;
    match quality {
        WindowsQuality::Auto => tr!("settings-windows-quality-auto"),
        WindowsQuality::Atmos => tr!("settings-windows-quality-atmos"),
        WindowsQuality::Stereo => tr!("settings-windows-quality-stereo"),
    }
}

#[cfg(windows)]
fn windows_quality_setting(app: &mut App, ui: &mut Ui) {
    use crate::backend::WindowsQuality;
    setting_row(ui, tr!("settings-windows-quality"), Some(tr!("settings-windows-quality-desc")), |ui| {
        let btn = dropdown_button(ui, windows_quality_label(app.windows_quality), 210.0, tr!("settings-windows-quality"));
        glass::popup(egui::Popup::menu(&btn), |ui| {
            ui.set_width(230.0);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.add_space(4.0);
            for quality in [WindowsQuality::Auto, WindowsQuality::Atmos, WindowsQuality::Stereo] {
                if option_row(ui, windows_quality_label(quality), quality == app.windows_quality).clicked() {
                    app.set_windows_quality(quality);
                    ui.close();
                }
            }
            ui.add_space(4.0);
        });
    });
}

/// Settings › Music sources: the providers ported from Mochy-Music. When one has the
/// song, its copy plays instead of YouTube's, and its quality shows in the player.
/// The page reads one way: how a song plays, then the sources in the order they're
/// asked — each with its own settings under its row, like every other — then the
/// servers themselves.
fn settings_sources(app: &mut App, ui: &mut Ui) {
    settings_section(ui, "How songs play", None, Some("Every source on this page plays by these, whichever one a song comes from."), |ui| {
        #[cfg(windows)]
        windows_quality_setting(app, ui);
        #[cfg(not(windows))]
        setting_row(ui, "Prefer Dolby Atmos", Some("Ask the addons for a Dolby Atmos copy when they offer one. Falls back to the best stereo copy when the stream's codec can't be decoded."), |ui| {
            if toggle(ui, &mut app.prefer_atmos, "Prefer Dolby Atmos").changed() {
                app.backend.set_prefer_atmos(app.prefer_atmos);
            }
        });
        divider(ui);
        setting_row(ui, "Play YouTube first, upgrade after", Some("Start every song from YouTube at once and swap in the hi-res copy in place when an addon answers, instead of waiting for the addons before the song starts."), |ui| {
            if toggle(ui, &mut app.disable_direct_stream, "Play YouTube first, upgrade after").changed() {
                app.backend.set_disable_direct_stream(app.disable_direct_stream);
            }
        });
        divider(ui);
        setting_row(ui, "Stats for nerds", Some("Show the codec, sample rate and bitrate of what's playing at the foot of the cover in Now playing, whatever the source."), |ui| {
            toggle(ui, &mut app.show_nerd_stats, "Stats for nerds");
        });
    });
    settings_section(ui, "Source priority", None, Some("The first source in this list that has the song plays its own copy; when none does, YouTube Music plays as usual. The arrows beside a source's switch move it up and down."), |ui| {
        for i in 0..app.source_order.len() {
            let kind = app.source_order[i];
            if i > 0 {
                divider(ui);
            }
            ui.horizontal(|ui| {
                setting_row(ui, kind.label(), Some(source_blurb(kind)), |ui| {
                    let mut on = match kind {
                        crate::backend::MusicSource::Addons => app.addons_on,
                        crate::backend::MusicSource::JioSaavn => app.jiosaavn,
                        crate::backend::MusicSource::Youtube => app.youtube_on,
                    };
                    if toggle(ui, &mut on, kind.label()).changed() {
                        match kind {
                            crate::backend::MusicSource::Addons => app.addons_on = on,
                            crate::backend::MusicSource::JioSaavn => app.jiosaavn = on,
                            crate::backend::MusicSource::Youtube => app.youtube_on = on,
                        }
                        app.apply_sources();
                    }
                    ui.add_space(8.0);
                    // The arrows live beside the switch: up and down through the order.
                    if widgets::icon_button(ui, icon::CHEVRON_UP, 11.0, "Move this source up", false).clicked()
                        && i > 0
                    {
                        app.source_order.swap(i - 1, i);
                        app.apply_sources();
                    }
                    if widgets::icon_button(ui, icon::CHEVRON_DOWN, 11.0, "Move this source down", false).clicked()
                        && i + 1 < app.source_order.len()
                    {
                        app.source_order.swap(i, i + 1);
                        app.apply_sources();
                    }
                });
            });
            // JioSaavn's own settings, under its row the same way: its stream quality and
            // its check, one unit in a search. Which quality plays is the row's say above.
            if kind == crate::backend::MusicSource::JioSaavn && filter_show(ui, "JioSaavn stream quality test connection") {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let btn = dropdown_button(ui, app.jiosaavn_quality.label(), 200.0, "JioSaavn stream");
                    glass::popup(egui::Popup::menu(&btn), |ui| {
                        ui.set_width(200.0);
                        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                        ui.add_space(4.0);
                        for quality in crate::providers::SaavnQuality::ALL {
                            if option_row(ui, quality.label(), app.jiosaavn_quality == quality).clicked() {
                                app.jiosaavn_quality = quality;
                                app.backend.set_saavn_quality(quality);
                                ui.close();
                            }
                        }
                        ui.add_space(4.0);
                    });
                    let slot = app.saavn_test.clone();
                    let state = slot.lock().unwrap().clone();
                    if matches!(state, Some(None)) {
                        ui.spinner();
                    } else if pill(ui, tr!("settings-test"), None, false).clicked() {
                        *slot.lock().unwrap() = Some(None);
                        let (slot, http) = (slot, app.backend.http());
                        app.backend.spawn(async move {
                            let (good, msg) = crate::providers::probe_saavn(&http).await;
                            *slot.lock().unwrap() = Some(Some((good, msg)));
                        });
                    }
                });
                test_line(ui, &app.saavn_test.lock().unwrap().clone());
                ui.add_space(10.0);
            }
        }
    });
    settings_provider_add(app, ui);
    settings_sources_lists(app, ui);
}

/// One source's row: what it is and what turning it off means.
fn source_blurb(kind: crate::backend::MusicSource) -> &'static str {
    match kind {
        crate::backend::MusicSource::Addons => "The Bitchord addon servers below: links that serve hi-res copies of songs, the same ones the BitChord Android app takes.",
        crate::backend::MusicSource::JioSaavn => "JioSaavn's catalog in AAC up to 320 kbps, no account needed. Strongest on Indian music; it misses many big international labels.",
        crate::backend::MusicSource::Youtube => "YouTube Music itself, where every song ends up when the sources above it have no copy. Switching it off leaves only the sources above.",
    }
}

/// Adding a custom provider: whatever is pasted is asked in the Bitchord addon
/// protocol, and the link is added when it answers, with the format's verdict (its Test,
/// which asks for real search results) on its own line. When it plays for a song is the
/// priority list's say.
fn settings_provider_add(app: &mut App, ui: &mut Ui) {
    settings_section(ui, "Add a custom provider", None, None, |ui| {
        let desc = "Paste an addon server's link and BitChord tries it as a Bitchord addon, adding it when it answers. The verdict tells you whether search really works there.";
        let adding_text = format!("Addon links {desc}");
        setting_row(ui, "Addon links", Some(desc), |ui| {
            if !app.provider_adding && pill(ui, "+  Add a custom provider", None, false).clicked() {
                app.provider_adding = true;
                app.provider_focus = true;
                app.provider_draft.clear();
            }
        });
        // The field and its Add are that row's unit: they show exactly when it does.
        if app.provider_adding && filter_hit(&adding_text) {
            ui.add_space(6.0);
            let resp = super::text_field(ui, "", &mut app.provider_draft, false, "https://your-provider.example");
            if app.provider_focus {
                resp.request_focus();
                app.provider_focus = false;
            }
            let typed = app.provider_draft.trim().to_owned();
            let slot = app.provider_tests.entry(typed.clone()).or_default().clone();
            let state = slot.lock().unwrap().clone();
            ui.horizontal(|ui| {
                let running = matches!(state, Some(None));
                if !typed.is_empty() && !running && pill(ui, "Add", None, true).clicked() {
                    *slot.lock().unwrap() = Some(None);
                    let (slot, http, link) = (slot.clone(), app.backend.http(), typed.clone());
                    app.backend.spawn(async move {
                        let bitchord = crate::hires::probe_link(&link, &http).await;
                        *slot.lock().unwrap() = Some(Some(ProviderVerdicts { bitchord: Some((bitchord.good(), bitchord.message().to_owned())) }));
                    });
                }
                if typed.is_empty() {
                    ui.label(RichText::new("Paste a link, then Add. Enter works too.").font(theme::regular(12.5)).color(theme::text_faint()));
                } else if running {
                    ui.label(RichText::new("Asking the server…").font(theme::regular(12.5)).color(theme::text_faint()));
                }
            });
            // Enter in the field adds, the same as the button.
            if resp.lost_focus() {
                let link = app.provider_draft.trim().to_owned();
                if !link.is_empty() && !matches!(slot.lock().unwrap().as_ref(), Some(None)) {
                    let running = matches!(slot.lock().unwrap().as_ref(), Some(None));
                    if !running {
                        *slot.lock().unwrap() = Some(None);
                        let (slot, http, link) = (slot, app.backend.http(), link);
                        app.backend.spawn(async move {
                            let bitchord = crate::hires::probe_link(&link, &http).await;
                            *slot.lock().unwrap() = Some(Some(ProviderVerdicts { bitchord: Some((bitchord.good(), bitchord.message().to_owned())) }));
                        });
                    }
                }
            }
            provider_verdicts(app, ui, &typed, &state);
            ui.add_space(6.0);
        }
        if !app.provider_adding && let Some(v) = &app.provider_last
            && filter_hit("Add a custom provider verdict")
            && FILTER.with_borrow(|f| f.in_section > 0)
        {
            ui.add_space(6.0);
            if let Some((good, msg)) = &v.bitchord {
                ui.label(RichText::new(verdict_line("Bitchord addon", *good, msg)).font(theme::regular(12.5)).color(if *good { theme::GREEN } else { theme::RED }));
            }
        }
    });
}

/// A format's verdict, or how the ask went.
fn verdict_line(format: &str, good: bool, msg: &str) -> String {
    if good {
        format!("{format}: {msg}")
    } else {
        format!("{format}: didn't work ({msg})")
    }
}

/// The verdicts of the add-probe while the row is open — and the moment it's in, the
/// link joins the addon list, the row closes and the verdict stays below.
fn provider_verdicts(app: &mut App, ui: &mut Ui, typed: &str, state: &Option<Option<ProviderVerdicts>>) {
    let Some(Some(v)) = state else { return };
    let link = typed.to_owned();
    let mut added = false;
    if let Some((good, _)) = &v.bitchord
        && *good
        && !app.hires_sources.iter().any(|s| s.trim() == link)
    {
        app.hires_sources.push(link.clone());
        app.hires_enabled.push(true);
        added = true;
    }
    if added {
        app.backend.set_hires_source(&live_sources(app));
        app.apply_sources();
    }
    app.provider_last = Some(v.clone());
    app.provider_adding = false;
    app.provider_draft.clear();
    if let Some((good, msg)) = &v.bitchord {
        ui.label(RichText::new(verdict_line("Bitchord addon", *good, msg)).font(theme::regular(12.5)).color(if *good { theme::GREEN } else { theme::RED }));
    }
}

/// The providers already added: the Bitchord addons, each row with its Test and its
/// switch; removing is the ×. New ones come from the one button above.
fn settings_sources_lists(app: &mut App, ui: &mut Ui) {
    settings_section(ui, "Bitchord addons", None, Some("Addon servers that serve hi-res copies of songs. A switched-off addon keeps its place in the list, but no song is looked up on it."), |ui| {
        bitchord_addons_editor(app, ui);
    });
}

/// The verdict line under a Test: green when the probe reached a working server, red
/// when the link (or the server) is wrong, nothing while it asks.
fn test_line(ui: &mut Ui, state: &Option<Option<(bool, String)>>) {
    let Some(Some((good, msg))) = state else { return };
    let color = if *good { theme::GREEN } else { theme::RED };
    let label = if *good { format!("{msg}") } else { format!("Didn't work: {msg}") };
    ui.label(RichText::new(label).font(theme::regular(12.5)).color(color));
}

/// Settings › General › Updates: the channel to take them from, and a check on demand.
/// A nightly build of the newest changes is published every night there are some; it can
/// break at any time. Stable follows the finished releases only.
fn settings_updates(app: &mut App, ui: &mut Ui) {
    use crate::update::State;
    let mut channel = None;
    settings_section(ui, tr!("settings-updates"), None, None, |ui| {
        // A Flatpak gets whichever version Flatpak gives it: there's no channel to pick.
        if !crate::update::flatpak() {
            let desc = "Stable: finished releases, ready for everyday listening.\nNightly: experimental. It can break at any time.";
            setting_row(ui, tr!("settings-update-channel"), Some(desc), |ui| {
                let btn = dropdown_button(ui, if app.update_nightly { tr!("settings-nightly") } else { tr!("settings-stable") }, 140.0, tr!("settings-update-channel"));
                glass::popup(egui::Popup::menu(&btn), |ui| {
                    ui.set_width(140.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.add_space(4.0);
                    for (label, nightly) in [("Stable", false), ("Nightly", true)] {
                        if option_row(ui, label, nightly == app.update_nightly).clicked() {
                            channel = Some(nightly);
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                });
            });
            divider(ui);
        }
        let status = match app.updater.as_ref().map(|u| u.state()) {
            Some(State::Checking) => tr!("settings-checking-for-updates").to_owned(),
            Some(State::Downloading { percent, .. }) => format!("Downloading… {percent}%"),
            Some(State::Ready { version, .. }) => format!("{version} is downloaded. Select Restart to update to install it"),
            Some(State::Available { version, missing: Some(crate::update::MissingAsset::AppImage), .. }) => format!("{version} is out. No AppImage is available for your system."),
            Some(State::Available { version, missing: Some(crate::update::MissingAsset::Rpm), .. }) => format!("{version} is out. No RPM package is available for your system."),
            Some(State::Available { version, .. }) => format!("{version} is out"),
            Some(State::Failed(e)) => format!("The check failed: {e}"),
            _ => format!("You're on {}. Checks run at launch and every six hours.", crate::update::current_version()),
        };
        let mut check = false;
        setting_row(ui, tr!("settings-check-now"), Some(&status), |ui| {
            ui.add_enabled_ui(super::updatable(), |ui| {
                check = pill(ui, "Check for updates", None, false).clicked();
            });
        });
        if check {
            if let Some(u) = &app.updater {
                u.set_nightly(app.update_nightly);
                u.check();
            }
        }
    });
    if let Some(nightly) = channel {
        app.set_update_nightly(nightly);
    }
}

/// Settings › General › About: where this app comes from. Most of it — the playback
/// engine, the UI, the jam sync, the installers — is ytm-rs's code, and the credit
/// for that belongs with ytm-rs. The README's Acknowledgements has the whole list.
fn settings_about(ui: &mut Ui) {
    settings_section(ui, tr!("settings-about"), None, None, |ui| {
        about_row(ui, "A fork of ytm-rs", "By grapedjuice — most of the code this app runs, from playback to the installers, comes from ytm-rs.", "github.com/grapedjuice/ytm-rs", "https://github.com/grapedjuice/ytm-rs");
        divider(ui);
        about_row(ui, "It continues BitChord-PC-Continued", "By jackychan4891 — in the style of the BitChord Android app by kushagrasinghx, which made the icon and hosts the Listen Together relay.", "github.com/jackychan4891/BitChord-PC-Continued", "https://github.com/jackychan4891/BitChord-PC-Continued");
        divider(ui);
        about_row(ui, "Credits", "Changes and additions by LoserDenji and nxfu, with lyrics providers following ForkChord and ideas from Sonora and Mochy-Music. The full list is in the README's Acknowledgements.", "github.com/LoserDenji/Bitchord-Desktop-Revived", "https://github.com/LoserDenji/Bitchord-Desktop-Revived");
        divider(ui);
        about_row(ui, "License", "BitChord Desktop Revived is free software under the GPL-3.0 license.", "gnu.org/licenses/gpl-3.0", "https://www.gnu.org/licenses/gpl-3.0");
        if filter_show(ui, "Noto Sans Devanagari font license") {
            divider(ui);
            egui::CollapsingHeader::new("Noto Sans Devanagari font license").show(ui, |ui| {
                ui.add(egui::Label::new(include_str!("../../assets/fonts/LICENSE-notosansdevanagari.txt")).wrap().selectable(true));
            });
        }
    });
}

/// One About row: like `setting_row`, but the link rides on its own line under the
/// description instead of in the row's control column — a URL long enough to read
/// won't fit in there beside the text without running over it.
fn about_row(ui: &mut Ui, title: &str, desc: &str, label: &str, url: &str) {
    if !filter_show(ui, &format!("{title} {desc}")) {
        return;
    }
    let w = ui.available_width();
    let title_g = widgets::galley(ui, title, theme::semibold(14.5), theme::text(), w);
    let desc_g = widgets::galley_wrapped(ui, desc, theme::regular(12.5), theme::text_dim(), w, 3);
    let (title_h, desc_h) = (title_g.size().y, desc_g.size().y);
    let color = if theme::light() { Color32::from_rgb(0, 102, 204) } else { Color32::from_rgb(62, 166, 255) };
    let link_g = egui::WidgetText::from(RichText::new(label).font(theme::regular(13.5)).color(color))
        .into_galley(ui, Some(egui::TextWrapMode::Wrap), w, egui::FontSelection::Default);
    let text_h = title_h + 3.0 + desc_h + 6.0 + link_g.size().y;
    let h = (text_h + 26.0).max(58.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let top = rect.center().y - text_h / 2.0;
    ui.painter().galley(pos2(rect.left(), top), title_g, theme::text());
    ui.painter().galley(pos2(rect.left(), top + title_h + 3.0), desc_g, theme::text_dim());
    let lrect = Rect::from_min_size(pos2(rect.left(), top + title_h + 3.0 + desc_h + 6.0), vec2(w, link_g.size().y));
    let mut lui = ui.new_child(egui::UiBuilder::new().max_rect(lrect).layout(egui::Layout::top_down(egui::Align::Min)));
    lui.hyperlink_to(link_g, url);
}

/// Settings › Mini player.
fn settings_mini(app: &mut App, ui: &mut Ui) {
    use super::mini;
    let dir = app.backend.data_dir().to_owned();
    let opengl = crate::renderer::active() == crate::renderer::Renderer::OpenGl;
    let desc = if opengl {
        "Experimental. A small pill that shows its controls when you point at it."
    } else {
        "Experimental. A small pill that shows its controls when you point at it. Needs OpenGL, not Vulkan."
    };
    settings_section(ui, tr!("settings-mini-player"), None, None, |ui| {
        setting_row(ui, tr!("settings-auto-mini-player"), Some(tr!("settings-auto-mini-player-desc")), |ui| {
            toggle(ui, &mut app.auto_mini_on_focus_loss, tr!("settings-auto-mini-player"));
        });
        divider(ui);
        ui.add_enabled_ui(opengl, |ui| {
            setting_row(ui, tr!("settings-pill-mini-player"), Some(desc), |ui| {
                let mut on = opengl && mini::pill_saved(&dir);
                if toggle(ui, &mut on, tr!("settings-pill-mini-player")).changed()
                    && let Err(e) = mini::save_pill(&dir, on)
                {
                    log::warn!("mini player: couldn't save the style: {e}");
                }
            });
            divider(ui);
            setting_row(ui, tr!("settings-mini-autohide"), Some("In lyrics mode, the top bar and player controls slide away, leaving only the lyrics. They come back while you point at the mini player."), |ui| {
                toggle(ui, &mut app.mini.lyrics_autohide, tr!("settings-mini-autohide"));
            });
            divider(ui);
            setting_row(ui, tr!("settings-mini-translation"), Some(tr!("settings-mini-translation-desc")), |ui| {
                toggle(ui, &mut app.mini.translation, tr!("settings-mini-translation"));
            });
            divider(ui);
            setting_row(ui, "Transparent lyrics background", Some("In card lyrics mode, hide the background and border so only the lyrics float on screen."), |ui| {
                toggle(ui, &mut app.mini.transparent_lyrics, "Transparent lyrics background");
            });
            divider(ui);
            setting_row(ui, tr!("settings-mini-pill-extended"), Some("The mini player stays at its hovered width while lyrics are showing, giving the line more room. Pointing at it still shows the controls."), |ui| {
                toggle(ui, &mut app.mini.pill_extended, tr!("settings-mini-pill-extended"));
            });
            // The cover fills the pill's card, which only Windows has.
            if mini::CARD {
                divider(ui);
                setting_row(ui, tr!("settings-mini-cover-bg"), Some("The song's cover art fills the mini player card, dimmed behind the lyrics and controls."), |ui| {
                    toggle(ui, &mut app.mini.cover_bg, tr!("settings-mini-cover-bg"));
                });
                if app.mini.cover_bg {
                    divider(ui);
                    setting_row(ui, tr!("settings-mini-cover-blur"), None, |ui| {
                        step_slider(ui, &mut app.mini.cover_blur, (0.0, 10.0, 1.0), Some(0.0), |v| format!("{}", v.round() as u32), tr!("settings-mini-cover-blur"));
                    });
                    divider(ui);
                    setting_row(ui, tr!("settings-mini-cover-opacity"), None, |ui| {
                        // Fills from the left like a level; a double-click still goes to 100%.
                        step_slider_home(ui, &mut app.mini.cover_opacity, (0.0, 100.0, 1.0), Some(0.0), Some(100.0), |v| format!("{}%", v.round() as u32), tr!("settings-mini-cover-opacity"));
                    });
                }
            }
            divider(ui);
            setting_row(ui, tr!("settings-mini-pill-opacity"), Some(tr!("settings-mini-pill-opacity-desc")), |ui| {
                // Fills from the left like a level; a double-click still goes to 100%.
                step_slider_home(ui, &mut app.mini.pill_opacity, (10.0, 100.0, 1.0), Some(10.0), Some(100.0), |v| format!("{}%", v.round() as u32), tr!("settings-mini-pill-opacity"));
            });
        });
        divider(ui);
        setting_row(ui, tr!("settings-keep-on-top"), Some(tr!("settings-keep-on-top-desc")), |ui| {
            let mut on = app.mini.pinned;
            if toggle(ui, &mut on, tr!("settings-keep-on-top")).changed() {
                app.mini.set_pinned(ui.ctx(), on);
            }
        });
        #[cfg(any(target_os = "macos", windows))]
        ui.add_enabled_ui(app.mini.pinned, |ui| {
            divider(ui);
            setting_row(ui, tr!("settings-mini-all-spaces"), Some(tr!("settings-mini-all-spaces-desc")), |ui| {
                toggle(ui, &mut app.mini.all_spaces, tr!("settings-mini-all-spaces"));
            });
        });
        divider(ui);
        setting_row(ui, tr!("settings-mini-swipe"), Some(tr!("settings-mini-swipe-desc")), |ui| {
            toggle(ui, &mut app.mini.swipe_to_corner, tr!("settings-mini-swipe"));
        });
    });
}

/// Settings › Downloads.
fn settings_downloads(ui: &mut Ui) {
    settings_section(ui, tr!("settings-downloads"), None, Some("Download songs from their menu, or whole albums and playlists from their page. They're saved at the best quality your account gets, tagged with their cover art, and play from the file, even offline."), |ui| {
        let folder = crate::downloads::folder().display().to_string();
        setting_row(ui, tr!("settings-download-folder"), Some(&folder), |ui| {
            if pill(ui, tr!("settings-change"), None, false).clicked() {
                crate::downloads::pick_folder(ui.ctx());
            }
            ui.add_space(6.0);
            if pill(ui, tr!("settings-open"), Some(icon::FOLDER_OPEN), false).clicked() {
                crate::downloads::open_folder();
            }
        });
        divider(ui);
        let label = |f: crate::downloads::FileFormat| match f {
            crate::downloads::FileFormat::Aac => tr!("settings-file-format-aac"),
            crate::downloads::FileFormat::Mp3 => tr!("settings-file-format-mp3"),
        };
        let now = crate::downloads::format();
        // MP3 isn't YouTube's own: what that costs is said once it's picked.
        let desc = if now == crate::downloads::FileFormat::Mp3 { tr!("settings-file-format-mp3-desc") } else { tr!("settings-file-format-desc") };
        setting_row(ui, tr!("settings-file-format"), Some(desc), |ui| {
            let btn = dropdown_button(ui, label(now), 160.0, tr!("settings-file-format"));
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(160.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for f in crate::downloads::FileFormat::ALL {
                    if option_row(ui, label(f), f == now).clicked() {
                        crate::downloads::set_format(f);
                        ui.close();
                    }
                }
            });
        });
    });
}

/// Settings › Lyrics: the better-lyrics extension's options.
fn settings_lyrics(app: &mut App, ui: &mut Ui) {
    settings_section(ui, tr!("settings-lyrics"), None, None, |ui| {
        setting_row(ui, tr!("settings-romanization"), Some("Japanese, Korean, Chinese, Cyrillic and other scripts in Latin letters. Timed with the lyrics when the source has it."), |ui| {
            toggle(ui, &mut app.show_roman, tr!("settings-romanization"));
        });
        if app.show_roman {
            divider(ui);
            setting_row(ui, tr!("settings-roman-only"), Some("Show the romanization in place of each line. Keep the original where no romanization is available."), |ui| {
                toggle(ui, &mut app.roman_only, tr!("settings-roman-only"));
            });
        }
        divider(ui);
        setting_row(ui, tr!("settings-translation"), Some("Translated by Unison, or Google when it can't. Lyrics that ship their own translation use it."), |ui| {
            toggle(ui, &mut app.show_trans, tr!("settings-translation"));
        });
        divider(ui);
        setting_row(ui, tr!("settings-translate-into"), None, |ui| {
            let current = super::lyric_prefs::LANGUAGES.iter().find(|(c, _)| *c == app.lyric_prefs.target)
                .map_or_else(|| app.lyric_prefs.target.clone(), |(c, _)| crate::i18n::content_language_name(c));
            let btn = dropdown_button(ui, &current, 200.0, tr!("settings-translate-into"));
            let just_opened = btn.clicked();
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(200.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    ui.add_space(4.0);
                    for (code, _) in super::lyric_prefs::LANGUAGES {
                        let on = app.lyric_prefs.target == *code;
                        let row = option_row(ui, &crate::i18n::content_language_name(code), on);
                        if on && just_opened {
                            row.scroll_to_me(Some(egui::Align::Center));
                        }
                        if row.clicked() {
                            app.lyric_prefs.target = (*code).to_owned();
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                });
            });
        });
        divider(ui);
        let label = tr!("settings-skip-translation");
        setting_row(ui, label, Some(tr!("settings-skip-translation-desc")), |ui| {
            translation_exceptions(ui, label, &mut app.lyric_prefs);
        });
        divider(ui);
        setting_row(ui, tr!("settings-text-size"), Some(tr!("settings-text-size-desc")), |ui| {
            let (min, max, step) = super::lyric_prefs::TEXT_SCALE;
            let v = &mut app.lyric_prefs.text_scale;
            if ui.add_enabled(*v < max - 0.01, egui::Button::new("+").min_size(vec2(28.0, 26.0))).on_hover_text(tr!("settings-larger")).clicked() {
                *v = ((*v + step) * 10.0).round() / 10.0;
            }
            ui.label(egui::RichText::new(format!("{:.0}%", *v * 100.0)).font(theme::semibold(13.0)));
            if ui.add_enabled(*v > min + 0.01, egui::Button::new("−").min_size(vec2(28.0, 26.0))).on_hover_text(tr!("settings-smaller")).clicked() {
                *v = ((*v - step) * 10.0).round() / 10.0;
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-lyrics-font"), Some(tr!("settings-lyrics-font-desc")), |ui| {
            if let Some(name) = font_picker(ui, &theme::lyric_font_choice(), tr!("settings-lyrics-font"), tr!("settings-lyrics-font-app"), false) {
                theme::set_lyric_font_choice(&name);
                // Applied again next frame, which loads an installed font.
                app.chrome_applied = None;
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-lyrics-full-frame-rate"), Some("Synced lyrics animate as fast as your screen refreshes, such as 144 fps on a 144 Hz monitor, instead of 60. Smoother on fast screens, for more CPU and graphics work."), |ui| {
            if toggle(ui, &mut app.lyrics_full_rate, tr!("settings-lyrics-full-frame-rate")).changed() {
                // A bundle (Settings › Appearance) set this too; a hand change isn't one.
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        // Offsets: seconds taken off the lyrics clock, as the extension's dock sets them.
        for (title, desc, which) in [
            (tr!("settings-timing-offset"), tr!("settings-timing-offset-desc"), 0),
            (tr!("settings-word-synced-trim"), tr!("settings-word-synced-trim-desc"), 1),
            (tr!("settings-line-synced-trim"), tr!("settings-line-synced-trim-desc"), 2),
        ] {
            setting_row(ui, title, Some(desc), |ui| {
                let v = match which {
                    0 => &mut app.lyric_prefs.global_offset,
                    1 => &mut app.lyric_prefs.word_trim,
                    _ => &mut app.lyric_prefs.line_trim,
                };
                if ui.add(egui::Button::new("+").min_size(vec2(28.0, 26.0))).on_hover_text(tr!("settings-later")).clicked() {
                    *v = ((*v + 0.1) * 10.0).round() / 10.0;
                }
                ui.label(egui::RichText::new(format!("{:+.1} s", *v).replace("+0.0", "0.0")).font(theme::semibold(13.0)));
                if ui.add(egui::Button::new("−").min_size(vec2(28.0, 26.0))).on_hover_text(tr!("settings-earlier")).clicked() {
                    *v = ((*v - 0.1) * 10.0).round() / 10.0;
                }
            });
            divider(ui);
        }
        // Source order: the first enabled source with lyrics for a song is shown; the
        // lyrics toolbar can pick another for that song. The row and the order rows
        // with their arrows are one unit in a search.
        let desc = "Tried in this order. Switch one off to skip it; the toolbar under the lyrics picks a different one for a single song.";
        let names = app.lyric_prefs.order.iter().map(|(p, _)| p.name()).collect::<Vec<_>>().join(" ");
        if filter_show(ui, &format!("Lyrics sources {desc} {names} order arrows")) {
            setting_row_shown(ui, tr!("settings-lyrics-sources"), Some(desc), 210.0, |_| {});
            let n = app.lyric_prefs.order.len();
            let mut swap: Option<(usize, usize)> = None;
            for (i, entry) in app.lyric_prefs.order.iter_mut().enumerate() {
                let (p, on) = *entry;
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
                let mut enabled = on;
                if toggle(&mut row, &mut enabled, p.name()).changed() {
                    entry.1 = enabled;
                }
                row.add_space(10.0);
                let kind = match p.sync() {
                    crate::lyrics::SyncKind::Syllable => "syllable",
                    crate::lyrics::SyncKind::Word => "word",
                    crate::lyrics::SyncKind::Line => "line",
                    crate::lyrics::SyncKind::Unsynced => "plain",
                };
                row.label(egui::RichText::new(p.name()).font(theme::semibold(13.5)).color(if on { theme::text() } else { theme::text_dim() }));
                row.label(egui::RichText::new(kind).font(theme::regular(12.0)).color(theme::text_dim()));
                row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(i + 1 < n, egui::Button::new("↓").min_size(vec2(28.0, 24.0))).on_hover_text(tr!("settings-lower")).clicked() {
                        swap = Some((i, i + 1));
                    }
                    if ui.add_enabled(i > 0, egui::Button::new("↑").min_size(vec2(28.0, 24.0))).on_hover_text(tr!("settings-higher")).clicked() {
                        swap = Some((i, i - 1));
                    }
                });
            }
            if let Some((a, b)) = swap {
                app.lyric_prefs.order.swap(a, b);
            }
            ui.add_space(6.0);
        }
    });
}

/// Settings › Appearance › Artist pages: the listener's own signature service.
fn settings_artists(app: &mut App, ui: &mut Ui) {
    settings_section(ui, "Artist pages", None, None, |ui| {
        // The row and its link field are one unit in a search.
        let desc = "A link to your own signature API. Artists get their handwritten signature, with “Signed by …” above it, standing in for their name in the page header; without a signature, their name is set in type.";
        if filter_show(ui, &format!("Signature service {desc} link")) {
            setting_row_shown(ui, "Signature service", Some(desc), 210.0, |_| {});
            divider(ui);
            ui.add_space(12.0);
            if super::text_field(ui, "Link", &mut app.signature_api, false, "https://your-signature-service.example").changed() {
                app.signature_reset();
            }
            ui.add_space(12.0);
        }
    });
}

/// Settings › Appearance.
fn settings_appearance(app: &mut App, ui: &mut Ui) {
    settings_section(ui, tr!("settings-appearance"), None, None, |ui| {
        let desc = if cfg!(windows) {
            "Light or dark pages. System follows Windows' app mode. Now playing stays dark, over the album art."
        } else {
            "Light or dark pages. System follows your system's setting. Now playing stays dark, over the album art."
        };
        let mut pick = None;
        setting_row(ui, tr!("settings-mode"), Some(desc), |ui| {
            let btn = dropdown_button(ui, app.appearance.label(), 160.0, tr!("settings-mode"));
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(160.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for a in theme::Appearance::ALL {
                    if option_row(ui, a.label(), a == app.appearance).clicked() {
                        pick = Some(a);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
        });
        if let Some(a) = pick {
            app.appearance = a;
        }
        divider(ui);
        // The row and its bundle: picking one sets every setting it owns, and changing
        // any of those by hand (here or in Lyrics, for the refresh rate) returns to
        // Custom, so the label never claims a bundle that isn't in force.
        setting_row(ui, "Visual preset", Some("A bundle of the visual settings below. Barebones turns every animation and glow off for older computers — Now playing keeps the theme's own backdrop, held still, and the lyrics take the Light renderer; nothing about playback changes. High visual turns them all on. Changing any of these settings afterwards returns to Custom."), |ui| {
            let mut pick = None;
            let btn = dropdown_button(ui, app.visual.label(), 160.0, "Visual preset");
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(160.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for v in theme::VisualPreset::ALL {
                    if option_row(ui, v.label(), v == app.visual).clicked() {
                        pick = Some(v);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
            if let Some(v) = pick {
                app.visual = v;
                app.apply_visual(Some(ui.ctx()));
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-artist-column"), Some(tr!("settings-artist-column-desc")), |ui| {
            toggle(ui, &mut app.artist_column, tr!("settings-artist-column"));
        });
        divider(ui);
        setting_row(ui, tr!("settings-animated-background"), Some("The album art slowly drifts behind everything."), |ui| {
            if toggle(ui, &mut app.anim_bg, tr!("settings-animated-background")).changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-pulse-with-the-music"), Some("The background swells with the beat."), |ui| {
            if toggle(ui, &mut app.reactive_bg, tr!("settings-pulse-with-the-music")).changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, "Disable heavy blur", Some("Replaces intensive GPU blur — the animated background and the player bar's glass — with clean flat fills. Drastically reduces GPU usage, heat and battery consumption on integrated GPUs."), |ui| {
            if toggle(ui, &mut app.disable_blur, "Disable heavy blur").changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-ambient-light"), Some("Now playing glows with the video's colours around it."), |ui| {
            if toggle(ui, &mut app.ambient_light, tr!("settings-ambient-light")).changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-animated-covers"), Some("Where Apple Music has a clip for a song or its album, the cover moves in Now playing and on the album page, looping while the music plays and holding still when it's paused. Finding them sends each song's title and artist to Apple Music, remembered on disk so each song asks once."), |ui| {
            if toggle(ui, &mut app.animated_covers, tr!("settings-animated-covers")).changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, "Now playing backdrop", Some("What plays behind the full-screen player: the theme's own, or one of the alternatives without editing the theme."), |ui| {
            use crate::preset::BgMode;
            let label = |m: Option<BgMode>| match m {
                None => tr!("settings-theme-default").to_owned(),
                Some(m) => match m {
                    BgMode::Kawarp => "Animated warp".to_owned(),
                    BgMode::CoverStatic => "Blurred cover".to_owned(),
                    BgMode::AccentGradient => "Flat accent".to_owned(),
                    BgMode::Solid => "Solid colour".to_owned(),
                    BgMode::CoverFullbleed => "Full-bleed cover".to_owned(),
                },
            };
            let mut pick: Option<Option<BgMode>> = None;
            let btn = dropdown_button(ui, &label(app.np_bg), 220.0, "Now playing backdrop");
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(220.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for option in [None, Some(BgMode::Kawarp), Some(BgMode::CoverStatic), Some(BgMode::AccentGradient), Some(BgMode::Solid), Some(BgMode::CoverFullbleed)] {
                    if option_row(ui, &label(option), option == app.np_bg).clicked() {
                        pick = Some(option);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
            if let Some(p) = pick {
                app.np_bg = p;
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, "Reduce motion", Some("Every transition lands at once — panels, hover states, the now-playing slide — and a record cover stops spinning. The lyrics' own sweep keeps its timing; how fast it redraws is set in Lyrics."), |ui| {
            if toggle(ui, &mut app.reduce_motion, "Reduce motion").changed() {
                theme::set_motion(!app.reduce_motion);
                theme::install_style(ui.ctx());
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, "Cover shadow and glow", Some("The soft shadow and the glow under the cover in Now playing."), |ui| {
            if toggle(ui, &mut app.cover_fx, "Cover shadow and glow").changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, "Lyric blur and glow", Some("The theme's blur on lines still to come and glow on the word being sung, in Now playing. Off leaves every line sharp and plain — much less work per frame."), |ui| {
            if toggle(ui, &mut app.lyric_fx, "Lyric blur and glow").changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        // Moved in from Lyrics: a visual effect among the others, so the presets reach it
        // (Barebones leaves it off with every other glow).
        setting_row(ui, "Intensive glow", Some("Light the word being sung with a far stronger glow than the theme's own, the way am-lyrics does it. Strength sets how far it goes."), |ui| {
            if toggle(ui, &mut app.lyric_prefs.glow_boost, "Intensive glow").changed() {
                app.visual = theme::VisualPreset::Custom;
            }
        });
        if app.lyric_prefs.glow_boost {
            divider(ui);
            setting_row(ui, "Glow strength", Some("How far the intensive glow goes, from a hint to all the way in."), |ui| {
                let (min, max, step) = super::lyric_prefs::GLOW_STRENGTH;
                let v = &mut app.lyric_prefs.glow_strength;
                if ui.add_enabled(*v < max - 0.01, egui::Button::new("+").min_size(vec2(28.0, 26.0))).on_hover_text("Stronger").clicked() {
                    *v = ((*v + step) * 10.0).round() / 10.0;
                }
                ui.label(egui::RichText::new(format!("{:.0}%", *v * 100.0)).font(theme::semibold(13.0)));
                if ui.add_enabled(*v > min + 0.01, egui::Button::new("−").min_size(vec2(28.0, 26.0))).on_hover_text("Softer").clicked() {
                    *v = ((*v - step) * 10.0).round() / 10.0;
                }
            });
        }
        divider(ui);
        setting_row(ui, "Lyrics renderer", Some("How the synced lyrics are drawn. The looks — ytm-rs's own (the default), the app's BitChord one, and the themes' — change only the lyrics, nothing else about the app. Light, ported from Sonora, draws whole words with a plain clipped sweep and one eased scroll — much the same look for a fraction of the work each frame. It gives up the letter waves, the words' sideways pop and the line's swell; Barebones uses it."), |ui| {
            let mut pick: Option<Option<&'static str>> = None;
            let btn = dropdown_button(ui, if app.lyric_light { "Light" } else { crate::preset::lyric_look_label(&app.lyric_look) }, 200.0, "Lyrics renderer");
            let just_opened = btn.clicked();
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(200.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    ui.add_space(4.0);
                    // Light is the engine, not a look: it draws whichever look is picked
                    // the cheap way, so it stands apart from the looks below.
                    let light = option_row(ui, "Light", app.lyric_light);
                    if app.lyric_light && just_opened {
                        light.scroll_to_me(Some(egui::Align::Center));
                    }
                    if light.clicked() {
                        pick = Some(None);
                        ui.close();
                    }
                    for look in crate::preset::lyric_looks() {
                        let on = !app.lyric_light && look.id == app.lyric_look;
                        let row = option_row(ui, look.label, on);
                        if on && just_opened {
                            row.scroll_to_me(Some(egui::Align::Center));
                        }
                        if row.clicked() {
                            pick = Some(Some(look.id));
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                });
            });
            if let Some(look) = pick {
                // A look rides the full renderer; Light is the engine alone.
                app.lyric_light = look.is_none();
                if let Some(id) = look {
                    app.lyric_look = id.to_owned();
                }
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, "Accent-coloured controls", Some("The play button and volume slider in the accent colour, like the progress line."), |ui| {
            toggle(ui, &mut app.accent_controls, "Accent-coloured controls");
        });
        divider(ui);
        setting_row(ui, "Dynamic colours", Some("The pages take their background and accent from artwork. An artist, album or playlist page wears its own artwork's colours; Home, Search and the rest keep the theme's own. Now playing always follows the song playing, whatever this says. Off, the app keeps its own colours everywhere but Now playing."), |ui| {
            toggle(ui, &mut app.dynamic_colours, "Dynamic colours");
        });
        if app.dynamic_colours {
            divider(ui);
            setting_row(ui, "Follow the playing song", Some("On artist, album and playlist pages, the playing song's artwork colours stand in for the page's own — so an artist page wears them even while another artist's songs play."), |ui| {
                toggle(ui, &mut app.dynamic_playing, "Follow the playing song");
            });
        }
        divider(ui);
        setting_row(ui, "Volume control", Some("How the volume shows at Now playing's left edge. Bar is the slim slider that grows out of the margin; Edge dial is the half disc pressed on the window's border, its level read round the rim. Bar is the app's own look."), |ui| {
            let mut pick = None;
            let btn = dropdown_button(ui, if app.np_vol_dial { "Edge dial" } else { "Bar" }, 160.0, "Volume control");
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(160.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for (label, dial) in [("Bar", false), ("Edge dial", true)] {
                    if option_row(ui, label, dial == app.np_vol_dial).clicked() {
                        pick = Some(dial);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
            if let Some(dial) = pick {
                app.np_vol_dial = dial;
            }
        });
        divider(ui);
        setting_row(ui, "Now playing visualizer", Some("The spectrum of what's playing — Sonora's visualizer, ported — drawn at the foot of Now playing, behind whichever tab is showing. Bars rise from the bottom edge; Wave is a line gliding through the bands with a glow; Both layer them."), |ui| {
            let mut pick = None;
            let btn = dropdown_button(ui, app.np_visualizer.label(), 120.0, "Now playing visualizer");
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(120.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                ui.add_space(4.0);
                for style in crate::ui::visualizer::Style::ALL {
                    if option_row(ui, style.label(), style == app.np_visualizer).clicked() {
                        pick = Some(style);
                        ui.close();
                    }
                }
                ui.add_space(4.0);
            });
            if let Some(style) = pick.filter(|&style| style != app.np_visualizer) {
                app.np_visualizer = style;
                app.visual = theme::VisualPreset::Custom;
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-font"), Some("For the whole app and the lyrics. Any font installed on this computer works, e.g. one made for your language."), |ui| {
            if let Some(name) = font_picker(ui, &theme::font_choice(), tr!("settings-font"), tr!("settings-themes-font"), true) {
                theme::set_font_choice(&name);
                app.chrome_applied = None;
            }
        });
        divider(ui);
        let hidden = app.hidden_playlists.len();
        let desc = match hidden {
            0 => "Nothing hidden. Right-click a playlist in the sidebar to hide it from there.".to_owned(),
            1 => "1 playlist is hidden from the sidebar. Right-click a playlist there to hide or show it.".to_owned(),
            n => format!("{} playlists are hidden from the sidebar. Right-click a playlist there to hide or show it.", thousands(n as u64)),
        };
        setting_row(ui, "Hidden playlists", Some(&desc), |ui| {
            if hidden > 0 && pill(ui, tr!("nav-show-all"), None, false).clicked() {
                app.hidden_playlists.clear();
            }
        });
        divider(ui);
        if cfg!(target_os = "macos") {
            setting_row(ui, tr!("settings-rubber-band-scrolling"), Some(tr!("settings-rubber-band-scrolling-desc")), |ui| {
                toggle(ui, &mut app.rubber_band, tr!("settings-rubber-band-scrolling"));
            });
        }
        divider(ui);
        settings_zoom(ui);
    });
}

/// Settings › Appearance › Zoom: the size of everything, as Ctrl + plus / minus sets it.
fn settings_zoom(ui: &mut Ui) {
    const STEPS: [f32; 9] = [0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];
    let pct = |z: f32| format!("{}%", (z * 100.0).round() as i32);
    let zoom = ui.ctx().zoom_factor();
    let mut pick = None;
    setting_row(ui, tr!("settings-zoom"), Some("Makes everything bigger or smaller. Ctrl + plus and Ctrl + minus do the same, and Ctrl + 0 goes back to 100%."), |ui| {
        let btn = dropdown_button(ui, &pct(zoom), 120.0, tr!("settings-zoom"));
        glass::popup(egui::Popup::menu(&btn), |ui| {
            ui.set_width(120.0);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.add_space(4.0);
            for z in STEPS {
                if option_row(ui, &pct(z), (z - zoom).abs() < 0.005).clicked() {
                    pick = Some(z);
                    ui.close();
                }
            }
            ui.add_space(4.0);
        });
    });
    if let Some(z) = pick {
        ui.ctx().set_zoom_factor(z);
    }
}

/// Settings › General's first card: the project's Discord server — the same place the
/// update catalogue's news lands first.
fn settings_community(ui: &mut Ui) {
    settings_section(ui, "Community", None, None, |ui| {
        setting_row(ui, "Join the Discord server", Some("Release news as it happens, help with the app, and the talk the project runs on."), |ui| {
            if pill(ui, "Join server", Some(icon::USERS), true).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(crate::discord::DISCORD_INVITE));
            }
        });
    });
}

/// Settings › General › Language: the app's own text, from the next start. The pickers in
/// the lyrics translation and Now playing name languages in it too.
fn settings_language(app: &mut App, ui: &mut Ui) {
    use crate::i18n;
    let system = tr!("settings-language-system", language = i18n::name(i18n::resolve(None)));
    settings_section(ui, tr!("settings-language"), None, None, |ui| {
        setting_row(ui, tr!("settings-language"), Some(tr!("settings-language-desc")), |ui| {
            let current = app.language.as_deref().map_or_else(|| system.clone(), i18n::name);
            let btn = dropdown_button(ui, &current, 210.0, tr!("settings-language"));
            let mut pick = None;
            glass::popup(egui::Popup::menu(&btn), |ui| {
                ui.set_width(260.0);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    ui.add_space(4.0);
                    if option_row(ui, &system, app.language.is_none()).clicked() {
                        pick = Some(None);
                        ui.close();
                    }
                    for lang in i18n::LANGUAGES {
                        let checked = app.language.as_deref() == Some(lang.locale);
                        let row = option_row(ui, &i18n::name(lang.locale), checked);
                        // The checked row is already in view when the menu opens from the
                        // button; scroll it to the middle of the list otherwise.
                        if checked && btn.clicked() {
                            row.scroll_to_me(Some(egui::Align::Center));
                        }
                        if row.clicked() {
                            pick = Some(Some(lang.locale));
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                });
            });
            if let Some(l) = pick {
                app.language = l.map(str::to_owned);
            }
        });
    });
}

struct LyricsLanguage {
    code: &'static str,
    name: String,
    folded: String,
}

impl LyricsLanguage {
    fn new(code: &'static str, name: String) -> Self {
        Self { code, folded: super::sorts::fold(&name), name }
    }

    fn matches(&self, filter: &str) -> bool {
        self.code.starts_with(filter) || self.folded.contains(filter)
    }
}

/// Keep the menu open for several picks. The interface language changes only on restart.
fn translation_exceptions(ui: &mut Ui, label: &str, prefs: &mut super::lyric_prefs::Prefs) {
    static LANGUAGES: std::sync::OnceLock<Vec<LyricsLanguage>> = std::sync::OnceLock::new();
    let languages = LANGUAGES.get_or_init(|| {
        let mut names: Vec<_> = super::lyric_prefs::source_languages().map(|(code, key)| {
            // The song info picker distinguishes regions, but these choices cover all of them.
            let name = crate::i18n::content_language_name(key);
            LyricsLanguage::new(code, name.split(['(', '（']).next().unwrap_or(&name).trim().to_owned())
        }).collect();
        names.sort_by_cached_key(|lang| lang.name.to_lowercase());
        names
    });
    let selected = &mut prefs.skip_translation;
    let names = languages.iter().filter(|lang| selected.contains(lang.code)).map(|lang| lang.name.as_str()).collect::<Vec<_>>().join(", ");
    let button = dropdown_button(ui, if names.is_empty() { tr!("ui-none") } else { &names }, 210.0, label);
    glass::popup(egui::Popup::menu(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| {
        ui.set_width(260.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let id = button.id.with("language-filter");
        let mut query = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_default();
        if button.clicked() {
            query.clear();
        }
        let hint = tr!("settings-search");
        let search = ui.add(egui::TextEdit::singleline(&mut query)
            .hint_text(hint)
            .margin(egui::Margin::symmetric(10, 7))
            .desired_width(ui.available_width())).accessible_name(hint);
        if button.clicked() {
            search.request_focus();
        }
        let filter = super::sorts::fold(query.trim());
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            // Otherwise a short result list can flip the popup below the button as you type.
            ui.set_min_height(280.0);
            let mut found = false;
            for lang in languages {
                if !lang.matches(&filter) {
                    continue;
                }
                found = true;
                if option_row(ui, &lang.name, selected.contains(lang.code)).clicked() {
                    if !selected.remove(lang.code) {
                        selected.insert(lang.code);
                    }
                    query.clear();
                    search.request_focus();
                }
            }
            if !found {
                ui.label(tr!("nav-no-results"));
            }
        });
        ui.data_mut(|d| d.insert_temp(id, query));
    });
}

/// Settings › General › Home: the sections hidden from Home (each one's ⋮ › Hide this
/// section), each with a button that brings it back.
fn settings_home(app: &mut App, ui: &mut Ui) {
    settings_section(ui, tr!("settings-hidden-home"), None, None, |ui| {
        if app.hidden_home.is_empty() {
            // As tall as a setting row, the line centered in it like a row's text.
            let text = tr!("settings-hidden-home-none");
            if !filter_show(ui, text) {
                return;
            }
            let w = ui.available_width();
            let base = widgets::ui_base();
            let g = widgets::galley_based(ui, text, theme::regular(13.0), theme::text_dim(), w, base);
            let (rect, _) = ui.allocate_exact_size(vec2(w, (g.size().y + 26.0).max(58.0)), Sense::hover());
            let x = if base.is_some() { rect.right() - g.size().x } else { rect.left() };
            ui.painter().galley(pos2(x, rect.center().y - g.size().y / 2.0), g, theme::text_dim());
            return;
        }
        let mut show = None;
        for (i, t) in app.hidden_home.iter().enumerate() {
            if i > 0 {
                divider(ui);
            }
            setting_row(ui, t, None, |ui| {
                if pill(ui, tr!("settings-hidden-home-show"), None, false).clicked() {
                    show = Some(i);
                }
            });
        }
        if let Some(i) = show {
            app.hidden_home.remove(i);
        }
    });
}

/// Settings › Window.
fn settings_window(app: &mut App, ui: &mut Ui) {
    settings_section(ui, tr!("settings-window"), None, None, |ui| {
        setting_row(ui, tr!("settings-close-to-tray"), Some("Clicking × hides the window and keeps the music playing. The tray icon is always up: left-click brings the window back, and its menu has the transport buttons, Launch at login and Quit. If the icon never shows up, launching BitChord again brings the window back; --no-tray starts a session without an icon, where × quits for real. On Linux, clicking the song in the system's media controls brings it back too, and Ctrl+Q quits."), |ui| {
            toggle(ui, &mut app.close_to_tray, tr!("settings-close-to-tray"));
        });
        // A Wayland window can only be minimized, and can't bring itself back: from the
        // next start the app opens an X11 window instead while this is on. The restart
        // it waits on is the sheet's header button.
        // winit can't keep a Wayland window above others; an X11 one (XWayland) can.
        if crate::wayland_session() {
            divider(ui);
            setting_row(ui, tr!("settings-keep-on-top-wayland"), Some("Wayland doesn't let apps keep their window above others, so the app opens through XWayland instead. Touchpad scrolling doesn't coast there, and text can look softer with fractional scaling."), |ui| {
                toggle(ui, &mut app.mini_x11, tr!("settings-keep-on-top-wayland"));
            });
        }
        // Linux tray icons can't tell a click from a menu request. The icon itself
        // doesn't depend on Close to tray, so the row gates on it existing at all.
        if !app.tray_off && !cfg!(target_os = "linux") {
            divider(ui);
            setting_row(ui, tr!("window-tray-click-plays"), Some("A click on the icon plays or pauses, a moment later, instead of bringing the window back. A double-click brings it back, as does a click with nothing to play."), |ui| {
                toggle(ui, &mut app.tray_click_plays, tr!("window-tray-click-plays"));
            });
        }
        if let Some(e) = &app.tray_error {
            ui.label(RichText::new(e).font(theme::regular(12.5)).color(theme::RED));
            ui.add_space(8.0);
        }
        if crate::notify::SUPPORTED {
            divider(ui);
            let ok = crate::notify::available();
            let desc = if ok {
                "When a new song starts while the window is minimized, in the tray or behind other windows, show its title, artist and cover in a notification."
            } else {
                "Needs the installed app: Windows only shows notifications from apps in the Start menu."
            };
            ui.add_enabled_ui(ok, |ui| {
                setting_row(ui, tr!("settings-song-notifications"), Some(desc), |ui| {
                    toggle(ui, &mut app.song_notifications, tr!("settings-song-notifications"));
                });
            });
        }
        divider(ui);
        setting_row(ui, tr!("settings-media-controls"), Some(tr!("settings-media-controls-desc")), |ui| {
            if toggle(ui, &mut app.media_controls, tr!("settings-media-controls")).changed()
                && let Some(m) = &mut app.media
            {
                m.set_enabled(app.media_controls);
            }
        });
        divider(ui);
        setting_row(ui, "Launch at login", Some("Start BitChord when the computer does. The OS keeps this: the Run key on Windows, an autostart entry on Linux, a launch agent on macOS — and the tray menu's own Launch at login item flips the same switch."), |ui| {
            if toggle(ui, &mut app.launch_at_login, "Launch at login").changed() {
                crate::autostart::set(app.launch_at_login);
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-collapse-sidebar"), Some("Show only icons in the sidebar, for narrow windows. The menu button at its top does the same."), |ui| {
            toggle(ui, &mut app.sidebar_collapsed, tr!("settings-collapse-sidebar"));
        });
    });
}

/// Settings › Advanced: how the window's drawn, which takes a restart.
fn settings_advanced(app: &mut App, ui: &mut Ui) {
    settings_section(ui, tr!("settings-advanced"), None, None, |ui| {
        if cfg!(target_os = "linux") {
            use super::titlebar::Choice;
            let dir = app.backend.data_dir().to_owned();
            let saved = Choice::load(&dir);
            setting_row(ui, tr!("settings-title-bar"), Some("Who draws the window's title bar and buttons. Automatic uses Bitchord's where the desktop draws none (GNOME on Wayland)."), |ui| {
                let btn = dropdown_button(ui, saved.label(), 120.0, tr!("settings-title-bar"));
                glass::popup(egui::Popup::menu(&btn), |ui| {
                    ui.set_width(120.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.add_space(4.0);
                    for c in Choice::ALL {
                        if option_row(ui, c.label(), c == saved).clicked() {
                            if let Err(e) = c.save(&dir) {
                                log::warn!("title bar: couldn't save the setting: {e}");
                            }
                            ui.close();
                        }
                    }
                    ui.add_space(4.0);
                });
            });
            divider(ui);
        }
        let api = crate::renderer::api_name();
        let title = format!("Draw with {api}");
        let desc = format!(
            "Use {api} (wgpu) instead of OpenGL. It isn't faster for this app and takes about three times the memory; try it if OpenGL draws wrong on this computer. If {api} won't start, the app goes back to OpenGL."
        );
        setting_row(ui, &title, Some(&desc), |ui| {
            if toggle(ui, &mut app.wgpu_renderer, &title).changed() {
                use crate::renderer::Renderer;
                let r = if app.wgpu_renderer { Renderer::Wgpu } else { Renderer::OpenGl };
                if let Err(e) = crate::renderer::save(app.backend.data_dir(), r) {
                    log::warn!("renderer: couldn't save the setting: {e}");
                }
            }
        });
        divider(ui);
        setting_row(ui, tr!("settings-settings-file"), Some(tr!("settings-settings-file-desc")), |ui| {
            if pill(ui, tr!("settings-import-settings"), None, false).clicked() {
                app.pick_settings_import(ui.ctx());
            }
            if pill(ui, tr!("settings-export-settings"), None, false).clicked() {
                app.pick_settings_export(ui.ctx());
            }
        });
    });
}

/// Settings › Account › Connections: Last.fm scrobbling.
fn settings_connections(app: &mut App, ui: &mut Ui) {
    settings_section(ui, tr!("settings-connections"), None, None, |ui| {
        let busy = app.lastfm_busy.load(Ordering::Relaxed);
        let desc = match &app.lastfm_user {
            Some(name) => format!("Scrobbling what you play to {name}'s profile."),
            None if busy => "Allow BitChord on the Last.fm page that opened in your browser.".to_owned(),
            None => tr!("settings-lastfm-desc").to_owned(),
        };
        let (mut lf_connect, mut lf_disconnect) = (false, false);
        setting_row(ui, "Last.fm", Some(&desc), |ui| {
            if app.lastfm_user.is_some() {
                lf_disconnect = pill(ui, tr!("settings-disconnect"), None, false).clicked();
            } else if busy {
                ui.spinner();
            } else {
                lf_connect = pill(ui, tr!("settings-connect"), None, false).clicked();
            }
        });
        if lf_connect {
            app.lastfm_sign_in();
        }
        if lf_disconnect {
            app.lastfm_sign_out();
        }

        divider(ui);

        let lb_busy = app.listenbrainz_busy.load(Ordering::Relaxed);
        let lb_desc = match &app.listenbrainz_user {
            Some(name) => format!("Scrobbling what you play to {name}'s profile."),
            None if lb_busy && app.listenbrainz_web_busy => {
                "Sign in to ListenBrainz in the window that opened.".to_owned()
            }
            None if lb_busy => "Validating your ListenBrainz user token...".to_owned(),
            None => "Scrobble what you play to your ListenBrainz profile.".to_owned(),
        };
        let (mut lb_web, mut lb_disconnect, mut lb_toggle_token) = (false, false, false);
        setting_row_wide(ui, "ListenBrainz", Some(&lb_desc), 240.0, |ui| {
            if app.listenbrainz_user.is_some() {
                lb_disconnect = pill(ui, tr!("settings-disconnect"), None, false).clicked();
            } else if lb_busy {
                ui.spinner();
            } else {
                ui.spacing_mut().item_spacing.x = 8.0;
                lb_web = pill(ui, "Sign in", None, false).clicked();
                let tok_lbl = if app.listenbrainz_show_token { "Hide token" } else { "Use token" };
                lb_toggle_token = pill(ui, tok_lbl, None, app.listenbrainz_show_token).clicked();
            }
        });
        if lb_web {
            app.listenbrainz_sign_in_web();
        }
        if lb_disconnect {
            app.listenbrainz_sign_out();
        }
        if lb_toggle_token {
            app.listenbrainz_show_token = !app.listenbrainz_show_token;
        }
        if app.listenbrainz_user.is_none() && !lb_busy && app.listenbrainz_show_token {
            ui.add_space(4.0);
            let mut submit = false;
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 36.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if pill(ui, tr!("settings-connect"), None, false).clicked() {
                        submit = true;
                    }
                    let w = ui.available_width().max(160.0);
                    let resp = ui.add_sized(
                        vec2(w, 34.0),
                        egui::TextEdit::singleline(&mut app.listenbrainz_token_draft)
                            .password(true)
                            .align(egui::Align2::LEFT_CENTER)
                            .hint_text("Paste User Token from listenbrainz.org/settings"),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                },
            );
            ui.add_space(6.0);
            if submit {
                let token = app.listenbrainz_token_draft.trim().to_owned();
                if token.is_empty() {
                    app.toast("Enter a ListenBrainz user token.");
                } else {
                    app.listenbrainz_sign_in_token(token);
                }
            }
        }

        // Spotify's canvas behind the lyrics panel — BitChord-PC's CanvasToggle,
        // offered only once signed in to Spotify.
        if app.transfer.spotify_session() {
            divider(ui);
            setting_row(ui, tr!("settings-canvas"), Some(tr!("settings-canvas-desc")), |ui| {
                if toggle(ui, &mut app.spotify_canvas, tr!("settings-canvas")).changed() {
                    // A song playing while the switch turns off stops asking and showing,
                    // and its decoder stops with the view — the clip kept looping and
                    // asking for frames otherwise, its backdrop long gone.
                    app.canvas_lyrics.clear();
                    app.motion_views.retain(|k, _| !k.starts_with("lyrics:"));
                }
            });
        }
    });
}

/// Settings › Network: the proxy everything goes through, a connection test, and a
/// restart when the setting changed.
fn network(app: &mut App, ui: &mut Ui) {
    use crate::proxy::{self, Setting};
    const HIGHLIGHT_SECS: f64 = 3.0;
    setting_row(ui, "Backup stream", Some("Play songs through Safari's HLS when YouTube refuses the usual stream partway, as VPNs make it. Starts each song a little slower."), |ui| {
        let response = toggle(ui, &mut app.backup_stream, "Backup stream");
        let now = ui.input(|input| input.time);
        if std::mem::take(&mut app.reveal_backup_setting) {
            response.scroll_to_me(Some(egui::Align::Center));
            response.request_focus();
            app.backup_setting_highlight_until = now + HIGHLIGHT_SECS;
        }
        let remaining = app.backup_setting_highlight_until - now;
        if remaining > 0.0 {
            let elapsed = (HIGHLIGHT_SECS - remaining) as f32;
            let pulse = 0.5 + 0.5 * (elapsed * std::f32::consts::TAU).cos();
            let fade = (remaining / 0.25).min(1.0) as f32;
            let color = theme::with_alpha(app.accent_color(), (0.2 + 0.8 * pulse) * fade);
            let stroke = egui::Stroke::new(2.0, color);
            ui.painter().rect_stroke(response.rect.expand(4.0), response.rect.height() / 2.0 + 4.0, stroke, egui::StrokeKind::Outside);
            ui.ctx().request_repaint();
        }
        if response.changed() {
            app.backend.set_backup_stream(app.backup_stream);
        }
    });
    divider(ui);
    let same = |a: &Setting, b: &Setting| std::mem::discriminant(a) == std::mem::discriminant(b);
    let mut pick = None;
    setting_row(ui, tr!("settings-proxy"), Some("Send everything BitChord fetches through a proxy: songs, lyrics, sign-in and Listen together."), |ui| {
        let btn = dropdown_button(ui, app.proxy_mode.label(), 220.0, tr!("settings-proxy"));
        glass::popup(egui::Popup::menu(&btn), |ui| {
            ui.set_width(220.0);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.add_space(4.0);
            for s in [Setting::System, Setting::Off, Setting::Custom(String::new())] {
                if option_row(ui, s.label(), same(&s, &app.proxy_mode)).clicked() {
                    pick = Some(s);
                    ui.close();
                }
            }
            ui.add_space(4.0);
        });
    });
    if let Some(s) = pick {
        app.proxy_error = None;
        *app.proxy_test.lock().unwrap() = None;
        app.proxy_mode = s.clone();
        // System and Off take effect as picked; a custom address once it's saved.
        if !matches!(s, Setting::Custom(_)) {
            match proxy::save(app.backend.data_dir(), &s) {
                Ok(()) => app.proxy_saved = s,
                Err(e) => app.proxy_error = Some(format!("{e:#}")),
            }
        }
    }
    match &app.proxy_mode {
        Setting::System => {
            divider(ui);
            match (proxy::system(), cfg!(windows)) {
                (Some(p), true) => {
                    setting_row(ui, tr!("settings-system-proxy"), Some(&format!("Windows is set to use {}.", proxy::redact(&p))), |_| {});
                }
                (None, true) => {
                    setting_row(ui, tr!("settings-system-proxy"), Some("Windows isn't set to use a proxy, so BitChord connects directly."), |_| {});
                }
                (Some(p), false) => {
                    setting_row(ui, tr!("settings-system-proxy"), Some(&format!("The environment sets {}.", proxy::redact(&p))), |_| {});
                }
                (None, false) => {
                    setting_row(ui, tr!("settings-system-proxy"), Some("No HTTPS_PROXY or ALL_PROXY is set, so BitChord connects directly."), |_| {});
                }
            }
        }
        Setting::Custom(_) => {
            divider(ui);
            // The address, its Save and the note are the Proxy row's unit in a search.
            if filter_show(ui, "Proxy custom address save password secret store") {
                ui.add_space(12.0);
                super::text_field(ui, "Address", &mut app.proxy_url, false, "http://127.0.0.1:8080 or socks5://user:pass@host:1080");
                ui.add_space(10.0);
                let custom = Setting::Custom(app.proxy_url.trim().to_owned());
                let saved = app.proxy_saved == custom;
                let mut save = false;
                ui.horizontal(|ui| {
                    save = pill(ui, if saved { tr!("settings-saved") } else { tr!("settings-save") }, None, !saved).clicked() && !saved;
                    ui.add_space(8.0);
                    // Wrapped to the room left in the row: egui's label in a horizontal
                    // row runs on past the edge, widening the whole Network card.
                    ui.add(egui::Label::new(RichText::new(format!("A password in the address is kept in {}.", super::secret_store())).font(theme::regular(12.5)).color(theme::text_dim())).wrap());
                });
                if save {
                    match proxy::save(app.backend.data_dir(), &custom) {
                        Ok(()) => {
                            app.proxy_saved = custom;
                            app.proxy_error = None;
                        }
                        Err(e) => app.proxy_error = Some(format!("{e:#}")),
                    }
                }
                ui.add_space(12.0);
            }
        }
        Setting::Off => {}
    }
    if let Some(e) = &app.proxy_error
        && filter_show(ui, "proxy error didn't connect save")
    {
        ui.label(RichText::new(e).font(theme::regular(12.5)).color(theme::RED));
        ui.add_space(8.0);
    }
    divider(ui);
    let result = app.proxy_test.lock().unwrap().clone();
    let desc = match &result {
        Some(Some((_, msg))) => msg.clone(),
        Some(None) => tr!("settings-checking").to_owned(),
        None => tr!("settings-proxy-test-desc").to_owned(),
    };
    setting_row(ui, tr!("settings-test-connection"), Some(&desc), |ui| {
        if matches!(result, Some(None)) {
            ui.spinner();
        } else if pill(ui, tr!("settings-test"), None, false).clicked() {
            let s = match &app.proxy_mode {
                Setting::Custom(_) => Setting::Custom(app.proxy_url.trim().to_owned()),
                other => other.clone(),
            };
            let (slot, b) = (app.proxy_test.clone(), app.backend.clone());
            *slot.lock().unwrap() = Some(None);
            app.backend.spawn(async move {
                let out = match proxy::test(&s).await {
                    Ok(t) => (true, format!("Working: YouTube Music answered in {} ms.", t.as_millis())),
                    Err(e) => (false, format!("Didn't connect: {e:#}")),
                };
                *slot.lock().unwrap() = Some(Some(out));
                b.wake();
            });
        }
    });
}

/// A font setting: its default, a bundled face, or one installed on this PC.
/// Returns the new choice ("" for `default`, the font it falls back to). `latin_only`
/// leaves out installed fonts without Latin letters.
fn font_picker(ui: &mut Ui, current: &str, label: &str, default: &str, latin_only: bool) -> Option<String> {
    let btn = dropdown_button(ui, if current.is_empty() { default } else { current }, 220.0, label);
    let just_opened = btn.clicked();
    let mut picked = None;
    glass::popup(egui::Popup::menu(&btn), |ui| {
        ui.set_width(220.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            ui.add_space(4.0);
            let mut row = |ui: &mut Ui, label: &str, value: &str| {
                let on = current.eq_ignore_ascii_case(value);
                let r = option_row(ui, label, on);
                if on && just_opened {
                    r.scroll_to_me(Some(egui::Align::Center));
                }
                if r.clicked() {
                    picked = Some(value.to_owned());
                    ui.close();
                }
            };
            row(ui, default, "");
            for name in theme::BUNDLED_FONTS {
                row(ui, name, name);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(RichText::new("Installed on this computer").font(theme::semibold(12.0)).color(theme::text_faint()));
            });
            ui.add_space(4.0);
            let ctx = ui.ctx().clone();
            match theme::installed_fonts(move || ctx.request_repaint()) {
                Some(fonts) => {
                    for f in fonts.iter().filter(|f| f.latin || !latin_only) {
                        row(ui, &f.name, &f.name);
                    }
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(RichText::new(tr!("settings-looking-for-fonts")).font(theme::regular(13.0)).color(theme::text_dim()));
                    });
                }
            }
            ui.add_space(4.0);
        });
    });
    picked.filter(|p| *p != current)
}

/// Where the music plays, by name: the sound card's or the speakers', saying so if
/// they're not there. Speakers are found in the background, so this is read afresh.
pub(super) fn destination_label(app: &App) -> String {
    use crate::audio::OutputMode;
    use crate::destination::{self, Destination};
    match &app.destination {
        Destination::Local(_) if cfg!(windows) && app.output_mode == OutputMode::Asio => app
            .asio_device
            .as_deref()
            .and_then(|id| app.asio_devices.iter().find(|d| d.id == id).map(|d| d.name.clone()))
            .filter(|n| !n.is_empty())
            .or_else(|| (!app.asio_device_name.is_empty()).then(|| app.asio_device_name.clone()))
            .unwrap_or_else(|| "ASIO driver".to_owned()),
        Destination::Local(None) => super::system_device_label().to_owned(),
        Destination::Local(Some(id)) => card_label(id, &app.destination_name, &app.output_devices).unwrap_or_else(|missing| missing),
        Destination::Remote { members, .. } => match destination::find_all(members) {
            Some(found) => found.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", "),
            None => not_connected(&app.destination_name),
        },
    }
}

/// A sound card by name: as `devices` lists it, or as `saved` while nothing could be
/// listed. `Err` is the name saying it isn't connected, as Play on shows it.
pub(super) fn card_label(id: &str, saved: &str, devices: &[crate::audio::OutputDevice]) -> Result<String, String> {
    match devices.iter().find(|d| d.id == id) {
        Some(d) => Ok(d.name.clone()),
        None if devices.is_empty() => Ok(saved.to_owned()),
        None => Err(not_connected(saved)),
    }
}

/// `name`, saying it isn't connected.
fn not_connected(name: &str) -> String {
    format!("{} (not connected)", if name.is_empty() { "?" } else { name })
}

fn play_on_picker(app: &mut App, ui: &mut Ui) {
    let live = app.audio.active_output();
    let label = if live.fallback_reason.is_some() {
        let name = if live.device_name.is_empty() { destination_label(app) } else { live.device_name };
        format!("{name} (Shared)")
    } else if cfg!(windows) && app.output_mode == crate::audio::OutputMode::WasapiExclusive && !app.destination.is_remote() {
        format!("{} (Exclusive)", destination_label(app))
    } else {
        destination_label(app)
    };
    let btn = dropdown_button(ui, &label, 210.0, "Output device");
    play_on_menu(app, &btn, 340.0);
}

fn output_mode_bar(app: &mut App, ui: &mut Ui) {
    use crate::audio::OutputMode;
    let total_w = (ui.available_width() - 16.0).max(180.0);
    let each_w = total_w / OutputMode::ALL.len() as f32;
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        let (bar_rect, _) = ui.allocate_exact_size(vec2(total_w, 30.0), Sense::hover());
        ui.painter().rect_filled(bar_rect, 8.0, theme::glass(0.06));
        for (i, mode) in OutputMode::ALL.into_iter().enumerate() {
            let cell = Rect::from_min_size(pos2(bar_rect.left() + i as f32 * each_w, bar_rect.top()), vec2(each_w, 30.0)).shrink(2.0);
            let resp = ui.interact(cell, ui.scope_id().with(("output-mode", mode.key())), Sense::click());
            let resp = widgets::named(resp, mode.label()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let active = app.output_mode == mode;
            let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
            if active {
                ui.painter().rect_filled(cell, 6.0, theme::with_alpha(accent, 0.28));
            } else if h > 0.0 {
                ui.painter().rect_filled(cell, 6.0, theme::glass(0.08 * h));
            }
            let fg = if active { theme::text() } else { theme::text_dim() };
            let font = if active { theme::semibold(12.5) } else { theme::regular(12.5) };
            ui.painter().text(cell.center(), Align2::CENTER_CENTER, mode.short_label(), font, fg);
            if resp.clicked() {
                app.output_mode = mode;
                if mode == OutputMode::Asio {
                    app.asio_devices = crate::audio::asio_devices();
                    if app.asio_device.is_none() && let Some(first) = app.asio_devices.first() {
                        app.asio_device = Some(first.id.clone());
                        app.asio_device_name = first.name.clone();
                    }
                }
                if app.destination.is_remote() {
                    app.destination = crate::destination::Destination::Local(None);
                    app.destination_name.clear();
                    app.apply_output();
                } else {
                    app.apply_output_mode();
                }
            }
        }
    });
    ui.add_space(4.0);
}

/// "Play on", from `btn`: this computer's sound cards, then speakers on the network.
/// For Settings › Play on and the player bar's button.
pub(super) fn play_on_menu(app: &mut App, btn: &egui::Response, width: f32) {
    use crate::audio::OutputMode;
    use crate::destination::{self, Destination};
    // Listed when opened, so a device that just connected shows up. Only then: the player
    // bar draws this every frame, and listing asks the system each time.
    let opened = btn.clicked();
    // When speakers began to be looked for, to say so for a while: they answer in seconds.
    let since = egui::Id::unique("play-on-looking");
    let mut pick: Option<(Destination, String)> = None;
    // It stays open on a pick, to watch the speaker connect or pick again.
    glass::popup(egui::Popup::menu(btn).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| {
        if opened {
            let card = match &app.destination {
                Destination::Local(id) => id.as_deref(),
                Destination::Remote { .. } => None,
            };
            app.output_devices = crate::audio::output_devices(card);
            app.asio_devices = crate::audio::asio_devices();
            destination::discover();
            // The time first: reading it inside `data_mut` would wait on the lock it holds.
            let now = ui.ctx().input(|i| i.time);
            ui.ctx().data_mut(|d| d.insert_temp(since, now));
        }
        // Speakers turn up as they answer, and connect a while after they're picked.
        app.speakers_wanted = Some(std::time::Instant::now());
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        ui.set_width(width);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
            ui.add_space(4.0);
            if cfg!(windows) {
                super::nowplaying::menu_caption(ui, "Output mode");
                output_mode_bar(app, ui);
            }
            let speaker = Some(theme::icon::VOLUME_2);
            if cfg!(windows) && app.output_mode == OutputMode::Asio {
                super::nowplaying::menu_caption(ui, "ASIO drivers");
                let drivers = app.asio_devices.clone();
                if drivers.is_empty() {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                    widgets::text_at(ui, pos2(r.left() + 14.0, r.center().y - 8.0), "No ASIO drivers registered", theme::regular(13.0), theme::text_faint(), r.width() - 28.0);
                } else {
                    for d in drivers {
                        let selected = !app.destination.is_remote() && app.asio_device.as_ref() == Some(&d.id);
                        if option_row_marked(ui, &d.name, Some(theme::icon::DISC_3), selected).clicked() {
                            app.connect.link.remote_stop();
                            if let Some(remote_id) = app.connect.remote_peer_id().map(str::to_owned)
                                && !super::connect::take_back_from_phone(app, &remote_id)
                            {
                                continue;
                            }
                            app.asio_device = Some(d.id);
                            app.asio_device_name = d.name;
                            if app.destination.is_remote() {
                                app.destination = Destination::Local(None);
                                app.destination_name.clear();
                                app.apply_output();
                            } else {
                                app.apply_output_mode();
                            }
                            ui.close();
                        }
                    }
                    if option_row_marked(ui, "Open ASIO control panel", Some(theme::icon::SETTINGS), false).clicked() {
                        app.audio.open_asio_panel();
                    }
                }
            } else {
                super::nowplaying::menu_caption(ui, "On this computer");
                // A sound card plays at once: nothing to watch, so the menu closes as it did.
                if option_row_marked(ui, super::system_device_label(), speaker, app.destination == Destination::Local(None)).clicked() {
                    pick = Some((Destination::Local(None), String::new()));
                    ui.close();
                }
                for d in &app.output_devices {
                    if option_row_marked(ui, &d.name, speaker, app.destination == Destination::Local(Some(d.id.clone()))).clicked() {
                        pick = Some((Destination::Local(Some(d.id.clone())), d.name.clone()));
                        ui.close();
                    }
                }
            }
            if cfg!(windows) && app.output_mode.is_exclusive() && !app.destination.is_remote() {
                super::nowplaying::menu_divider(ui);
                let live = app.audio.active_output();
                if let Some(reason) = &live.fallback_reason {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                    widgets::text_at(ui, pos2(r.left() + 14.0, r.center().y - 7.0), &format!("Shared fallback: {reason}"), theme::regular(12.0), theme::RED, r.width() - 28.0);
                } else if live.sample_rate > 0 {
                    let summary = output_format_summary(&live, app.audio.status.bit_perfect());
                    let label = format!("{} · {summary}", live.mode.short_label());
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                    widgets::text_at(ui, pos2(r.left() + 14.0, r.center().y - 7.0), &label, theme::regular(12.0), theme::text_dim(), r.width() - 28.0);
                }
                if option_row_marked(ui, "Bit-perfect mode", Some(theme::icon::SPARKLES), app.bit_perfect).clicked() {
                    app.bit_perfect = !app.bit_perfect;
                    app.set_bit_perfect();
                }
                if option_row_marked(ui, "Lock volume at 100%", speaker, app.lock_volume).clicked() {
                    app.lock_volume = !app.lock_volume;
                    app.set_lock_volume();
                }
            }
            // The paired phones this computer can hand its music to (Mochy Link).
            let link = app.connect.link.state();
            let steering = link.remote.as_ref().map(|r| r.id.clone());
            let devices: Vec<crate::mochy_link::DeviceView> =
                link.devices.iter().filter(|d| d.kind != "tv" && d.remote_control).cloned().collect();
            if !devices.is_empty() {
                super::nowplaying::menu_divider(ui);
                super::nowplaying::menu_caption(ui, "On your devices");
                for d in &devices {
                    let steered = steering.as_deref() == Some(d.id.as_str());
                    let detail = if steered {
                        "Playing there"
                    } else if d.live {
                        "Around, tap to play there"
                    } else {
                        "Not around right now"
                    };
                    if phone_row(ui, &d.name, detail, steered, d.live).clicked() {
                        if steered {
                            continue;
                        }
                        if !d.live {
                            app.toast(format!("{} isn't around. Open Mochy there and try again.", d.name));
                            continue;
                        }
                        // What plays here moves over from the same spot in the same
                        // song; while a phone is the one playing, that spot is where
                        // it has got to, not where this computer's speaker last was.
                        let position = if app.steered().is_some() {
                            app.steer_position()
                        } else {
                            app.resume_at.unwrap_or_else(|| app.audio.status.position_smooth()).as_secs_f64()
                        };
                        let songs = app.current().map(|_| app.queue.tracks.clone()).unwrap_or_default();
                        // The hub says both ends of it: the refusal when the
                        // phone turns the queue away, and "Playing on …" only
                        // once it has taken them.
                        // Defer Connect release until Mochy actually accepts the handoff.
                        app.connect.defer_release_for_mochy(&d.id);
                        app.connect.link.hand_over(&d.id, songs, app.queue.index.unwrap_or(0), position);
                        ui.close();
                    }
                }
            }
            super::nowplaying::menu_divider(ui);
            super::nowplaying::menu_caption(ui, tr!("settings-on-your-network"));
            // Speakers need the network looked over, which the firewall may ask about:
            // only once it's asked for. The menu stays open for them to turn up.
            if !app.local_network {
                if hint_row(ui, theme::icon::AIRPLAY, tr!("settings-local-network"), tr!("settings-local-network-hint")).clicked() {
                    app.local_network = true;
                    app.set_local_network();
                    let now = ui.input(|i| i.time);
                    ui.data_mut(|d| d.insert_temp(since, now));
                }
            } else {
                let found = destination::receivers();
                let state = app.audio.remote_state();
                for r in &found {
                    if speaker_row(ui, r, app.destination.has(&r.id), &state).clicked() {
                        pick = Some((Destination::speaker(r), r.name.clone()));
                    }
                }
                // Looking, for a while after it's opened; then nothing, or that there's none.
                const LOOKING: f64 = 8.0;
                let now = ui.input(|i| i.time);
                let looking = ui.data(|d| d.get_temp::<f64>(since)).is_some_and(|t| now - t < LOOKING);
                let note = match (looking, found.is_empty()) {
                    (true, true) => Some(tr!("settings-airplay-searching")),
                    (true, false) => Some("Looking for more speakers…"),
                    (false, true) => Some(tr!("settings-speakers-none")),
                    (false, false) => None,
                };
                if let Some(note) = note {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                    if looking {
                        spinner(ui, pos2(r.left() + 20.0, r.center().y), 5.0, theme::text_faint());
                    }
                    widgets::text_at(ui, pos2(r.left() + 38.0, r.center().y - 8.0), note, theme::regular(13.0), theme::text_faint(), r.width() - 50.0);
                }
            }
            ui.add_space(4.0);
            divider(ui);
            let phone_snap = app.connect.manager.snapshot();
            let connected_phones: Vec<_> = phone_snap
                .devices
                .into_iter()
                .filter(|d| d.paired && d.connected)
                .collect();
            let mut handoff_to: Option<String> = None;
            let mut take_back_id: Option<String> = None;
            for phone in &connected_phones {
                let is_remote = app.connect.remote_peer_id() == Some(phone.id.as_str());
                let label = if is_remote {
                    format!("{} (playing)", phone.name)
                } else {
                    format!("Play on {}", phone.name)
                };
                if option_row_marked(ui, &label, Some(theme::icon::LINK), is_remote).clicked() {
                    if is_remote {
                        take_back_id = Some(phone.id.clone());
                    } else {
                        handoff_to = Some(phone.id.clone());
                    }
                    ui.close();
                }
            }
            if let Some(id) = handoff_to {
                super::connect::transfer_to_phone(app, &id);
            } else if let Some(id) = take_back_id {
                super::connect::take_back_from_phone(app, &id);
            }
            let phone_label = match app.connect.active_remote_name() {
                Some(phone) => format!("Connect to Phone · {phone}"),
                None => "Connect to Phone".to_owned(),
            };
            if option_row_marked(ui, &phone_label, Some(theme::icon::LINK), false).clicked() {
                settings_open(app, SettingsTab::PhoneConnect);
                app.actions.push(Action::Go(Page::Settings));
                ui.close();
            }
            let mochy_label = match app.connect.link.state().remote.as_ref().map(|r| r.name.clone()) {
                Some(phone) => format!("Steering {phone}"),
                None => "Devices (Mochy Link)".to_owned(),
            };
            if option_row_marked(ui, &mochy_label, Some(theme::icon::LINK), false).clicked() {
                settings_open(app, SettingsTab::Devices);
                app.actions.push(Action::Go(Page::Settings));
                ui.close();
            }
            ui.add_space(4.0);
        });
    });
    if let Some((to, name)) = pick {
        // A destination picked here is this computer's own sound again, so
        // whatever phone was being steered lets go: its control ends and the
        // queue set aside for it comes back, rather than the speaker changing
        // while the buttons still steer the phone.
        if let Some(remote_id) = app.connect.remote_peer_id().map(str::to_owned)
            && !super::connect::take_back_from_phone(app, &remote_id)
        {
            return;
        }
        app.connect.link.remote_stop();
        app.set_destination(to, name);
    }
}

/// The sound cards a pin's picker offers: all but the one the other pin has, as two pins
/// on one card would switch nowhere.
fn pin_choices<'a>(devices: &'a [crate::audio::OutputDevice], other: Option<&super::Pin>) -> impl Iterator<Item = &'a crate::audio::OutputDevice> {
    let other = other.map(|(to, _)| to.clone());
    devices.iter().filter(move |d| other.as_ref().is_none_or(|o| *o != crate::destination::Destination::Local(Some(d.id.clone()))))
}

/// Which of the two pins a picker edits.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    A,
    B,
}

/// The picker for a pinned device (Settings > Playback): the sound cards alone, and
/// nothing pinned to unpin. The switch shortcut (Settings > Keyboard shortcuts) jumps
/// between the two pins.
fn pinned_device_picker(app: &mut App, ui: &mut Ui, slot: Slot) {
    use crate::destination::Destination;
    let (picked, other) = match slot {
        Slot::A => (&app.pinned_a, &app.pinned_b),
        Slot::B => (&app.pinned_b, &app.pinned_a),
    };
    let label = match slot {
        Slot::A => tr!("settings-pin-a"),
        Slot::B => tr!("settings-pin-b"),
    };
    let current = match picked {
        None => tr!("settings-pin-none").to_owned(),
        Some((Destination::Local(Some(id)), name)) => card_label(id, name, &app.pin_devices).unwrap_or_else(|missing| missing),
        Some((_, name)) => name.clone(),
    };
    let btn = dropdown_button(ui, &current, 160.0, label);
    if btn.clicked() {
        // Listed around this pin, so on Linux the way ALSA plays it is the one offered.
        let card = match picked {
            Some((Destination::Local(id), _)) => id.as_deref(),
            _ => None,
        };
        app.pin_devices = crate::audio::output_devices(card);
    }
    let mut pick: Option<Option<(Destination, String)>> = None;
    glass::popup(egui::Popup::menu(&btn), |ui| {
        ui.set_width(300.0);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            ui.add_space(4.0);
            if option_row(ui, tr!("settings-pin-none"), picked.is_none()).clicked() {
                pick = Some(None);
                ui.close();
            }
            for d in pin_choices(&app.pin_devices, other.as_ref()) {
                let checked = picked.as_ref().is_some_and(|(cur, _)| *cur == Destination::Local(Some(d.id.clone())));
                if option_row(ui, &d.name, checked).clicked() {
                    pick = Some(Some((Destination::Local(Some(d.id.clone())), d.name.clone())));
                    ui.close();
                }
            }
            ui.add_space(4.0);
        });
    });
    if let Some(pick) = pick {
        match slot {
            Slot::A => app.pinned_a = pick,
            Slot::B => app.pinned_b = pick,
        }
    }
}

/// A small circle going round, for something on its way.
fn spinner(ui: &Ui, center: egui::Pos2, radius: f32, color: egui::Color32) {
    let a = ui.input(|i| i.time) as f32 * 6.0;
    let points = (0..16).map(|i| {
        let t = a + i as f32 * 0.28;
        center + vec2(t.cos(), t.sin()) * radius
    });
    ui.painter().add(egui::Shape::line(points.collect(), egui::Stroke::new(1.5, color)));
    // Fifteen updates per second keep the spinner legible without extra layout work.
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(66));
}

/// A speaker on the network in "Play on": its kind's icon, its name and kind, and on the
/// one picked a check, a spinner while it connects, or why it isn't playing under it.
fn speaker_row(ui: &mut Ui, r: &crate::destination::Receiver, selected: bool, state: &crate::audio::RemoteState) -> egui::Response {
    use crate::audio::RemoteState;
    let why = match state {
        RemoteState::Failed(why) if selected => Some(why.as_str()),
        _ => None,
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), if why.is_some() { 52.0 } else { 34.0 }), Sense::click());
    let resp = widgets::named(resp, &r.name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 || selected {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.05 * selected as u8 as f32 + 0.08 * h));
    }
    let kind = r.best();
    let y = rect.top() + 17.0;
    let x = rect.left() + 38.0;
    widgets::icon_at(ui, pos2(rect.left() + 20.0, y), kind.icon(), 15.0, theme::text_dim());
    let label = ui.painter().layout_no_wrap(kind.label().to_owned(), theme::regular(12.0), theme::text_faint());
    // At the edge, leaving room for the check only on the row that has it.
    let label_x = rect.right() - if selected { 36.0 } else { 12.0 } - label.size().x;
    ui.painter().galley(pos2(label_x, y - label.size().y / 2.0), label, theme::text_faint());
    let font = if selected { theme::semibold(14.0) } else { theme::regular(14.0) };
    widgets::text_at_elided(ui, pos2(x, y - 9.0), &r.name, font, theme::text(), label_x - 10.0 - x);
    if selected {
        let mark = pos2(rect.right() - 16.0, y);
        if *state == RemoteState::Connecting {
            spinner(ui, mark, 6.0, theme::text());
        } else {
            widgets::icon_at(ui, mark, theme::icon::CHECK, 15.0, theme::text());
        }
    }
    if let Some(why) = why {
        widgets::text_at_elided(ui, pos2(x, y + 10.0), why, theme::regular(12.0), theme::text_dim(), rect.right() - 16.0 - x);
    }
    resp
}

/// An option with an icon, and a line under it saying what it does.
fn hint_row(ui: &mut Ui, mark: char, label: &str, hint: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click());
    let resp = widgets::named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.08 * h));
    }
    let x = rect.left() + 38.0;
    widgets::icon_at(ui, pos2(rect.left() + 20.0, rect.top() + 17.0), mark, 15.0, theme::text_dim());
    widgets::text_at(ui, pos2(x, rect.top() + 8.0), label, theme::regular(14.0), theme::text(), rect.right() - 12.0 - x);
    widgets::text_at(ui, pos2(x, rect.top() + 27.0), hint, theme::regular(12.0), theme::text_faint(), rect.right() - 12.0 - x);
    resp
}

/// Volume normalization's description: what the levels do, and what it does to the song playing.
fn normalization_desc(app: &App) -> String {
    use crate::audio::Normalize;
    let what = match app.normalize {
        Normalize::Off => return tr!("settings-normalization-off-desc").to_owned(),
        Normalize::Loud => tr!("settings-normalization-loud-desc"),
        Normalize::Normal => tr!("settings-normalization-normal-desc"),
        Normalize::Quiet => tr!("settings-normalization-quiet-desc"),
    };
    match (app.current().is_some(), super::shell::normalization_note(app)) {
        (true, Some(note)) => format!("{what} This song: {note}."),
        _ => what.to_owned(),
    }
}

/// A dropdown's closed state: the chosen value and a chevron on a glass pill.
pub(super) fn dropdown_button(ui: &mut Ui, value: &str, width: f32, name: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
    let resp = widgets::named(resp, name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || open, 0.12);
    ui.painter().rect_filled(rect, theme::corner(10.0), theme::glass(0.08 + 0.05 * h));
    widgets::text_at(ui, pos2(rect.left() + 14.0, rect.center().y - 9.0), value, theme::regular(14.0), theme::text(), rect.width() - 44.0);
    let glyph = if open { theme::icon::CHEVRON_UP } else { theme::icon::CHEVRON_DOWN };
    widgets::icon_at(ui, pos2(rect.right() - 18.0, rect.center().y), glyph, 15.0, theme::lerp_color(theme::text_dim(), theme::text(), h));
    resp
}

/// A dropdown option: hover glass, and a check on the chosen one.
pub(super) fn option_row(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    option_row_marked(ui, label, None, selected)
}

/// An option with an icon before it (an AirPlay speaker's).
/// One of the paired phones as a place to play (Mochy Link): its icon, name and
/// state, with a check on the one playing now.
fn phone_row(ui: &mut Ui, name: &str, detail: &str, picked: bool, reachable: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let resp = widgets::named(resp, name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 || picked {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.05 * picked as u8 as f32 + 0.08 * h));
    }
    let fade = if reachable { theme::text() } else { theme::text_faint() };
    super::connect::link_icon(ui, pos2(rect.left() + 20.0, rect.center().y), "phone", 15.0, fade);
    widgets::text_at(ui, pos2(rect.left() + 38.0, rect.center().y - 9.0), name, theme::semibold(13.5), fade, rect.width() - 80.0);
    let detail_g = ui.painter().layout_no_wrap(detail.to_owned(), theme::regular(11.5), theme::text_faint());
    if picked {
        widgets::icon_at(ui, pos2(rect.right() - 16.0, rect.center().y), theme::icon::CHECK, 14.0, theme::text());
    } else {
        ui.painter().galley(pos2(rect.right() - 16.0 - detail_g.size().x, rect.center().y - detail_g.size().y / 2.0), detail_g, theme::text_faint());
    }
    resp
}

fn option_row_marked(ui: &mut Ui, label: &str, mark: Option<char>, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    let resp = widgets::named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 || selected {
        ui.painter().rect_filled(rect, theme::menu_row_radius(), theme::glass(0.05 * selected as u8 as f32 + 0.08 * h));
    }
    let font = if selected { theme::semibold(14.0) } else { theme::regular(14.0) };
    let mut x = rect.left() + 12.0;
    if let Some(m) = mark {
        widgets::icon_at(ui, pos2(x + 8.0, rect.center().y), m, 15.0, theme::text_dim());
        x += 26.0;
    }
    widgets::text_at(ui, pos2(x, rect.center().y - 9.0), label, font, theme::text(), rect.right() - 32.0 - x);
    if selected {
        widgets::icon_at(ui, pos2(rect.right() - 16.0, rect.center().y), theme::icon::CHECK, 15.0, theme::text());
    }
    resp
}

/// 12345 -> "12,345".
pub(super) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Small heading above a settings card, with an optional value on the right.
pub(super) fn section_label(ui: &mut Ui, title: &str, value: Option<&str>) {
    ui.add_space(30.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    ui.painter().text(pos2(rect.left() + 2.0, rect.center().y), Align2::LEFT_CENTER, title, theme::bold(17.0), theme::text());
    if let Some(v) = value {
        ui.painter().text(pos2(rect.right() - 2.0, rect.center().y), Align2::RIGHT_CENTER, v, theme::semibold(13.0), theme::text_dim());
    }
    ui.add_space(10.0);
}

pub(super) fn settings_card(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    settings_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        body(ui);
    });
}

fn settings_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::glass(0.06))
        .stroke(egui::Stroke::new(1.0, theme::glass(0.05)))
        .corner_radius(theme::panel_radius())
        .inner_margin(egui::Margin::symmetric(20, 6))
}

/// The value beside a section's heading: in a search, the category it's in.
fn settings_value(value: Option<&str>) -> Option<String> {
    FILTER.with_borrow(|f| if f.words.is_empty() { value.map(str::to_owned) } else { Some(f.tab.to_owned()) })
}

/// A section of Settings: its heading, a line about it, and a card of rows. In a search
/// it shows only the rows that match, and nothing at all if none do.
pub(super) fn settings_section(ui: &mut Ui, title: &str, value: Option<&str>, note: Option<&str>, body: impl FnOnce(&mut Ui)) {
    if !filtering() {
        section_label(ui, title, value);
        if let Some(n) = note {
            ui.label(RichText::new(n).font(theme::regular(13.0)).color(theme::text_dim()));
            ui.add_space(12.0);
        }
        settings_card(ui, body);
        return;
    }
    FILTER.with_borrow_mut(|f| {
        f.section = title.to_owned();
        f.in_section = 0;
    });
    // In a child, for whether it had anything to show to decide if it takes up room.
    const HEADING: f32 = 60.0;
    let area = ui.available_rect_before_wrap();
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("settings-section", title)).max_rect(area).layout(egui::Layout::top_down(egui::Align::Min)));
    child.add_space(HEADING);
    let mut card = settings_frame().begin(&mut child);
    let w = card.content_ui.available_width();
    card.content_ui.set_width(w);
    body(&mut card.content_ui);
    if FILTER.with_borrow(|f| f.in_section > 0) {
        card.end(&mut child);
        let heading = Rect::from_min_size(pos2(area.left(), area.top() + 30.0), vec2(area.width(), 20.0));
        ui.painter().text(pos2(heading.left() + 2.0, heading.center().y), Align2::LEFT_CENTER, title, theme::bold(17.0), theme::text());
        if let Some(v) = settings_value(value).filter(|v| *v != title) {
            ui.painter().text(pos2(heading.right() - 2.0, heading.center().y), Align2::RIGHT_CENTER, v, theme::semibold(13.0), theme::text_dim());
        }
        ui.advance_cursor_after_rect(child.min_rect());
    }
}

/// A settings row: title and description on the left, the control on the right. A search
/// that doesn't find it leaves it out.
pub(super) fn setting_row(ui: &mut Ui, title: &str, desc: Option<&str>, control: impl FnOnce(&mut Ui)) {
    if !filter_show(ui, &format!("{title} {}", desc.unwrap_or_default())) {
        return;
    }
    setting_row_shown(ui, title, desc, 210.0, control);
}

/// A settings row whose controls take `control_w` rather than one control's 230, for a
/// dropdown with a switch beside it (Discord's card lines).
pub(super) fn setting_row_wide(ui: &mut Ui, title: &str, desc: Option<&str>, control_w: f32, control: impl FnOnce(&mut Ui)) {
    if !filter_show(ui, &format!("{title} {}", desc.unwrap_or_default())) {
        return;
    }
    setting_row_shown(ui, title, desc, control_w, control);
}

/// The row itself, without the filter check: for a block that's gated as one unit — a row
/// and the widgets that belong to it show together or not at all.
fn setting_row_shown(ui: &mut Ui, title: &str, desc: Option<&str>, control_w: f32, control: impl FnOnce(&mut Ui)) {
    let w = ui.available_width();
    let text_w = (w - control_w - 20.0).max(200.0);
    let title_g = widgets::galley_based(ui, title, theme::semibold(14.5), theme::text(), text_w, widgets::ui_base());
    // Up to three lines, and as many again for each line the description starts itself.
    let desc_g = desc.map(|d| widgets::galley_wrapped_based(ui, d, theme::regular(12.5), theme::text_dim(), text_w, 3 * (1 + d.matches('\n').count()), widgets::ui_base()));
    let text_h = title_g.size().y + desc_g.as_ref().map_or(0.0, |g| g.size().y + 3.0);
    let h = (text_h + 26.0).max(58.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let fade = if ui.is_enabled() { 1.0 } else { 0.45 };
    let top = rect.center().y - text_h / 2.0;
    let title_pos = pos2(rect.left(), top);
    widgets::galley_tipped(ui, title_pos, title_g.clone(), theme::with_alpha(theme::text(), fade), title);
    if let (Some(d), Some(g)) = (desc, desc_g) {
        let desc_pos = pos2(rect.left(), top + title_g.size().y + 3.0);
        widgets::galley_tipped(ui, desc_pos, g, theme::with_alpha(theme::text_dim(), fade), d);
    }
    let ctl = Rect::from_min_max(pos2(rect.left() + text_w + 20.0, rect.top()), rect.max);
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(ctl).layout(egui::Layout::right_to_left(egui::Align::Center)));
    control(&mut cui);
}

pub(super) fn divider(ui: &mut Ui) {
    // A search has rows left out: each one it shows draws its own.
    if !filtering() {
        divider_line(ui);
    }
}

/// A settings row that opens somewhere else: the whole row is the button, with a
/// chevron on the right. A search that doesn't find it leaves it out.
pub(super) fn open_row(ui: &mut Ui, title: &str, desc: &str) -> bool {
    if !filter_show(ui, &format!("{title} {desc}")) {
        return false;
    }
    let w = ui.available_width();
    let text_w = (w - 230.0).max(200.0);
    let title_g = widgets::galley(ui, title, theme::semibold(14.5), theme::text(), text_w);
    let desc_g = widgets::galley_wrapped(ui, desc, theme::regular(12.5), theme::text_dim(), text_w, 3);
    let text_h = title_g.size().y + desc_g.size().y + 3.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, (text_h + 26.0).max(58.0)), Sense::click());
    let resp = named(resp, title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let top = rect.center().y - text_h / 2.0;
    let title_h = title_g.size().y;
    ui.painter().galley(pos2(rect.left(), top), title_g, theme::text());
    ui.painter().galley(pos2(rect.left(), top + title_h + 3.0), desc_g, theme::text_dim());
    widgets::icon_at(ui, pos2(rect.right() - 8.0, rect.center().y), icon::CHEVRON_RIGHT, 16.0, theme::text_faint());
    resp.clicked()
}

fn divider_line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::glass(0.07));
}

/// On/off switch tinted with the accent.
pub(super) fn toggle(ui: &mut Ui, on: &mut bool, name: &str) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(44.0, 26.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let value = *on;
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), value, name));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let t = theme::anim_bool(ui.ctx(), resp.id.with("t"), value, 0.16);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    let fade = if ui.is_enabled() { 1.0 } else { 0.4 };
    let off = theme::glass(0.16 + 0.06 * h);
    ui.painter().rect_filled(rect, 13.0, theme::with_alpha(theme::lerp_color(off, accent, t), fade));
    let knob = pos2(egui::lerp(rect.left() + 13.0..=rect.right() - 13.0, t), rect.center().y);
    ui.painter().circle_filled(knob + vec2(0.0, 1.0), 10.0, theme::shade(0.25 * fade));
    ui.painter().circle_filled(knob, 10.0, theme::with_alpha(Color32::WHITE, fade));
    resp
}

/// A slider over `lo..=hi` in steps of `step`, for a settings row: the value, then the
/// track between its ends. It fills from `from` (`lo` when none) to the knob.
pub(super) fn step_slider(ui: &mut Ui, v: &mut f32, range: (f32, f32, f32), from: Option<f32>, text: impl Fn(f32) -> String, name: &str) -> egui::Response {
    step_slider_home(ui, v, range, from, None, text, name)
}

/// [`step_slider`] with the fill's start and the double-click's home apart.
fn step_slider_home(ui: &mut Ui, v: &mut f32, range: (f32, f32, f32), fill_from: Option<f32>, home: Option<f32>, text: impl Fn(f32) -> String, name: &str) -> egui::Response {
    let label = |ui: &mut Ui, text: String, w: Option<f32>, font: egui::FontId, color: Color32| {
        let g = widgets::galley(ui, &text, font, color, 60.0);
        let (rect, _) = ui.allocate_exact_size(vec2(w.unwrap_or(g.size().x), 26.0), Sense::hover());
        ui.painter().galley(pos2(rect.right() - g.size().x, rect.center().y - g.size().y / 2.0), g, color);
    };
    label(ui, text(*v), Some(40.0), theme::semibold(13.0), theme::text());
    ui.add_space(6.0);
    label(ui, text(range.1), None, theme::regular(12.0), theme::text_dim());
    let resp = slider_track_home(ui, v, range, fill_from, home, 170.0, name);
    label(ui, text(range.0), None, theme::regular(12.0), theme::text_dim());
    resp
}

/// Just the track and knob of a step slider, `width` wide.
pub(super) fn slider_track(ui: &mut Ui, v: &mut f32, range: (f32, f32, f32), from: Option<f32>, width: f32, name: &str) -> egui::Response {
    slider_track_home(ui, v, range, from, None, width, name)
}

/// [`slider_track`] with a double-click's home apart from the fill's start.
fn slider_track_home(ui: &mut Ui, v: &mut f32, (lo, hi, step): (f32, f32, f32), fill_from: Option<f32>, home: Option<f32>, width: f32, name: &str) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 16.0, 4.0));
    let old = *v;
    // Back home on a double-click, as the caller names it.
    if let Some(home) = home.filter(|_| resp.double_clicked()) {
        *v = home;
    } else if let Some(p) = resp.interact_pointer_pos()
        && (resp.dragged() || resp.clicked())
    {
        let t = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
        *v = (((lo + t * (hi - lo)) / step).round() * step).clamp(lo, hi);
    }
    if *v != old {
        resp.mark_changed();
    }
    let value = *v;
    resp.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), value as f64, name));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() || resp.dragged(), 0.12);
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::RED);
    let x = |v: f32| egui::lerp(track.left()..=track.right(), (v - lo) / (hi - lo));
    let knob = pos2(x(value), track.center().y);
    let from = x(fill_from.unwrap_or(lo));
    ui.painter().rect_filled(track, 2.0, theme::glass(0.15));
    ui.painter().rect_filled(Rect::from_min_max(pos2(from.min(knob.x), track.min.y), pos2(from.max(knob.x), track.max.y)), 2.0, accent);
    ui.painter().circle_filled(knob + vec2(0.0, 1.0), 7.0 + h, theme::shade(0.25));
    ui.painter().circle_filled(knob, 7.0 + h, Color32::WHITE);
    resp
}

/// Draw a key cap whose right edge is at `right`; returns its left edge.
pub(super) fn keycap(ui: &Ui, right: egui::Pos2, key: &str) -> f32 {
    let g = widgets::galley(ui, key, theme::semibold(12.5), theme::text(), 200.0);
    let size = vec2((g.size().x + 18.0).max(30.0), 26.0);
    let rect = Rect::from_min_size(pos2(right.x - size.x, right.y - size.y / 2.0), size);
    ui.painter().rect_filled(rect, theme::corner(7.0), theme::glass(0.08));
    ui.painter().rect_stroke(rect, theme::corner(7.0), egui::Stroke::new(1.0, theme::glass(0.12)), egui::StrokeKind::Inside);
    ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left() + 2.0, rect.bottom() - 2.0), pos2(rect.right() - 2.0, rect.bottom())), 2.0, theme::shade(0.25));
    ui.painter().galley(rect.center() - g.size() / 2.0, g, theme::text());
    rect.left()
}

/// Cover-fit UV rect for an artist banner of aspect `img_ratio` inside a hero of aspect
/// `box_ratio`: wider banners crop symmetrically from the sides, taller ones keep the top
/// band so faces aren't cut off.
fn banner_cover_uv(img_ratio: f32, box_ratio: f32) -> Rect {
    if img_ratio > box_ratio {
        let vis_w = (box_ratio / img_ratio).clamp(0.0, 1.0);
        let pad = (1.0 - vis_w) * 0.5;
        Rect::from_min_max(pos2(pad, 0.0), pos2(1.0 - pad, 1.0))
    } else {
        let vis_h = (img_ratio / box_ratio).clamp(0.0, 1.0);
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, vis_h))
    }
}

#[test]
fn passthrough_summary_distinguishes_the_carrier_from_the_program() {
    let live = crate::audio::ActiveOutput {
        mode: crate::audio::OutputMode::WasapiExclusive, sample_rate: 192_000, channels: 2,
        format_label: "IEC 61937 DD+".into(), program_channels: Some(6), bit_perfect: true, ..Default::default()
    };
    let summary = output_format_summary(&live, true);
    assert!(!summary.contains("Stereo"), "{summary}");
    assert!(summary.contains(&tr!("player-output-carrier-channels", channels = 2)), "{summary}");
    assert!(summary.contains(&tr!("player-output-program-channels", channels = 6)), "{summary}");
    let pcm = crate::audio::ActiveOutput { channels: 2, sample_rate: 48_000, ..Default::default() };
    assert!(output_format_summary(&pcm, false).contains("Stereo"));
}

#[cfg(test)]
mod banner_tests {
    use super::banner_cover_uv;

    #[test]
    fn wider_banner_crops_sides_symmetrically() {
        // Typical 2560x1066 (2.4:1) YouTube Music artist banner in a 1.6:1 hero box.
        let uv = banner_cover_uv(2.4, 1.6);
        assert!((uv.width() - (1.6 / 2.4)).abs() < 1e-5);
        assert!((uv.height() - 1.0).abs() < 1e-5);
        assert!((uv.left() - (1.0 - uv.right())).abs() < 1e-5);
    }

    #[test]
    fn taller_banner_crops_bottom_keeping_top() {
        let uv = banner_cover_uv(1.5, 2.0);
        assert!((uv.width() - 1.0).abs() < 1e-5);
        assert!((uv.top() - 0.0).abs() < 1e-5);
        assert!((uv.height() - 0.75).abs() < 1e-5);
    }
}

#[cfg(test)]
mod speed_dial_tests {
    use super::{CARD, Card, Target, Track, card_width, speed_dial_columns, speed_dial_rows, speed_dial_two_rows, speed_dial_wide};

    fn item(video: bool) -> Card {
        Card { title: String::new(), subtitle: String::new(), thumbs: Vec::new(), target: Target::Song(Track { video, ..Default::default() }), round: false, links: Vec::new(), album: None }
    }

    fn shelf_width(columns: usize) -> f32 {
        columns as f32 * (CARD + 18.0) - 18.0
    }

    /// Two rows while their columns reach the page's edge, so the shelf pages by as many
    /// cards as two rows show.
    #[test]
    fn two_rows_where_their_columns_fill_the_page() {
        // The account's shelf has 17 cards: nine columns, the last holding one.
        assert_eq!(speed_dial_rows(17, 6), 2);
        assert_eq!(speed_dial_rows(17, 9), 2);
        assert_eq!(speed_dial_rows(20, 10), 2);
    }

    /// A wide page that two rows would leave empty at its end gets one row instead.
    #[test]
    fn one_row_where_two_would_end_short() {
        assert_eq!(speed_dial_rows(20, 11), 1);
        assert_eq!(speed_dial_rows(20, 12), 1);
        // Every card fits in one row.
        assert_eq!(speed_dial_rows(17, 20), 1);
        assert_eq!(speed_dial_rows(1, 6), 1);
    }

    /// With widescreen cards off, or no video in the shelf, the speed dial keeps its
    /// square columns, videos included.
    #[test]
    fn square_columns_unless_widescreen_has_a_video_to_show() {
        let (song, video) = (item(false), item(true));
        assert!(!speed_dial_wide(&[&song, &video, &video], false, CARD));
        assert!(!speed_dial_wide(&[&song, &song, &song], true, CARD));
        assert!(speed_dial_wide(&[&song, &video, &song], true, CARD));
    }

    /// Both rows sit in the same columns, so they scroll as one: one scroller, one offset,
    /// and every page stop is a column's start in the top row and the bottom row alike.
    #[test]
    fn widescreen_rows_share_their_columns() {
        let (song, video) = (item(false), item(true));
        let cards = [&song, &video, &song, &song, &video, &song, &song];
        let columns = speed_dial_columns(&cards, true, CARD);
        assert_eq!(columns, [(CARD, vec![0, 2]), (CARD * 16.0 / 9.0, vec![1, 4]), (CARD, vec![3, 5]), (CARD, vec![6])]);
        // Every card is in exactly one column, and every column holds the same shape.
        let mut all: Vec<usize> = columns.iter().flat_map(|(_, s)| s.clone()).collect();
        all.sort_unstable();
        assert_eq!(all, (0..cards.len()).collect::<Vec<_>>());
        for (w, stack) in &columns {
            assert!(stack.iter().all(|&i| card_width(cards[i], true, CARD) == *w));
        }

        // An unpaired video goes at the end rather than leaving a half-empty column mid-shelf.
        let one_video = [&video, &song, &song, &song, &song];
        assert_eq!(speed_dial_columns(&one_video, true, CARD), [(CARD, vec![1, 2]), (CARD, vec![3, 4]), (CARD * 16.0 / 9.0, vec![0])]);
    }

    /// The widescreen speed dial falls back to one row where two would end short.
    #[test]
    fn widescreen_two_rows_only_while_they_reach_the_edge() {
        let wide = CARD * 16.0 / 9.0;
        let widths = [CARD, wide, CARD, CARD, wide, CARD];
        let row = widths.iter().sum::<f32>() + 18.0 * 5.0;
        assert!(speed_dial_two_rows(&widths, shelf_width(6), CARD, 18.0));
        assert!(speed_dial_two_rows(&widths, row, CARD, 18.0));
        assert!(!speed_dial_two_rows(&widths, shelf_width(9), CARD, 18.0));
        assert!(!speed_dial_two_rows(&[wide], shelf_width(6), CARD, 18.0));
    }
}

#[cfg(test)]
mod album_artist_tests {
    use super::{by_album_artists, row_artists};
    use crate::model::Link;

    fn names(n: &[&str]) -> Vec<Link> {
        n.iter().map(|n| Link { name: (*n).to_owned(), id: None }).collect()
    }

    /// A solo album's songs leave their artists out; a feature and a compilation's song
    /// name theirs. A duo's names in another order are still the album's.
    #[test]
    fn only_songs_by_others_than_the_album_artists_name_them() {
        let album = names(&["Lead"]);
        assert!(by_album_artists(&names(&["Lead"]), &album));
        assert!(!by_album_artists(&names(&["Lead", "Guest"]), &album));
        assert!(!by_album_artists(&names(&["Someone"]), &names(&["Various Artists"])));
        assert!(by_album_artists(&names(&["B", "A"]), &names(&["A", "B"])));
        assert!(!by_album_artists(&names(&["Lead"]), &[]));
        assert!(by_album_artists(&names(&["LEAD"]), &album));
        // Two artists of one name are told apart by their profiles.
        let linked = |id: &str| vec![Link { name: "Nova".to_owned(), id: Some(id.to_owned()) }];
        assert!(by_album_artists(&linked("UC_a"), &linked("UC_a")));
        assert!(!by_album_artists(&linked("UC_b"), &linked("UC_a")));
    }

    /// With the artist column on, an album's rows still have none, a feature's and a
    /// compilation's too; other lists get it. (The fork's list hands the album's own
    /// artists, or none when it isn't an album, so no-album is the empty slice.)
    #[test]
    fn an_albums_rows_have_no_artist_column_even_when_it_is_on() {
        let album = names(&["Lead"]);
        assert_eq!(row_artists(&names(&["Lead"]), &album, true), (true, false));
        assert_eq!(row_artists(&names(&["Lead", "Guest"]), &album, true), (false, false));
        assert_eq!(row_artists(&names(&["Someone"]), &names(&["Various Artists"]), true), (false, false));
        assert_eq!(row_artists(&names(&["Lead", "Guest"]), &[], true), (false, true));
        assert_eq!(row_artists(&names(&["Lead", "Guest"]), &[], false), (false, false));
    }
}


#[cfg(test)]
mod song_grid_tests {
    use std::collections::HashSet;

    use egui::{Color32, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

    use super::{Rows, song_grid};
    use crate::model::Track;
    use crate::ui::{Action, widgets::PlayingSong};

    fn rows(hide_explicit: bool) -> Rows {
        Rows {
            current: PlayingSong::default(),
            playing: false,
            accent: Color32::WHITE,
            now: 0.0,
            hide_explicit,
            replays: false,
            transfer_pick: false,
            artist_column: false,
        }
    }

    fn track(id: &str, explicit: bool) -> Track {
        Track { id: id.into(), title: id.into(), explicit, ..Track::default() }
    }

    fn play_all_center(ctx: &egui::Context, rows_ctx: &Rows, tracks: &[Track], play_all: bool) -> Option<Pos2> {
        let liked = HashSet::new();
        let mut acts = Vec::new();
        let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 400.0))), ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            song_grid(ui, rows_ctx, &liked, &mut acts, "test-shelf", "Song mixes", None, tracks, 4, play_all, false, None);
        });
        out.textures_delta.clear();
        let label = tr!("ui-play-all");
        out.platform_output.accesskit_update.as_ref().and_then(|u| {
            u.nodes.iter().find_map(|(_, node)| {
                (node.label() == Some(label)).then_some(node.bounds()?).map(|b| pos2((b.x0 as f32 + b.x1 as f32) * 0.5, (b.y0 as f32 + b.y1 as f32) * 0.5))
            })
        })
    }

    #[test]
    fn play_all_queues_only_visible_songs_and_skips_podcasts() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let liked = HashSet::new();
        let tracks = [track("a", false), track("b", true), track("c", false)];
        let rows_ctx = rows(true);

        // First render finds the Play all pill; clicking it queues only the non-explicit songs.
        let center = play_all_center(&ctx, &rows_ctx, &tracks, true).expect("Play all button missing");
        let mut acts = Vec::new();
        for events in [
            vec![Event::PointerMoved(center), Event::PointerButton { pos: center, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }],
            vec![Event::PointerButton { pos: center, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }],
        ] {
            let raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 400.0))), events, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                song_grid(ui, &rows_ctx, &liked, &mut acts, "test-shelf", "Song mixes", None, &tracks, 4, true, false, None);
            }).textures_delta.clear();
        }
        assert_eq!(acts.len(), 1);
        match &acts[0] {
            Action::PlayAll(queued) => {
                let ids: Vec<&str> = queued.iter().map(|t| t.id.as_str()).collect();
                assert_eq!(ids, ["a", "c"]);
            }
            _ => panic!("expected PlayAll"),
        }

        // Podcast episode shelves and shelves with every track hidden don't show Play all.
        assert!(play_all_center(&ctx, &rows_ctx, &tracks, false).is_none());
        assert!(play_all_center(&ctx, &rows_ctx, &[track("b", true)], true).is_none());
    }
}

#[cfg(test)]
mod transfer_pick_tests {
    use egui::Color32;

    use super::{Rows, Action};
    use crate::model::Target;
    use crate::model::Track;

    fn rows(transfer_pick: bool) -> Rows {
        Rows { current: Default::default(), playing: false, accent: Color32::RED, now: 0.0, hide_explicit: false, replays: false, transfer_pick, artist_column: false }
    }

    /// While a transfer match is chosen, a song row picks its song; the header's Play,
    /// Resume and Radio pills don't go through rows, so they still play.
    #[test]
    fn only_a_song_row_picks_a_transfer_match() {
        let track = |id: &str| Track { id: id.into(), ..Track::default() };
        let list = vec![track("a"), track("b")];
        match rows(true).play(Action::Play(list.clone(), 1)) {
            Action::TransferPick(t) => assert_eq!(t.id, "b"),
            _ => panic!("a row picks"),
        }
        assert!(matches!(rows(false).play(Action::Play(list.clone(), 1)), Action::Play(_, 1)));
        assert!(matches!(rows(true).play(Action::Play(vec![], 0)), Action::Play(..)));
        // Not a row: an album's Play and a radio still play.
        assert!(matches!(rows(true).play(Action::PlayCollection(Target::Album("MPRE1".into()), false)), Action::PlayCollection(..)));
        assert!(matches!(rows(true).play(Action::Radio(track("a"))), Action::Radio(_)));
    }

    /// A Home or Explore song grid's row picks too, and otherwise starts the song's radio.
    #[test]
    fn a_song_grid_row_picks_a_transfer_match() {
        let t = Track { id: "c".into(), ..Track::default() };
        assert!(matches!(rows(true).open_song(t.clone()), Action::TransferPick(p) if p.id == "c"));
        assert!(matches!(rows(false).open_song(t), Action::Radio(p) if p.id == "c"));
    }
}

#[cfg(test)]
mod collection_duration_tests {
    use super::collection_duration;

    #[test]
    fn uses_seconds_and_minutes_below_an_hour() {
        assert_eq!(collection_duration(39), "39 sec");
        assert_eq!(collection_duration(60), "1 min");
        assert_eq!(collection_duration(256), "4 min, 16 sec");
    }

    #[test]
    fn uses_hours_and_minutes_without_seconds() {
        assert_eq!(collection_duration(3_600), "1 hr");
        assert_eq!(collection_duration(3_600 + 23 * 60 + 59), "1 hr, 23 min");
    }

    #[test]
    fn uses_days_and_hours_without_minutes() {
        assert_eq!(collection_duration(86_400), "1 day");
        assert_eq!(collection_duration(86_400 + 3 * 3_600 + 59 * 60 + 59), "1 day, 3 hr");
        assert_eq!(collection_duration(2 * 86_400 + 3_600), "2 days, 1 hr");
    }

    #[test]
    fn edges_stay_in_the_smaller_unit() {
        assert_eq!(collection_duration(0), "0 sec");
        assert_eq!(collection_duration(59), "59 sec");
        assert_eq!(collection_duration(3_599), "59 min, 59 sec");
        assert_eq!(collection_duration(86_399), "23 hr, 59 min");
        assert_eq!(collection_duration(86_400 + 5 * 60), "1 day");
    }
}

#[cfg(test)]
mod pinned_device_tests {
    use super::{card_label, pin_choices};
    use crate::audio::OutputDevice;
    use crate::destination::Destination;

    fn card(id: &str, name: &str) -> OutputDevice {
        OutputDevice { id: id.to_owned(), name: name.to_owned() }
    }

    /// A pinned card that's unplugged says so, as Play on does, rather than its name alone:
    /// the system's default plays in its place.
    #[test]
    fn a_card_not_listed_is_not_connected() {
        let listed = [card("a", "Desk Speakers"), card("b", "USB Headset")];
        assert_eq!(card_label("b", "Old name", &listed), Ok("USB Headset".to_owned()));
        let missing = card_label("c", "Studio Monitors", &listed).unwrap_err();
        assert!(missing.contains("Studio Monitors") && missing.contains("not connected"), "{missing}");
        assert!(card_label("c", "", &listed).unwrap_err().contains('?'));
        // Nothing listed (not looked yet, or the system wouldn't say): the saved name.
        assert_eq!(card_label("c", "Studio Monitors", &[]), Ok("Studio Monitors".to_owned()));
    }

    #[test]
    fn a_pin_picker_leaves_out_the_other_pins_card() {
        let listed = [card("a", "Desk Speakers"), card("b", "USB Headset"), card("c", "HDMI")];
        let ids = |other: Option<&super::super::Pin>| pin_choices(&listed, other).map(|d| d.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids(None), ["a", "b", "c"]);
        assert_eq!(ids(Some(&(Destination::Local(Some("b".into())), "USB Headset".into()))), ["a", "c"]);
        // A pin on something that isn't a listed card hides nothing.
        assert_eq!(ids(Some(&(Destination::Local(None), String::new()))), ["a", "b", "c"]);
    }
}

#[cfg(test)]
mod lyrics_language_tests {
    use super::*;

    /// Typing without accents, and by language code, finds the language (upstream #1052).
    #[test]
    fn lyrics_language_search_ignores_accents_and_accepts_codes() {
        let ro = LyricsLanguage::new("ro", "Română".into());
        let de = LyricsLanguage::new("de", "Germană".into());
        assert!(ro.matches("romana"));
        assert!(ro.matches(&super::super::sorts::fold("MÂNĂ")));
        assert!(de.matches("germana"));
        assert!(de.matches("de"));
        assert!(de.matches(""));
        assert!(!de.matches("romana"));
    }
}

#[cfg(test)]
mod settings_search_tests {
    use super::{settings_words as words, words_match};

    /// Typing without accents finds the sections and rows that carry them (upstream #1088).
    #[test]
    fn settings_ignore_accents_in_queries_sections_and_labels() {
        assert!(words_match(&words("redare automata"), "Redare", "Redare automată"));
        assert!(words_match(&words("tastatura ÎNAINTE"), "Comenzi rapide de la tastatură", "Înainte"));
        assert!(words_match(&words("automată"), "Redare", "Automata"));
        assert!(!words_match(&words("redare manuala"), "Redare", "Redare automată"));
    }
}
