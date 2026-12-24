//! What the backend answers, applied to the app.

use std::collections::HashSet;
use std::time::Duration;

use souvlaki::MediaControlEvent;

use crate::audio::{AudioCmd, AudioEvent};
use crate::backend::{LinkTo, LinkUse, Req, Resp, SearchSection};
use crate::link::Link;
use crate::model::{Card, ShelfKind, Target, Track};
use crate::ytm::{HomePage, Scope};

use super::{Action, App, Dialog, HomeRows, HomeState, LibTab, MixFrom, Page, PlayingAs, Sleep, dev_var, shuffle};

pub(super) fn timed_sleep_blocks_advance(
    generation: u64, sleep_blocked: Option<u64>, sleep: Option<Sleep>, now: std::time::Instant,
) -> bool {
    sleep_blocked == Some(generation) || matches!(sleep, Some(Sleep::At(at)) if at <= now)
}

fn radio_can_continue(
    finished: Option<u64>, generation: u64, held_or_busy: bool,
    sleep_blocked: Option<u64>, sleep: Option<Sleep>, now: std::time::Instant,
) -> bool {
    finished == Some(generation) && !held_or_busy
        && !timed_sleep_blocks_advance(generation, sleep_blocked, sleep, now)
}

#[cfg(test)]
mod radio_tests {
    use super::*;

    #[test]
    fn radio_reply_at_the_sleep_deadline_keeps_the_exhausted_track_paused() {
        let now = std::time::Instant::now();
        assert!(!radio_can_continue(Some(4), 4, false, None, Some(Sleep::At(now)), now));
        assert!(!radio_can_continue(Some(4), 5, false, None, None, now));
        assert!(!radio_can_continue(Some(4), 4, true, None, None, now));
        assert!(radio_can_continue(Some(4), 4, false, None, Some(Sleep::At(now + Duration::from_secs(1))), now));
    }

    #[test]
    fn timed_sleep_blocks_finish_before_and_after_timer_cleanup() {
        let now = std::time::Instant::now();
        assert!(timed_sleep_blocks_advance(4, None, Some(Sleep::At(now)), now));
        assert!(timed_sleep_blocks_advance(4, Some(4), None, now));
        assert!(!timed_sleep_blocks_advance(5, Some(4), None, now));
        assert!(!timed_sleep_blocks_advance(4, None, Some(Sleep::SongEnd), now));
    }

    #[test]
    fn radio_reply_after_sleep_expiry_respects_the_blocked_generation() {
        let now = std::time::Instant::now();
        assert!(!radio_can_continue(Some(4), 4, false, Some(4), None, now));
        assert!(radio_can_continue(Some(5), 5, false, Some(4), None, now));
    }
}

