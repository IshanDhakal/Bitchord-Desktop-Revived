//! While this computer steers a phone, the player shows the phone's song and
//! queue, and every control goes to the phone; this computer's own queue waits
//! aside until it stops (Mochy Link).

use super::queue::{Queue, QueueFill};
use super::{App, Repeat};
use crate::mochy_link::RemoteView;
use crate::model::Track;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

/// How long a volume asked of the phone stands in for its own say: a poll or
/// two at the pace a steered phone is read, so a second turn of the wheel
/// before then starts where the first ended, and a phone that never took the
/// ask is heard again soon enough.
const VOLUME_PENDING_MS: i64 = 2500;

fn unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// This computer's own queue, set aside whole while the player shows the phone's:
/// its pending playlist pages keep coming to it, so it plays on finished when
/// steering ends.
pub(crate) struct Steer {
    queue: Queue,
    /// A playlist this screen started on the phone that's still loading here:
    /// its later pages follow over while that playlist stays the one playing
    /// there, and a different list starting on the phone retires it.
    remote_fill: Option<QueueFill>,
    /// The same list while the phone is still being offered it: the pages that
    /// land in that window wait here with it, sent only once the phone has
    /// taken the list — a refusal never hears them.
    remote_fill_pending: Option<PendingOffer>,
    /// The volume this side last asked the phone for, with which phone it was
    /// and when: the wheel and the mute turn from it, so a second turn before
    /// the phone's next say starts where the first ended rather than where
    /// the phone last was. The phone is part of it, so steering moving to
    /// another one ends the hold — that phone's own say is the level there.
    volume_pending: Option<(String, f32, i64)>,
    /// A Connect playlist still loading: collect pages and send one Load once complete
    /// (the v1.11 wire protocol has no append frame for the desktop to send).
    connect_fill: Option<ConnectPendingFill>,
}

/// A Connect list whose later pages are still arriving before its one Load is sent.
struct ConnectPendingFill {
    peer: String,
    fill: QueueFill,
    tracks: Vec<Track>,
    index: usize,
}

/// A list on its way to the phone, with the pages that arrived while it
/// travelled: they go over only when the answer that comes back names this
/// very offer, so an earlier pick's late answer can neither send them nor
/// drop the ones a newer pick is holding.
struct PendingOffer {
    fill: QueueFill,
    held: Vec<(Vec<Track>, bool)>,
    offer: u64,
    phone: String,
}

/// Where a playlist's next page goes while the player shows a phone.
pub(super) enum SteerPage {
    /// Onto the desktop queue set aside with steering.
    Saved,
    /// Over to the phone, still taking a playlist from this screen.
    Remote,
    /// Nowhere yet: the phone is still being offered the list this page
    /// belongs to, so the page waits with it.
    Held,
    /// Neither of this player's queues, and the mirror would throw it away.
    None,
}

impl App {
    /// Whether playback is currently handed off to a BitChord Connect v1.11 phone.
    pub(super) fn is_connect_remote(&self) -> bool {
        self.connect.remote_peer_id().is_some()
    }

