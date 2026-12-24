//! Playing the queue: starting songs, Next and Back, pausing and seeking, picking up
//! after a dropped download, SponsorBlock, the art and lyrics that follow a song, and
//! the session kept across launches and devices.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::audio::AudioCmd;
use crate::backend::{self, Req};
use crate::link::Link;
use crate::lyrics::Lyrics;
use crate::model::Track;

use super::queue::{Entry, QueueFill};
use super::{App, MixFrom, PlayingAs, Repeat, Session, Sleep, StagedNext, VideoChoice, Watched, lyric_prefs, widgets};

/// Where in the blend the two songs trade places: the outgoing one holds its level for
/// the first 30% (see `audio::mix_handoff`) and the curves are mirrors, so the next song
/// becomes the louder of the two at 65% of the mix. That's when the player follows it.
const MIX_SWITCH: f32 = 0.65;

/// How long a SponsorBlock skip takes to show in the position: no second one meanwhile.
const SKIP_SETTLE: Duration = Duration::from_millis(1500);

/// What's left at `now` of a wait of `len` from `since`, if any. By the clock, not egui's:
/// that one stands still while the window is hidden.
fn wait_left(since: Option<std::time::Instant>, len: Duration, now: std::time::Instant) -> Option<Duration> {
    since.map(|t| len.saturating_sub(now.saturating_duration_since(t))).filter(|d| !d.is_zero())
}

fn segment_holds_for_sleep(end: f64, duration: f64, sleep: Option<Sleep>) -> bool {
    end >= duration - 1.0 && sleep == Some(Sleep::SongEnd)
}

#[cfg(test)]
mod sleep_tests {
    use super::*;

    #[test]
    fn only_a_terminal_skip_consumes_end_of_song() {
        assert!(!segment_holds_for_sleep(98.99, 100.0, Some(Sleep::SongEnd)));
        assert!(segment_holds_for_sleep(99.0, 100.0, Some(Sleep::SongEnd)));
        assert!(!segment_holds_for_sleep(100.0, 100.0, None));
        assert!(!segment_holds_for_sleep(100.0, 100.0, Some(Sleep::At(std::time::Instant::now()))));
    }
}

/// Whether a play shows video: the Song/Video switch's choice for it, or the "Show music
/// videos" setting.
fn video_on(setting: bool, choice: Option<bool>) -> bool {
    choice.unwrap_or(setting)
}

/// Whether playing the listed upload has something to put back: the other version was
/// `playing_as`, or a music video's song version is on show before `playing_as` caught up.
fn has_stand_in(playing_as: bool, song_on_show: bool) -> bool {
    playing_as || song_on_show
}

fn needs_extras(lyrics: &Lyrics, target: &str, romanize: bool, translate: bool) -> bool {
    lyrics.lines.iter().any(|x| {
        !x.instrumental
            && !x.text.trim().is_empty()
            && ((romanize && x.romanization.is_none() && crate::translate::non_latin(&x.text))
                || (translate && lyric_prefs::shipped_translation(x, target).is_none()))
    })
}

/// What's in hand, or not needed, for the shown lyrics' romanization and translation, so
/// each is asked for once.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ExtrasAsked {
    /// Video ID, source key and target language.
    lyrics: (String, String, String),
    roman: bool,
    translate: bool,
}

/// One check of the extras for `lyrics`, with romanization and translation shown or not.
/// `None`: what's settled already covers them. Otherwise what's settled after this check,
/// and whether to send a request; `needs` says whether any line is missing one. A request
/// always brings romanization, and its answer replaces the extras in hand.
fn plan_extras(asked: Option<&ExtrasAsked>, lyrics: (String, String, String), roman: bool, translate: bool, needs: impl FnOnce() -> bool) -> Option<(ExtrasAsked, bool)> {
    let kept = asked.filter(|a| a.lyrics == lyrics);
    // Translations in hand while they're off are just not shown.
    if kept.is_some_and(|a| (a.roman || !roman) && (a.translate || !translate)) {
        return None;
    }
    let send = needs();
    let settled = ExtrasAsked {
        roman: send || roman || kept.is_some_and(|a| a.roman),
        translate: translate || (!send && kept.is_some_and(|a| a.translate)),
        lyrics,
    };
    Some((settled, send))
}

/// Whether a track has a song version to play in its place: "Songs not videos" allows one,
/// it's a music video, and not in a jam, which plays the host's exact upload.
fn has_song_version(play_songs: bool, music_video: bool, jam: bool) -> bool {
    play_songs && !jam && music_video
}

/// Whether a track plays as its song version: the switch chose Song, or the setting asks
/// for songs, and it has one.
fn as_song_version(play_songs: bool, setting: bool, choice: Option<bool>, music_video: bool, jam: bool) -> bool {
    has_song_version(play_songs, music_video, jam) && !video_on(setting, choice)
}

/// Whether Now playing shows the Song/Video switch: a music video keeps its own; a song
/// gets one while its music video plays or is known, or when this play chose a side;
/// songs-only leaves a song without one unless that happened.
pub(super) fn shows_video_switch(songs_only: bool, choice: Option<bool>, has_video: bool, playing_as: bool, song_video_found: bool, jam: bool) -> bool {
    if jam {
        return false;
    }
    has_video || choice.is_some() || playing_as || (!songs_only && song_video_found)
}

/// The id to ask SponsorBlock about and skip in: what plays (a song version's segments
/// are its own), only while that's a video. Album audio has nothing to skip, and a
/// segment marked on its id cuts into the song (#1016): a music video played as its song
/// version is album audio too. While a music video's song version is still being looked
/// up (`song_lookup`), what plays isn't known yet: nothing until it is.
fn segments_for(sponsorblock: bool, song_lookup: bool, playing: Option<&Track>) -> Option<&str> {
    playing.filter(|t| sponsorblock && !song_lookup && t.has_video()).map(|t| t.id.as_str())
}

impl App {
    pub fn current(&self) -> Option<&Track> {
        self.queue.current()
    }

    /// The lyrics shown for the current song: the song's pick, then the listener's order.
    fn lyric_choice(&self) -> Option<&Lyrics> {
        let (id, set) = self.lyrics.as_ref()?;
        self.lyric_prefs
            .choose(id, set)
            .and_then(|p| set.get(p))
            .or_else(|| self.lyrics_custom.then(|| set.sources.first()).flatten())
    }

    /// Lyrics have loaded, and no enabled source has any.
    pub(super) fn no_lyrics(&self) -> bool {
        self.lyrics.is_some() && self.lyric_choice().is_none()
    }

    /// Ask for romanization/translation of the shown source once, when they're switched on
    /// and some line needs one the lyrics don't ship.
    pub(super) fn request_lyric_extras(&mut self) {
        if !(self.show_roman || self.show_trans) {
            return;
        }
        let Some(l) = self.lyric_choice() else { return };
        let Some((id, _)) = &self.lyrics else { return };
        let target = self.lyric_prefs.target.clone();
        let translate = self.show_trans && !self.lyric_prefs.skips_translation(l.language.as_deref());
        let lyrics = (id.clone(), l.provider.key().to_owned(), target.clone());
        let Some((asked, send)) = plan_extras(self.extras_asked.as_ref(), lyrics, self.show_roman, translate, || needs_extras(l, &target, self.show_roman, translate)) else {
            return;
        };
        let generation = self.lyrics_extras_gen + 1;
        let req = send.then(|| Req::LyricsExtras {
            video_id: id.clone(),
            source: l.provider.key().to_owned(),
            lines: l.lines.iter().map(|x| if x.instrumental { String::new() } else { x.text.clone() }).collect(),
            lang: l.language.clone(),
            target,
            translate,
            generation,
        });
        self.extras_asked = Some(asked);
        if let Some(r) = req {
            // An answer still on its way was asked for with other choices; this one replaces it.
            self.lyrics_extras_gen = generation;
            self.backend.request(r);
        }
    }

    pub(super) fn current_id(&self) -> Option<&str> {
        self.current().map(|t| t.id.as_str())
    }

    /// The song version standing in for the current music video. Only for the play it
    /// came with: a new play, or a queue that changed under it, leaves it behind.
    pub(super) fn playing_as(&self) -> Option<&Track> {
        self.playing_as.as_ref().filter(|p| p.generation == self.generation && self.current_id() == Some(p.listed.as_str())).map(|p| &p.song)
    }

    /// What actually plays: the current track, or the song version standing in for it.
    /// Lyrics, SponsorBlock, Last.fm, Discord, media controls and Now playing's actions go
    /// by this (timing, length and title are the upload's own); lists and the queue keep
    /// the track as listed.
    pub(super) fn playing_track(&self) -> Option<&Track> {
        self.playing_as().or(self.current())
    }

    pub(super) fn playing_id(&self) -> Option<&str> {
        self.playing_track().map(|t| t.id.as_str())
    }

    /// The ids a song's row or card lights up for, and a click on it pauses rather than
    /// restarts: the track as listed and the one standing in for it.
    pub(super) fn playing_song(&self) -> widgets::PlayingSong {
        let id = |t: Option<&Track>| t.map(|t| t.id.clone());
        widgets::PlayingSong([id(self.current()), id(self.playing_as())])
    }

    /// The outgoing song of an Automix handoff, while it is still the louder of the
    /// two: its tail keeps the player until the next song has taken over.
    pub(super) fn mix_hold(&self) -> Option<&MixFrom> {
        self.mix_from.as_ref().filter(|h| !h.released)
    }

    /// The blend is under way: the handoff exists until both of its halves have played.
    pub(super) fn mixing(&self) -> bool {
        self.mix_from.as_ref().is_some_and(|h| h.started && self.audio.status.mixing())
    }

    /// That song's progress, in seconds: its tail runs out as the mix goes on.
    pub(super) fn mix_hold_pos(&self, h: &MixFrom) -> f32 {
        self.audio.status.outgoing_position().as_secs_f32().min(h.total)
    }

    /// Note where the handoff has got to; true on the frame the next song becomes the
    /// louder one and takes the screen over (see `MIX_SWITCH`).
    pub(super) fn watch_mix(&mut self) -> bool {
        let pos = self.audio.status.position().as_secs_f32();
        let Some(h) = &mut self.mix_from else { return false };
        if let Some(duration) = self.audio.status.mix_duration(self.generation) {
            h.started = true;
            h.mix = duration;
        }
        let switch = h.started && !h.released && pos >= h.mix * MIX_SWITCH;
        if switch {
            h.released = true;
        }
        switch
    }

    /// The handoff's whole blend has played: the transition is over.
    pub(super) fn mix_over(&self) -> bool {
        self.mix_from.as_ref().is_some_and(|h| h.started && !self.audio.status.mixing())
    }

    /// The song the player shows: a handoff's outgoing one while it's still the louder,
    /// then whatever actually plays.
    pub(super) fn shown(&self) -> Option<&Track> {
        self.mix_hold().map(|h| &h.track).or_else(|| self.playing_track())
    }