impl App {
    pub(super) fn pump(&mut self, ctx: &egui::Context, now: f64) {
        // Whatever the song on now has got of actual listening, before anything else
        // moves the player on this frame.
        self.watch_listening(now);
        // Home's rows grow from that listening: ask once, again after a few plays or
        // skips, and every half hour (see `ask_reco`).
        self.ask_reco(now);
        // The per-song canvas bookkeeping grows a little with every track played; keep
        // it bounded. A forgotten song asks again — Apple's answers are on disk, and a
        // Spotify miss only means a fresh 10-minute window.
        if self.canvas_missed.len() > 512 {
            self.canvas_missed
                .retain(|_, t| t.elapsed() < std::time::Duration::from_secs(600));
        }
        if self.canvas_covers.len() > 512 {
            self.canvas_covers.clear();
            // A live texture has already passed its first frame.
            self.clip_art.retain(|id, _| self.motion_views.contains_key(id));
            self.canvas_apple_done.clear();
        }
        if self.canvas_lyrics_missed.len() > 512 {
            self.canvas_lyrics_missed
                .retain(|_, t| t.elapsed() < std::time::Duration::from_secs(600));
        }
        if self.canvas_lyrics_failed.len() > 512 {
            self.canvas_lyrics_failed
                .retain(|_, t| t.elapsed() < std::time::Duration::from_secs(60));
        }
        if self.canvas_lyrics.len() > 512 {
            self.canvas_lyrics.clear();
        }
        // Sorted playlists load again when it's time, for their new order. One whose load
        // ended without its first page (it failed) stops waiting, so Sort comes back.
        let mut due = Vec::new();
        let lists = &self.lists;
        self.sorting.retain(|id, w| {
            if w.take_due(now) {
                due.push(id.clone());
                return true;
            }
            w.awaiting() && lists.loading(id)
        });
        for id in due {
            self.load_list(&id, false, true);
        }
        let cover = self.media_cover.lock().unwrap().take();
        // The listed track's art.
        if let Some((id, file)) = cover
            && self.current().is_some_and(|t| t.id == id)
            && let Some(m) = &mut self.media
        {
            m.set_cover(&file);
        }
        while let Ok(r) = self.ch.resp_rx.try_recv() {
            self.on_resp(ctx, r, now);
        }
        while let Ok(ev) = self.ch.audio_rx.try_recv() {
            match ev {
                AudioEvent::Finished { generation } if generation == self.generation => {
                    // The queue keeps the last song selected even when its stream has ended.
                    self.finished_generation = Some(generation);
                    if !self.jam.follows() {
                        self.left_at_end();
                        if timed_sleep_blocks_advance(generation, self.sleep_blocked_generation, self.sleep, std::time::Instant::now()) {
                            self.hold_finished_for_sleep();
                        } else if self.sleep == Some(Sleep::SongEnd) {
                            self.sleep_at_song_end();
                        } else if self.repeats_one() {
                            self.play_current();
                        } else {
                            let before = self.generation;
                            self.next();
                            // Nothing started (the last song, or only hidden ones after it).
                            if self.generation == before {
                                self.park_at_start();
                            }
                        }
                    }
                }
                AudioEvent::Finished { .. } => {}
                AudioEvent::Seeked { generation, at } if generation == self.generation => {
                    let playing = self.playing() || self.buffering;
                    if let Some(m) = &mut self.media {
                        m.seeked(playing, at);
                    }
                }
                AudioEvent::Seeked { .. } => {}
                // Crossfade into the next song, or into the song again on Repeat one; the
                // end of the queue waits for the end. With the sleep timer set to the
                // song's end, it plays out instead (`Finished`).
                AudioEvent::Ending { generation, blend } if generation == self.generation
                    && !self.jam.follows() && self.sleep != Some(Sleep::SongEnd)
                    && !timed_sleep_blocks_advance(generation, self.sleep_blocked_generation, self.sleep, std::time::Instant::now()) =>
                {
                    // Automix: the next song eases in under this one, which keeps the
                    // player until the blend has given the next song the louder half
                    // (see `MixFrom`).
                    if blend.automix && let Some(from) = self.playing_track().cloned() {
                        let total = self
                            .audio
                            .status
                            .duration()
                            .map(|d| d.as_secs_f32())
                            .or_else(|| from.duration.map(|d| d as f32))
                            .unwrap_or(0.0);
                        let mix = blend.ms as f32 / 1000.0;
                        if total > 0.0 && mix > 0.5 {
                            self.pending_mix = Some(MixFrom { track: from, total, mix, started: false, released: false });
                        }
                    }
                    let before = self.playing_id().map(str::to_owned);
                    self.handoff = Some(blend);
                    if self.repeats_one() {
                        self.play_current();
                    } else {
                        self.next();
                    }
                    self.handoff = None;
                    if self.playing_id().map(str::to_owned) != before {
                        self.mix_from = self.pending_mix.take();
                    } else {
                        self.pending_mix = None;
                    }
                }
                AudioEvent::Ending { .. } => {}
                AudioEvent::PrepareNext { generation } => self.stage_next(generation),
                AudioEvent::GaplessAdvanced { generation, metadata } => self.on_gapless_advanced(generation, *metadata),
                AudioEvent::Interrupted { generation, at, failure } if generation == self.generation => self.recover(at, failure),
                AudioEvent::Interrupted { .. } => {}
                AudioEvent::Error(e) => self.toast(e),
            }
        }
        // Once the next song is the louder of the two, it takes the player over; the
        // caption stays while the handoff's tail runs out.
        let released = self.mix_from.as_ref().is_some_and(|h| h.released);
        let switched = self.watch_mix();
        let over = self.mix_over();
        if (switched || over) && !released {
            self.release_mix();
        }
        if over {
            self.mix_from = None;
        }
        while let Ok(ev) = self.ch.media_rx.try_recv() {
            log::debug!("media: {ev:?}");
            // Take the button for what it asks for, not as a flip of wherever we happen to
            // be: a room already holding still doesn't start because Windows said "pause",
            // and every answer here goes through `toggle`, so the room hears about it.
            match ev {
                MediaControlEvent::Play if !self.playing() => self.toggle(),
                MediaControlEvent::Pause | MediaControlEvent::Stop if self.playing() => self.toggle(),
                MediaControlEvent::Toggle => self.toggle(),
                MediaControlEvent::Next => self.next(),
                MediaControlEvent::Previous => self.prev(),
                // The window from the OS's media controls (KDE's, say; GNOME's use the .desktop file).
                MediaControlEvent::Raise => self.show_window(ctx),
                MediaControlEvent::Quit => self.quit(ctx),
                // As the Shuffle and Repeat buttons do (a jam guest can't shuffle); either
                // way the widget hears back what the app has now.
                MediaControlEvent::SetShuffle(on) => {
                    if on != self.queue.shuffled() {
                        self.shuffle_toggle();
                    }
                    if let Some(m) = &mut self.media {
                        m.resend_shuffle();
                    }
                }
                MediaControlEvent::SetLoopStatus(status) => {
                    self.queue.repeat = crate::media::repeat_from_os(status);
                    if let Some(m) = &mut self.media {
                        m.resend_repeat();
                    }
                }
                MediaControlEvent::SetVolume(v) => {
                    if let Some(v) = crate::media::volume_from_os(v) {
                        self.audio.set_volume(v);
                    }
                }
                // Seeks go the way the seek bar's do: to the host in a jam, to the start
                // point of a song not loaded yet, and none without a length to keep them in.
                ev => {
                    let len = self.audio.status.duration().or(self.current().and_then(|t| t.duration).map(|d| Duration::from_secs(d as u64)));
                    if let Some(len) = len
                        && let Some(at) = crate::media::seek_target(&ev, self.audio.status.position(), len)
                    {
                        self.apply(Action::Seek(at.as_secs_f32()));
                    }
                }
            }
        }
        // Playing here (not at a party host's position): where it's left is noted.
        if self.left_from.is_none() && !self.jam.follows() && self.audio.status.started(self.generation) {
            self.left_from = self.current().map(|t| t.id.clone());
        }
        if self.buffering && self.audio.status.started(self.generation) {
            self.buffering = false;
            self.skip_streak = 0;
            self.prefetch_next();
            // Dev hook: YTM_SEEK=<secs> jumps into the first track once it starts.
            if self.generation == 1 {
                if let Some(s) = std::env::var("YTM_SEEK").ok().and_then(|v| v.parse::<f32>().ok()) {
                    self.audio.send(AudioCmd::Seek(Duration::from_secs_f32(s)));
                }
                // YTM_SEEK_LATER=<secs>@<delay> seeks again that many seconds later.
                if let Some((s, d)) = dev_var("YTM_SEEK_LATER").and_then(|v| v.split_once('@')).and_then(|(s, d)| Some((s.parse::<f32>().ok()?, d.parse::<f32>().ok()?))) {
                    let audio = self.audio.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs_f32(d));
                        audio.send(AudioCmd::Seek(Duration::from_secs_f32(s)));
                    });
                }
            }
        }
        if self.suggest_due.is_some_and(|d| now >= d) {
            self.suggest_due = None;
            let q = self.search_text.trim().to_owned();
            match crate::link::parse(&q) {
                // A link isn't searched for: its song shows instead.
                Some(link) => {
                    if matches!(link, Link::Song { .. }) && self.link_preview.as_ref().is_none_or(|(l, song)| *l != link || song.is_err()) {
                        self.backend.request(Req::Link { link, to: LinkUse::Preview });
                    }
                }
                // An empty box signed in shows the account's recent searches.
                None if self.forgets_pending == 0 && (!q.is_empty() || self.logged_in) => self.backend.request(Req::Suggest { query: q, round: self.suggest_round }),
                None => {}
            }
        }
    }

    /// A search's results are on screen: the first result clicked becomes what
    /// "Recently Searched" remembers, not the words that were typed.
    pub(super) fn expect_search_click(&mut self, query: &str) {
        if matches!(&self.page, Page::Search(q) if q == query) {
            self.search_pending = true;
        }
    }

    /// The entry a click makes: the item itself, with the artwork it was shown with.
    fn search_click_entry(&self, a: &Action) -> Option<super::RecentSearch> {
        let r = self.search.as_ref()?;
        let best = |thumbs: &[crate::model::Thumb]| thumbs.iter().max_by_key(|t| t.width).map(|t| t.url.clone());
        let song = |t: &Track| {
            Some(super::RecentSearch {
                query: r.query.clone(),
                target: Some(crate::model::Target::Song(t.clone())),
                title: t.title.clone(),
                subtitle: format!("Song • {}", t.artist_line()),
                thumb: best(&t.thumbs),
                round: false,
            })
        };
        let card = |target: &crate::model::Target| {
            let c = r.artists.iter().chain(&r.albums).chain(&r.playlists).find(|c| c.target == *target)?;
            Some(super::RecentSearch {
                query: r.query.clone(),
                target: Some(target.clone()),
                title: c.title.clone(),
                subtitle: c.subtitle.clone(),
                thumb: best(&c.thumbs),
                round: c.round,
            })
        };
        match a {
            Action::Open(crate::model::Target::Song(t)) | Action::Radio(t) => song(t),
            Action::Open(target) | Action::PlayCollection(target, _) => card(target),
            Action::Play(tracks, i) => tracks.get(*i).and_then(song),
            Action::PlayRows(entries, i, _) => entries.get(*i).map(|e| &e.track).and_then(song),
            _ => None,
        }
    }

    /// Record the thing the search's first click opened, once.
    pub(super) fn remember_search_click(&mut self, a: &Action) {
        if !self.search_pending || !matches!(self.page, Page::Search(_)) {
            return;
        }
        let Some(entry) = self.search_click_entry(a) else { return };
        self.search_pending = false;
        // One entry per thing; a bare query left by an older version goes with it.
        self.recent_searches.retain(|s| {
            s.target.as_ref() != entry.target.as_ref() && !(s.target.is_none() && s.query.eq_ignore_ascii_case(&entry.query))
        });
        self.recent_searches.insert(0, entry);
        self.recent_searches.truncate(8);
    }

    fn on_resp(&mut self, ctx: &egui::Context, r: Resp, now: f64) {
        match r {
            Resp::ForListening(scope, answer) => {
                if scope == self.listening_scope && scope == self.backend.listening_scope() {
                    self.on_resp(ctx, *answer, now);
                }
            }
            // Parsed before Show music videos on Home changed: it would bring back what the
            // switch took away (or the other way round), and be cached under the new setting.
            Resp::Home(page) if home_is_stale(&page, self.home_videos) => {}
            // Asked of an older feed (the switch flipped or a fresh Home arrived since):
            // its shelves and continuation belong to one no longer shown.
            Resp::HomeMore { page, generation } if generation != self.home_gen || home_is_stale(&page, self.home_videos) => {
                if let Some(h) = &mut self.home {
                    h.loading_more = None;
                }
            }
            Resp::Home(page) => self.on_home(page),
            Resp::HomeMore { page, .. } => {
                if let Some(h) = &mut self.home {
                    h.shelves.extend(drop_banned_shelves(page.shelves, &self.listening.banned));
                    h.continuation = page.continuation;
                    h.loading_more = None;
                }
            }
            Resp::Explore(e) => {
                self.explore = Some(e);
                self.loading = false;
            }
            Resp::Mood(m) => {
                if self.page == Page::Mood(m.params.clone()) {
                    self.loading = false;
                }
                self.mood = Some(m);
            }
            Resp::VideoStream { video_id, max_height, stream } => {
                // Not one asked for before the quality changed.
                if let Some((id, player)) = &mut self.video
                    && *id == video_id
                    && max_height == self.video_quality
                {
                    let none = stream.is_none();
                    *player = stream.map(|s| crate::video::Player::start(s, self.backend.http(), self.audio.status.clone()));
                    if none {
                        // Not the picture from before a change of quality, frozen.
                        self.video_frame = None;
                        self.toast(tr!("status-video-unavailable"));
                    }
                }
            }
            Resp::SearchIn(r) => {
                if r.ask == self.search_ask {
                    self.search = Some(r);
                    self.loading = false;
                }
            }
            Resp::Search(r) => {
                // An account search that was still on its way when a transfer lookup opened
                // the page must not replace the signed-out results.
                if r.ask != self.search_ask {
                    return;
                }
                if self.smoke.as_ref() == Some(&r.query) {
                    self.smoke = None;
                    if !r.tracks.is_empty() {
                        log::info!("smoke: playing {}", r.tracks[0].title);
                        self.play_list(r.tracks.clone(), 0);
                    }
                }
                self.expect_search_click(&r.query);
                self.search = Some(r);
                self.loading = false;
            }
            Resp::SearchMore { query, scope, section, token, tracks, continuation } => {
                self.more_search(query, scope, section, token, tracks, continuation);
            }
            Resp::SearchForgotten => {
                // Replies dropped meanwhile left the list behind what's typed: ask again.
                self.forgets_pending = self.forgets_pending.saturating_sub(1);
                if self.forgets_pending == 0 {
                    self.suggest_due = Some(now);
                }
            }
            Resp::SpeedDialChanged { pinned } => {
                self.toast(if pinned { tr!("status-speed-dial-pinned") } else { tr!("status-speed-dial-unpinned") });
                // The shelf is YouTube Music's to fill: ask for it again so a pinned item
                // shows where it now belongs, and one unpinned that isn't played anymore goes.
                if self.page == Page::Home && !self.home_mood {
                    self.request_home(None);
                } else {
                    // Picked up by the next visit to Home.
                    self.invalidate_home();
                }
            }
            Resp::Suggest { query, round, terms, mut hits } => {
                if round == self.suggest_round && self.forgets_pending == 0 {
                    hits.retain(|c| keep_suggested_target(&c.target, self.show_podcasts, self.hide_explicit));
                    // Keep late answers for backspacing/revisiting, but never display
                    // an answer for a query other than the one currently in the box.
                    self.suggest_cache.retain(|(q, _, _)| q != &query);
                    self.suggest_cache.push_back((query.clone(), terms.clone(), hits.clone()));
                    if self.suggest_cache.len() > 32 {
                        self.suggest_cache.pop_front();
                    }
                    if self.search_text.trim() == query {
                        self.suggestions = (query, terms, hits);
                        self.suggest_sel = None;
                    }
                }
            }
            Resp::Collection { load, c, more } => {
                let id = c.id.clone();
                self.collection_in(load, c, more);
                // A sort waiting for its order, from this load (an older one isn't kept).
                let sorted = self.lists.get(&id).filter(|o| o.load == load).zip(self.sorting.get_mut(&id)).is_some_and(|(o, w)| w.arrived(&o.c.sorts, now));
                if sorted {
                    self.sorting.remove(&id);
                }
            }
            Resp::CollectionMore { id, load, tracks, set_ids, more } => self.collection_more(id, load, tracks, set_ids, more),
            Resp::Artist(mut a) => {
                // A slow answer for an artist left meanwhile doesn't replace the one on screen.
                if matches!(&self.page, Page::Artist(id) if *id != a.id)
                    && !self.shelf_pending.as_ref().is_some_and(|(id, _)| *id == a.id)
                {
                    return;
                }
                if self.page == Page::Artist(a.id.clone()) {
                    self.loading = false;
                }
                // Asked for before a subscribe here was answered, it can be from before that.
                if let Some(channel) = &a.channel_id {
                    a.subscribed = self.subscriptions.shown(channel, a.subscribed, a.asked);
                }
                // A shelf page that opened before its artist page was here gets its
                // request out now, with the More link the page carries.
                let pending = self.shelf_pending.take_if(|(id, _)| *id == a.id);
                self.artist = Some(a);
                if let Some((id, title)) = pending {
                    if let Some(req) = self.open_shelf(&id, &title) {
                        self.backend.request(req);
                    }
                }
            }
            Resp::ArtistShelf { artist, title, cards } => {
                // Only the shelf that asked shows the answer: its key rode with the
                // request, so a slow answer for a shelf left meanwhile is dropped.
                let filled = self.shelf.as_mut().filter(|s| s.key == (artist.clone(), title.clone()) && s.loading).map(|s| {
                    s.cards = cards;
                    s.loading = false;
                });
                if filled.is_some() && self.page == (Page::ArtistShelf { artist: artist.clone(), title: title.clone() }) {
                    self.loading = false;
                }
            }
            Resp::Library(mut l) => {
                // A half that didn't load keeps what was shown (or last launch's sidebar),
                // rather than emptying it.
                let playlists_listed = !l.playlists_failed;
                if l.playlists_failed {
                    l.playlists = self.library.as_ref().map(|o| o.playlists.clone()).or_else(|| self.sidebar_cache.clone()).unwrap_or_default();
                }
                if l.albums_failed {
                    l.albums = self.library.as_ref().map(|o| o.albums.clone()).unwrap_or_default();
                }
                if l.artists_failed {
                    l.artists = self.library.as_ref().map(|o| o.artists.clone()).unwrap_or_default();
                }
                // One made here that it doesn't list yet stays in. The failed half's
                // fallback is a copy this app filled in: it can't acknowledge a
                // playlist, so its markers stay for the server's next list.
                if playlists_listed {
                    super::collections::keep_made(&mut l.playlists, &mut self.made_playlists);
                } else {
                    super::collections::add_made(&mut l.playlists, &mut self.made_playlists);
                }
                // One deleted or removed from library here, waiting on its Undo, stays out.
                l.playlists.retain(|c| !matches!(&c.target, Target::Playlist(p) if self.deleting_soon(p) || self.removing_playlist_from_library(p)));
                l.albums.retain(|c| !matches!(&c.target, Target::Album(a) if self.removing_album_from_library(a)));
                super::saved::albums_in(l.albums.iter().filter_map(|c| match &c.target {
                    Target::Album(id) => Some(id.as_str()),
                    _ => None,
                }));
                self.library = Some(l);
                self.loading = false;
            }
            Resp::History(h) => {
                self.history = Some(h);
                self.loading = false;
            }
            Resp::SeedTaste { history, liked } => {
                // Once per account (see `seed_from`); what plays here takes over from
                // here.
                self.listening.seed_from(history, liked);
                self.store_listening();
                self.rebuild_home_rows();
            }
            Resp::RecoRows(rows) => self.reco.land(rows),
            Resp::NewFromArtists(cards) => {
                // An empty answer is a thin one, not nothing to show: keep what's there.
                if !cards.is_empty() {
                    self.reco.new_from = cards;
                }
            }
            Resp::DailyDiscover(discoveries) => {
                // An empty answer is a failed fetch: the cards already showing stay.
                if !discoveries.is_empty() {
                    self.discover = discoveries;
                    self.rebuild_gacha_pool();
                }
            }
            Resp::AllTimeHits(hits) => {
                if !hits.is_empty() {
                    self.all_time_hits = hits;
                }
            }
            Resp::CommunityPlaylists(cards) => {
                if !cards.is_empty() {
                    self.community = cards;
                }
            }
            Resp::ArtistVideos { live, videos } => {
                if !live.is_empty() {
                    self.live_shows = live;
                }
                if !videos.is_empty() {
                    self.videos_for_you = videos;
                }
            }
            Resp::Uploads(t) => {
                self.set_uploads(t);
                if self.page == Page::Library(LibTab::Uploads) {
                    self.loading = false;
                }
            }
            Resp::PlaylistExported { title, path } => {
                log::info!("exported to {}", path.display());
                let msg = tr!("status-playlist-exported", title = title.as_str());
                match path.parent() {
                    Some(dir) => self.toast_folder(msg, dir.to_owned()),
                    None => self.toast(msg),
                }
            }
            Resp::Downloaded { title, path } => {
                log::info!("downloaded to {}", path.display());
                self.toast(format!("Downloaded \u{201c}{title}\u{201d}"));
                self.all_downloaded.clear();
                if self.page == Page::Downloads {
                    self.reload_downloads();
                }
            }
            Resp::Deleted { id, title, path } => {
                if let Some(path) = &path {
                    log::info!("deleted {}", path.display());
                    self.toast(format!("Deleted \u{201c}{title}\u{201d}"));
                }
                self.all_downloaded.clear();
                if let Some(list) = &mut self.downloads
                    && crate::downloads::path(&id).is_none()
                    && let Some(i) = list.iter().position(|t| t.id == id)
                {
                    list.remove(i);
                    if self.selection.page == Some(Page::Downloads) {
                        // Its row goes, so the picks below it move up a row with their songs.
                        let shift = |r: usize| match r {
                            r if r == i => None,
                            r if r > i => Some(r - 1),
                            r => Some(r),
                        };
                        self.selection.rows = self.selection.rows.iter().filter_map(|&r| shift(r)).collect();
                        self.selection.anchor = self.selection.anchor.and_then(shift);
                    }
                }
            }
            Resp::Downloads(runs) => self.on_download_runs(runs),
            Resp::ConfirmDownload { target, title, tracks, count } => {
                // Edit playlist's picked picture isn't shown any more.
                if let Some(Dialog::EditPlaylist { cover: Some(super::NewCover::Picked(uri, _)), .. }) = &self.dialog {
                    ctx.forget_image(uri);
                }
                self.dialog = Some(Dialog::ConfirmDownload { target, title, tracks, count });
            }
            Resp::Uploaded { done, failed } => {
                let songs = |n: usize| if n == 1 { "1 song".to_owned() } else { format!("{n} songs") };
                self.toast(match (done, failed.len()) {
                    (_, 0) => format!("Uploaded {}. It can take a minute for YouTube Music to process them.", songs(done)),
                    (0, _) => format!("Upload failed: {}", failed.join(", ")),
                    _ => format!("Uploaded {}; failed: {}", songs(done), failed.join(", ")),
                });
            }
            Resp::Lyrics { video_id, lyrics, custom, edit } => {
                self.lyrics_ask.got(&video_id);
                // A look already on its way when custom lyrics were saved or reset comes
                // back from before: it must not replace what the user picked or reset.
                if self.shown().is_some_and(|t| t.id == video_id) && self.lyric_edits.current(&video_id, edit) {
                    let available = self.lyric_prefs.available(&lyrics);
                    let shown = self.lyric_prefs.choose(&video_id, &lyrics);
                    let missing: Vec<&str> = self.lyric_prefs.order.iter().filter(|(p, on)| *on && !available.contains(p)).map(|(p, _)| p.key()).collect();
                    log::info!(
                        "lyrics: showing {} ({}/{}); available: {}; no lyrics from: {}",
                        shown.map_or("nothing", |p| p.key()),
                        shown.and_then(|p| available.iter().position(|x| *x == p)).map_or(0, |i| i + 1),
                        available.len(),
                        available.iter().map(|p| p.key()).collect::<Vec<_>>().join(", "),
                        missing.join(", ")
                    );
                    self.lyrics = Some((video_id, lyrics));
                    self.lyrics_custom = custom;
                }
            }
            Resp::ManualLyricsSearch { video_id, generation, results } => {
                if let Some(Dialog::ManualLyrics(d)) = &mut self.dialog
                    && d.video_id == video_id
                    && d.generation == generation
                {
                    d.searching = false;
                    d.results = Some(results);
                }
            }
            Resp::CustomLyricsSaved { video_id, lyrics, edit } => {
                // A reset or save made after this one stands.
                if !self.lyric_edits.current(&video_id, edit) {
                    return;
                }
                if self.shown().is_some_and(|t| t.id == video_id.as_str()) {
                    self.lyrics = Some((video_id, lyrics));
                    self.lyrics_custom = true;
                    self.lyrics_extras = None;
                    // The picked lyrics may share a source key with what was shown before,
                    // so the ask has to be forgotten for them to be asked for again, and an
                    // answer still on its way for the old ones must not land on these.
                    self.extras_asked = None;
                    self.lyrics_extras_gen += 1;
                    self.lyric_view.reset();
                }
                self.toast(tr!("toast-lyrics-saved"));
            }
            Resp::CustomLyricsSaveFailed { video_id, edit } => {
                // A later save or reset owns the song now; its own reply says what happened.
                if !self.lyric_edits.current(&video_id, edit) {
                    return;
                }
                if let Some(track) = self.shown().filter(|t| t.id == video_id.as_str()).cloned() {
                    self.toast(tr!("toast-lyrics-save-failed"));
                    // The save's edit was begun, so an automatic answer asked for before it
                    // is out of date and lands nowhere, and its ask is spent: the song's
                    // lyrics go out again under the begun edit, as the reset's failure does.
                    self.lyrics_ask.asked_elsewhere(&video_id, std::time::Instant::now());
                    self.backend.request(Req::Lyrics { track, edit });
                }
            }
            Resp::CommentsPage { token, page } => super::comments::on_page(&token, page),
            Resp::Segments { video_id, segments } => {
                if self.playing_id() == Some(video_id.as_str()) {
                    log::info!("sponsorblock: {} segment(s) for {video_id}", segments.len());
                    self.segments = Some((video_id, segments));
                }
            }
            Resp::Heatmap { video_id, heatmap } => {
                match heatmap {
                    Ok(heatmap) => {
                        match &heatmap {
                            Some(h) => log::info!("most replayed {video_id}: {:.0} s, peak {:?}", h.secs, h.peak.map(|p| (p * h.secs).round())),
                            None => log::info!("most replayed {video_id}: none"),
                        }
                        self.heatmaps.insert(video_id, heatmap);
                    }
                    // Asked again the next time it plays.
                    Err(e) => {
                        log::warn!("most replayed {video_id}: {e}");
                        self.heatmaps.remove(&video_id);
                    }
                }
            }
            Resp::LyricsExtras { video_id, source, target, extras, generation } => {
                // The lyrics may have been picked anew (or reset) while this was on its
                // way, so an answer about the ones shown before is dropped.
                if self.shown().is_some_and(|t| t.id == video_id) && generation == self.lyrics_extras_gen {
                    self.lyrics_extras = Some(std::sync::Arc::new((video_id, source, target, extras)));
                }
            }
            // A page's artwork colours, for Settings › Appearance's dynamic background:
            // kept by the page's id (the `page:` key [`App::page_art_request`] asked
            // under) along with the cover they came from, so a page whose artwork
            // changed asks again. A miss isn't asked again this visit. The background
            // re-syncs after the responses, in the same pass that draws them.
            Resp::Art { key, url, art } if key.starts_with("page:") => {
                let id = &key["page:".len()..];
                // A cover the page replaced meanwhile makes this answer too old: the
                // latest cover is the one to keep, whether it was asked for or is already
                // cached (the per-visit retry set doesn't record the latter). The want
                // was sampled before the pump, so a collection the pump installed this
                // pass — a playlist update for a new cover, drained ahead of this reply —
                // counts too: a late reply for the cover it replaced can't land in the
                // same pass that installs the new one.
                let stale = self.page_art_want.get(id).is_some_and(|want| Some(want.as_str()) != url.as_deref())
                    || self.page_cover(id).as_deref().is_some_and(|now| Some(now) != url.as_deref());
                if let (Some(art), false) = (art, stale) {
                    self.page_arts.insert(id.to_owned(), (url.unwrap_or_default(), art));
                }
            }
            Resp::Art { key, art, .. } => {
                // An older request's failure doesn't take away a cover already showing.
                let covered = self.art_key.as_deref() == Some(key.as_str()) && !self.art_uncovered;
                if self.mix_hold().is_none() && self.current_id() == Some(key.as_str()) && (art.is_some() || !covered) {
                    self.art_uncovered = art.is_none();
                    // No cover: the idle backdrop's colours, not the song before's (#356).
                    let art = art.unwrap_or_else(|| crate::art::idle().clone());
                    self.track_art = Some(art);
                    self.art_key = Some(key);
                    // The mini player's card rebuilds its blurred cover from what arrived.
                    self.mini.cover_changed();
                    // An animated cover on screen keeps its own colours.
                    self.show_cover_colours(now);
                }
            }
            Resp::CanvasUrl { id, url } => {
                // Apple's answer is in (`canvas` remembers a miss on disk): a found
                // clip goes up, a miss hands the song to Spotify's canvas.
                self.canvas_apple_waiting.remove(&id);
                self.canvas_apple_done.insert(id.clone());
                if let Some(url) = url {
                    self.canvas_covers.insert(id, url);
                }
            }
            Resp::ArtistSignature { key, signature } => {
                self.signature_waiting.remove(&key);
                match signature {
                    Some(s) => {
                        self.signature_missed.remove(&key);
                        self.signature_images.insert(key, (s.width, s.height, s.rgba));
                    }
                    None => {
                        self.signature_missed.insert(key, std::time::Instant::now());
                    }
                }
            }
            Resp::SpotifyCanvas { key, url, lyrics, failed } => {
                if lyrics {
                    // the lyrics panel's own ask: routed to its own map, so the
                    // sleeve's Apple-first order never hears of it
                    self.canvas_lyrics_waiting.remove(&key);
                    // A reply from work started before a sign-out carries no
                    // session of its own: the backdrop ends with the sign-in, and
                    // the map must not refill behind its back.
                    if self.transfer.spotify_session() {
                        match (url, failed) {
                            (Some(url), _) => {
                                self.canvas_lyrics_missed.remove(&key);
                                self.canvas_lyrics_failed.remove(&key);
                                self.canvas_lyrics.insert(key, url);
                            }
                            // the song has no canvas — an answer, held for ten minutes
                            (None, false) => {
                                self.canvas_lyrics_failed.remove(&key);
                                self.canvas_lyrics_missed.insert(key, std::time::Instant::now());
                            }
                            // the ask itself broke — a backoff, not an absence
                            (None, true) => {
                                self.canvas_lyrics_missed.remove(&key);
                                self.canvas_lyrics_failed.insert(key, std::time::Instant::now());
                            }
                        }
                    }
                } else {
                    self.canvas_waiting.remove(&key);
                    match url {
                        Some(url) => {
                            self.canvas_missed.remove(&key);
                            self.canvas_covers.insert(key, url);
                        }
                        None => {
                            self.canvas_missed.insert(key, std::time::Instant::now());
                        }
                    }
                }
            }
            Resp::SongAlbum { video_id, album } => {
                if self.queue.name_album(&video_id, &album) && self.current_id() == Some(video_id.as_str()) {
                    // What shows the song follows: the media controls here, Discord at its
                    // next sync, and the animated cover, which isn't looked for without an
                    // album.
                    if let Some(shown) = self.playing_track().cloned() {
                        self.show_in_media(&shown);
                    }
                    // Apple's canvas lookup went without the album: it can run again now.
                    if !self.canvas_covers.contains_key(&video_id) {
                        self.canvas_apple_done.remove(&video_id);
                    }
                }
            }
            Resp::Radio { seed, tracks, autoplay } => {
                self.radio_pending = false;
                // Autoplay's, and it was turned off meanwhile: its songs don't line up
                // behind whatever plays now.
                if autoplay && !self.autoplay {
                    return;
                }
                if autoplay {
                    if tracks.is_empty() {
                        // nothing landed: ask again soon, not every frame
                        self.radio_retry_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(10));
                    } else {
                        self.radio_retry_at = None;
                        // what autoplay served sits out of recommendations a while, so
                        // the next one doesn't hand it straight back
                        self.listening.note_reco(&tracks);
                        self.store_listening();
                    }
                }
                // While a phone shows, the queue here is its mirror: radio picks
                // would line up behind rows the phone never queued, and its own
                // autoplay (a setting that follows) keeps it going instead.
                if self.steered().is_none() {
                    // Held is buffering or playing — not a park at the queue's end
                    // (`park_at_start`), which is exhaustion, not a listener's hold: it
                    // keeps its resume point for Play without standing in the way of this
                    // reply. An explicit hold mid-song never finished its generation.
                    let exhausted = radio_can_continue(self.finished_generation, self.generation,
                        self.buffering || self.playing(),
                        self.sleep_blocked_generation, self.sleep, std::time::Instant::now());
                    if self.queue.extend_radio(&seed, tracks, exhausted) {
                        // The track ended while radio was loading: continue now.
                        self.next();
                    } else if !self.buffering {
                        self.prefetch_next();
                    }
                }
            }
            Resp::Link { link, to: LinkUse::Preview, found } => {
                if crate::link::parse(&self.search_text).as_ref() == Some(&link) {
                    self.link_preview = match found {
                        Ok(LinkTo::Song(t)) => Some((link, Ok(t))),
                        Ok(_) => None,
                        // Drawn as it is under the search box, not through `toast`.
                        Err(e) => Some((link, Err(super::without_urls(e)))),
                    };
                }
            }
            Resp::Link { found: Ok(LinkTo::Song(t)), to: LinkUse::Queue, .. } => self.apply(Action::Enqueue(t)),
            Resp::Link { found: Err(e), to: LinkUse::Queue, .. } => self.toast(e),
            Resp::Link { link, found, .. } => {
                // Unless something else was asked for meanwhile.
                if self.link_pending.take_if(|l| *l == link).is_none() {
                    return;
                }
                match found {
                    Err(e) => self.toast(e),
                    Ok(LinkTo::Page(target)) => self.apply(Action::Open(target)),
                    Ok(LinkTo::Song(t)) => self.play_from_link(&link, |app| app.play_linked(t)),
                    // Someone else's party takes just the song.
                    Ok(LinkTo::InList(_, mut tracks, i)) if self.jam.follows() => self.play_from_link(&link, |app| app.play_linked(tracks.swap_remove(i))),
                    Ok(LinkTo::InList(source, tracks, i)) => self.play_from_link(&link, |app| {
                        app.queue_list = super::queue::QueueList::of(&source);
                        app.queue_source = Some(source);
                        app.play_list(tracks, i);
                    }),
                }
            }
            // Unless something else was asked to play meanwhile; shuffled as last asked.
            // The answer is matched by its ask's number: a play intent and a queue
            // intent for the same collection each take their own.
            Resp::PlayQueue { ask, target, title, mut tracks } => {
                if let Some((_, shuffled, a)) = &self.play_pending
                    && *a == ask
                {
                    if *shuffled {
                        shuffle(&mut tracks);
                    }
                    // While a phone shows, the collection goes to it — the title
                    // card and the source pill belong to the queue that was set
                    // aside, not to the phone's.
                    if self.steered().is_some() {
                        self.play_remote(tracks, 0, None);
                    } else {
                        self.played_title = Some((target.clone(), title));
                        self.queue_list = super::queue::QueueList::of(&target);
                        self.queue_source = Some(target);
                        self.play_list(tracks, 0);
                    }
                } else if let Some(i) = self.queue_pending.iter().position(|(_, _, a)| *a == ask) {
                    let (_, next, _) = self.queue_pending.remove(i);
                    self.queue_tracks(tracks, next);
                }
            }
            Resp::PlayAskFailed { ask } => {
                // The ask whose songs never came is spent — only it: another ask's
                // intent would otherwise answer a later ask for the same collection.
                self.play_pending = self.play_pending.take_if(|(_, _, a)| *a != ask);
                self.queue_pending.retain(|(_, _, a)| *a != ask);
            }
            Resp::Liked { video_id, like } => {
                self.ratings.finish_write(&video_id, like, true);
                if !self.unliking_soon(&video_id) {
                    self.lists.edits.confirm_likes(std::slice::from_ref(&video_id), &[]);
                    if like {
                        self.liked.insert(video_id);
                    }
                }
            }
            Resp::SongRating { video_id, round, rating } => self.ratings.finish(video_id, round, rating, now),
            Resp::QuickPicksMore { seed, tracks } => {
                if let Some(h) = &mut self.home {
                    h.picks_loading = false;
                    let banned = &self.listening.banned;
                    if let Some(shelf) = h.shelves.iter_mut().find(|s| s.title == "Quick picks")
                        && let ShelfKind::Songs { tracks: picks, .. } = &mut shelf.kind
                        && picks.iter().any(|t| t.id == seed)
                    {
                        h.picks_expanded = true;
                        let mut seen: HashSet<String> = picks.iter().map(|t| t.id.clone()).collect();
                        picks.extend(tracks.into_iter().filter(|t| !banned.contains(&t.id) && seen.insert(t.id.clone())).take(24));
                    }
                }
            }
            Resp::LikeProgress { done, total, like } => {
                if done == 0 {
                    // A Spotify transfer is adding to Liked Music (maybe paused): this waits for it.
                    self.toast(tr!("status-waiting-transfer"));
                } else if total > 1 && done < total && (like || self.rating_settings.unlike_notices) {
                    let note = if self.backend.api().limited() { " (YouTube Music is limiting requests; waiting)" } else { "" };
                    self.toast(format!("{} {done} of {total} songs…{note}", if like { "Liking" } else { "Removing likes:" }));
                }
            }
            Resp::LikedMany { video_ids, failed, like } => self.on_liked_many(video_ids, failed, like),
            Resp::PlaylistCreated { id, title, songs } => {
                // In the sidebar and Add to playlist at once: the library asked for below
                // can come back without it.
                let card = crate::model::Card { title, subtitle: String::new(), thumbs: Vec::new(), target: Target::Playlist(id.clone()), round: false, links: Vec::new(), album: None };
                self.made_playlists.push((card, std::time::Instant::now()));
                let mut made = std::mem::take(&mut self.made_playlists);
                if let Some(cards) = self.playlist_cards() {
                    // The copy is this app's own — inserted here, nothing acknowledged:
                    // a marker made after it (a playlist made before YouTube Music
                    // lists any) must survive to the server's next list.
                    super::collections::add_made(cards, &mut made);
                }
                self.made_playlists = made;
                self.request_library();
                self.toast(match songs {
                    0 => tr!("status-playlist-created").to_owned(),
                    1 => "Song added to new playlist".to_owned(),
                    n => format!("{n} songs added to new playlist"),
                });
                self.go(Page::Playlist(id));
            }
            Resp::PlaylistChanged { id, message, seq } => {
                // Done's toast says the adds were sent, not that they landed: one that
                // lands (or a duplicate's question) is what says so. The marker is still
                // taken here, so a late question or failure can't take it for a newer ask.
                if message == "status-playlist-added" {
                    self.done_adds.answered_playlist(&id);
                }
                self.on_playlist_changed(id, message, seq, true);
            }
            Resp::AlreadyInPlaylist { id, tracks, done } => {
                let video_ids: Vec<String> = tracks.iter().map(|t| t.id.clone()).collect();
                let from_done = done && self.done_adds.answered(&id, &video_ids);
                self.already_in_playlist(id, tracks, from_done);
            }
            Resp::AddFailed { id, video_ids, error, done } => {
                if done {
                    self.done_adds.answered(&id, &video_ids);
                }
                // Ticked in the Add to playlist dialog: not after all — but only one
                // YouTube Music said was there when it opened. A pick made since isn't
                // this failure's to take out: the failed add was an earlier ask's.
                if let Some(Dialog::PickPlaylist { tracks, ticks, .. }) = &mut self.dialog
                    && tracks.iter().any(|t| video_ids.contains(&t.id))
                    && ticks.opened_with(&id)
                {
                    ticks.take_out(&id);
                }
                self.toast(error);
            }
            Resp::PlaylistsWith { video_id, ids } => {
                // A playlist the song was just unticked out of still says it has it —
                // its Undo stands, its removal is in flight, or it went through here
                // lately — but its box stays off.
                let pending = self.removal_pending_playlists(&video_id);
                let ids = ids.map(|mut ids| {
                    self.lists.correct_playlists_with(&video_id, &mut ids);
                    ids
                });
                if let Some(Dialog::PickPlaylist { tracks, ticks, .. }) = &mut self.dialog
                    && matches!(&tracks[..], [t] if t.id == video_id)
                {
                    ticks.answered(ids, &pending);
                }
            }
            Resp::RemoveFailed { id, video_ids, set_ids, error, seq } => {
                // Its songs are still there: they come back with a reload, and the song's
                // tick in the Add to playlist dialog with them — only when this is still
                // the latest removal intent for it. An older failure can't re-tick a newer
                // untick, nor clear the intent that newer untick owns.
                let tick_back = match &self.dialog {
                    Some(Dialog::PickPlaylist { tracks, .. }) => tracks.first().is_some_and(|t| video_ids.contains(&t.id) && self.removal_owned(&id, &t.id, seq)),
                    _ => false,
                };
                if tick_back
                    && let Some(Dialog::PickPlaylist { ticks, .. }) = &mut self.dialog
                {
                    ticks.put_back(&id);
                }
                self.removal_failed_result(&id, &video_ids, seq);
                self.removal_failed(&id, &set_ids, &video_ids);
                if self.lists.known(&id) {
                    self.load_list(&id, false, true);
                }
                self.toast(error);
            }
            Resp::DeleteFailed { error } => {
                // It's still there: the library lists it again.
                self.request_library();
                self.toast(error);
            }
            Resp::Subscribed { channel_id, on, ok } => {
                // As it now stands, over a reload fetched before the change.
                let now = self.subscriptions.finish(&channel_id, on, ok);
                if let Some(a) = self.artist.as_mut().filter(|a| a.channel_id.as_deref() == Some(&channel_id)) {
                    a.subscribed = now;
                }
                // Library › Artists lists it now (or no longer).
                if ok {
                    self.request_library();
                }
                self.toast(match (ok, on) {
                    (true, true) => tr!("ui-subscribed"),
                    (true, false) => tr!("status-unsubscribed"),
                    (false, true) => tr!("status-subscribe-failed"),
                    (false, false) => tr!("status-unsubscribe-failed"),
                });
            }
            Resp::Suggestions { id, generation, epoch, batch } => {
                self.suggested.on_resp(&id, generation, epoch, self.backend.api().epoch(), batch, now);
            }
            Resp::RemovedFromLibrary { target, result } => {
                if let Target::Song(t) = &target {
                    super::saved::set_removing_song(&t.id, false);
                }
                match result {
                    Ok(id) => match self.library_removal_done(&target) {
                        // Saved again meanwhile: its answer reloads the library.
                        Some(save) => self.backend.request(save),
                        None => self.on_playlist_changed(id, "status-library-removed", None, true),
                    },
                    Err(error) => self.library_removal_failed(&target, error),
                }
            }
            Resp::Collaboration(c) => {
                if let Some(Dialog::Collaborate { id, info, busy, .. }) = &mut self.dialog
                    && *id == c.playlist_id
                {
                    *info = Some(c);
                    *busy = false;
                }
            }
            Resp::PlayingAs { generation, listed, song } => {
                // For the track it was looked up for: joining a jam swaps the queue without a new play.
                if generation == self.generation
                    && self.current_id() == Some(listed.as_str())
                    && let Some(track) = self.current().cloned()
                {
                    // What plays is known now: SponsorBlock may be asked about it.
                    self.song_lookup = None;
                    let shown = match song {
                        // The song keeps the listed track's album and art when it has none.
                        Some(song) => {
                            let song = Track { album: song.album.or(track.album.clone()), thumbs: if song.thumbs.is_empty() { track.thumbs.clone() } else { song.thumbs }, ..song };
                            self.playing_as = Some(PlayingAs { generation, listed: track.id.clone(), song: song.clone() });
                            song
                        }
                        None => {
                            self.playing_as = None;
                            track
                        }
                    };
                    if self.mix_hold().is_none() {
                        self.show_in_media(&shown);
                        self.refresh_lyrics(shown);
                    }
                }
            }
            Resp::MusicVideo { song, video } => {
                self.music_videos.insert(song, video);
            }
            Resp::PlayError { generation, msg, offer_backup_at, without_premium } => self.on_play_error(generation, msg, offer_backup_at, without_premium),
            Resp::AudioInfo { generation, info } => {
                // The stream that answered may already have been skipped past.
                if generation == self.generation {
                    self.audio_info = Some((generation, info));
                }
            }
            Resp::StreamStats { generation, stats } => {
                if generation == self.generation {
                    self.stream_stats = Some((generation, stats));
                }
            }
            Resp::SongQualityNotice { generation, revision, message } => {
                if generation == self.generation && revision == self.audio.status.quality_revision.load(std::sync::atomic::Ordering::Acquire) {
                    self.toast(message);
                }
            }
            Resp::UpgradeAskClosed { generation, ask, upgraded } => {
                // The ask's own close, matched by its identity: only it may say the
                // ask found nothing, and only if it didn't hand off a copy itself.
                if generation == self.generation
                    && close_upgrade_ask(&mut self.upgrade_asked, ask, upgraded)
                {
                    self.toast(tr!("player-quality-missing"));
                }
            }
            Resp::UpgradingQuality { generation, active, upgraded } => {
                // The aggregate indicator only: one hold shows it, the last release
                // hides it. It never completes an ask; the ask's own close does.
                if generation == self.generation {
                    self.upgrading_quality = active;
                    // A duplicate hide that landed nothing must not erase a success;
                    // only the next active upgrade or a new song clears it.
                    if active {
                        self.upgraded_quality = false;
                    } else if upgraded {
                        self.upgraded_quality = true;
                    }
                    let track = self.current().map(|t| t.id.clone());
                    super::nowplaying::record_upgrade(ctx, now, track, active, self.upgraded_quality);
                }
            }
            Resp::ServerQueue(q) => self.adopt_server_queue(q),
            Resp::Account { name, photo } => {
                self.account_name = name.or(self.account_name.take());
                self.account_avatar = photo.or(self.account_avatar.take());
            }
            Resp::Channels(c) => self.channels = Some(c),
            Resp::SwitchedChannel { page_id, epoch, error } => {
                let name = self.switching_to.take().unwrap_or_else(|| tr!("status-another-channel").to_owned());
                match error {
                    Some(e) => self.toast(e),
                    None => {
                        // Everything reloads as after signing in, but it's the same sign-in
                        // with the same channels: only which one is used changed.
                        let channels = self.channels.take().map(|c| crate::backend::Channels { current: page_id, epoch, ..c });
                        let asked = self.channels_asked;
                        self.on_resp(ctx, Resp::LoggedIn(true), now);
                        (self.channels, self.channels_asked) = (channels, asked);
                        self.toast(format!("Switched to {name}"));
                    }
                }
            }
            Resp::LoggedIn(v) => self.on_logged_in(v, now),
            Resp::Error(e) => self.on_error(e, None),
            Resp::LoadFailed { load, failed } => match *failed {
                Resp::Error(e) => self.on_error(e, Some(load)),
                other => self.on_resp(ctx, other, now),
            },
        }
    }

    /// Ask for Home's recommendation rows, grown from what you play here (the
    /// HomeRecommender port): once, again after two skips or four plays — never
    /// within a minute of the last ask — and every half hour. Nothing played and
    /// nothing liked leaves nothing to grow from; subscribed artists stand in for
    /// a first signed-in run. The local rows come off the same listening, rebuilt
    /// with each ask.
    fn ask_reco(&mut self, now: f64) {
        if self.reco_asked.is_some_and(|t| now - t < 60.0) {
            return;
        }
        let never = self.reco_asked.is_none();
        let stale = self.reco_asked.is_some_and(|t| now - t > 1800.0);
        let moved = self.listening.refresh_due();
        if !never && !stale && !moved {
            return;
        }
        let library: Vec<crate::model::Card> = self
            .library
            .as_ref()
            .map(|l| l.artists.clone())
            .or_else(|| self.sidebar_cache.clone())
            .unwrap_or_default();
        let fallback: Vec<(String, String)> = library
            .iter()
            .filter_map(|c| match &c.target {
                crate::model::Target::Artist(id) => Some((c.title.clone(), id.clone())),
                _ => None,
            })
            .collect();
        let taste = crate::recommend::Taste::build(&self.listening, fallback);
        if taste.song_seeds.is_empty() && taste.top_artists.is_empty() {
            return;
        }
        self.reco_asked = Some(now);
        self.listening.mark_refreshed();
        self.rebuild_home_rows();
        let lite = taste.lite(self.hide_explicit);
        self.request_for_listening(Req::BecauseYouLike {
            seeds: taste.song_seeds.iter().take(4).cloned().collect(),
            taste: lite.clone(),
        });
        let mut artists = taste.top_artists.iter().take(8).cloned().collect::<Vec<_>>();
        shuffle(&mut artists);
        self.request_for_listening(Req::MoreLike {
            artists: artists
                .iter()
                .take(3)
                .filter_map(|(a, _)| a.id.clone().map(|id| (id, a.name.clone())))
                .collect(),
            taste: lite.clone(),
        });
        self.request_for_listening(Req::GenreRows {
            artists: taste.top_artists.iter().take(12).map(|(a, secs)| (a.name.clone(), *secs)).collect(),
            taste: lite.clone(),
        });
        self.request_for_listening(Req::NewFromArtists(taste.top_artists.iter().take(8).filter_map(|(a, _)| a.id.clone()).collect()));
        // the hero's discoveries, from seeds out of three directions (see
        // `recommend::discover_seeds`)
        let seeds = crate::recommend::discover_seeds(&self.listening, &mut crate::recommend::Rng::new());
        if !seeds.is_empty() {
            self.request_for_listening(Req::DailyDiscover { seeds, taste: lite });
        }
        // "All time hits" answers to nobody's taste; the community and video rows
        // grow from the artists you play — three of the top ten for the playlists,
        // the six most listened for the videos
        self.request_for_listening(Req::AllTimeHits);
        let mut top = taste.top_artists.iter().take(10).cloned().collect::<Vec<_>>();
        shuffle(&mut top);
        self.request_for_listening(Req::CommunityPlaylists(top.iter().take(3).filter_map(|(a, _)| a.id.clone().map(|id| (id, a.name.clone()))).collect()));
        self.request_for_listening(Req::ArtistVideos(taste.top_artists.iter().take(6).filter_map(|(a, _)| a.id.clone().map(|id| (id, a.name.clone()))).collect()));
    }

    /// Home's local rows, rebuilt from the listening history: recently played,
    /// most played, the favourites drifted from, and what to pick back up — the
    /// local half of Mochy's home, with its offsets that keep each row off the
    /// others' heels (Keep listening past Most played's head, its albums past
    /// the songs').
    pub(super) fn rebuild_home_rows(&mut self) {
        let recently_played: Vec<crate::model::Card> = self.listening.recently_played(15).iter().map(song_card).collect();
        let most_played = self.listening.most_played(30, 0, 20);
        let mut forgotten = self.listening.forgotten_favorites();
        crate::recommend::Rng::new().shuffle(&mut forgotten);
        forgotten.truncate(20);
        let mut rng = crate::recommend::Rng::new();
        let mut keep_songs = self.listening.most_played(14, 5, 15);
        rng.shuffle(&mut keep_songs);
        keep_songs.truncate(10);
        let mut keep: Vec<crate::model::Card> = keep_songs.iter().map(song_card).collect();
        let mut albums: Vec<crate::model::Card> = self
            .listening
            .most_played_albums(14, 2, 5)
            .into_iter()
            .map(|(album, thumbs)| crate::model::Card {
                title: album.name.clone(),
                subtitle: "Album".into(),
                thumbs,
                target: crate::model::Target::Album(album.id.clone().unwrap_or_default()),
                round: false,
                links: Vec::new(),
                album: None,
            })
            .collect();
        rng.shuffle(&mut albums);
        keep.extend(albums);
        rng.shuffle(&mut keep);
        self.home_rows = HomeRows { recently_played, most_played, forgotten, keep };
        self.rebuild_gacha_pool();
    }

    /// The songs a gacha rolls from (Mochy's pool): the most played, the forgotten
    /// favourites, the discoveries, the recently played and what to pick back up,
    /// with covers, no doubles.
    fn rebuild_gacha_pool(&mut self) {
        let mut pool: Vec<Track> = self.listening.most_played(30, 0, 10);
        pool.extend(self.listening.forgotten_favorites().into_iter().take(5));
        pool.extend(self.discover.iter().map(|d| d.found.clone()));
        pool.extend(self.listening.recently_played(10));
        pool.extend(self.home_rows.keep.iter().filter_map(|c| match &c.target {
            crate::model::Target::Song(t) => Some(t.clone()),
            _ => None,
        }));
        let mut seen = HashSet::new();
        pool.retain(|t| !t.thumbs.is_empty() && seen.insert(t.id.clone()));
        let mut rng = crate::recommend::Rng::new();
        rng.shuffle(&mut pool);
        pool.truncate(10);
        self.gacha_pool = pool;
    }

    /// A search's next page: only into the results it was asked for, and only if that
    /// section still waits on the same token (a refresh or another query since, it's stale).
    fn more_search(&mut self, query: String, scope: Scope, section: SearchSection, token: String, tracks: Vec<Track>, continuation: Option<String>) {
        let Some(r) = self.search.as_mut().filter(|r| r.query == query && r.scope == scope) else { return };
        let (listed, loading, more) = match section {
            SearchSection::Songs => (&mut r.tracks, &mut r.tracks_more_loading, &mut r.tracks_more),
            SearchSection::Videos => (&mut r.videos, &mut r.videos_more_loading, &mut r.videos_more),
            // These arrive whole.
            SearchSection::Artists | SearchSection::Albums | SearchSection::Playlists => return,
        };
        if more.as_deref() != Some(token.as_str()) {
            return;
        }
        *loading = false;
        // A page that points back at itself would be asked for again and again.
        *more = continuation.filter(|next| *next != token);
        // YouTube Music can repeat a row across pages; the list shows each song once.
        let mut seen: HashSet<String> = listed.iter().map(|t| t.id.clone()).collect();
        listed.extend(tracks.into_iter().filter(|t| seen.insert(t.id.clone())));
    }

    /// The home feed, replacing the one shown.
    fn on_home(&mut self, page: HomePage) {
        // The listener's bans reach the feed's own shelves (Mochy filters its home
        // feed the same way); what lands here is what shows and what the cache keeps.
        let page = HomePage { shelves: drop_banned_shelves(page.shelves, &self.listening.banned), ..page };
        // A new feed: next pages asked of the old one no longer belong here.
        self.home_gen = self.home_gen.wrapping_add(1);
        // Until the account menu answers (Req::Account).
        if self.account_avatar.is_none() {
            self.account_avatar = page.shelves.iter().find(|s| s.own).and_then(|s| s.strap_thumb.clone());
        }
        let mut chips = page.chips;
        // The feed marks the active mood itself; keep the bar when it doesn't send chips.
        if chips.is_empty() {
            chips = self.home.as_ref().map(|h| h.chips.clone()).unwrap_or_default();
        }
        self.home = Some(HomeState {
            chips,
            shelves: page.shelves,
            continuation: page.continuation,
            loading_more: None,
            picks_loading: false,
            picks_expanded: false,
        });
        self.home_loading = false;
        // Only a reply covering every invalidation so far clears staleness: one asked
        // before a newer invalidation (a speed-dial change, Restricted Mode) leaves the
        // feed due again, so the next visit asks for it as it did before.
        if self.home_revision == self.home_asked {
            self.home_stale = false;
        }
        if self.page == Page::Home {
            self.loading = false;
        }
        // Kept for the next launch, unless a mood filters it.
        if let Some(h) = self.home.as_ref().filter(|h| !self.home_mood && !h.shelves.is_empty() && !h.chips.iter().any(|c| c.selected)) {
            let cache = super::HomeCache { logged_in: self.logged_in, videos: self.home_videos, chips: h.chips.clone(), shelves: h.shelves.clone() };
            super::HomeCache::store(self.backend.data_dir(), Some(cache));
        }
    }

    /// The Downloads page read whole: every file looked at (disk work, so on a visit,
    /// not as each song lands).
    pub(super) fn read_downloads(&mut self) {
        // Counted first: a song saved meanwhile is taken on again next time, not missed.
        self.downloads_seen = crate::downloads::saves();
        self.downloads = Some(crate::downloads::list());
    }

    /// The Uploads page's local half read again: the list lives in the local index,
    /// which a picker thread may have changed since the last look.
    pub(super) fn read_local(&mut self) {
        self.local = crate::local::tracks();
        self.local_seen = crate::local::revision();
    }

    /// A new Uploads list. Picks are row numbers, so they go when the rows change.
    fn set_uploads(&mut self, t: Vec<Track>) {
        let ids = |t: &[Track]| t.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        if self.selection.page == Some(Page::Library(LibTab::Uploads)) && self.uploads.as_deref().map(ids) != Some(ids(&t)) {
            self.selection.clear();
        }
        self.uploads = Some(t);
    }

    /// The Downloads page takes on the songs saved since it was read, at the top, from
    /// the index (no look at the other files). New files come first, so the picked rows
    /// move: the same songs stay picked.
    fn reload_downloads(&mut self) {
        let Some(old) = self.downloads.take() else { return self.read_downloads() };
        let (seen, mut new) = crate::downloads::saved_since(self.downloads_seen);
        self.downloads_seen = seen;
        if new.is_empty() {
            self.downloads = Some(old);
            return;
        }
        let fresh: HashSet<String> = new.iter().map(|t| t.id.clone()).collect();
        new.extend(old.iter().filter(|t| !fresh.contains(&t.id)).cloned());
        if self.selection.page == Some(Page::Downloads) {
            let id = |i: usize| old.get(i).map(|t| t.id.as_str());
            let at = |id: &str| new.iter().position(|t| t.id == id);
            let picked: HashSet<&str> = self.selection.rows.iter().filter_map(|&i| id(i)).collect();
            self.selection.rows = new.iter().enumerate().filter(|(_, t)| picked.contains(t.id.as_str())).map(|(i, _)| i).collect();
            self.selection.anchor = self.selection.anchor.and_then(id).and_then(at);
        }
        self.downloads = Some(new);
    }

    /// Downloads of albums, playlists and selections moved on. One toast as each starts
    /// and one as it ends, not one per song: their pages and the Downloads page show
    /// how far they are.
    fn on_download_runs(&mut self, runs: Vec<crate::backend::DownloadRun>) {
        let mut notes = Vec::new();
        for r in &runs {
            let name = if r.title.is_empty() { String::new() } else { format!(" \u{201c}{}\u{201d}", r.title) };
            if r.finished() {
                notes.push(download_summary(r, &name));
            } else if !self.download_runs.iter().any(|o| o.key == r.key) {
                notes.push(format!("Downloading {}{}", songs(r.total - r.done), if name.is_empty() { String::new() } else { format!(" from{name}") }));
            }
        }
        // Lists that finished are looked at again for their "Downloaded".
        if runs.iter().any(|r| r.finished()) {
            self.all_downloaded.clear();
        }
        let saved = |rs: &[crate::backend::DownloadRun], key: &str| rs.iter().find(|r| r.key == key).map_or(0, |r| r.saved);
        let more = runs.iter().any(|r| r.saved > saved(&self.download_runs, &r.key));
        self.download_runs = runs.into_iter().filter(|r| !r.finished()).collect();
        if !notes.is_empty() {
            self.toast(notes.join(" \u{b7} "));
        }
        if more && self.page == Page::Downloads {
            self.reload_downloads();
        }
    }

    /// Liking or unliking many songs at once has finished: `failed` are the ones YouTube
    /// Music refused.
    fn on_liked_many(&mut self, video_ids: Vec<String>, failed: Vec<String>, like: bool) {
        log::debug!("like={like} answered: {} taken, {} refused {:?}", video_ids.len(), failed.len(), failed.iter().take(5).collect::<Vec<_>>());
        for id in &video_ids {
            self.ratings.finish_write(id, like, true);
        }
        for id in &failed {
            self.ratings.finish_write(id, like, false);
        }
        self.lists.edits.confirm_likes(&video_ids, &failed);
        // The refused ones come back as they were with a reload.
        if !failed.is_empty() {
            self.request_liked(true);
        }
        let count = video_ids.len();
        let mut msg = format!("{} {count} {}", if like { "Liked" } else { "Removed like from" }, if count == 1 { "song" } else { "songs" });
        if count == 0 {
            msg = format!("YouTube Music refused all {} songs; try again in a while", failed.len());
        } else if !failed.is_empty() {
            msg += &format!("; YouTube Music refused {}", failed.len());
        }
        self.toast(msg);
    }

    /// A playlist was edited, added to, removed from, saved or deleted; `message` is the
    /// locale id that says which. `seq`: for a removal that succeeded, its edit number.
    /// `show_toast`: false for an add the Add to playlist dialog's Done sent — its own
    /// toast already told of it.
    fn on_playlist_changed(&mut self, id: String, message: &'static str, seq: Option<u64>, show_toast: bool) {
        self.request_library();
        // A sort taken waits on, for the reload in its order; anything else ends it.
        match self.sorting.get_mut(&id) {
            Some(w) if message == "status-playlist-sorted" => w.taken(),
            _ => {
                self.sorting.remove(&id);
            }
        }
        if message == "status-playlist-deleted" {
            // Its load is dropped too, and the queue stops waiting for it.
            self.lists.forget(&id);
            if self.queue.fill.as_ref().is_some_and(|f| f.id == id) {
                self.queue.fill = None;
            }
            self.leave_playlist(&id);
        } else {
            if message == "status-removed-playlist" {
                self.lists.edits.confirm_removal(&id);
                if let Some(seq) = seq {
                    self.removal_succeeded(&id, seq);
                }
            }
            // Kept for going back (or playing): reload it. What YouTube Music still
            // lists after a removal is dropped as it arrives.
            if self.lists.known(&id) {
                self.load_list(&id, false, true);
            }
        }
        if !show_toast {
            return;
        }
        // These the toast said when they were made (and another now would take an Undo's place).
        if !matches!(message, "status-removed-playlist" | "status-playlist-deleted" | "status-library-removed") {
            self.toast(crate::i18n::text(message));
        }
    }

    /// A song couldn't play: skip it, or stop when skipping can't help. A bot-checked
    /// stream refused is the backup stream's to offer first.
    fn on_play_error(&mut self, generation: u64, msg: String, offer_backup_at: Option<Duration>, without_premium: bool) {
        if generation == self.generation {
            if super::connect::handle_local_play_error(self, generation) {
                return;
            }
            if offer_backup_at.is_some_and(|at| self.offer_backup_stream(at)) {
                return;
            }
            self.buffering = false;
            if self.mix_from.take().is_some() {
                self.pending_mix = None;
                self.audio.send(AudioCmd::Stop);
                self.release_mix();
            }
            let title = self.current().map(|t| t.title.clone()).unwrap_or_default();
            let has_next = !self.queue.at_end() && self.queue.index.is_some();
            // Skipping can't help when the account is the problem: the rest of
            // an album like this needs it too. Stop on the song instead. The raw
            // answer decides — the reason below is words for the toast, and an upload
            // without Premium says "Premium" in them without being an account block.
            if let Some(why) = account_block(&msg, self.logged_in) {
                self.skip_streak = 0;
                self.toast(why.replace("{title}", &title));
            } else {
                let upload = self.current().is_some_and(crate::ytm::is_upload);
                let reason = failure_reason(&msg, upload, without_premium && self.logged_in).to_owned();
                if has_next && self.skip_streak < MAX_SKIPS {
                    // Don't stall the queue on one unplayable song.
                    self.skip_streak += 1;
                    self.toast(format!("Skipped \"{title}\": {reason}"));
                    self.next();
                } else {
                    self.skip_streak = 0;
                    // The last song (or one that can't be skipped past) waits at its start:
                    // Play or its row starts it again as a new play.
                    if !self.jam.follows() {
                        self.park_at_start();
                    }
                    self.toast(format!("Can't play \"{title}\": {reason}"));
                }
            }
        }
    }

    /// Signed in or out: what belonged to the last account goes, and the new one's home,
    /// library and likes load.
    fn on_logged_in(&mut self, v: bool, now: f64) {
        // Picks of its playlists were the last account's: they aren't made or asked about
        // as this one.
        super::dialogs::forget_account(&mut self.dialog, &mut self.done_adds);
        // The listening is the account's own: what was listened to as the last one (or
        // signed out) stays that scope's, and the new scope's store takes over — fresh
        // for an account's first sign-in here, so its own history and likes seed the
        // taste (the ask below), never the last account's. The taste-grown rows go with
        // the account they grew from, and grow anew from this store — at once, not on
        // the next paced ask.
        let scope = self.backend.listening_scope();
        if scope != self.listening_scope {
            self.settle_listening();
            self.store_listening();
            self.listening = crate::listening::Listening::load(self.backend.data_dir(), scope.as_deref());
            self.listening_scope = scope;
            self.reco = Default::default();
            self.reco_asked = None;
            self.discover.clear();
            self.all_time_hits.clear();
            self.community.clear();
            self.live_shows.clear();
            self.videos_for_you.clear();
            // The drum's spin and its last win are the old scope's, not the new one's.
            self.hero.reset_gacha();
            self.rebuild_home_rows();
        }
        // An Undo made meanwhile was the last account's: it isn't sent as this one.
        self.undo = None;
        self.removal_intents.clear();
        self.library_removals = Default::default();
        self.suggested.sync_account(self.backend.api().epoch());
        self.logged_in = v;
        super::saved::reset(v);
        self.channels = None;
        self.channels_asked = None;
        // Recent searches belong to the account.
        self.suggestions = Default::default();
        self.suggest_sel = None;
        self.forgetting = None;
        self.suggest_round += 1;
        self.suggest_cache.clear();
        self.forgets_pending = 0;
        self.suggest_due = Some(now);
        self.account_name = None;
        self.account_avatar = None;
        self.sidebar_cache = None;
        self.library = None;
        self.history = None;
        self.uploads = None;
        // Playlists made here lately belong to the account that made them: keep_made
        // would otherwise put the last account's into this one's list for their two
        // minutes.
        self.made_playlists = Vec::new();
        // Whether it's subscribed is this account's (or channel's) to say.
        self.artist = None;
        self.subscriptions = Default::default();
        // Your own playlists show differently (and private ones not at all) to another
        // account, and its likes aren't this one's.
        self.ratings.reset();
        self.lists.clear();
        self.lists.edits = Default::default();
        self.liked.clear();
        self.queue.fill = None;
        // What the queue was started from was the last account's: its Liked Music isn't
        // this one's, which has the same id.
        self.queue_source = None;
        self.queue_list = None;
        self.play_pending = None;
        self.queue_pending.clear();
        (self.link_pending, self.link_preview) = (None, None);
        // History, Uploads and a search's Library or Uploads tab went above: asked for again
        // with a new load, so the page waits for this account's and its failure shows.
        let scoped = matches!(&self.page, Page::Search(_) if self.search_scope != Scope::Everywhere);
        if self.page_list().is_some() || scoped || matches!(self.page, Page::Artist(_) | Page::Library(LibTab::History | LibTab::Uploads)) {
            self.refresh();
        }
        self.home = None;
        self.home_loading = true;
        self.home_mood = false;
        // The last account's: the next launch waits for this one's.
        super::HomeCache::store(self.backend.data_dir(), None);
        self.request_home(None);
        if v {
            self.request_library();
            self.request_liked(false);
            self.backend.request(Req::Account);
            // The taste starts from this account's own history and likes, its first
            // sign-in here (the store above is its own).
            if !self.listening.seeded {
                self.request_for_listening(Req::SeedTaste);
            }
        }
        self.toast(if v { tr!("status-signed-in") } else { tr!("status-signed-out") });
    }

    /// Whether the page is still waiting for its first data.
    fn page_waiting(&self) -> bool {
        self.loading || (self.page == Page::Home && self.home_loading)
    }

    /// A request failed: what waited for it stops waiting, and the error shows. `load`: the
    /// load it was for (`Backend::request_load`), if a page's: a slow one for a page left
    /// meanwhile doesn't fail the page shown.
    fn on_error(&mut self, e: String, load: Option<u64>) {
        if let Some(Dialog::Collaborate { info, busy, .. }) = &mut self.dialog {
            *busy = false;
            // Nothing to show if it never loaded.
            if info.is_none() {
                self.dialog = None;
            }
        }
        let (page, home) = ends_waits(load, self.page_load, self.home_load, self.page == Page::Home);
        // A page still waiting for its first data shows a retry instead of loading forever.
        if page && self.page_waiting() {
            self.load_failed = true;
        }
        if page {
            self.loading = false;
        }
        if home {
            self.home_loading = false;
        }
        self.radio_pending = false;
        // An autoplay radio that failed is the queue still at its end: without a
        // cooldown it would fire again the very next frame.
        self.radio_retry_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(10));
        if let Some(h) = &mut self.home {
            h.loading_more = None;
            h.picks_loading = false;
        }
        self.toast(e);
    }
}