    /// Live `RemoteView` projected from the active BitChord Connect v1.11 phone, if any.
    fn connect_remote_view(&self) -> Option<RemoteView> {
        let peer_id = self.connect.remote_peer_id()?;
        let dev = self.connect.manager.device(peer_id)?;
        if !dev.connected {
            return None;
        }
        let state = dev.state.as_ref();
        let queue = dev.queue.as_ref();
        let song = state
            .and_then(|s| s.track.clone())
            .map(crate::connect::ConnectTrack::into_track)
            .or_else(|| {
                queue
                    .and_then(|q| usize::try_from(q.index).ok().and_then(|i| q.tracks.get(i)))
                    .cloned()
                    .map(crate::connect::ConnectTrack::into_track)
            });
        let up_next = match queue {
            Some(q) => {
                let cur = super::connect::reconcile_queue_index(
                    &q.tracks,
                    q.index,
                    song.as_ref().map(|s| s.id.as_str()),
                );
                match cur {
                    Some(c) => q
                        .tracks
                        .iter()
                        .enumerate()
                        .skip(c + 1)
                        .map(|(i, t)| (i as i64, t.clone().into_track()))
                        .collect(),
                    None => Vec::new(),
                }
            }
            None => Vec::new(),
        };
        let position = dev.position_ms_now().max(0) as f64 / 1000.0;
        let duration = state
            .map(|s| s.duration_ms)
            .filter(|&d| d > 0)
            .or_else(|| state.and_then(|s| s.track.as_ref()).and_then(|t| t.duration_ms))
            .unwrap_or(0)
            .max(0) as f64
            / 1000.0;
        let repeat = match state.map(|s| s.repeat.as_str()) {
            Some("one") => 1,
            Some("all") => 2,
            _ => 0,
        };
        let liked = song.as_ref().is_some_and(|s| self.song_is_liked(&s.id));
        let playing = self
            .connect
            .effective_remote_playing(&dev.id, state.is_some_and(|s| s.playing && !s.buffering));
        Some(RemoteView {
            id: dev.id,
            name: dev.name,
            kind: "bitchord".to_owned(),
            reachable: dev.connected,
            song,
            playing,
            position,
            duration,
            liked,
            up_next,
            read_at: unix_ms(),
            shuffle: state.is_some_and(|s| s.shuffle),
            repeat,
            volume: state.map(|s| s.volume.clamp(0.0, 1.0)),
        })
    }

    fn raw_remote_view(&self) -> Option<RemoteView> {
        // While a Mochy-to-Connect transfer is unconfirmed, Mochy remains the source view.
        if self.connect.transfer_from_mochy()
            && let Some(view) = self.connect.link.remote_view()
        {
            return Some(view);
        }
        self.connect_remote_view()
            .or_else(|| self.connect.link.remote_view())
    }

    /// The steered phone, as its last answer said: a copy, so callers never
    /// hold the app. Only while the player is showing it — the hub keeps the
    /// last view a moment after steering stops, so the pill and the reads don't.
    pub(super) fn steered(&self) -> Option<RemoteView> {
        self.steer.as_ref().and_then(|_| self.raw_remote_view())
    }

    /// Starts, follows or ends showing the phone, called whenever the link's
    /// state comes in (once a frame, in `connect::tick`).
    pub(super) fn steer_follow(&mut self) {
        let remote = self.raw_remote_view();
        match (&remote, self.steer.is_some()) {
            (Some(r), false) => {
                self.steer_begin();
                self.steer_show(r);
            }
            (Some(r), true) => self.steer_show(r),
            (None, true) => self.steer_end(),
            (None, false) => {}
        }
    }

    /// Restores the desktop queue immediately when a remote handoff fails or ends before
    /// the next `steer_follow` frame (e.g. so `toggle()` resumes the real desktop queue).
    pub(super) fn end_steer_now(&mut self) {
        if self.steer.is_some() && self.raw_remote_view().is_none() {
            self.steer_end();
        }
    }