    /// The next song has taken the blend over: its art, lyrics and media info follow.
    pub(super) fn release_mix(&mut self) {
        if let Some(track) = self.playing_track().cloned() {
            self.show_in_media(&track);
            self.request_art();
            self.ask_album();
            self.refresh_lyrics(track);
        }
    }

    /// The song of what's playing, for scrobbles: the song version standing in for a
    /// music video, or the song a music video stands in for.
    pub(super) fn heard_song(&self) -> Option<&Track> {
        self.playing_as().filter(|t| !t.has_video()).or(self.current())
    }

    /// The video on show, when one is: the music video playing, or the one picked on a
    /// song's switch. Lyrics are timed to the song, so they don't go with it.
    pub(super) fn shown_video(&self) -> Option<&Track> {
        let t = self.playing_track().filter(|t| t.has_video() && !self.jam.active())?;
        (self.video_on() || self.playing_as().is_some()).then_some(t)
    }

    /// What the Song/Video switch shows picked: on a song, whether its music video plays
    /// in its place; on a video, this play's Video choice (or the setting).
    pub(super) fn video_picked(&self) -> bool {
        match self.current() {
            Some(t) if !t.has_video() => self.playing_as().is_some(),
            Some(_) => self.video_choice().unwrap_or(self.show_video && self.playing_as().is_none()),
            None => self.show_video,
        }
    }

    /// The current song's music video, for its Song/Video switch. Asked for the first
    /// time it's wanted, once per song.
    pub(super) fn song_video(&mut self) -> Option<&crate::ytm::MusicVideo> {
        let t = self.current().filter(|t| !t.has_video() && !self.jam.active())?;
        if !self.music_videos.contains_key(&t.id) {
            let t = t.clone();
            if self.music_videos.len() >= 1000 {
                self.music_videos.clear();
            }
            self.music_videos.insert(t.id.clone(), None);
            self.backend.request(Req::MusicVideo(t));
            return None;
        }
        let found = self.music_videos.get(&t.id)?.as_ref()?;
        (!(self.hide_explicit && found.video.explicit)).then_some(found)
    }

    /// How far the music video playing for the current song runs ahead of the song.
    fn video_offset(&self) -> i64 {
        let (Some(song), Some(video)) = (self.current(), self.playing_as()) else { return 0 };
        self.music_videos.get(&song.id).and_then(Option::as_ref).filter(|m| m.video.id == video.id).map_or(0, |m| m.offset_ms)
    }

    /// Play the current music video as itself again, from where its song is now. Not in
    /// a party: the switch stays out of rooms, whose songs each device plays its own way.
    pub(super) fn play_listed_upload(&mut self) {
        let video = self.current().is_some_and(|t| t.has_video());
        // A video track whose song version is on show has a stand-in even if `playing_as`
        // hasn't caught up with the selection yet (it is set when the play starts).
        let song_on_show = !self.jam.active() && video && self.shown_video().is_none();
        if !has_stand_in(self.playing_as().is_some(), song_on_show) {
            return;
        }
        // The switch did something: its choice is for this play, the setting for the next.
        self.choose_video(video);
        let at = shifted(self.audio.status.position(), -self.video_offset());
        self.playing_as = None;
        self.resume_as_song = false;
        if self.playing() || self.buffering {
            self.play_current_at(at, false);
        } else {
            self.resume_at = Some(at);
        }
    }

    /// From a song to its music video, at the same place in the song: the video stands
    /// in for it as a song version does for a video, so it's the same play.
    pub(super) fn play_music_video(&mut self) {
        if self.playing_as().is_some() {
            return;
        }
        let Some(found) = self.song_video().cloned() else { return };
        let Some(listed) = self.current_id().map(str::to_owned) else { return };
        self.choose_video(true);
        let at = shifted(self.audio.status.position(), found.offset_ms);
        self.playing_as = Some(PlayingAs { generation: self.generation, listed, song: found.video });
        if self.playing() || self.buffering {
            self.start_current(at, false, true, false);
        } else {
            self.resume_at = Some(at);
        }
    }

    fn wants_song_version(&self, t: &Track) -> bool {
        self.play_songs && !self.show_video && t.music_video
    }

    /// `t`, when it's a music video to play as its song version. A party shares song ids,
    /// not streams: each device plays the best copy of the song it has.
    pub(super) fn song_of(&self, t: &Track) -> Option<Track> {
        self.wants_song_version(t).then(|| t.clone())
    }

    /// The current track as its song version, following the switch's choice for this play
    /// before the setting.
    fn song_of_current(&self, t: &Track) -> Option<Track> {
        as_song_version(self.play_songs, self.show_video, self.video_choice(), t.music_video, self.jam.active()).then(|| t.clone())
    }

    /// The Song/Video switch's choice for the current track, if one was picked this play.
    pub(super) fn video_choice(&self) -> Option<bool> {
        self.video_choice.as_ref().filter(|c| self.current_id() == Some(c.listed.as_str())).map(|c| c.video)
    }

    fn choose_video(&mut self, video: bool) {
        self.video_choice = self.current_id().map(|id| VideoChoice { listed: id.to_owned(), video });
    }

    /// Whether the current play shows video rather than its song: the switch's choice for
    /// it, or the setting.
    fn video_on(&self) -> bool {
        video_on(self.show_video, self.video_choice())
    }

    pub(super) fn playing(&self) -> bool {
        self.audio.status.playing.load(Ordering::Relaxed)
    }

    /// Watch what each song actually gets of listening, for the events and skips
    /// Home grows from (see `listening`). The watched song is the listed one, so the
    /// Song/Video switch mid-song doesn't split it into two plays; the seconds count
    /// only while the player runs, and settle the moment the song stops being current.
    pub(super) fn watch_listening(&mut self, now: f64) {
        let dt = (now - self.watched_frame).max(0.0) as f32;
        self.watched_frame = now;
        let current = self.current().cloned();
        let same = self.watched.as_ref().is_some_and(|w| current.as_ref().is_some_and(|c| c.id == w.track.id));
        if same {
            if self.playing() {
                let w = self.watched.as_mut().unwrap();
                // the event's timestamp is when the song began, not when it was queued
                w.started.get_or_insert_with(crate::unix_secs);
                w.played += dt;
            }
            return;
        }
        if self.watched.is_some() {
            self.settle_listening();
            self.store_listening();
        }
        if let Some(c) = current {
            self.watched = Some(Watched { track: c, started: None, played: 0.0 });
        }
    }

    pub(super) fn settle_listening(&mut self) {
        if let Some(w) = self.watched.take() {
            self.listening.note_left(w.track, w.started.unwrap_or_else(crate::unix_secs), w.played);
        }
    }

    /// Ask for the album of the song starting when its listing named none: a card's text
    /// doesn't (Home's Listen again), and the media controls, Discord, scrobbles and the
    /// animated cover all go by it. Once a play; not a video, which has no album.
    pub(super) fn ask_album(&mut self) {
        let Some(t) = self.current().filter(|t| t.album.is_none() && !t.has_video()) else { return };
        if self.album_asked.as_deref() == Some(t.id.as_str()) {
            return;
        }
        let id = t.id.clone();
        self.album_asked = Some(id.clone());
        self.backend.request(Req::SongAlbum(id));
    }

    /// Fetch the current song's art for the background and accent. A local song's
    /// cover is a file the backend reads, not a fetch (see `art_uri`).
    pub(super) fn request_art(&mut self) {
        let Some(track) = self.current() else { return };
        if self.art_key.as_deref() == Some(track.id.as_str()) && !self.art_uncovered {
            return;
        }
        // Asked for without a cover too: the answer takes the song before's colours away.
        let (key, url) = (track.id.clone(), backend::art_uri(track));
        self.backend.request(Req::Art { key, url });
    }

    pub(super) fn play_list(&mut self, tracks: Vec<Track>, start: usize) {
        self.play_list_filling(tracks, start, None);
    }

    /// `fill`: the queue is a playlist still coming in, and its other songs follow.
    pub(super) fn play_list_filling(&mut self, tracks: Vec<impl Into<Entry>>, start: usize, fill: Option<QueueFill>) {
        self.play_list_filling_marked(tracks, start, fill, None);
    }

    /// Like `play_list_filling`, for a list deliberately shuffled before playing:
    /// `original` is its unshuffled song order.
    pub(super) fn play_list_shuffled(&mut self, tracks: Vec<Entry>, start: usize, fill: Option<QueueFill>, original: Vec<Track>) {
        self.play_list_filling_marked(tracks, start, fill, Some(original));
    }

    fn play_list_filling_marked(&mut self, tracks: Vec<impl Into<Entry>>, start: usize, fill: Option<QueueFill>, shuffled_original: Option<Vec<Track>>) {
        let tracks: Vec<Entry> = tracks.into_iter().map(Into::into).collect();
        // Every list this player didn't pick itself — an opened episode, a link's
        // playlist, an answer from the backend — lands here, so a phone showing
        // takes the list here: the row picked goes over as picked, and the
        // phone's own shuffle and explicit rules govern it.
        if self.steered().is_some() {
            let start = start.min(tracks.len().saturating_sub(1));
            self.play_remote(tracks.into_iter().map(|e| e.track).collect(), start, fill);
            return;
        }
        // A song opened from a link, say: the next one that isn't explicit plays, if any.
        let hidden = tracks.get(start).is_some_and(|e| self.hide_explicit && e.track.explicit);
        // Shuffle stays on for the next list (#376), but not in someone else's party, whose
        // shuffle is the host's.
        let played = if self.jam.follows() { self.queue.replace(tracks, start, fill) } else { self.queue.replace_keeping_shuffle(tracks, start, fill) };
        if played && let Some(original) = shuffled_original {
            self.queue.set_shuffled_order(original);
        }
        if hidden {
            self.toast(if played { tr!("status-explicit-skipped") } else { tr!("status-no-clean-tracks") });
        }
        if !played {
            // The ask is answered even though nothing plays: its pending is spent, so a
            // queue ask behind it still gets its own answer.
            self.drop_pending_play();
            return;
        }
        self.drop_pending_play();
        self.picked = true;
        self.play_current();
    }

    /// Start the chosen radio seed. The radio's order is its own, so shuffle goes off.
    pub(super) fn play_for_radio(&mut self, t: Track) {
        let played = self.queue.replace(vec![t], 0, None);
        if played {
            self.drop_pending_play();
            self.picked = true;
            self.play_current();
        }
    }

    /// Whatever was about to play doesn't: something else does.
    pub(super) fn drop_pending_play(&mut self) {
        self.play_pending = None;
        self.link_pending.take_if(|l| matches!(l, Link::Song { .. }));
    }