/// Which waits a failed request ends: the page shown's, and Home's. `load` is the page
/// load it was asked for, `page` the page shown's load, `home` the last Home request's;
/// that one is the page's too while Home is shown. One asked for without a load (a page
/// asked for again on a sign-in or a setting, an action) ends both, as any error did.
fn ends_waits(load: Option<u64>, page: u64, home: u64, on_home: bool) -> (bool, bool) {
    let Some(load) = load else { return (true, true) };
    let home = load == home;
    (load == page || (home && on_home), home)
}

#[cfg(test)]
mod ends_waits_tests {
    use super::ends_waits;

    #[test]
    fn only_the_page_own_load_fails_it() {
        // The page shown is load 5; Home was last asked for as load 3.
        assert_eq!(ends_waits(Some(5), 5, 3, false), (true, false));
        // A slow load for a page left meanwhile: the page shown keeps waiting for its own.
        assert_eq!(ends_waits(Some(4), 5, 3, false), (false, false));
        // Without a load (asked for again on a sign-in, say): it may be the page's own.
        assert_eq!(ends_waits(None, 5, 3, false), (true, true));
        // Home's own request stops Home's wait wherever you are, and fails Home if shown.
        assert_eq!(ends_waits(Some(3), 5, 3, false), (false, true));
        assert_eq!(ends_waits(Some(3), 5, 3, true), (true, true));
        // An older Home request, since asked again (a mood chip): the newer one counts.
        assert_eq!(ends_waits(Some(2), 5, 3, true), (false, false));
    }
}