    /// Sets this computer's queue aside and quiets its speaker, so nothing
    /// starts playing by surprise when it comes back.
    fn steer_begin(&mut self) {
        if self.playing() {
            self.audio.send(crate::audio::AudioCmd::Pause);
        }
        // A song still buffering is retired rather than paused: a pause doesn't
        // reach it, and its decoder would start the desktop's speaker from under
        // the phone once it loaded. Its generation is invalidated, the place it
        // had got to waits in the resume, and nothing sounds until steering ends.
        if self.buffering {
            let at = self.audio.status.position();
            let keep_version = self.playing_as().is_some();
            self.generation = self.alloc_generation();
            if let Some(version) = self.playing_as.as_mut().filter(|_| keep_version) {
                version.generation = self.generation;
            }
            self.audio.status.wanted_gen.store(self.generation, Ordering::Relaxed);
            self.audio.send(crate::audio::AudioCmd::Stop);
            self.hold_interrupted_track(at);
        }
        // A handoff half-done keeps the outgoing song on the player; the phone's
        // song shows from here on, so the hold can't outlive the queue it held.
        self.mix_from = None;
        // The whole queue goes aside — pending playlist pages and all — and a
        // mirror of the phone's takes its place on the player. The mirror keeps
        // the desktop's say of what it hides, since a phone's play is filtered
        // here the same either way.
        let mut mirror = Queue::new(self.queue.repeat);
        mirror.hide_explicit = self.queue.hide_explicit;
        self.steer = Some(Steer {
            queue: std::mem::replace(&mut self.queue, mirror),
            remote_fill: None,
            remote_fill_pending: None,
            volume_pending: None,
            connect_fill: None,
        });
        if !self.is_connect_remote() {
            self.connect.link.remote_watch(true);
        }
        self.drop_pending_play();
    }

    /// The phone's song becomes the player's, with what plays after it, and a
    /// new song brings its lyrics.
    fn steer_show(&mut self, remote: &RemoteView) {
        let changed = self.shown().map(|t| &t.id) != remote.song.as_ref().map(|s| &s.id);
        if self.steer.is_none() {
            return;
        }
        // The phone's say of its volume settles the level this side asked for:
        // equal is the ask landing, so the pending is done — and only the
        // phone it was asked of can answer it. A say that differs from the
        // one before while nothing was asked means it moved on its own, and
        // its own level is what the next turn starts from.
        if let Some(steer) = self.steer.as_mut() {
            if let Some(now) = remote.volume
                && steer.volume_pending.as_ref().is_some_and(|(id, level, _)| *id == remote.id && *level == now)
            {
                steer.volume_pending = None;
            }
        }
        self.queue.becomes(remote.song.clone().into_iter().chain(remote.up_next.iter().map(|(_, s)| s.clone())).collect());
        self.queue.index = remote.song.is_some().then_some(0);
        self.queue.repeat = match remote.repeat {
            // The phone's three modes, all of them this player has: 0 off, 1
            // the one song, 2 the whole queue.
            1 => Repeat::One,
            2 => Repeat::All,
            _ => Repeat::Off,
        };
        if !changed {
            return;
        }
        match remote.song.clone() {
            Some(song) => {
                self.refresh_lyrics(song);
                self.request_art();
            }
            None => {}
        }
    }

    /// This computer's own queue comes back as it was, paused, so nothing
    /// starts playing by surprise.
    fn steer_end(&mut self) {
        let Some(steer) = self.steer.take() else { return };
        self.queue = steer.queue;
        self.connect.link.remote_watch(false);
        match self.current().cloned() {
            Some(song) => {
                self.refresh_lyrics(song);
                self.request_art();
            }
            None => {}
        }
    }