    /// Put last session's queue back, paused at the saved position, without loading audio.
    pub(super) fn restore_session(&mut self, json: &str) {
        let Ok(s) = serde_json::from_str::<Session>(json) else { return };
        let Some(track) = s.queue.get(s.index).cloned() else { return };
        // It stopped on a song that's hidden now: nothing to pick up.
        if self.hide_explicit && track.explicit {
            return;
        }
        self.queue.adopt(s.queue, s.index, s.unshuffled);
        self.queue_list = s.list;
        self.queue_source = self.queue_list.as_ref().and_then(|l| l.target());
        self.played_title = self.queue_source.clone().zip(s.source_title);
        let shown = s.playing_as.clone().unwrap_or_else(|| track.clone());
        self.playing_as = s.playing_as.map(|song| PlayingAs { generation: self.generation, listed: track.id.clone(), song });
        let dur = shown.duration.map_or(s.duration_ms, |d| d as u64 * 1000);
        self.audio.status.duration_ms.store(dur, Ordering::Relaxed);
        self.audio.status.position_ms.store(s.position_ms, Ordering::Relaxed);
        self.resume_at = Some(Duration::from_millis(s.position_ms));
        self.listened_at = s.listened_at;
        self.request_art();
        self.show_in_media(&shown);
        self.want_lyrics(shown);
        self.request_heatmap();
    }

    /// Settings › Resume playback when the app opens: last session's song plays on, once,
    /// unless the app was opened with a link (see `logic`) or is in a Jam. A song that
    /// can't play takes the usual error path.
    pub(super) fn resume_on_open(&mut self) {
        if self.resume_at.is_none() || self.queue.index.is_none() || self.jam.active() {
            return;
        }
        log::info!("resuming last session's song on open");
        self.toggle();
    }

    /// Ask for the queue YouTube Music keeps across devices when the app starts and
    /// whenever its window comes back into focus with nothing playing, so a song
    /// started on the phone is here to carry on with.
    pub(super) fn sync_server_queue(&mut self, refocused: bool, now: f64) {
        if self.playing() {
            self.listened_at = crate::unix_secs();
        }
        // Back in the window: likes changed on another device show. Liked Music's entries
        // stand in for individual like reads, so it's asked for again, at most every ten
        // minutes (upstream's Ratings::refresh_if_stale); the cross-device queue keeps its
        // own minute below.
        if refocused && self.liked_checked.is_none_or(|t| now - t >= 600.0) {
            self.liked_checked = Some(now);
            self.request_liked(false);
        }
        if refocused {
            // Ratings changed on another device show once the window is back.
            self.ratings.refresh_if_stale(now);
        }
        let idle = !self.playing() && !self.buffering && !self.jam.active() && self.smoke.is_none();
        let due = self.queue_checked.is_none_or(|t| refocused && now - t > 60.0);
        if self.logged_in && idle && due && std::env::var_os("YTM_SMOKE").is_none() {
            self.queue_checked = Some(now);
            self.backend.request(Req::ServerQueue);
        }
    }

    /// Take up what another device was playing, paused at its start like a restored
    /// session, when it played there after anything played here.
    pub(super) fn adopt_server_queue(&mut self, q: crate::ytm::ServerQueue) {
        let Some(track) = q.tracks.get(q.index).cloned() else { return };
        let idle = !self.playing() && !self.buffering && !self.jam.active();
        // A minute's slack: this app's own plays reach that queue too.
        let hidden = self.hide_explicit && track.explicit;
        if !idle || hidden || q.watched_at <= self.listened_at + 60 || self.current_id() == Some(track.id.as_str()) {
            return;
        }
        log::info!("picking up {} from another device ({} in its queue)", track.id, q.tracks.len());
        self.note_where_left();
        self.left_from = None;
        self.queue.adopt(q.tracks, q.index, None);
        // Not a new play: an old song version mustn't come back with its video.
        self.playing_as = None;
        self.video_choice = None;
        self.queue_source = None;
        self.queue_list = None;
        self.listened_at = q.watched_at;
        self.clear_staged();
        self.audio.send(AudioCmd::Stop);
        self.hold_at_start(&track);
        self.toast(format!("Picked up \"{}\" from your other device. Press play to carry on.", track.title));
    }

    /// Nothing plays on from the current song (the queue ran out, only hidden songs are
    /// left, or it wouldn't play) and the player has let go of it: it waits at its start.
    /// Play or its row starts it again as a new play; the seek bar moves where it starts.
    pub(super) fn park_at_start(&mut self) {
        self.audio.status.position_ms.store(0, Ordering::Relaxed);
        self.resume_at = Some(Duration::ZERO);
        self.resume_counts = true;
    }

    /// `track` (the current one) waits at its start, paused, without loading audio: Play
    /// starts it as a new play.
    fn hold_at_start(&mut self, track: &Track) {
        self.audio.status.duration_ms.store(track.duration.map_or(0, |d| d as u64 * 1000), Ordering::Relaxed);
        self.audio.status.position_ms.store(0, Ordering::Relaxed);
        self.resume_at = Some(Duration::ZERO);
        self.resume_counts = true;
        // The held song loads its own stream on Play; the previous song's stats belong
        // to it, not to this one, and adoption doesn't change the generation to hide them.
        self.stream_stats = None;
        self.request_art();
        self.show_in_media(track);
        self.refresh_lyrics(track.clone());
    }

    /// Set the sleep timer, or call it off with `None`.
    pub(super) fn set_sleep(&mut self, sleep: Option<Sleep>) {
        self.sleep = sleep;
        self.audio.status.stop_at_end.store(sleep == Some(Sleep::SongEnd), Ordering::Relaxed);
        self.audio.send(AudioCmd::SleepAt(match sleep {
            Some(Sleep::At(at)) => Some(at),
            _ => None,
        }));
    }

    /// Every frame: a timer that has gone off is over (the audio thread paused), and a jam
    /// calls it off, since pausing would pause everyone in it.
    pub(super) fn sync_sleep(&mut self) {
        match self.sleep {
            Some(_) if self.jam.active() => self.set_sleep(None),
            Some(Sleep::At(at)) if at <= std::time::Instant::now() => {
                self.sleep = None;
                self.sleep_blocked_generation = Some(self.generation);
                // The audio thread's pause doesn't hold back a song still loading: it would
                // start once it came. Call it off, to wait where it was for Play.
                if self.buffering {
                    let at = self.audio.status.position();
                    // Retire the decoder, but keep the selected upload's timeline.
                    let keep_version = self.playing_as().is_some();
                    self.generation = self.alloc_generation();
                    if let Some(version) = self.playing_as.as_mut().filter(|_| keep_version) {
                        version.generation = self.generation;
                    }
                    self.audio.status.wanted_gen.store(self.generation, Ordering::Relaxed);
                    self.audio.send(AudioCmd::Stop);
                    self.seek_drag = None;
                    self.resume_counts = at.is_zero();
                    self.hold_interrupted_track(at);
                }
            }
            _ => {}
        }
    }

    /// The song ran out with the sleep timer set to its end: the next song waits at its
    /// start, paused (on Repeat one, or at the end of the queue, this one does).
    pub(super) fn sleep_at_song_end(&mut self) {
        // An outro skip can arrive while the decoder (and its successor) is still live.
        // Retire this generation before disarming the audio thread's end guard.
        self.generation = self.alloc_generation();
        self.audio.status.wanted_gen.store(self.generation, Ordering::Release);
        self.clear_staged();
        self.audio.send(AudioCmd::Stop);
        self.set_sleep(None);
        // At the end of what has come of a playlist still loading, `advance` marks the queue
        // to play on when the rest arrives: not while asleep, so this song waits instead.
        // A hidden song is stepped over on the way.
        if !self.repeats_one() && !self.advance_skipping_hidden() {
            self.queue.started();
        }
        self.playing_as = None;
        let Some(track) = self.current().cloned() else { return };
        self.hold_at_start(&track);
    }

    pub(super) fn hold_finished_for_sleep(&mut self) {
        // Finished retired the decoder. Explicit Play must load this upload again from its start.
        self.sleep_blocked_generation = Some(self.generation);
        self.resume_counts = true;
        self.hold_interrupted_track(Duration::ZERO);
    }

    pub(super) fn session_json(&self) -> Option<String> {
        // While a phone is steered the queue on show is its mirror: the session
        // saves the desktop's own queue, the one that comes back when steering
        // ends, so a restart picks the desktop up and not the phone's songs.
        let (queue, index, unshuffled, from_steer) = match self.steer_saved_queue() {
            Some(saved) => {
                let (queue, index) = saved.saved()?;
                (queue.to_vec(), index, saved.saved_order(), true)
            }
            None => {
                let (queue, index) = self.queue.saved()?;
                (queue.to_vec(), index, self.queue.saved_order(), false)
            }
        };
        // The song version standing in for the current one goes with the queue
        // it belongs to, checked against that queue's own row: playing_as()
        // reads the phone mirror's current while a phone is steered, and would
        // drop the alternate exactly when it's the saved queue's to keep.
        let playing_as = if from_steer {
            self.playing_as
                .as_ref()
                .filter(|p| p.generation == self.generation && queue.get(index).is_some_and(|t| t.id == p.listed))
                .map(|p| p.song.clone())
        } else {
            self.playing_as().cloned()
        };
        serde_json::to_string(&Session {
            queue,
            index,
            position_ms: self.resume_at.unwrap_or_else(|| self.audio.status.position()).as_millis() as u64,
            duration_ms: self.audio.status.duration_ms.load(Ordering::Relaxed),
            listened_at: if self.playing() { crate::unix_secs() } else { self.listened_at },
            playing_as,
            unshuffled,
            list: self.queue_list.clone(),
            source_title: self.queue_source.as_ref().and_then(|s| self.source_label_and_name(s)).map(|(_, name)| name),
        })
        .ok()
    }

    /// The song's download failed partway: pick it up where it stopped from a fresh
    /// stream, rather than letting it end early and skip to the next one. If that keeps
    /// failing, stay on the song, ready to resume from there.
    pub(super) fn recover(&mut self, at: Duration, failure: crate::stream::DownloadFailure) {
        if super::responses::timed_sleep_blocks_advance(
            self.generation, self.sleep_blocked_generation, self.sleep, std::time::Instant::now(),
        ) {
            // A fresh decoder would start playing again despite the expired timer.
            self.resume_counts = false;
            self.hold_interrupted_track(at);
            return;
        }

        const MAX_RECOVERIES: u32 = 3;
        let reason = failure.reason;
        if failure.offer_backup && self.offer_backup_stream(at) {
            log::warn!("playback interrupted at {at:?} ({reason}); offering the backup stream");
            return;
        }
        if self.recoveries < MAX_RECOVERIES {
            self.recoveries += 1;
            log::warn!("playback interrupted at {at:?} ({reason}); reopening (try {})", self.recoveries);
            self.play_current_at(at, false);
            return;
        }
        log::warn!("playback interrupted at {at:?} ({reason}); giving up");
        self.hold_interrupted_track(at);
        let title = self.current().map(|t| t.title.clone()).unwrap_or_default();
        self.toast(format!("Lost the connection while playing \"{title}\". Press play to pick up where it stopped."));
    }