/// Unplayable songs skipped in a row before playback stops.
const MAX_SKIPS: u32 = 3;

/// A played song as a card, for Home's "Recently played" and "Keep listening" rows.
pub(super) fn song_card(t: &Track) -> Card {
    Card { title: t.title.clone(), subtitle: t.artist_line(), thumbs: t.thumbs.clone(), target: Target::Song(t.clone()), round: false, links: t.artists.clone(), album: None }
}

/// YouTube's own shelves drop the songs the listener banned — the ban is a promise
/// everywhere a recommendation appears, not only where one grows from the listening
/// (Mochy filters its feed the same way). A shelf left with nothing leaves the page.
pub(super) fn drop_banned_shelves(shelves: Vec<crate::model::Shelf>, banned: &[String]) -> Vec<crate::model::Shelf> {
    shelves
        .into_iter()
        .filter_map(|mut s| {
            match &mut s.kind {
                ShelfKind::Cards(cards) => cards.retain(|c| !matches!(&c.target, Target::Song(t) if banned.contains(&t.id))),
                ShelfKind::Songs { tracks, .. } => tracks.retain(|t| !banned.contains(&t.id)),
            }
            let empty = match &s.kind {
                ShelfKind::Cards(cards) => cards.is_empty(),
                ShelfKind::Songs { tracks, .. } => tracks.is_empty(),
            };
            (!empty).then_some(s)
        })
        .collect()
}