    /// The next page of a playlist while the player shows a phone: onto the
    /// desktop queue set aside with steering when that's what it was filling
    /// from, or over to a phone still taking a playlist from this screen. Never
    /// into the mirror on screen, which would only throw it away next frame.
    pub(super) fn steer_fill_page(&mut self, id: &str, load: u64, page: &[Track], set_ids: &[Option<String>], more: bool) -> SteerPage {
        if self.steer.is_none() {
            return SteerPage::None;
        }
        // A Connect playlist still loading accumulates pages and sends one complete Load.
        let matching = self.steer.as_ref().is_some_and(|s| {
            s.connect_fill
                .as_ref()
                .is_some_and(|p| p.fill.id == id && p.fill.load == load)
        });
        if matching {
            let done = {
                let steer = self.steer.as_mut().unwrap();
                let pending = steer.connect_fill.as_mut().unwrap();
                pending.tracks.extend(page.iter().cloned());
                if more {
                    return SteerPage::Held;
                }
                steer.connect_fill.take()
            };
            if let Some(done) = done {
                super::connect::send_remote_tracks(self, &done.peer, &done.tracks, done.index);
            }
            return SteerPage::Held;
        }
        let Some(steer) = self.steer.as_mut() else { return SteerPage::None };
        let mut to = SteerPage::None;
        if steer.queue.fill.as_ref().is_some_and(|f| f.id == id && f.load == load) {
            // Nothing drives the audio for the saved queue — it waits paused, so
            // the page only joins it, and its fill completes the same as it
            // would have.
            let playing_it = self.queue_source == Some(crate::model::Target::Playlist(id.to_owned()));
            let entries: Vec<super::queue::Entry> = page.iter().cloned().zip(set_ids.iter().cloned().chain(std::iter::repeat(None))).map(|(t, s)| super::queue::Entry::listed(t, id, s)).collect();
            steer.queue.fill_from(id, load, entries, more, playing_it);
            to = SteerPage::Saved;
        }
        if let Some(pending) = steer.remote_fill_pending.as_mut()
            && pending.fill.id == id
            && pending.fill.load == load
        {
            // The phone is still being offered this list: the page waits with
            // it, so a phone that turns the list away never hears the page for
            // a queue it never took.
            pending.held.push((page.to_vec(), more));
            return SteerPage::Held;
        }
        if steer.remote_fill.as_ref().is_some_and(|f| f.id == id && f.load == load) {
            // The phone is on a playlist this screen is still loading: its pages
            // follow over, until the last of them has landed and nothing more
            // will come for it.
            if !more {
                steer.remote_fill = None;
            }
            // Both fills can hold the same list — the desktop was loading it
            // when the phone took it — so the saved queue's copy of the page
            // doesn't keep it from the phone's.
            return SteerPage::Remote;
        }
        to
    }

    /// A list picked here plays on the phone the player shows. A replacement
    /// play: whatever was still about to play here is dropped, so a collection
    /// that finishes loading later can't supersede the pick the phone already
    /// took. `fill`: a playlist still coming in, whose later pages follow over
    /// while it stays the one playing there — a later pick retires it, and the
    /// pages hold until the phone has taken the list.
    pub(super) fn play_remote(&mut self, tracks: Vec<Track>, index: usize, fill: Option<QueueFill>) {
        self.drop_pending_play();
        if let Some(peer_id) = self.connect.remote_peer_id().map(str::to_owned) {
            if let Some(steer) = self.steer.as_mut() {
                steer.connect_fill = None;
            }
            if let Some(fill) = fill {
                if let Some(steer) = self.steer.as_mut() {
                    steer.connect_fill = Some(ConnectPendingFill {
                        peer: peer_id,
                        fill,
                        tracks,
                        index,
                    });
                } else {
                    super::connect::send_remote_tracks(self, &peer_id, &tracks, index);
                }
                return;
            }
            super::connect::send_remote_tracks(self, &peer_id, &tracks, index);
            return;
        }
        // A link's start goes in the offer itself: the mirror shows the phone's song
        // only once it answers, so the seek after the offer would come before there
        // was anything there to seek.
        let at = tracks.get(index).and_then(|t| self.link_start(&t.id, t.duration)).map_or(0.0, |d| d.as_secs_f64());
        let offer = self.connect.link.remote_play_async(tracks, index, at, "play");
        if let Some(steer) = self.steer.as_mut() {
            // The list being replaced retires here: while the new pick's play
            // is still out, its pages must not follow the old list onto a
            // queue the phone may not have taken yet.
            steer.remote_fill = None;
            if let (Some(fill), Some((offer, phone))) = (fill, offer) {
                steer.remote_fill_pending = Some(PendingOffer { fill, held: Vec::new(), offer, phone });
            } else {
                steer.remote_fill_pending = None;
            }
        }
    }