    /// Offer the backup-stream prompt for a bot-checked stream: it takes over the song,
    /// held where it stopped. False if it can't (already on, dismissed, a jam guest, or
    /// nothing playing).
    pub(super) fn offer_backup_stream(&mut self, at: Duration) -> bool {
        use super::BackupPrompt;
        if self.backup_stream || self.backup_prompt == BackupPrompt::Dismissed || self.jam.follows() || self.current().is_none() {
            return false;
        }
        self.backup_prompt = BackupPrompt::Open;
        self.skip_streak = 0;
        self.recoveries = 0;
        self.audio.send(AudioCmd::Pause);
        self.hold_interrupted_track(at);
        true
    }

    /// The player has already run dry; Stop would also reset the position to 0:00.
    pub(super) fn hold_interrupted_track(&mut self, at: Duration) {
        self.audio.status.position_ms.store(at.as_millis() as u64, Ordering::Relaxed);
        self.resume_at = Some(at);
        self.buffering = false;
    }

    pub(super) fn play_current(&mut self) {
        self.recoveries = 0;
        // A new play starts from the setting, not the switch's choice of before.
        self.video_choice = None;
        super::jam::hand_picked(self);
        self.play_current_at(Duration::ZERO, true);
    }

    /// Start the current track, opened directly at `at` so nothing plays from 0:00 first.
    /// `report`: a new play for the account's history (not picking up last session's song).
    pub(super) fn play_current_at(&mut self, at: Duration, report: bool) {
        self.start_current(at, report, false, false);
    }

    /// Whether a video is what's on show for `t`: lyrics are timed to its song, so they
    /// don't go with it.
    pub(super) fn video_mode(&self, t: &Track) -> bool {
        self.video_on() && t.has_video() && self.playing_as().is_none() && !self.jam.active()
    }

    /// From its video to its song version, at about the same place.
    pub(super) fn play_song_version(&mut self) {
        self.choose_video(false);
        // No song version to play (a liked video, "Songs not videos" off, a jam): Song just
        // hides the video, and the audio goes on.
        if !has_song_version(self.play_songs, self.current().is_some_and(|t| t.music_video), self.jam.active()) {
            return;
        }
        let at = self.audio.status.position();
        if self.playing() || self.buffering {
            self.start_current(at, false, true, false);
        } else {
            self.resume_at = Some(at);
            self.resume_as_song = true;
        }
    }

    /// How far the playlist playing has got, for its Resume: not with a song that joined the
    /// queue after it (autoplay's, or one played next), nor shuffled, nor in a jam's shared
    /// queue.
    fn note_list_place(&mut self, id: &str) {
        if let Some(crate::model::Target::Playlist(list)) = &self.queue_source
            && !self.queue.plays_elsewhere()
            && !self.queue.shuffled()
            && !self.jam.active()
        {
            self.left_lists.note(list, id);
        }
    }

    fn start_current(&mut self, at: Duration, report: bool, as_song: bool, resume_held: bool) {
        let as_song = std::mem::take(&mut self.resume_as_song) || as_song;
        let picked = std::mem::take(&mut self.picked) && std::env::var_os("YTM_SMOKE").is_none();
        self.note_where_left();
        // Noted again once it's playing: one that fails to start has got nowhere.
        self.left_from = None;
        let Some(track) = self.current().cloned() else { return };
        self.note_list_place(&track.id);
        // A link's time goes before where it was left.
        let linked = if at.is_zero() && !as_song && !resume_held { self.link_start(&track.id, track.duration) } else { None };
        // A long track picked again picks up where it was left (not in a party, which plays
        // at the host's position). Come to by Next, the queue or radio, it starts over.
        let resumed = (linked.is_none() && picked && at.is_zero() && report && !as_song && !self.jam.active()).then(|| self.resume.at(&track.id)).flatten();
        let at = resumed.unwrap_or(at);
        // A natural Automix handoff keeps the outgoing song on screen until the next one
        // is louder (see `MixFrom`); any other play switches at once.
        let mixing = self.pending_mix.is_some();
        if !mixing {
            self.mix_from = None;
        }
        // A held play keeps its selected upload even if buffering stopped at 0:00.
        // A mid-song restart uses the upload whose timeline the position refers to.
        let carried = if !at.is_zero() || (resume_held && !as_song) { self.playing_as().cloned() } else { None };
        // A link's time is a new play starting partway in: no picking up, as from 0:00.
        let from = linked.unwrap_or(at);
        self.queue.started();
        self.clear_staged();
        self.resume_at = None;
        self.resume_counts = false;
        self.generation = self.alloc_generation();
        self.scrobble_unscrobbled_generation = (report || linked.is_some()).then_some(self.generation);
        self.audio.status.wanted_gen.store(self.generation, Ordering::Relaxed);
        self.audio_info = None;
        // The new song's stream stats arrive with its own decoder; a background
        // upgrade under way was for the song before it.
        self.stream_stats = None;
        self.upgrading_quality = false;
        self.upgraded_quality = false;
        self.upgrade_asked = None;
        let shown = carried.clone().unwrap_or_else(|| track.clone());
        self.audio.status.duration_ms.store(shown.duration.map_or(0, |d| d as u64 * 1000), Ordering::Relaxed);
        // A song running into the next crossfades, and so does a skip when blend skips is
        // on (the Transition section); going back or picking a song cuts over. A jam's
        // guest starts the next song where the host is in it, a little past its start,
        // and crossfades out of the old one when the room's fade asked for one (the
        // handoff flag `reconcile` sets for the play).
        let mid_song = self.jam.follows() && self.handoff.is_some();
        let blend = !self.bit_perfect_active() && ((self.handoff.is_some() || self.transition.blend_skips) && from.is_zero() || mid_song);
        self.audio.send(if blend { AudioCmd::Handoff { natural: self.handoff } } else { AudioCmd::Stop });
        self.audio.send(AudioCmd::Warm);
        self.buffering = true;
        self.seek_drag = None;
        // A carried song version goes with its music video, which plays if the song won't.
        let song_of = if carried.is_none() && (at.is_zero() || as_song) { self.song_of_current(&track) } else { None };
        self.playing_as = carried.clone().map(|song| PlayingAs { generation: self.generation, listed: track.id.clone(), song });
        self.song_lookup = song_of.is_some().then_some(self.generation);
        self.backend.request(Req::Play { video_id: track.id.clone(), generation: self.generation, at: from, report, song_of, song: carried, track: Some(track.clone()) });
        if mixing {
            // The outgoing song keeps the art, lyrics and media info it still deserves.
        } else {
            self.show_in_media(&shown);
            // Background art follows the track; lyrics and segments, what plays.
            self.request_art();
            self.ask_album();
            self.refresh_lyrics(shown);
        }
        if let Some(m) = &mut self.media {
            m.start(from);
        }
        self.top_up();
        if let Some(at) = resumed {
            self.toast(format!("Picking up where you left off, at {}", super::fmt_time(at.as_secs() as u32)));
        }
    }

    /// Where the track playing was left, for a long one to pick up from there next time.
    /// Not while it's still loading, which hasn't got anywhere yet, nor in someone else's
    /// party, which plays at the host's position.
    pub(super) fn note_where_left(&mut self) {
        let Some(id) = self.left_from.clone() else { return };
        let at = self.audio.status.position().as_secs() as u32;
        let duration = (self.audio.status.duration_ms.load(Ordering::Relaxed) / 1000) as u32;
        if self.buffering || duration == 0 || self.jam.follows() {
            return;
        }
        self.resume.note(&id, at, duration);
    }

    /// The track playing played to its end: it starts from the top next time.
    pub(super) fn left_at_end(&mut self) {
        if let Some(id) = self.left_from.take() {
            self.resume.forget(&id);
        }
    }

    /// The playing track's title, artist and length for the system's media controls,
    /// with the listed track's art (what the app shows too).
    pub(super) fn show_in_media(&mut self, shown: &Track) {
        let Some(track) = self.current().cloned() else { return };
        let Some(m) = &mut self.media else { return };
        // Windows fetches a cover URL on its own, through its own proxy setting only.
        let by_url = matches!(crate::proxy::active(), crate::proxy::Setting::System);
        // A local song's cover is a file already: the OS reads it from where it is.
        let local = crate::local::cover_file(&track.id).map(|p| format!("file://{}", p.display()));
        let art = backend::art_url(&track);
        let cover = local.as_deref().or_else(|| art.as_deref().filter(|_| by_url));
        m.set_track(&shown.title, &shown.artist_line(), shown.album.as_ref().map(|a| a.name.as_str()), cover, shown.duration);
        if !by_url && local.is_none() && let Some(url) = art {
            self.fetch_media_cover(track.id.clone(), url);
        }
    }

    /// Lyrics, SponsorBlock segments and the "Most replayed" graph for `playing`, which
    /// timing is its own.
    pub(super) fn refresh_lyrics(&mut self, playing: Track) {
        self.want_lyrics(playing);
        self.segments = None;
        self.request_segments();
        self.request_heatmap();
    }

    /// Ask YouTube for what plays' "Most replayed" graph, once a run. Not while a music
    /// video's song version is being looked up: what plays isn't known yet.
    fn request_heatmap(&mut self) {
        if self.song_lookup() {
            return;
        }
        let Some(id) = self.playing_id().filter(|id| crate::jam::is_video_id(id) && !self.heatmaps.contains_key(*id)).map(str::to_owned) else { return };
        // A few hundred bytes each: a long run's worth is let go at once.
        if self.heatmaps.len() >= 500 {
            self.heatmaps.clear();
        }
        self.heatmaps.insert(id.clone(), None);
        self.backend.request(Req::Heatmap { video_id: id });
    }

    /// What plays' "Most replayed" graph, when YouTube has one made for `secs` of it.
    /// During an Automix hold the screen still shows the outgoing song and its timeline,
    /// so the graph is its own too; the incoming one comes with the handoff that ends it.
    pub(super) fn heatmap(&self, secs: f32) -> Option<&crate::heatmap::Heatmap> {
        let id = match self.mix_hold() {
            Some(h) => h.track.id.as_str(),
            None => self.playing_id()?,
        };
        self.heatmaps.get(id)?.as_ref().filter(|h| h.fits(secs))
    }