/// Apply a manual ask's own close. Returns whether the listener should be told
/// nothing was found: only the ask it answers may say so, and only once — a close
/// that handed off a finer copy says nothing, and an ask replaced by a newer click
/// waits for that click's own close.
fn close_upgrade_ask(asked: &mut Option<u64>, ask: u64, upgraded: bool) -> bool {
    if *asked != Some(ask) {
        return false;
    }
    *asked = None;
    !upgraded
}

/// Why a song didn't play, as its toast says it. Without Premium, YouTube answers for the
/// account's own uploads as it does for a video that's gone ("Video unavailable"), so
/// that's said as what it is: only for an upload, as a video that is gone says the same.
/// `without_premium` is set only for that answer; an age restriction still says so.
fn failure_reason(msg: &str, upload: bool, without_premium: bool) -> &str {
    if msg.contains("age-restricted") || msg.contains("confirm your age") {
        tr!("status-age-restricted")
    } else if upload && without_premium {
        tr!("status-upload-premium")
    } else {
        msg
    }
}

/// When a song failed because of the account (Premium-only, or needs signing in),
/// the message to show instead of skipping: the rest of an album like that fails the
/// same way.
fn account_block(msg: &str, logged_in: bool) -> Option<&'static str> {
    let m = msg.to_ascii_lowercase();
    if m.contains("premium") {
        Some("\"{title}\" needs YouTube Music Premium")
    } else if !logged_in && (m.contains("sign in") || m.contains("age-restricted")) {
        Some("Sign in to play \"{title}\"")
    } else {
        None
    }
}