    /// The phone's answer to a list this screen offered it: taken, and the
    /// pages that waited go now with the fill still open for the ones to come
    /// (or closed, when the last of them already waited) — or turned away, and
    /// the waiting pages are retired with the fill that would have carried
    /// them, never sent on to whatever the phone had before.
    pub(super) fn steer_play_answered(&mut self, offer: u64, phone: &str, ok: bool) {
        let Some(steer) = self.steer.as_mut() else { return };
        // Only the fill this very offer was made for settles on its answer: an
        // earlier pick's answer arriving late — taken or turned away — can
        // neither send a newer pick's held pages nor drop them.
        let Some(pending) = steer.remote_fill_pending.take_if(|p| p.offer == offer && p.phone == phone) else {
            return;
        };
        if !ok {
            return;
        }
        // The last page already waited: the fill is done, and stays closed.
        let done = pending.held.last().is_some_and(|(_, more)| !more);
        for (tracks, _) in pending.held {
            self.connect.link.remote_play_async(tracks, 0, 0.0, "queue");
        }
        steer.remote_fill = (!done).then_some(pending.fill);
    }

    /// The volume the wheel and the mute turn from while a phone is steered:
    /// the level this side last asked for, held only until the phone could
    /// have answered it, and its own last say otherwise. None when no phone is
    /// steered or one too old to say its volume.
    pub(super) fn steer_volume_now(&self) -> Option<f32> {
        let steer = self.steer.as_ref()?;
        let view = self.raw_remote_view();
        // The pending only holds as long as a poll or two would take to hear it
        // back: past that, the phone's say is the fresher one. And only the phone
        // it was asked of owes it: steering moved on to another phone means that
        // one's own say is the level, not the holdover of the one before it.
        steer
            .volume_pending
            .as_ref()
            .filter(|(id, _, at)| (unix_ms() - at).abs() <= VOLUME_PENDING_MS && view.as_ref().is_some_and(|r| &r.id == id))
            .map(|(_, level, _)| *level)
            .or_else(|| view.and_then(|r| r.volume))
    }

    /// A volume asked of the steered phone, remembered with the phone so the
    /// next turn starts from it rather than from the phone's last say, which
    /// hasn't heard the first turn yet — and so it can't stand in for a
    /// different phone's say after steering moves.
    pub(super) fn steer_volume_sent(&mut self, level: f32) {
        let phone = self.raw_remote_view().map(|r| r.id.clone());
        if let Some(steer) = self.steer.as_mut() {
            if let Some(id) = phone {
                steer.volume_pending = Some((id, level, unix_ms()));
            }
        }
    }

    /// The desktop queue set aside while the player shows the phone's, for the
    /// session save: a restart has to bring this computer's own queue back,
    /// not the mirror of the phone's.
    pub(super) fn steer_saved_queue(&self) -> Option<&Queue> {
        self.steer.as_ref().map(|s| &s.queue)
    }

    /// The explicit filter changed with a phone on show: the queue set aside
    /// with steering takes the new setting too, dropping the upcoming songs it
    /// now hides, so what comes back at the end of steering neither plays them
    /// nor lets its later pages refill them.
    pub(super) fn steer_set_hide_explicit(&mut self, hide: bool, follows: bool) {
        if let Some(steer) = self.steer.as_mut() {
            steer.queue.hide_explicit = hide;
            if !follows {
                steer.queue.drop_explicit();
            }
        }
    }

    /// The phone's position runs on from when it last said, while it plays.
    pub(super) fn steer_position(&self) -> f64 {
        match self.steered() {
            Some(remote) if remote.playing => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
                let ran = (now - remote.read_at).max(0) as f64 / 1000.0;
                let at = remote.position + ran;
                if remote.duration > 0.0 { at.min(remote.duration) } else { at }
            }
            Some(remote) => remote.position,
            None => 0.0,
        }
    }
}

/// The phone's own queue spot behind a row the player shows: the playing song
/// is row 0, and each row after it is one of the phone's `upNext` spots.
pub(super) fn steer_spot(remote: &RemoteView, row: usize) -> Option<i64> {
    row.checked_sub(1).and_then(|i| remote.up_next.get(i).map(|(spot, _)| *spot))
}