    /// `playing`'s lyrics are the ones to show, asked for when `ask_lyrics` says. The same
    /// song again keeps what it has, loaded or on its way; an empty answer (no lyrics, or
    /// a lookup that failed offline) is asked for again.
    fn want_lyrics(&mut self, playing: Track) {
        use super::lyrics_ask::Held;
        self.lyric_view.reset();
        let held = match &self.lyrics {
            Some((id, set)) if *id == playing.id => {
                if set.sources.is_empty() { Held::Empty } else { Held::Lyrics }
            }
            _ => Held::Nothing,
        };
        if self.lyrics_ask.want(playing, held, std::time::Instant::now()) {
            self.lyrics = None;
            self.lyrics_custom = false;
            self.lyrics_extras = None;
            self.extras_asked = None;
        }
    }

    /// Lyrics are on screen: now playing on them (or on a video, with its line), or the
    /// mini player in its lyrics mode. The mini player is the window itself, so neither
    /// shows while it's minimized or in the tray.
    pub(super) fn lyrics_on_screen(&self) -> bool {
        if self.window_hidden || self.current().is_none() {
            return false;
        }
        if self.mini.busy() {
            self.mini.lyrics_on()
        } else {
            self.np_open && (self.np_tab == super::NpTab::Lyrics || self.shown_video().is_some())
        }
    }

    /// Every frame: ask for the playing song's lyrics once they're due (see `lyrics_ask`).
    pub(super) fn ask_lyrics(&mut self, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        let playing = self.playing() && !self.buffering;
        // Stalled midway (the download fell behind): not heard, and looked at again soon.
        let heard = self.lyrics_ask.moving(playing, self.audio.status.position(), now);
        if playing && !heard && self.lyrics_ask.waiting() {
            ctx.request_repaint_after(super::lyrics_ask::STALLED);
        }
        let seen = super::lyrics_ask::Seen { on_screen: self.lyrics_on_screen(), hidden: self.window_hidden, playing: heard };
        match self.lyrics_ask.poll(now, seen) {
            super::lyrics_ask::Due::Now(track) => {
                log::debug!("lyrics: asking for {} (on screen: {}, playing: {})", track.id, seen.on_screen, seen.playing);
                let edit = self.lyric_edits.of(&track.id);
                self.backend.request(Req::Lyrics { track, edit });
            }
            super::lyrics_ask::Due::After(wait) => ctx.request_repaint_after(wait),
            super::lyrics_ask::Due::Wait => {}
        }
    }

    /// Keep the queue topped up so autoplay never stalls at the end; a playlist still
    /// coming in goes first. The seed drifts — the newest queue song this session
    /// hasn't grown a radio from yet, so the queue keeps moving forward instead of
    /// orbiting one mix (Mochy's infinite queue does the same); an answer that lands
    /// nothing cools off first, so a dead station can't become a request a frame.
    pub(super) fn top_up(&mut self) {
        if let Some(at) = self.radio_retry_at
            && std::time::Instant::now() < at
        {
            return;
        }
        // While a phone shows, its own autoplay — a setting that follows to it
        // — keeps its queue going, and the one here is its mirror, not one to grow.
        if self.autoplay && !self.radio_pending && !self.jam.follows() && self.steered().is_none() && self.queue.fill.is_none() && self.queue.at_end() {
            let banned = &self.listening.banned;
            let radio_seed = |t: &&Track| !t.episode && !crate::local::is_local(&t.id);
            let seed = self
                .queue
                .tracks
                .iter()
                .rev()
                .filter(radio_seed)
                .find(|t| !self.used_radio_seeds.contains(&t.id) && !banned.contains(&t.id))
                .or_else(|| self.current().filter(radio_seed))
                .cloned();
            if let Some(t) = seed {
                self.radio_pending = true;
                self.used_radio_seeds.push_back(t.id.clone());
                if self.used_radio_seeds.len() > 100 {
                    self.used_radio_seeds.pop_front();
                }
                // the queue's own radio: picked from the taste, the way Home's rows are
                let taste = crate::recommend::TasteLite::of(&self.listening, self.hide_explicit);
                self.backend.request(Req::AutoRadio { song_of: self.song_of(&t), seed: t.id, taste });
            }
        }
    }

    /// Every frame: a jam starting or ending changes it too. Normal in a jam, where
    /// everyone hears the same song at the same moment (and no reverb, which is only
    /// for here: downloads don't get it either).
    pub(super) fn sync_tempo(&self) {
        let normal = self.jam.active() || !self.tempo_on;
        self.audio.set_speed(if normal { 1.0 } else { self.speed });
        self.audio.set_keep_pitch(self.keep_pitch);
        self.audio.set_reverb(if normal { 0 } else { self.reverb }, self.reverb_room);
    }

    /// Apply the transition settings to the engine: the mode's crossfade length and
    /// DJ-style handoff, the gapless chain, and the pause, play and skip fades.
    pub(crate) fn set_transition(&mut self) {
        let mode = self.transition.mode;
        // Any blend overlaps songs rather than chaining them, so a staged next track
        // would be overtaken by it (unless Bit-perfect bypasses transitions).
        if mode != crate::transition::Mode::Off && !self.bit_perfect_active() {
            self.clear_staged();
        }
        self.audio.set_automix(mode == crate::transition::Mode::CrossMix);
        self.audio.set_gapless(self.transition.keep_gapless);
        self.audio.set_pause_fade(self.transition.fade);
        self.audio.set_fade_secs(self.transition.fade_secs);
        self.audio.set_skip_fade_secs(if self.transition.blend_skips { self.transition.fade_secs } else { 0.0 });
        self.sync_transition();
    }

    /// The crossfade in force for the song after this one, rethought every frame so a
    /// queue change retargets it: none while the next song chains gaplessly into this one
    /// (the transition off, or the same album's and the listener keeps those intact),
    /// otherwise the mode's own length.
    pub(super) fn sync_transition(&self) {
        let chains = self.chains_next();
        self.audio.set_chain_next(chains);
        self.audio.set_crossfade(if chains || self.bit_perfect_active() { 0 } else { self.transition.blend_secs() });
    }

    /// Whether the next song chains sample-accurately into this one: the transition is
    /// off (or bypassed in Bit-perfect mode), or it's the same album's next song and
    /// gapless albums are kept intact.
    fn chains_next(&self) -> bool {
        if self.transition.mode == crate::transition::Mode::Off || self.bit_perfect_active() {
            return self.transition.keep_gapless;
        }
        self.transition.keep_gapless
            && self.current().zip(self.gapless_next(self.repeats_one())).is_some_and(|(a, b)| {
                // The browse id when either album has one, else the name under the same
                // lead artist, so an album's songs line up without linking unrelated ones.
                match (a.album.as_ref(), b.album.as_ref()) {
                    (Some(x), Some(y)) if x.id.is_some() || y.id.is_some() => x.id == y.id,
                    (Some(x), Some(y)) => {
                        x.name == y.name && a.artists.first().zip(b.artists.first()).is_some_and(|(p, q)| p.id == q.id && p.name == q.name)
                    }
                    _ => false,
                }
            })
    }

    pub(super) fn alloc_generation(&mut self) -> u64 {
        self.gen_counter += 1;
        self.gen_counter
    }

    /// The next number for a manual quality ask: each ask its own, so its own
    /// close is matched to the click that asked.
    pub(super) fn alloc_upgrade_ask(&mut self) -> u64 {
        self.upgrade_ask_counter += 1;
        self.upgrade_ask_counter
    }

    /// The number of the next play/queue collection ask: every ask its own, so the
    /// answer — or the failure — is matched to the intent that asked.
    pub(super) fn alloc_collection_ask(&mut self) -> u64 {
        self.alloc_ask()
    }

    /// The next number for an answer matched to the edit that asked for it.
    pub(super) fn alloc_ask(&mut self) -> u64 {
        self.ask_counter += 1;
        self.ask_counter
    }

    /// Stops any in-flight decoder for the previous generation and holds the current track
    /// paused at `at` so pressing Play later resumes cleanly from that spot.
    /// When `preserve_upload` is true (holding the same selection), carries any selected
    /// alternate upload (`playing_as`) into the new generation; when false (selecting a
    /// different track), clears `playing_as` and updates desktop media metadata and lyrics.
    pub(super) fn hold_paused_at(&mut self, at: Duration, preserve_upload: bool) {
        let cleared_mix = self.mix_from.take().is_some();
        self.clear_staged();
        let keep_version = preserve_upload && self.playing_as().is_some();
        self.generation = self.alloc_generation();
        if keep_version {
            if let Some(version) = self.playing_as.as_mut() {
                version.generation = self.generation;
            }
        } else {
            self.playing_as = None;
        }
        self.audio.status.wanted_gen.store(self.generation, Ordering::Relaxed);
        self.audio.send(AudioCmd::HoldAt(at));
        self.buffering = false;
        self.resume_at = Some(at);
        if !preserve_upload {
            self.resume_counts = at.is_zero();
        }
        self.audio.status.set_position(at.as_millis() as u64);
        if let Some(track) = self.playing_track().cloned() {
            self.audio
                .status
                .duration_ms
                .store(track.duration.map_or(0, |d| d as u64 * 1000), Ordering::Relaxed);
            self.request_art();
            if !preserve_upload || cleared_mix {
                self.show_in_media(&track);
                self.refresh_lyrics(track);
            }
        }
    }

    /// What track gapless handoff should stage after the current song (`Queue::gapless_next`).
    fn gapless_next(&self, repeat_one: bool) -> Option<&Track> {
        self.queue.gapless_next(repeat_one, &self.hidden_tracks)
    }

    /// Stage the next track's decoder ahead of the current song's end for gapless handoff.
    pub(super) fn stage_next(&mut self, after: u64) {
        // Not while a blend runs: it hands the player over its own way, overlapping songs.
        if after != self.generation || !self.chains_next() || self.jam.active() || !self.audio.status.started(after) {
            return;
        }
        let repeat_one = self.repeats_one();
        let Some(track) = self.gapless_next(repeat_one).cloned() else { return };
        let song_of = self.song_of(&track);
        let generation = self.alloc_generation();
        let fallback_duration_ms = track.duration.map_or(0, |d| d as u64 * 1000);
        self.audio.status.staged_gen.store(generation, Ordering::Release);
        self.staged = Some(StagedNext { after, generation, repeat_one, want_song: song_of.is_some(), track: track.clone() });
        let video_id = track.id.clone();
        self.backend.request(Req::StageNext { video_id, after, generation, song_of, fallback_duration_ms, track: Some(track) });
    }

    /// Drop any staged gapless next track (when the queue, repeat/shuffle, or settings change).
    pub(super) fn clear_staged(&mut self) {
        if self.staged.take().is_some() {
            self.audio.status.staged_gen.store(0, Ordering::Release);
            self.audio.send(AudioCmd::ClearNext);
        }
    }