#[cfg(test)]
mod account_block_tests {
    use super::{account_block, failure_reason};

    #[test]
    fn an_upload_without_premium_says_it_needs_premium() {
        let gone = "[youtube] cy5_wOUTsfU: Video unavailable. This video is not available";
        // An upload the account can't play without Premium: not "unavailable", nor a stop.
        let reason = failure_reason(gone, true, true);
        assert_eq!(reason, crate::tr!("status-upload-premium"));
        // The reason is words for the toast; the decision reads the raw answer, which stays
        // a skip — classified off the reason, the "Premium" in it would stop the queue.
        assert!(account_block(gone, true).is_none());
        assert!(account_block(reason, true).is_some());
        // A song that's gone, or blocked here, keeps YouTube's words, Premium or not.
        assert_eq!(failure_reason(gone, false, true), gone);
        assert_eq!(failure_reason(gone, false, false), gone);
        // An upload with Premium (or not known to be without it) failed for another reason.
        assert_eq!(failure_reason(gone, true, false), gone);
        assert_eq!(failure_reason("Sign in to confirm your age", false, false), crate::tr!("status-age-restricted"));
    }

    #[test]
    fn an_upload_without_premium_keeps_other_reasons() {
        // An age restriction says so, upload or not.
        assert_eq!(failure_reason("LOGIN_REQUIRED: Sign in to confirm your age", true, true), crate::tr!("status-age-restricted"));
        assert_eq!(failure_reason("This video is age-restricted", true, true), crate::tr!("status-age-restricted"));
        // Rate limits, timeouts and network errors never set `without_premium` (backend `gone`),
        // so they keep their own words.
        for msg in ["HTTP status client error (429 Too Many Requests)", "operation timed out", "error sending request: connection reset"] {
            assert_eq!(failure_reason(msg, true, false), msg);
        }
    }