    /// Every frame: if what plays next no longer matches the staged gapless track, drop it so
    /// the audio engine won't play the wrong one.
    pub(super) fn sync_staged(&mut self) {
        let Some(staged) = &self.staged else { return };
        let repeat_one = self.repeats_one();
        let expected = self.gapless_next(repeat_one);
        let matches = (self.chains_next() || self.audio.status.started(staged.generation))
            && !self.jam.active()
            && staged.after == self.generation
            && staged.repeat_one == repeat_one
            && expected.is_some_and(|t| t.id == staged.track.id && self.wants_song_version(t) == staged.want_song);
        if !matches {
            self.clear_staged();
        }
    }

    /// Stop an already-started gapless track that has no queue slot to advance into.
    fn stop_untracked_gapless(&mut self) {
        self.generation = self.alloc_generation();
        self.audio.status.wanted_gen.store(self.generation, Ordering::Relaxed);
        self.audio.send(AudioCmd::Stop);
        if !self.jam.follows() {
            self.park_at_start();
            if self.queue.at_end() {
                self.top_up();
            }
        }
    }

    /// The staged gapless track `generation` began playing seamlessly after the previous song:
    /// advance the queue and refresh UI/media/lyrics without touching the audio player.
    pub(super) fn on_gapless_advanced(&mut self, generation: u64, metadata: crate::audio::GaplessMetadata) {
        self.sync_staged();
        let Some(staged) = self.staged.take().filter(|s| s.generation == generation) else {
            // `clear_staged` raced with the audio thread's gate: the engine already switched
            // to `generation` by itself (`wanted_gen == generation`). Catch up as if the
            // previous song had finished so UI and engine stay on the same generation.
            if self.audio.status.wanted_gen.load(Ordering::Relaxed) == generation {
                self.left_at_end();
                let before = self.generation;
                if !self.jam.follows() {
                    if self.repeats_one() {
                        self.play_current();
                    } else {
                        self.next();
                    }
                }
                if self.generation == before {
                    self.stop_untracked_gapless();
                }
            }
            return;
        };
        // The staged song is never a hidden one (`gapless_next`, `sync_staged`): the queue
        // steps onto what the audio now plays.
        if !staged.repeat_one && !self.queue.advance() {
            self.note_where_left();
            self.left_from = None;
            self.stop_untracked_gapless();
            return;
        }
        self.queue.started();
        self.left_at_end();
        self.left_from = self.current().map(|t| t.id.clone());
        self.generation = generation;
        // A gapless handoff (including Repeat One) is a new play for scrobbling.
        self.scrobble_unscrobbled_generation = Some(generation);
        // The next song starts from the setting, not the switch's choice of the one before.
        self.video_choice = None;
        self.recoveries = 0;
        self.skip_streak = 0;
        self.resume_at = None;
        self.resume_counts = false;
        self.buffering = false;
        self.seek_drag = None;
        let track = self.current().cloned().unwrap_or(staged.track);
        // Gapless is on by default: most songs of a playlist played through start here.
        self.note_list_place(&track.id);
        self.audio_info = metadata.info.map(|info| (generation, info));
        self.stream_stats = Some((generation, metadata.stats));
        // The new song's stream is already playing its own decoder; an upgrade
        // under way was for the song before it, and so was any pending ask.
        self.upgrading_quality = false;
        self.upgraded_quality = false;
        self.upgrade_asked = None;
        let shown = match metadata.song {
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
        self.backend.request(Req::GaplessStarted { track: shown.clone(), generation });
        self.show_in_media(&shown);
        if let Some(m) = &mut self.media {
            m.start(Duration::ZERO);
        }
        self.request_art();
        self.ask_album();
        self.refresh_lyrics(shown);
        self.top_up();
        self.prefetch_next();
    }

    pub(crate) fn set_eq(&self) {
        self.audio.set_eq(self.eq_on, &self.eq_gains, self.eq_no_clip);
    }

    pub(super) fn bit_perfect_active(&self) -> bool {
        self.audio.status.bit_perfect()
    }

    pub(super) fn volume_locked(&self) -> bool {
        self.audio.status.volume_locked()
    }

    pub(super) fn apply_output_mode(&mut self) {
        self.audio.set_output_mode(self.output_mode, self.asio_device.clone());
    }

    pub(super) fn apply_output(&mut self) {
        self.audio.set_output(self.destination.clone(), self.output_mode, self.asio_device.clone());
    }

    pub(super) fn set_bit_perfect(&mut self) {
        self.audio.set_bit_perfect(self.bit_perfect);
    }

    pub(super) fn set_lock_volume(&mut self) {
        self.audio.set_lock_volume(self.lock_volume);
    }

    /// `t` is explicit while those are hidden: it won't play, and the toast says why.
    pub(super) fn explicit_hidden(&mut self, t: &Track) -> bool {
        let hidden = self.hide_explicit && t.explicit;
        if hidden {
            self.toast(tr!("status-explicit-skipped"));
        }
        hidden
    }

    /// Repeat One replays the song, unless it's hidden, or an explicit one left to finish
    /// when those were hidden (`Queue::repeats_one`).
    pub(super) fn repeats_one(&self) -> bool {
        self.queue.repeats_one(&self.hidden_tracks)
    }

    /// Applies Settings › Playback › Find speakers on your network: on, speakers are looked
    /// for; off, they're forgotten, and ones playing hand the music back to Windows' default
    /// device.
    pub(super) fn set_local_network(&mut self) {
        use crate::destination::{self, Destination};
        destination::set_allowed(self.local_network);
        if self.local_network {
            destination::discover();
            self.speakers_wanted = Some(std::time::Instant::now());
        } else if self.destination.is_remote() {
            self.destination = Destination::default();
            self.destination_name.clear();
            self.audio.send(crate::audio::AudioCmd::SetDestination(Destination::default()));
        }
    }

    /// Speakers are looked for while they may be wanted: the music plays on them (or
    /// reconnects to them), or the "Play on" menu was up a moment ago. Otherwise the mDNS
    /// listener stops: it wakes for every device announcing itself on the network, all day.
    pub(super) fn sync_speaker_search(&mut self, ctx: &egui::Context) {
        // Long enough that the menu opened again soon still has its speakers listed.
        const KEEP: Duration = Duration::from_secs(30);
        // Played on, they're kept looked for (the audio thread started it), and a while
        // after the music comes back here.
        if self.destination.is_remote() {
            self.speakers_wanted = Some(std::time::Instant::now());
            return;
        }
        let Some(at) = self.speakers_wanted else { return };
        let left = KEEP.saturating_sub(at.elapsed());
        if left.is_zero() {
            crate::destination::stop_looking();
            self.speakers_wanted = None;
        } else {
            ctx.request_repaint_after(left);
        }
    }

    /// Settings › Playback › Show podcasts: Home and the library are asked for again, with
    /// or without them.
    pub(super) fn set_show_podcasts(&mut self) {
        crate::ytm::set_podcasts(self.show_podcasts);
        self.clear_filtered_suggestions();
        if !self.show_podcasts && self.page == super::Page::Library(super::LibTab::Podcasts) {
            self.page = super::Page::Library(super::LibTab::Playlists);
        }
        self.search = None;
        self.home_mood = false;
        self.request_home(None);
        if self.logged_in {
            self.backend.request(Req::Library);
        }
    }

    /// Settings › Music videos › Show music videos on Home: re-fetch Home with or without
    /// music videos, and strip any already shown when turned off.
    pub(super) fn set_home_videos(&mut self) {
        // Its next page would be the old feed's: the new Home brings its own, and a next
        // page already asked of the old one is retired with the generation, so it can't
        // land on the new feed once the switch is back where it was.
        self.home_gen = self.home_gen.wrapping_add(1);
        if let Some(h) = &mut self.home {
            h.continuation = None;
        }
        if !self.home_videos
            && let Some(h) = &mut self.home
        {
            strip_home_videos(&mut h.shelves);
        }
        super::HomeCache::store(self.backend.data_dir(), None);
        self.home_mood = false;
        self.request_home(None);
    }

    /// Explicit songs hidden or shown again: queued ones go (all but the one playing; a
    /// follower's queue is the room's), and YouTube's Restricted Mode applies to what
    /// loads from now on.
    pub(super) fn set_hide_explicit(&mut self) {
        self.queue.hide_explicit = self.hide_explicit;
        // While a phone is the one on show, the queue set aside with steering is
        // the one the filter has to reach as well: it comes back when steering
        // ends and must not play the songs the setting now hides, nor keep a
        // flag that lets its later pages refill them.
        let follows = self.jam.follows();
        self.steer_set_hide_explicit(self.hide_explicit, follows);
        self.clear_filtered_suggestions();
        if !follows {
            self.queue.drop_explicit();
            // What was fetched ahead may have gone.
            self.prefetch_next();
        }
        self.backend.set_hide_explicit(self.hide_explicit, self.restricted_mode);
        // Restricted Mode changes what Home is sent: the next visit asks for it again.
        self.home_stale = true;
    }

    fn clear_filtered_suggestions(&mut self) {
        // A reply sent before the filter changed may also be missing newly visible cards.
        self.suggest_round += 1;
        self.suggest_cache.clear();
        self.suggestions = Default::default();
        self.suggest_sel = None;
    }

    /// This play's music video is still being looked up as a song.
    fn song_lookup(&self) -> bool {
        self.song_lookup == Some(self.generation)
    }

    /// Ask SponsorBlock about the playing video, when that's switched on.
    pub(super) fn request_segments(&mut self) {
        if !self.sponsorblock || self.segments.is_some() {
            return;
        }
        let Some(video_id) = segments_for(self.sponsorblock, self.song_lookup(), self.playing_track()).map(str::to_owned) else { return };
        self.backend.request(Req::Segments { video_id });
    }

    /// Jump over a SponsorBlock segment once playback is inside it; one that runs to the
    /// end finishes the song. A member who doesn't drive the party follows it, and the one
    /// who does skips for everyone.
    pub(super) fn skip_segments(&mut self, ctx: &egui::Context) {
        if !self.sponsorblock || self.jam.follows() || self.resume_at.is_some() || self.buffering || !self.playing() {
            return;
        }
        let Some((id, segs)) = &self.segments else { return };
        if segments_for(self.sponsorblock, self.song_lookup(), self.playing_track()) != Some(id.as_str()) {
            return;
        }
        // A seek takes a moment to show in the position: don't send it twice, but look again
        // once it has (nothing else may wake it, hidden).
        if let Some(left) = wait_left(self.segment_skipped, SKIP_SETTLE, std::time::Instant::now()) {
            ctx.request_repaint_after(left);
            return;
        }
        // The stream's own length: the song row's can be another cut's (the song's,
        // where the video plays), and a segment marked on another cut skips wrong.
        let Some(duration) = self.audio.status.duration().map(|d| d.as_secs_f64()) else { return };
        let pos = self.audio.status.position().as_secs_f64();
        let mut segs = segs.iter().filter(|s| s.fits(duration));
        let Some(seg) = segs.clone().find(|s| pos >= s.start && pos < s.end - 0.3).copied() else {
            // Wake up for the next one even when nothing else repaints. The position moves
            // at the song's speed, the clock in real time.
            if let Some(next) = segs.find(|s| s.start > pos) {
                let speed = (self.audio.status.speed() as f64).max(0.1);
                ctx.request_repaint_after(Duration::from_secs_f64((next.start - pos) / speed + 0.05));
            }
            return;
        };
        self.segment_skipped = Some(std::time::Instant::now());
        log::info!("sponsorblock: skipping {:.1}–{:.1} s", seg.start, seg.end);
        if segment_holds_for_sleep(seg.end, duration, self.sleep) {
            self.sleep_at_song_end();
        } else if seg.end >= duration - 1.0 {
            if self.repeats_one() {
                self.play_current();
            } else {
                self.next();
            }
        } else {
            self.audio.send(AudioCmd::Seek(Duration::from_secs_f64(seg.end)));
        }
    }

    /// Fetch whatever plays after the current track so skipping is instant.
    pub(super) fn prefetch_next(&self) {
        if let Some(t) = self.queue.upcoming()
            && self.staged.as_ref().is_none_or(|s| s.track.id != t.id)
        {
            self.backend.request(Req::Prefetch { video_id: t.id.clone(), song_of: self.song_of(t), track: Some(t.clone()) });
        }
    }

    /// Advance the queue past hidden songs (`Queue::advance_past`).
    fn advance_skipping_hidden(&mut self) -> bool {
        self.queue.advance_past(&self.hidden_tracks)
    }

    pub(super) fn next(&mut self) {
        // A phone is steered: the skip goes there, this computer's queue waits aside.
        if self.steered().is_some() {
            if let Some(peer) = self.connect.remote_peer_id().map(str::to_owned) {
                self.connect.manager.send(
                    &peer,
                    crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                        action: "next".to_owned(),
                        ..crate::connect::ConnectControl::default()
                    }),
                );
            } else {
                self.connect.link.remote_command(serde_json::json!({ "action": "next" }));
            }
            return;
        }
        if self.jam.locked() {
            return self.toast("Only the host can change the party");
        }
        if !self.advance_skipping_hidden() {
            return;
        }
        self.play_current();
    }

    pub(super) fn prev(&mut self) {
        if self.steered().is_some() {
            if let Some(peer) = self.connect.remote_peer_id().map(str::to_owned) {
                self.connect.manager.send(
                    &peer,
                    crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                        action: "previous".to_owned(),
                        ..crate::connect::ConnectControl::default()
                    }),
                );
            } else {
                self.connect.link.remote_command(serde_json::json!({ "action": "previous" }));
            }
            return;
        }
        if self.jam.locked() {
            return self.toast("Only the host can change the party");
        }
        if self.audio.status.position() > Duration::from_secs(3) {
            self.seek_to(Duration::ZERO);
            return;
        }
        if self.queue.back_past(&self.hidden_tracks) {
            self.play_current();
        }
    }

    pub(super) fn seek_to(&mut self, at: Duration) {
        if self.steered().is_some() {
            if let Some(peer) = self.connect.remote_peer_id().map(str::to_owned) {
                self.connect.manager.send(
                    &peer,
                    crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                        action: "seek".to_owned(),
                        position_ms: Some(at.as_millis() as i64),
                        ..crate::connect::ConnectControl::default()
                    }),
                );
            } else {
                self.connect.link.remote_command(serde_json::json!({ "action": "seek", "position": at.as_millis() as i64 }));
            }
            return;
        }
        self.seek_wheel_seeked(at.as_secs_f32());
        // A needle this device moved is the room's to hear about; `publish` keeps telling
        // it until the room agrees. Only hand seeks come through here — the sync's own
        // corrections seek the player directly, so drift never gets reported as a move.
        if self.jam.active() {
            self.jam.pending_seek = Some(at.as_millis() as u64);
        }
        if self.resume_at.is_some() {
            // Restored but not loaded yet (nothing for the player to seek): move the start point instead.
            self.resume_at = Some(at);
            self.audio.status.set_position(at.as_millis() as u64);
            self.audio.send(AudioCmd::HoldAt(at));
        } else {
            self.audio.send(AudioCmd::Seek(at));
        }
    }

    pub(super) fn toggle(&mut self) {
        let playing = self.playing();
        let _ = self.toggle_from(playing);
    }

    /// `toggle` against an assumed playing state: a pass that settles two toggles
    /// before the audio thread moves reads the same state twice, and unstaged
    /// relative toggles need the first one's intent accounted for. Returns whether
    /// the toggle accepted a state change, so the caller advances its assumption
    /// only then (a locked jam's rejoin that resumes nothing accepted nothing).
    pub(super) fn toggle_from(&mut self, playing: bool) -> bool {
        // While steering, play and pause are the phone's.
        if let Some(remote) = self.steered() {
            if remote.kind == "bitchord" {
                let want_play = !self.connect.effective_remote_playing(&remote.id, remote.playing);
                self.connect.note_remote_play_intent(&remote.id, want_play);
                let action = if want_play { "play" } else { "pause" };
                self.connect.manager.send(
                    &remote.id,
                    crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                        action: action.to_owned(),
                        ..crate::connect::ConnectControl::default()
                    }),
                );
            } else {
                self.connect.link.remote_command(serde_json::json!({ "action": "toggle" }));
            }
            return true;
        }
        if self.queue.index.is_none() {
            return false;
        }
        if self.jam.active() {
            if self.jam.locked() && !playing {
                return super::jam::rejoin(self);
            }
            // Play and pause are the room's to know, so say so here first: that keeps the
            // sync from walking us straight back to the room's still-unmoved state while
            // our own ask is on its way. In a room only the host drives, a play stays the
            // room's alone, and a pause is ours.
            self.jam.intent = Some(!playing);
        }
        if let Some(at) = self.resume_at {
            // Last session's song, already counted when it started then (unless it was
            // another device's).
            let report = std::mem::take(&mut self.resume_counts);
            self.start_current(at, report, false, true);
            return true;
        }
        if !playing && self.sleep_blocked_generation == Some(self.generation) {
            self.sleep_blocked_generation = None;
        }
        // The media controls catch up in `logic` once the player has switched.
        self.audio.send(if playing { AudioCmd::Pause } else { AudioCmd::Resume });
        true
    }

    /// Shuffle up next, or back to the original order: a toggle, so a playlist or album
    /// can return to its sequence.
    pub(super) fn shuffle_toggle(&mut self) {
        // The steered phone shuffles its own queue, and the button shows its answer.
        if let Some(remote) = self.steered() {
            let on = !remote.shuffle;
            if let Some(peer) = self.connect.remote_peer_id().map(str::to_owned) {
                self.connect.manager.send(
                    &peer,
                    crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                        action: "shuffle".to_owned(),
                        shuffle: Some(on),
                        ..crate::connect::ConnectControl::default()
                    }),
                );
            } else {
                self.connect.link.remote_command(serde_json::json!({ "action": "shuffle", "value": on }));
            }
            return;
        }
        if self.jam.locked() {
            return self.toast("Only the host can shuffle the party");
        }
        match self.queue.shuffle_toggle() {
            Some(true) => {
                self.toast("Shuffled up next");
                self.prefetch_next();
            }
            Some(false) => {
                self.toast("Original order restored");
                self.prefetch_next();
            }
            None => {}
        }
    }

    /// Cycle repeat off, all, then the one song. A steered phone takes the next
    /// mode itself — its own say is what the button shows, so writing the
    /// mirrored queue would only be undone by the next frame's answer.
    pub(super) fn repeat_toggle(&mut self) {
        if let Some(remote) = self.steered() {
            if let Some(peer) = self.connect.remote_peer_id().map(str::to_owned) {
                let next = match remote.repeat {
                    0 => crate::connect::REPEAT_ALL,
                    2 => crate::connect::REPEAT_ONE,
                    _ => crate::connect::REPEAT_OFF,
                };
                self.connect.manager.send(
                    &peer,
                    crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                        action: "repeat".to_owned(),
                        repeat: Some(next.to_owned()),
                        ..crate::connect::ConnectControl::default()
                    }),
                );
            } else {
                // The phone's cycle, the mirror of the button's: 0 off, 2 all, 1 the one song.
                let next = match remote.repeat {
                    0 => 2,
                    2 => 1,
                    _ => 0,
                };
                self.connect.link.remote_command(serde_json::json!({ "action": "repeat", "value": next }));
            }
            return;
        }
        self.queue.repeat = match self.queue.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
    }
}

/// Drops music videos from the loaded Home feed when "Show music videos on Home" is
/// turned off, keeping Listen again's videos only when nothing else is left (matching
/// `ytm::shelf_with`).
fn strip_home_videos(shelves: &mut Vec<crate::model::Shelf>) {
    for s in shelves.iter_mut() {
        let keep_if_empty = s.speed_dial || s.own;
        match &mut s.kind {
            crate::model::ShelfKind::Cards(cards) => {
                if !keep_if_empty || cards.iter().any(|c| !matches!(&c.target, crate::model::Target::Song(t) if t.has_video())) {
                    cards.retain(|c| !matches!(&c.target, crate::model::Target::Song(t) if t.has_video()));
                }
            }
            crate::model::ShelfKind::Songs { tracks, .. } => {
                if !keep_if_empty || tracks.iter().any(|t| !t.has_video()) {
                    tracks.retain(|t| !t.has_video());
                }
            }
        }
    }
    shelves.retain(|s| match &s.kind {
        crate::model::ShelfKind::Cards(cards) => !cards.is_empty(),
        crate::model::ShelfKind::Songs { tracks, .. } => !tracks.is_empty(),
    });
}

/// A position moved by `ms` milliseconds, which can be negative.
pub(super) fn shifted(pos: Duration, ms: i64) -> Duration {
    if ms >= 0 {
        pos + Duration::from_millis(ms as u64)
    } else {
        pos.saturating_sub(Duration::from_millis(ms.unsigned_abs()))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{SKIP_SETTLE, ExtrasAsked, as_song_version, has_song_version, has_stand_in, needs_extras, plan_extras, segments_for, shows_video_switch, strip_home_videos, video_on, wait_left};
    use crate::model::{Card, Shelf, ShelfKind, Target, Track};

    fn segment_track(id: &str, music_video: bool, video: bool) -> Track {
        Track { id: id.to_owned(), music_video, video, ..Track::default() }
    }

    #[test]
    fn sponsorblock_skips_only_in_a_video() {
        // An album song: its audio, nothing to skip (#1016's "RPG", a song from "Tree").
        let album_song = segment_track("album-song", false, false);
        assert_eq!(segments_for(true, false, Some(&album_song)), None);
        // A music video with "Play songs, not music videos": its song version plays, which
        // is album audio.
        let video = segment_track("music-video", true, true);
        let song_version = segment_track("song-version", false, false);
        assert_eq!(segments_for(true, false, Some(&song_version)), None);
        // The music video itself, as a video.
        assert_eq!(segments_for(true, false, Some(&video)), Some("music-video"));
        // Saved before `video` was, a music video only says `music_video`.
        assert_eq!(segments_for(true, false, Some(&segment_track("old-music-video", true, false))), Some("old-music-video"));
        // A song switched to Video: its music video plays in its place.
        let switched = segment_track("song-music-video", true, true);
        assert_eq!(segments_for(true, false, Some(&switched)), Some("song-music-video"));
        // Any other video (a live performance, a channel's own upload).
        assert_eq!(segments_for(true, false, Some(&segment_track("live", false, true))), Some("live"));
        // Switched off, or nothing playing: none.
        assert_eq!(segments_for(false, false, Some(&video)), None);
        assert_eq!(segments_for(true, false, None), None);
    }

    #[test]
    fn sponsorblock_waits_for_the_song_lookup() {
        // "Play songs, not music videos": while the music video's song version is looked
        // up, it isn't known what plays, so SponsorBlock isn't asked yet (#1016).
        let video = segment_track("music-video", true, true);
        assert_eq!(segments_for(true, true, Some(&video)), None);
        // No song version found: the video plays, and is asked about.
        assert_eq!(segments_for(true, false, Some(&video)), Some("music-video"));
        // Found: album audio plays, with nothing to ask about.
        assert_eq!(segments_for(true, false, Some(&segment_track("song-version", false, false))), None);
    }

    #[test]
    fn a_wait_says_what_is_left_of_it() {
        let now = Instant::now();
        let len = Duration::from_millis(1500);
        assert_eq!(wait_left(None, len, now), None, "nothing waited for");
        assert_eq!(wait_left(Some(now), len, now), Some(len));
        assert_eq!(wait_left(Some(now - Duration::from_millis(200)), len, now), Some(Duration::from_millis(1300)));
        assert_eq!(wait_left(Some(now - len), len, now), None, "over: no wake asked for");
        assert_eq!(wait_left(Some(now - Duration::from_secs(5)), len, now), None);
        assert_eq!(SKIP_SETTLE, Duration::from_millis(1500));
    }

    /// "Songs only", as Now playing works it out: songs, not videos.
    fn songs_only(play_songs: bool, setting: bool) -> bool {
        play_songs && !setting
    }

    #[test]
    fn the_switch_choice_is_apart_from_the_setting() {
        // Show music videos on, Song picked on a music video: the video still plays as its
        // song, but the setting stays on and the switch stays to pick Video again (#675).
        assert!(!video_on(true, Some(false)));
        assert!(as_song_version(true, true, Some(false), true, false));
        // A plain upload has no song version to switch to.
        assert!(!as_song_version(true, true, Some(false), false, false));
        assert!(shows_video_switch(false, Some(false), true, true, false, false));
        // A song whose music video was playing, then Song: the switch stays too.
        assert!(shows_video_switch(false, Some(false), false, false, true, false));

        // Show music videos off, Video picked for this play: it plays its video, and a new
        // play goes back to its song.
        assert!(video_on(false, Some(true)));
        assert!(!as_song_version(true, false, Some(true), true, false));
        assert!(shows_video_switch(songs_only(true, false), Some(true), true, false, false, false));
    }

    #[test]
    fn song_on_a_video_with_no_song_version_hides_the_video() {
        // A plain video upload, a music video with "Songs not videos" off, and one in a jam
        // have nothing to swap to: Song only records the choice (the setting stays on), the
        // video is hidden and the switch shows Song.
        for (play_songs, music_video, jam) in [(true, false, false), (false, true, false), (true, true, true)] {
            assert!(!has_song_version(play_songs, music_video, jam));
            assert!(!video_on(true, Some(false)));
            assert!(!as_song_version(play_songs, true, Some(false), music_video, jam));
        }
        // A music video with a song version does swap.
        assert!(has_song_version(true, true, false));
        // Video again shows it.
        assert!(video_on(true, Some(true)));
    }

    #[test]
    fn without_a_choice_a_new_play_follows_the_setting() {
        assert!(video_on(true, None));
        assert!(!as_song_version(true, true, None, true, false));
        assert!(!video_on(false, None));
        assert!(as_song_version(true, false, None, true, false));
        // Off: an ordinary song keeps no switch, but a music video keeps its own.
        assert!(!shows_video_switch(songs_only(true, false), None, false, false, true, false));
        assert!(shows_video_switch(songs_only(true, false), None, true, false, false, false));
        // A video playing as a stand-in keeps the switch, and so does a side chosen this
        // play after Song.
        assert!(shows_video_switch(songs_only(true, false), None, false, true, false, false));
        assert!(shows_video_switch(songs_only(true, false), Some(false), false, false, false, false));
        // "Songs not videos" off: no song version, though the switch can still show.
        assert!(!as_song_version(false, false, Some(false), true, false));
        // A jam has neither side.
        assert!(!shows_video_switch(songs_only(true, true), Some(false), true, true, true, true));
    }

    #[test]
    fn a_video_whose_song_is_on_show_has_a_listed_upload_to_return_to() {
        // Choosing Video again right after Song must restart the video, not early-return
        // because `playing_as` hasn't been set by the response yet (#675).
        assert!(has_stand_in(false, true));
        assert!(has_stand_in(true, false));
        // Already playing the listed upload: nothing to restart.
        assert!(!has_stand_in(false, false));
    }

    /// Frame by frame, which checks ask for extras: `None` is no check at all, `Some(sent)`
    /// a check that sent a request or found nothing missing.
    #[test]
    fn extras_are_asked_for_once_per_choice_that_needs_them() {
        use crate::lyrics::{Line, Lyrics, Provider, Sync};
        // Japanese, so romanizable, with no translation shipped.
        let lyrics = Lyrics {
            lines: vec![Line { text: "\u{671d}".into(), ..Default::default() }],
            sync: Sync::Line, provider: Provider::BLyricsSynced, language: Some("ja".into()), songwriters: vec![], unison: None,
        };
        let key = |id: &str| (id.to_owned(), "blyrics".to_owned(), "en".to_owned());
        let frame = |asked: &mut Option<ExtrasAsked>, id: &str, roman: bool, translate: bool| {
            let (settled, sent) = plan_extras(asked.as_ref(), key(id), roman, translate, || needs_extras(&lyrics, "en", roman, translate))?;
            *asked = Some(settled);
            Some(sent)
        };

        // Translation skipped for this language, romanization off: nothing to ask for.
        let mut asked = None;
        assert_eq!(frame(&mut asked, "a", false, false), Some(false));
        assert_eq!(frame(&mut asked, "a", false, false), None);
        // Romanization switched on later still gets asked for, once.
        assert_eq!(frame(&mut asked, "a", true, false), Some(true));
        assert_eq!(frame(&mut asked, "a", true, false), None);
        // Off and on again: it's in hand, nothing more is asked.
        assert_eq!(frame(&mut asked, "a", false, false), None);
        assert_eq!(frame(&mut asked, "a", true, false), None);
        // Translation on: that's new, so asked for, and the answer has both.
        assert_eq!(frame(&mut asked, "a", true, true), Some(true));
        assert_eq!(frame(&mut asked, "a", false, true), None);
        assert_eq!(frame(&mut asked, "a", true, true), None);
        // Translation off keeps what's in hand rather than asking again.
        assert_eq!(frame(&mut asked, "a", true, false), None);

        // A translation request brings romanization along, so turning it on asks nothing.
        let mut asked = None;
        assert_eq!(frame(&mut asked, "a", false, true), Some(true));
        assert_eq!(frame(&mut asked, "a", true, true), None);

        // Other lyrics are checked afresh.
        assert_eq!(frame(&mut asked, "b", true, true), Some(true));

        // With nothing missing (romanization shipped), romanization on asks nothing either.
        let mut shipped = lyrics.clone();
        shipped.lines[0].romanization = Some("asa".into());
        let mut asked = None;
        let check = |asked: &mut Option<ExtrasAsked>, roman: bool| {
            let (settled, sent) = plan_extras(asked.as_ref(), key("a"), roman, false, || needs_extras(&shipped, "en", roman, false))?;
            *asked = Some(settled);
            Some(sent)
        };
        assert_eq!(check(&mut asked, true), Some(false));
        assert_eq!(check(&mut asked, false), None);
        assert_eq!(check(&mut asked, true), None);
    }

    #[test]
    fn skipping_translation_only_requests_missing_romanization() {
        use crate::lyrics::{Line, Lyrics, Provider, Sync};
        let mut lyrics = Lyrics {
            lines: vec![Line { text: "Bun\u{0103} diminea\u{21b}a".into(), ..Default::default() }],
            sync: Sync::Line, provider: Provider::BLyricsSynced, language: Some("ro".into()), songwriters: vec![], unison: None,
        };
        assert!(needs_extras(&lyrics, "en", true, true));
        assert!(!needs_extras(&lyrics, "en", true, false));
        lyrics.language = Some("ja".into());
        lyrics.lines[0].text = "\u{671d}".into();
        assert!(needs_extras(&lyrics, "en", true, false));
        lyrics.lines[0].romanization = Some("asa".into());
        assert!(!needs_extras(&lyrics, "en", true, false));
    }

    #[test]
    fn turning_off_home_videos_keeps_listen_again_videos() {
        let card = |id: &str, video: bool| Card {
            title: id.to_owned(),
            subtitle: "Artist".into(),
            thumbs: vec![],
            target: Target::Song(segment_track(id, false, video)),
            round: false,
            links: vec![],
            album: None,
        };
        let shelf = |title: &str, own: bool, speed_dial: bool, cards: Vec<Card>| Shelf {
            title: title.into(),
            strapline: None,
            strap_thumb: None,
            own,
            speed_dial,
            kind: ShelfKind::Cards(cards),
        };
        let mut shelves = vec![
            shelf("Listen again", true, true, vec![card("v1", true), card("v2", true)]),
            shelf("Listen again (mixed)", true, true, vec![card("s0", false), card("v0", true)]),
            shelf("Music videos for you", false, false, vec![card("v3", true)]),
            shelf("Mixed", false, false, vec![card("s1", false), card("v4", true)]),
        ];
        strip_home_videos(&mut shelves);
        assert_eq!(shelves.len(), 3);
        assert_eq!(shelves[0].title, "Listen again");
        assert!(matches!(&shelves[0].kind, ShelfKind::Cards(c) if c.len() == 2));
        assert_eq!(shelves[1].title, "Listen again (mixed)");
        assert!(matches!(&shelves[1].kind, ShelfKind::Cards(c) if c.len() == 1 && c[0].title == "s0"));
        assert_eq!(shelves[2].title, "Mixed");
        assert!(matches!(&shelves[2].kind, ShelfKind::Cards(c) if c.len() == 1 && c[0].title == "s1"));
    }
}