    #[test]
    fn account_errors_stop_instead_of_skipping() {
        assert!(account_block("sign in to play this song", false).is_some());
        assert!(account_block("sign in to play this song", true).is_none());
        assert!(account_block("This video is only available to Music Premium members", true).is_some());
        assert!(account_block("decode: end of stream", false).is_none());
    }
}

fn songs(n: usize) -> String {
    if n == 1 { "1 song".to_owned() } else { format!("{n} songs") }
}

/// What a finished download of many songs did; `name` is " “its title”", or empty for a selection.
fn download_summary(r: &crate::backend::DownloadRun, name: &str) -> String {
    let mut msg = if r.cancelled {
        format!("Stopped downloading{name}: {} saved", songs(r.saved))
    } else if r.saved == 0 && r.failed.is_empty() {
        return if name.is_empty() { tr!("status-download-already").to_owned() } else { format!("{} is downloaded already", name.trim_start()) };
    } else {
        format!("Downloaded{name}: {}", songs(r.saved))
    };
    if r.skipped > 0 && !r.cancelled {
        msg += &format!(", {} already there", r.skipped);
    }
    if !r.failed.is_empty() {
        let few: Vec<&str> = r.failed.iter().take(3).map(String::as_str).collect();
        let more = if r.failed.len() > 3 { ", …" } else { "" };
        msg += &format!("; {} couldn't be downloaded ({}{more})", r.failed.len(), few.join(", "));
    }
    msg
}

fn keep_suggested_target(target: &Target, show_podcasts: bool, hide_explicit: bool) -> bool {
    match target {
        Target::Playlist(id) if crate::ytm::list_id(id) != id => show_podcasts,
        Target::Song(t) => !hide_explicit || !t.explicit,
        _ => true,
    }
}

#[cfg(test)]
mod upgrade_ask_tests {
    use super::close_upgrade_ask;

    #[test]
    fn only_an_ask_own_close_speaks_and_only_once() {
        // The ask's own close, nothing found: says so once.
        let mut asked = Some(4);
        assert!(close_upgrade_ask(&mut asked, 4, false));
        assert_eq!(asked, None);
        // A duplicate close (the aggregate's duplicate hide) doesn't say it twice.
        assert!(!close_upgrade_ask(&mut asked, 4, false));
        // A close that handed off a copy says nothing.
        asked = Some(5);
        assert!(!close_upgrade_ask(&mut asked, 5, true));
        assert_eq!(asked, None);
        // An older ask's close never speaks for — or spends — the newer one waiting.
        asked = Some(6);
        assert!(!close_upgrade_ask(&mut asked, 5, false));
        assert_eq!(asked, Some(6));
    }
}

#[cfg(test)]
mod suggestion_tests {
    use super::*;

    #[test]
    fn podcasts_and_explicit_songs_are_filtered_independently() {
        let podcast = Target::Playlist("MPSPshow".into());
        let explicit = Target::Song(Track { explicit: true, ..Default::default() });
        let ordinary = [Target::Song(Track::default()), Target::Album("album".into()), Target::Artist("artist".into()), Target::Playlist("playlist".into())];
        for show_podcasts in [false, true] {
            for hide_explicit in [false, true] {
                assert_eq!(keep_suggested_target(&podcast, show_podcasts, hide_explicit), show_podcasts);
                assert_eq!(keep_suggested_target(&explicit, show_podcasts, hide_explicit), !hide_explicit);
                assert!(ordinary.iter().all(|target| keep_suggested_target(target, show_podcasts, hide_explicit)));
            }
        }
    }
}

#[cfg(test)]
mod download_summary_tests {
    use super::download_summary;
    use crate::backend::DownloadRun;

    fn run(saved: usize, skipped: usize, failed: &[&str], cancelled: bool) -> DownloadRun {
        let failed: Vec<String> = failed.iter().map(|s| s.to_string()).collect();
        DownloadRun { key: "PL1".into(), title: "Mix".into(), total: saved + failed.len(), done: saved + failed.len(), saved, skipped, failed, cancelled, ..Default::default() }
    }

    #[test]
    fn says_what_a_run_did() {
        let name = " \u{201c}Mix\u{201d}";
        assert_eq!(download_summary(&run(37, 3, &[], false), name), "Downloaded \u{201c}Mix\u{201d}: 37 songs, 3 already there");
        assert_eq!(download_summary(&run(0, 12, &[], false), name), "\u{201c}Mix\u{201d} is downloaded already");
        assert_eq!(download_summary(&run(0, 2, &[], false), ""), "Downloaded already");
        assert_eq!(download_summary(&run(5, 0, &[], true), name), "Stopped downloading \u{201c}Mix\u{201d}: 5 songs saved");
        assert_eq!(
            download_summary(&run(1, 0, &["A", "B", "C", "D"], false), ""),
            "Downloaded: 1 song; 4 couldn't be downloaded (A, B, C, …)"
        );
    }
}

#[cfg(test)]
mod drop_banned_shelves_tests {
    use super::drop_banned_shelves;
    use crate::model::{Card, Shelf, ShelfKind, Target, Track};

    fn song(id: &str) -> Track {
        Track { id: id.into(), title: id.into(), ..Default::default() }
    }

    #[test]
    fn banned_songs_leave_the_feed_and_emptied_shelves_leave_the_page() {
        // `speed_dial` and `own` came to `Shelf` after this test was written (ytm-rs
        // b7d406c3's port, and #1049's): a plain shelf here has always meant both off.
        let shelf = |title: &str, kind: ShelfKind| Shelf { title: title.into(), strapline: None, strap_thumb: None, own: false, speed_dial: false, kind };
        let card = |id: &str| Card { title: id.into(), subtitle: String::new(), thumbs: vec![], target: Target::Song(song(id)), round: false, links: vec![], album: None };
        let shelves = vec![
            shelf(tr!("nav-listen-again"), ShelfKind::Songs { tracks: vec![song("keep"), song("gone")], rows: 2, episodes: false }),
            shelf("For you", ShelfKind::Cards(vec![card("stay"), card("gone")])),
            shelf("Only the one", ShelfKind::Songs { tracks: vec![song("gone")], rows: 1, episodes: false }),
            shelf(tr!("nav-albums"), ShelfKind::Cards(vec![Card { title: "After Hours".into(), subtitle: "Album".into(), thumbs: vec![], target: Target::Album("ALB".into()), round: false, links: vec![], album: None }])),
        ];
        let out = drop_banned_shelves(shelves, &["gone".to_owned()]);
        // the emptied shelf left the page; the others kept what wasn't banned
        assert_eq!(out.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), [tr!("nav-listen-again"), "For you", tr!("nav-albums")]);
        assert!(matches!(&out[0].kind, ShelfKind::Songs { tracks, .. } if tracks.iter().all(|t| t.id == "keep")));
        assert!(matches!(&out[1].kind, ShelfKind::Cards(c) if c.iter().all(|c| !matches!(&c.target, Target::Song(t) if t.id == "gone"))));
        // an album card isn't a song target: the ban doesn't touch it
        assert!(matches!(&out[2].kind, ShelfKind::Cards(c) if c.len() == 1));
    }
}

/// A Home page (or more of it) parsed under the other Show music videos on Home setting:
/// asked for before it was switched, and answered after.
fn home_is_stale(page: &crate::ytm::HomePage, home_videos: bool) -> bool {
    page.videos != home_videos
}

#[cfg(test)]
mod home_videos_tests {
    use super::home_is_stale;
    use crate::ytm::HomePage;

    fn page(videos: bool) -> HomePage {
        HomePage { chips: vec![], shelves: vec![], continuation: None, videos }
    }

    #[test]
    fn a_home_page_from_before_the_switch_is_dropped() {
        // Asked for with videos shown, answered after they were hidden: dropped.
        assert!(home_is_stale(&page(true), false));
        // And the other way round.
        assert!(home_is_stale(&page(false), true));
        // Answered under the setting it was asked for with: kept.
        assert!(!home_is_stale(&page(true), true));
        assert!(!home_is_stale(&page(false), false));
    }
}
