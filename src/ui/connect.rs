//! The devices page and per-frame bridge for both device integrations: Mochy
//! Link (a Mochy phone pairs with this computer, they steer each other, swap
//! likes and stream each other's files) and BitChord LAN Connect (the BitChord
//! Android companion), drawn the way Mochy's device integration is.

use std::time::Duration;

use egui::{Color32, CornerRadius, Pos2, Rect, RichText, Sense, Ui, pos2, vec2};

use super::pages::{divider, settings_card};
use super::widgets::pill;
use super::{App, Repeat};
use crate::connect::{
    ConnectCommand, ConnectHost, PublishedWindow, REPEAT_ALL, REPEAT_OFF, REPEAT_ONE,
};
use crate::mochy_link::{self, follow::FollowSettings, DeviceView, LinkCommand, LinkEvent, PlayerMirror, VOLUME_STEP};
use crate::model::Track;
use crate::theme::{self, icon};

const GREEN: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
const RED: Color32 = Color32::from_rgb(0xff, 0x8a, 0x80);
/// The light badge Mochy's device rows sit in, on any theme.
const BADGE_BG: Color32 = Color32::from_rgb(0xe8, 0xe8, 0xea);
const BADGE_INK: Color32 = Color32::from_rgb(0x11, 0x11, 0x11);

/// Which of the page's own screens is showing.
#[derive(Clone, PartialEq, Eq, Debug)]
enum DevicesSub {
    Main,
    Add,
    Detail(String),
    /// One of the BitChord Android companion's paired clients, by its id.
    AndroidDetail(String),
}

/// How many phone commands one frame applies before leaving the rest queued: a phone
/// flooding controls must not hold local input and rendering hostage behind its backlog.
const COMMANDS_PER_FRAME: usize = 8;

pub struct ConnectUi {
    pub host: ConnectHost,
    /// The Mochy Link hub, always running so a phone finds this computer whenever they share a Wi-Fi.
    pub link: std::sync::Arc<mochy_link::LinkHub>,
    sub: DevicesSub,
    device_name_draft: String,
    device_name_synced: bool,
    /// A name the Android host saved but Mochy couldn't write out: Save stays
    /// up for it, so the retry is a click and not a different name first.
    device_name_owed: bool,
    /// The settings as they last went to the link, so only what moved since
    /// goes again.
    settings_pushed: Option<FollowSettings>,
    peer_codes: std::collections::HashMap<String, String>,
    show_address_form: bool,
    manual_addr: String,
    manual_code: String,
    pair_note: Option<(String, bool)>,
    confirm_unlink: Option<String>,
    name_input: String,
    pin_input: String,
    pin_feedback: Option<(String, bool)>,
    qr_cache: Option<(String, usize, Vec<bool>)>,
    /// The liked library as it last went to the link, pushed again when it changes.
    liked_mark: Option<u64>,
}

impl ConnectUi {
    pub fn new(backend: &crate::backend::Backend) -> Self {
        let mut host = ConnectHost::new(backend.data_dir().to_owned(), backend.wake_arc());
        let snap = host.snapshot();
        if snap.enabled {
            // A failed startup stays in last_error for the status line; the toggle is
            // saved off, so retrying is one click, not a detour through off first.
            let _ = host.start(backend);
        }
        let link = mochy_link::LinkHub::new(backend.data_dir());
        link.start(env!("CARGO_PKG_VERSION"), backend.wake_arc());
        // Windows turns phones' calls away until this exe has an allow rule; the
        // first launch asks once (one elevation prompt) and puts it right.
        crate::firewall::init(backend.data_dir().to_owned());
        let wake = backend.wake_arc();
        std::thread::spawn(move || {
            let outcome = crate::firewall::ensure(false);
            if let Some(msg) = crate::firewall::message(outcome, false)
                && let Ok(mut note) = FIREWALL_NOTE.lock()
            {
                *note = Some(msg.to_owned());
                // Nothing else may draw for a while yet, and the note says so
                // now: the toast doesn't wait for the next thing that happens.
                wake();
            }
        });
        Self {
            host,
            link,
            sub: DevicesSub::Main,
            device_name_draft: String::new(),
            device_name_synced: false,
            device_name_owed: false,
            settings_pushed: None,
            peer_codes: std::collections::HashMap::new(),
            show_address_form: false,
            manual_addr: String::new(),
            manual_code: String::new(),
            pair_note: None,
            confirm_unlink: None,
            name_input: snap.device_name,
            pin_input: snap.pin,
            pin_feedback: None,
            qr_cache: None,
            liked_mark: None,
        }
    }

    pub fn active_remote_name(&self) -> Option<String> {
        self.host.snapshot().connected_clients.first().map(|c| c.client_name.clone())
    }

    fn is_pairing(&self) -> bool {
        matches!(self.sub, DevicesSub::Add)
    }

    fn reset_sub(&mut self) {
        self.sub = DevicesSub::Main;
        self.pair_note = None;
        self.confirm_unlink = None;
        self.show_address_form = false;
    }

    /// Opens one paired device's own page (the steer pill's click).
    pub fn open_device(&mut self, id: &str) {
        if self.link.remote_view().as_ref().is_some_and(|r| r.id == id) || self.link.state().devices.iter().any(|d| d.id == id) {
            self.sub = DevicesSub::Detail(id.to_owned());
            self.confirm_unlink = None;
        }
    }

    fn on_paired(&mut self, name: String) {
        // The pairing screen is over: its listener and advert come down with
        // it, the same as the back button taking them down.
        self.link.close_pairing();
        self.sub = DevicesSub::Main;
        self.pair_note = Some((format!("Paired with {name}."), false));
        self.manual_code.clear();
        self.peer_codes.clear();
    }
}

/// The firewall thread's toast, handed to the UI thread: egui isn't there off the
/// main thread. A slot each note is taken out of, not a lock-and-hold: a note
/// is toasted once, and a later repair result replaces one still waiting.
static FIREWALL_NOTE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Runs once per frame in `App::update`: the BitChord Android companion's
/// commands and playback bridge, then the Mochy Link's — phone commands, the
/// player mirror a steering phone reads, and the settings and liked library
/// that follow onto a steered phone.
pub fn tick(app: &mut App, ctx: &egui::Context) {
    tick_connect(app, ctx);
    tick_link(app, ctx);
}

fn tick_connect(app: &mut App, ctx: &egui::Context) {
    if !app.connect.host.is_running() {
        // Discard any residual commands from a stopped run and skip per-frame sampling.
        let _ = app.connect.host.take_commands();
        return;
    }

    // A bounded slice per frame, and a follow-up frame whenever the backlog isn't
    // empty, so the work is spread instead of landing on one frame all at once.
    let cmds = app.connect.host.take_commands_bounded(COMMANDS_PER_FRAME);
    for cmd in cmds {
        apply_command(app, cmd);
    }
    if app.connect.host.has_pending_commands() {
        ctx.request_repaint();
    }

    let has_clients = app.connect.host.has_connected_clients();
    let is_playing = app.playing();
    let buffering = app.buffering;
    // A natural handoff keeps the outgoing song on screen after the audio position has
    // switched to the incoming one: the track and its clock come from the same side of
    // it, or the phone pairs the outgoing song with the incoming timer.
    let hold = app.mix_hold();
    let shown = hold.map(|h| h.track.clone()).or_else(|| app.shown().cloned());
    let pos_ms = app
        .resume_at
        .unwrap_or_else(|| if hold.is_some() { app.audio.status.outgoing_position() } else { app.audio.status.position_smooth() })
        .as_millis() as i64;
    let dur_ms = hold
        .map(|h| (h.total * 1000.0) as i64)
        .or_else(|| app.audio.status.duration().map(|d| d.as_millis() as i64))
        .or_else(|| shown.as_ref().and_then(|t| t.duration).map(|s| s as i64 * 1000))
        .unwrap_or(0);
    let volume = app.audio.volume();
    let repeat_mode = match app.queue.repeat {
        Repeat::Off => REPEAT_OFF,
        Repeat::One => REPEAT_ONE,
        Repeat::All => REPEAT_ALL,
    };
    let shuffle = app.queue.shuffled();

    app.connect.host.publish_playback(
        &app.queue.tracks,
        app.queue.index,
        shown.as_ref(),
        is_playing,
        buffering,
        pos_ms,
        dur_ms,
        volume,
        repeat_mode,
        shuffle,
    );

    if has_clients && (is_playing || buffering) {
        ctx.request_repaint_after(Duration::from_secs(2));
    }
}

fn tick_link(app: &mut App, ctx: &egui::Context) {
    // The steered phone comes first: what plays decides everything else this frame.
    app.steer_follow();
    // One note per check, not one per frame: a repeated toast would put the
    // firewall over every other message and keep committing its own Undo.
    if let Ok(mut note) = FIREWALL_NOTE.lock()
        && let Some(msg) = note.take()
    {
        app.toast(msg);
    }
    // Who is signed in here, for the phone's say of this computer beside its name.
    app.connect.link.update_user(app.account_name.clone());
    for event in app.connect.link.take_events() {
        match event {
            LinkEvent::Command(cmd) => apply_link_command(app, cmd),
            LinkEvent::Likes { liked, unliked } => {
                if !liked.is_empty() {
                    app.apply(super::Action::LikeMany(liked, true));
                }
                if !unliked.is_empty() {
                    let gone: Vec<Track> = unliked.into_iter().map(|id| Track { id, ..Track::default() }).collect();
                    app.apply(super::Action::LikeMany(gone, false));
                }
            }
            LinkEvent::Settings(moved) => {
                // A controller's patch, exactly the keys it moved: each goes to
                // whoever does its work — the skip-silence and quality setters,
                // the explicit filter's — or the saved value says one thing and
                // what plays here keeps doing another. The keys the patch
                // didn't touch keep whatever this side has them at, so a
                // desktop edit made before the next push survives to be pushed
                // instead of being written over by the hub's older say. The
                // explicit filter is the only one with side work attached, and
                // a patch that leaves it as it was doesn't redo that work: the
                // redo empties the open suggestion list, which an unrelated
                // phone setting must not.
                for (key, value) in &moved {
                    let took = match key.as_str() {
                        "normalize" => {
                            app.normalize = if value.as_bool().unwrap_or(false) { crate::audio::Normalize::Normal } else { crate::audio::Normalize::Off };
                            app.audio.set_normalize(app.normalize);
                            true
                        }
                        "skipSilence" => {
                            app.skip_silence = value.as_bool().unwrap_or(false);
                            app.audio.set_skip_silence(app.skip_silence);
                            true
                        }
                        "autoplay" => {
                            app.autoplay = value.as_bool().unwrap_or(false);
                            true
                        }
                        "audioQuality" => {
                            app.high_quality = value.as_str() != Some("LOW");
                            app.backend.set_high_quality(app.high_quality);
                            true
                        }
                        "hideExplicit" => {
                            let hide = value.as_bool().unwrap_or(false);
                            let explicit_changed = app.hide_explicit != hide;
                            app.hide_explicit = hide;
                            if explicit_changed {
                                app.set_hide_explicit();
                            }
                            true
                        }
                        _ => false,
                    };
                    // The pushed baseline takes this key alone, so the frame's
                    // own push measures from the hub's say of it — or a patch
                    // here would echo the phone's own set back to it — while
                    // the keys the patch didn't touch keep what the push last
                    // measured, edits included.
                    if took
                        && let Some(before) = app.connect.settings_pushed.as_mut()
                    {
                        match key.as_str() {
                            "normalize" => before.normalize = app.normalize != crate::audio::Normalize::Off,
                            "skipSilence" => before.skip_silence = app.skip_silence,
                            "autoplay" => before.autoplay = app.autoplay,
                            "audioQuality" => before.high_quality = app.high_quality,
                            "hideExplicit" => before.hide_explicit = app.hide_explicit,
                            _ => {}
                        }
                    }
                }
            }
            LinkEvent::Paired { name } => app.connect.on_paired(name),
            LinkEvent::Toast { message } => app.toast(message),
            LinkEvent::RemotePlay { offer, phone, ok } => app.steer_play_answered(offer, &phone, ok),
            LinkEvent::Unreachable => {
                // A phone answers this computer but can't call it: check the
                // firewall and put it right, off the UI thread (the check runs
                // PowerShell on Windows).
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let outcome = crate::firewall::ensure(true);
                    if let Some(msg) = crate::firewall::message(outcome, true)
                        && let Ok(mut note) = FIREWALL_NOTE.lock()
                    {
                        *note = Some(msg.to_owned());
                        // The frame that lands the note may be the last for a
                        // while — a paused player draws nothing new — so the
                        // toast doesn't wait for the next thing that happens.
                        ctx.request_repaint();
                    }
                });
            }
            LinkEvent::Changed => {}
        }
    }

    // What a steering phone reads: the song, where it is, what's lined up. While this
    // computer steers a phone of its own, it says nothing — a phone that is itself
    // steering something mustn't pass the songs on again.
    let hold = app.mix_hold();
    let shown = if app.steered().is_some() { None } else { hold.map(|h| h.track.clone()).or_else(|| app.shown().cloned()) };
    let mirror = PlayerMirror {
        song: shown.clone(),
        playing: app.steered().is_none() && app.playing(),
        // An automix handoff keeps the outgoing song on screen after the audio position
        // has switched to the incoming one, so the phone sees the same song the screen does.
        position: app
            .resume_at
            .unwrap_or_else(|| if hold.is_some() { app.audio.status.outgoing_position() } else { app.audio.status.position_smooth() })
            .as_secs_f64(),
        duration: hold
            .map(|h| h.total as f64)
            .or_else(|| app.audio.status.duration().map(|d| d.as_secs_f64()))
            .or_else(|| shown.as_ref().and_then(|t| t.duration).map(|s| s as f64))
            .unwrap_or(0.0),
        index: app.queue.index.unwrap_or(0),
        up_next: app.queue.index.map(|i| app.queue.tracks.iter().skip(i + 1).take(15).cloned().collect()).unwrap_or_default(),
        liked: shown.as_ref().map(|t| app.liked.contains(&t.id)).unwrap_or(false),
        shuffle: app.queue.shuffled(),
        // The wire's three modes, carried whole: the phone that set repeat-all
        // hears 2 back, not a 1 that would tell it the one song is repeating.
        repeat: match app.queue.repeat {
            Repeat::Off => 0,
            Repeat::One => 1,
            Repeat::All => 2,
        },
        volume: app.audio.volume(),
    };
    app.connect.link.update_player(mirror);

    // The settings that follow onto whatever this computer steers, as the
    // changes they are: a whole snapshot from a frame that hasn't seen a
    // phone's patch yet would write the old value of a key back over it on
    // the way in, so only what moved since the last push goes.
    let now = FollowSettings {
        normalize: app.normalize != crate::audio::Normalize::Off,
        skip_silence: app.skip_silence,
        autoplay: app.autoplay,
        high_quality: app.high_quality,
        hide_explicit: app.hide_explicit,
    };
    let changed = match &app.connect.settings_pushed {
        Some(before) => mochy_link::follow::changed(&mochy_link::follow::values(&now), &mochy_link::follow::values(before)),
        None => mochy_link::follow::values(&now),
    };
    if !changed.is_empty() {
        app.connect.settings_pushed = Some(now);
        app.connect.link.update_settings_changed(&changed);
    }

    // The liked library a mirroring phone takes at each sync, pushed again when it changes.
    let liked: Vec<Track> = app
        .lists
        .get(super::lists::LIKED_MUSIC)
        .map(|o| o.c.tracks.clone())
        .unwrap_or_default();
    let mut mark = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    for track in &liked {
        track.id.hash(&mut mark);
    }
    let mark = mark.finish();
    if app.connect.liked_mark != Some(mark) {
        app.connect.liked_mark = Some(mark);
        app.connect.link.update_library(liked);
    }
}

/// A Mochy phone steered this computer: run what it asked for.
fn apply_link_command(app: &mut App, cmd: LinkCommand) {
    match cmd {
        LinkCommand::Play { mut songs, index, position, from } => {
            if app.jam.locked() || songs.is_empty() {
                return;
            }
            // The wire's place in the song is checked before anything changes: a
            // finite but absurd one can't panic half-way through, after the queue
            // was already adopted and left changed with playback not started.
            let Ok(start) = Duration::try_from_secs_f64(position.max(0.0)) else {
                return;
            };
            let mut safe_index = index.min(songs.len().saturating_sub(1));
            // The phone's selection is new here, so the explicit filter takes it the
            // way the Android companion's LoadQueue does — the row it picked isn't
            // playing here to be exempted, and an all-explicit selection is refused
            // rather than emptied — with the same index shift.
            if app.queue.hide_explicit {
                safe_index = songs.iter().take(safe_index).filter(|t| !t.explicit).count();
                songs.retain(|t| !t.explicit);
                if songs.is_empty() {
                    return;
                }
                safe_index = safe_index.min(songs.len() - 1);
            }
            app.drop_pending_play();
            app.queue.adopt(songs, safe_index, None);
            app.play_current_at(start, true);
            app.toast(format!("Playing from {from}."));
        }
        LinkCommand::Next { songs, from } => {
            let _ = from;
            for song in songs.into_iter().rev() {
                app.apply(super::Action::PlayNext(song));
            }
        }
        LinkCommand::Queue { songs, .. } => {
            for song in songs {
                app.apply(super::Action::Enqueue(song));
            }
        }
        LinkCommand::Jump { index } => {
            if let Some(i) = index.filter(|i| *i >= 0).map(|i| i as usize) {
                app.apply(super::Action::QueueJump(i));
            }
        }
        LinkCommand::Remove { index } => {
            if let Some(i) = index.filter(|i| *i >= 0).map(|i| i as usize) {
                // The song playing stays, the same as on the queue page.
                if Some(i) != app.queue.index {
                    app.apply(super::Action::QueueRemove(i));
                }
            }
        }
        LinkCommand::Control { action, position, value } => control(app, &action, position, value),
    }
}

/// A button pressed on the phone, done to this computer's own player.
fn control(app: &mut App, action: &str, position: Option<f64>, value: Option<serde_json::Value>) {
    match action {
        "toggle" => app.toggle(),
        "play" => {
            if !app.playing() && !app.buffering {
                app.toggle();
            }
        }
        "pause" => {
            if app.playing() {
                app.toggle();
            } else if app.buffering {
                let at = app.resume_at.unwrap_or_else(|| app.audio.status.position());
                app.hold_paused_at(at, true);
            }
        }
        "next" => app.next(),
        "previous" => app.prev(),
        "seek" => {
            // Same bound as /play: a position that can't be a place in any song
            // is ignored, not converted into a panic.
            if let Some(at) = position.filter(|p| *p >= 0.0)
                && let Ok(at) = Duration::try_from_secs_f64(at)
            {
                app.seek_to(at);
            }
        }
        // A phone that says which way it wants the heart only flips it when it isn't that way yet.
        "like" => {
            if let Some(track) = app.shown().cloned() {
                let liked = app.song_is_liked(&track.id);
                if value.as_ref().and_then(|v| v.as_bool()).map_or(true, |wanted| wanted != liked) {
                    app.apply(super::Action::Like(track, !liked));
                }
            }
        }
        "shuffle" => {
            let want = value.as_ref().and_then(|v| v.as_bool()).unwrap_or(!app.queue.shuffled());
            if app.queue.shuffled() != want {
                app.shuffle_toggle();
            }
        }
        // The phone's three repeat modes, all of them this player has: 0 off, 1
        // the one song, 2 the whole queue.
        "repeat" => {
            app.queue.repeat = match value.as_ref().and_then(|v| v.as_i64()) {
                Some(2) => Repeat::All,
                Some(1) => Repeat::One,
                Some(_) => Repeat::Off,
                // A button with no say in it flips between off and the one song.
                None if app.queue.repeat == Repeat::Off => Repeat::One,
                None => Repeat::Off,
            };
        }
        "volume" => {
            if let Some(level) = value.as_ref().and_then(|v| v.as_f64()).filter(|v| (0.0..=1.0).contains(v)) {
                app.audio.set_volume(level as f32);
            }
        }
        "volume_up" => nudge_volume(app, VOLUME_STEP),
        "volume_down" => nudge_volume(app, -VOLUME_STEP),
        // The radio a phone starts from the song playing here.
        "radio" => {
            if let Some(track) = app.shown().cloned() {
                app.apply(super::Action::Radio(track));
            }
        }
        _ => {}
    }
}

fn nudge_volume(app: &mut App, step: f32) {
    app.audio.set_volume((app.audio.volume() + step).clamp(0.0, 1.0));
}

fn apply_command(app: &mut App, cmd: ConnectCommand) {
    match cmd {
        ConnectCommand::Play => {
            if !app.playing() && !app.buffering {
                app.toggle();
            }
        }
        ConnectCommand::Pause => {
            if app.playing() {
                app.toggle();
            } else if app.buffering {
                if app.jam.active() {
                    app.jam.intent = Some(false);
                }
                let at = app.resume_at.unwrap_or_else(|| app.audio.status.position());
                app.hold_paused_at(at, true);
            }
        }
        ConnectCommand::TogglePlayPause => {
            if app.buffering && !app.playing() {
                if app.jam.active() {
                    app.jam.intent = Some(false);
                }
                let at = app.resume_at.unwrap_or_else(|| app.audio.status.position());
                app.hold_paused_at(at, true);
            } else {
                app.toggle();
            }
        }
        ConnectCommand::Stop => {
            if app.jam.locked() {
                if app.playing() {
                    app.toggle();
                } else if app.buffering {
                    app.jam.intent = Some(false);
                    let at = app.resume_at.unwrap_or_else(|| app.audio.status.position());
                    app.hold_paused_at(at, true);
                }
                return;
            }
            if app.jam.active() {
                app.jam.intent = Some(false);
                app.jam.pending_seek = Some(0);
            }
            app.hold_paused_at(Duration::ZERO, true);
        }
        ConnectCommand::Seek(ms) => {
            if app.jam.locked() {
                return;
            }
            app.seek_to(Duration::from_millis(ms.max(0) as u64));
        }
        ConnectCommand::Next => {
            app.next();
        }
        ConnectCommand::Previous => {
            app.prev();
        }
        ConnectCommand::SetVolume(v) => {
            app.audio.set_volume(v.clamp(0.0, 1.0));
        }
        ConnectCommand::SetRepeat(mode) => {
            if app.jam.locked() {
                return;
            }
            app.queue.repeat = match mode.to_ascii_uppercase().as_str() {
                "ONE" => Repeat::One,
                "ALL" => Repeat::All,
                _ => Repeat::Off,
            };
        }
        ConnectCommand::SetShuffle(want) => {
            if app.queue.shuffled() != want {
                app.shuffle_toggle();
            }
        }
        ConnectCommand::LoadQueue { tracks, index, position_ms, play, repeat_mode } => {
            if app.jam.locked() || tracks.is_empty() {
                return;
            }
            let existing: std::collections::HashMap<String, Track> = app
                .queue
                .tracks
                .iter()
                .map(|t| (t.id.clone(), t.clone()))
                .collect();
            let mut songs: Vec<Track> = tracks
                .into_iter()
                .map(|wire| {
                    if let Some(known) = existing.get(&wire.video_id) {
                        known.clone()
                    } else {
                        wire.into_track()
                    }
                })
                .collect();
            let mut safe_index = index.min(songs.len().saturating_sub(1));
            // The phone's queue is a new selection, so the explicit filter takes it as the
            // Replace path takes a played list — the row it picks isn't playing here to
            // be exempted — with the same index shift, and an all-explicit queue is
            // refused rather than emptied.
            if app.queue.hide_explicit {
                safe_index = songs.iter().take(safe_index).filter(|t| !t.explicit).count();
                songs.retain(|t| !t.explicit);
                if songs.is_empty() {
                    app.connect.host.force_resync();
                    return;
                }
                // The count can name a slot past the filtered tail — the row the phone
                // picked was explicit — and adopt doesn't clamp, so the last clean
                // song plays, the way replace clamps its own selection.
                safe_index = safe_index.min(songs.len() - 1);
            }
            app.drop_pending_play();
            // The phone's queue is unrelated to what was playing: the source card that
            // was active belongs to the old queue, and its pill must not toggle this one.
            app.queue_source = None;
            app.queue_list = None;
            app.played_title = None;
            app.queue.adopt(songs, safe_index, None);
            app.connect.host.invalidate_published_window();
            if let Some(mode) = repeat_mode {
                app.queue.repeat = match mode.to_ascii_uppercase().as_str() {
                    "ONE" => Repeat::One,
                    "ALL" => Repeat::All,
                    _ => Repeat::Off,
                };
            }
            let at = Duration::from_millis(position_ms.max(0) as u64);
            if play {
                app.play_current_at(at, true);
            } else {
                app.hold_paused_at(at, false);
            }
        }
        ConnectCommand::UpdateUpcoming { tracks, window_rev } => {
            if app.jam.locked() {
                return;
            }
            let Some(cur_idx) = app.queue.index else { return };
            // The revision check is the cheap one: a stale edit must not pay for cloning
            // the whole queue before it is turned away.
            if published_window_stale(app.connect.host.published_window(), window_rev) {
                app.connect.host.force_resync();
                return;
            }
            let existing: std::collections::HashMap<String, Track> = app
                .queue
                .tracks
                .iter()
                .map(|t| (t.id.clone(), t.clone()))
                .collect();
            let upcoming: Vec<Track> = tracks
                .into_iter()
                .map(|wire| {
                    if let Some(known) = existing.get(&wire.video_id) {
                        known.clone()
                    } else {
                        wire.into_track()
                    }
                })
                .collect();
            // The edit reorders the songs straight in the queue, so their playlist rows
            // are taken out first and put back on their own songs after it.
            let rows = app.queue.rows_snapshot();
            if !apply_upcoming_edit(
                &mut app.queue.tracks,
                cur_idx,
                app.connect.host.published_window(),
                window_rev,
                upcoming,
            ) {
                app.connect.host.force_resync();
                return;
            }
            app.queue.rows_followed(rows);
            app.connect.host.invalidate_published_window();
            // The edit is the new order: shuffle is off by it, and a playlist still
            // loading behind must not shuffle its pages into that order.
            app.queue.shuffle_off();
            // The splice can remove the staged next track: re-check staging now so the
            // gapless decoder doesn't start it before the next frame's own check.
            app.sync_staged();
            app.prefetch_next();
        }
        ConnectCommand::JumpTo { video_id, index, window_rev, position_ms, play } => {
            if app.jam.locked() {
                return;
            }
            // An index-only jump is a position in the queue as the phone last saw it:
            // the revision it was aimed at has to still be the advertised one, or the
            // same index now names a different song. An ID-based lookup finds its own
            // track wherever it landed.
            if video_id.is_empty() && published_window_stale(app.connect.host.published_window(), window_rev) {
                app.connect.host.force_resync();
                return;
            }
            let Some(target_idx) = resolve_jump_target(
                &app.queue.tracks,
                app.connect.host.published_window(),
                &video_id,
                index,
            ) else {
                app.connect.host.force_resync();
                return;
            };
            app.drop_pending_play();
            app.queue.index = Some(target_idx);
            let at = Duration::from_millis(position_ms.max(0) as u64);
            if play {
                app.play_current_at(at, true);
            } else {
                app.hold_paused_at(at, false);
            }
        }
    }
}

/// The revision a phone edited against is no longer the advertised one (or nothing is
/// advertised): the edit cannot be applied without guessing at the queue's state.
fn published_window_stale(window: Option<&PublishedWindow>, expected_rev: Option<u64>) -> bool {
    match window {
        Some(win) => expected_rev != Some(win.revision),
        None => true,
    }
}

/// Returns `true` only when the live desktop queue still matches the span and ordered IDs
/// captured in `win`.
fn window_matches_live(tracks: &[Track], win: &PublishedWindow) -> bool {
    if win.total_len != tracks.len() {
        return false;
    }
    let Some(win_end) = win.start.checked_add(win.len) else {
        return false;
    };
    if win_end > tracks.len() || win.len != win.window_ids.len() {
        return false;
    }
    tracks[win.start..win_end]
        .iter()
        .map(|t| t.id.as_str())
        .eq(win.window_ids.iter().map(String::as_str))
}

/// Applies `UpdateUpcoming` strictly to the upcoming span that was advertised to the phone,
/// preserving any unseen suffix beyond the published window. Requires the echoed `windowRev`
/// to match the current publication and the live queue to match the advertised window.
fn apply_upcoming_edit(
    tracks: &mut Vec<Track>,
    cur_idx: usize,
    window: Option<&PublishedWindow>,
    expected_rev: Option<u64>,
    upcoming: Vec<Track>,
) -> bool {
    let Some(win) = window else { return false };
    if expected_rev != Some(win.revision) {
        return false;
    }
    if win.current_index != Some(cur_idx) || !window_matches_live(tracks, win) {
        return false;
    }
    let cur_id = tracks.get(cur_idx).map(|t| t.id.as_str());
    if cur_id != win.current_id.as_deref() {
        return false;
    }
    let win_end = win.start + win.len;
    if cur_idx < win.start || cur_idx >= win_end {
        return false;
    }
    tracks.splice((cur_idx + 1)..win_end, upcoming);
    true
}

/// Resolves a `JumpTo` request whose optional `wire_index` is in the published queue window's
/// index space. Rejects index-only requests when no published window exists or when the live
/// queue rows have diverged from that window, and rejects requests naming a `video_id` that is
/// no longer present in the queue.
fn resolve_jump_target(
    tracks: &[Track],
    window: Option<&PublishedWindow>,
    video_id: &str,
    wire_index: Option<usize>,
) -> Option<usize> {
    let Some(win) = window else {
        if video_id.is_empty() {
            return None;
        }
        return tracks.iter().position(|t| t.id == video_id);
    };
    let win_start = win.start.min(tracks.len());
    let win_end = (win.start + win.len).min(tracks.len());
    let mapped = wire_index.and_then(|rel| {
        let abs = win_start.checked_add(rel)?;
        (abs < win_end).then_some(abs)
    });

    if video_id.is_empty() {
        return window_matches_live(tracks, win).then_some(mapped).flatten();
    }
    if let Some(abs) = mapped
        && tracks[abs].id == video_id
    {
        return Some(abs);
    }
    // Search within the advertised window first, then the full queue if the track shifted.
    tracks[win_start..win_end]
        .iter()
        .position(|t| t.id == video_id)
        .map(|rel| win_start + rel)
        .or_else(|| tracks.iter().position(|t| t.id == video_id))
}

/// Settings › Connect (LAN Remote) page.
// ------------------------------------------------------------------ the page

/// Settings › Devices: Mochy Link's device integration, with the BitChord
/// Android companion beside it.
pub fn page(app: &mut App, ui: &mut Ui) {
    let avail = ui.available_width();
    let w = avail.min(720.0);

    ui.horizontal(|ui| {
        ui.add_space(((avail - w) / 2.0).max(0.0));
        ui.vertical(|ui| {
            ui.set_width(w);
            if !app.connect.device_name_synced {
                // One name for everything: what the Android companion already had
                // set for it, or the link's own.
                let android_name = app.connect.host.snapshot().device_name;
                let shown = if android_name.trim().is_empty() { app.connect.link.name() } else { android_name };
                app.connect.device_name_draft = shown;
                app.connect.device_name_synced = true;
            }
            match app.connect.sub.clone() {
                DevicesSub::Main => render_main(app, ui),
                DevicesSub::Add => {
                    if back_button(ui, "dev-back", "Device integration") {
                        app.connect.link.close_pairing();
                        app.connect.reset_sub();
                    }
                    render_add(app, ui);
                }
                DevicesSub::Detail(dev_id) => {
                    if back_button(ui, "dev-back", "Device integration") {
                        app.connect.reset_sub();
                    }
                    render_detail(app, ui, &dev_id);
                }
                DevicesSub::AndroidDetail(client_id) => {
                    if back_button(ui, "dev-back", "Device integration") {
                        app.connect.reset_sub();
                    }
                    render_android_detail(app, ui, &client_id);
                }
            }
        });
    });
}

fn render_main(app: &mut App, ui: &mut Ui) {
    page_title(ui, "Device integration");

    // The hero card at the top: the laptop, the link and the phone.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 130.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 28.0, theme::glass(0.08));
    draw_hero_graphic(painter, pos2(rect.center().x - 75.0, rect.top() + 24.0));
    let title = "Connect your phone here (Experimental)";
    let g = painter.layout_no_wrap(title.to_owned(), theme::bold(16.5), theme::text());
    let pos = pos2(rect.center().x - g.size().x / 2.0, rect.bottom() - 30.0 - g.size().y / 2.0);
    painter.galley(pos, g, theme::text());
    ui.add_space(8.0);

    // One list of everything paired with this computer: the Mochy phones it steers
    // and is steered by, and the BitChord Android companion's clients.
    let state = app.connect.link.state();
    let snap = app.connect.host.snapshot();
    let steering = state.remote.as_ref().map(|r| r.id.clone());
    if !state.devices.is_empty() || !snap.paired_clients.is_empty() {
        section_label_devices(ui, "my cool device");
        card_group(ui, |ui| {
            let mut divider_before = false;
            for dev in &state.devices {
                if divider_before {
                    row_divider(ui);
                }
                divider_before = true;
                let steered = steering.as_deref() == Some(dev.id.as_str());
                let mut open_detail = false;
                let mut flip_control = false;
                device_row(
                    ui,
                    egui::Id::new(("dev-row", &dev.id)),
                    dev,
                    steered,
                    &mut open_detail,
                    &mut flip_control,
                );
                if open_detail {
                    app.connect.sub = DevicesSub::Detail(dev.id.clone());
                    app.connect.confirm_unlink = None;
                }
                if flip_control {
                    if steered {
                        app.connect.link.remote_stop();
                    } else {
                        app.connect.link.remote_start_async(&dev.id);
                    }
                }
            }
            for client in &snap.paired_clients {
                if divider_before {
                    row_divider(ui);
                }
                divider_before = true;
                let live = snap.connected_clients.iter().find(|c| c.client_id == client.client_id);
                let mut open_detail = false;
                android_client_row(ui, egui::Id::new(("dev-android", client.client_id.clone())), client, live, &mut open_detail);
                if open_detail {
                    app.connect.sub = DevicesSub::AndroidDetail(client.client_id.clone());
                    app.connect.confirm_unlink = None;
                }
            }
        });
    }

    let add_clicked = wide_button(ui, egui::Id::new("dev-open-add"), "plus", "Add more devices here");
    ui.add_space(4.0);
    if add_clicked {
        app.connect.sub = DevicesSub::Add;
        app.connect.pair_note = None;
        app.connect.link.open_pairing();
    }

    if let Some((msg, err)) = app.connect.pair_note.clone() {
        ui.add_space(8.0);
        let color = if err { RED } else { GREEN };
        ui.label(RichText::new(msg).font(theme::regular(12.5)).color(color));
    }

    // This computer, all of it: one name for every end, the Android companion's
    // switch, and whether its song files are offered to phones.
    section_label_devices(ui, tr!("ui-options"));
    settings_card(ui, |ui| {
        let link_name = app.connect.link.name();
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("settings-this-computer")).font(theme::semibold(13.5)).color(theme::text()));
            ui.add_space(6.0);
            input_box(ui, &mut app.connect.device_name_draft, &link_name, 40, ui.available_width() - 150.0);
            let changed = app.connect.device_name_draft.trim() != link_name.trim()
                || app.connect.device_name_draft.trim() != snap.device_name.trim()
                // A name Mochy couldn't write out is still owed to it: Save
                // stays up, so the fix is a click and not a different name
                // first.
                || app.connect.device_name_owed;
            if action_pill(ui, egui::Id::new("dev-name-save"), tr!("settings-save"), false, changed).clicked() && changed {
                let name = app.connect.device_name_draft.trim().to_owned();
                match app.connect.host.set_device_name(&name) {
                    // The host's own saved name is what both integrations then
                    // go by, so an emptied box takes its default on both ends
                    // rather than this computer answering to nothing. A name
                    // the link couldn't write out says so instead of a yes —
                    // it only holds until this run does.
                    Ok(saved) => {
                        app.connect.device_name_draft = saved.clone();
                        if app.connect.link.update_self(Some(saved), None) {
                            app.connect.device_name_owed = false;
                            app.toast("Updated device name.");
                        } else {
                            app.connect.device_name_owed = true;
                        }
                    }
                    Err(err) => app.toast(format!("Failed to save PC name: {err}")),
                }
            }
        });
        ui.add_space(6.0);
        divider(ui);
        let status_line = if let Some(err) = &snap.last_error {
            format!("Error: {err}")
        } else if !snap.enabled {
            "Remote control is disabled.".to_owned()
        } else if snap.running {
            let host = snap.primary_address().unwrap_or("0.0.0.0");
            let mdns = if snap.mdns_active { "mDNS active" } else { "manual IP only" };
            format!("Listening on {host}:{} · {mdns}", snap.port)
        } else {
            "Starting server…".to_owned()
        };
        let mut enabled = snap.enabled;
        toggle_row_with_note(
            ui,
            egui::Id::new("connect-toggle"),
            Some("link"),
            "BitChord Android remote control",
            &status_line,
            &mut enabled,
        );
        if enabled != snap.enabled {
            match app.connect.host.set_enabled(enabled, &app.backend) {
                Ok(()) => {
                    let next = app.connect.host.snapshot();
                    if !next.pin.is_empty() {
                        app.connect.pin_input = next.pin;
                    }
                }
                Err(err) => app.toast(format!("Could not save Connect setting: {err}")),
            }
        }
        divider(ui);
        let mut share = app.connect.link.share_local_files();
        toggle_row(ui, egui::Id::new("dev-share-local"), Some("music"), "Share local files", &mut share);
        if share != app.connect.link.share_local_files() {
            // The hub says its own failure out loud; the switch shows what the
            // store holds now, which is the share as it is for this run.
            app.connect.link.update_self(None, Some(share));
        }
        ui.add_space(6.0);
    });
}

fn render_add(app: &mut App, ui: &mut Ui) {
    page_title(ui, "Add a device");
    let state = app.connect.link.state();

    // The pairing code with its barcode.
    let pairing = state.pairing.clone();
    let (block_h, has_code) = match &pairing {
        Some(p) => {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 170.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 26.0, theme::glass(0.08));
            let inner = rect.shrink2(vec2(20.0, 18.0));
            painter.text(
                pos2(inner.left(), inner.top()),
                egui::Align2::LEFT_TOP,
                "Enter this code on your other device",
                theme::regular(12.5),
                theme::text_dim(),
            );
            let code = if p.code.len() == 6 { format!("{} {}", &p.code[..3], &p.code[3..]) } else { p.code.clone() };
            let g = painter.layout_no_wrap(code, theme::bold(38.0), theme::text());
            let pos = pos2(rect.center().x - g.size().x / 2.0, inner.top() + 26.0);
            painter.galley(pos, g, theme::text());
            draw_barcode(
                painter,
                Rect::from_center_size(pos2(rect.center().x, pos.y + 52.0), vec2(240.0, 26.0)),
                &p.code,
            );
            let caption = match &p.address {
                Some(ip) => format!("{}  ·  {}:{}", p.name, ip, p.port),
                None => format!("{}  ·  port {}", p.name, p.port),
            };
            painter.text(
                pos2(rect.center().x, pos.y + 96.0),
                egui::Align2::CENTER_TOP,
                caption,
                theme::regular(11.0),
                theme::text_faint(),
            );
            (170.0, true)
        }
        None => {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::hover());
            ui.painter().rect_filled(rect, 26.0, theme::glass(0.08));
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Opening pairing window...",
                theme::regular(13.5),
                theme::text_dim(),
            );
            (64.0, false)
        }
    };
    let _ = block_h;

    ui.add_space(14.0);
    // Looking for devices on your Wi-Fi, with the three pulsing dots.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 22.0, theme::glass(0.08));
    painter.text(
        pos2(rect.left() + 18.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "Looking for devices on your Wi-Fi",
        theme::bold(13.5),
        theme::text(),
    );
    let now = ui.input(|i| i.time) as f32;
    for k in 0..3 {
        let phase = ((now / 1.2) + k as f32 * 0.333).fract();
        let alpha = if phase < 0.33 { 0.92 } else { 0.25 };
        painter.circle_filled(
            pos2(rect.right() - 58.0 + k as f32 * 11.0, rect.center().y),
            3.0,
            theme::with_alpha(theme::text(), alpha),
        );
    }
    ui.ctx().request_repaint_after(Duration::from_millis(80));

    // Discovered nearby peers in pairing mode.
    ui.add_space(10.0);
    for (idx, peer) in state.nearby.iter().enumerate() {
        let code_entry = app.connect.peer_codes.entry(peer.id.clone()).or_default();
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 62.0), Sense::hover());
        let hover = theme::anim_bool(ui.ctx(), egui::Id::new(("dev-peer", idx)), resp.hovered(), 0.12);
        ui.painter().rect_filled(rect, 22.0, theme::glass(0.05 + 0.05 * hover));
        light_badge(ui, pos2(rect.left() + 29.0, rect.center().y), "swap");
        let name_g = ui.painter().layout_no_wrap(peer.name.clone(), theme::bold(14.0), theme::text());
        ui.painter().galley(pos2(rect.left() + 54.0, rect.center().y - name_g.size().y - 2.0), name_g, theme::text());
        let host_g = ui.painter().layout_no_wrap(format!("{}:{}", peer.host, peer.port), theme::regular(11.5), theme::text_dim());
        ui.painter().galley(pos2(rect.left() + 54.0, rect.center().y + 3.0), host_g, theme::text_dim());
        let field = Rect::from_min_max(
            pos2(rect.right() - 300.0, rect.center().y - 18.0),
            pos2(rect.right() - 160.0, rect.center().y + 18.0),
        );
        let mut sub = false;
        text_field(ui, egui::Id::new(("dev-peer-code", idx)), code_entry, "6-digit code", 6, field, &mut sub);
        let pair_btn = Rect::from_min_max(pos2(rect.right() - 140.0, rect.center().y - 21.0), pos2(rect.right() - 16.0, rect.center().y + 21.0));
        let code_now = code_entry.clone();
        if sub || action_pill_at(ui, egui::Id::new(("dev-peer-pair", idx)), pair_btn, "Pair", false, true).clicked() {
            if code_now.len() == 6 {
                app.connect.pair_note = Some((format!("Pairing with {}...", peer.name), false));
                app.connect.link.pair(Some(peer.id.clone()), None, code_now);
            }
        }
        ui.add_space(8.0);
    }

    // Link by address, for a Wi-Fi that hides devices from each other.
    let toggled = text_link(ui, egui::Id::new("dev-toggle-addr"), if app.connect.show_address_form { "Hide manual address" } else { "Link by IP address instead" });
    if toggled {
        app.connect.show_address_form = !app.connect.show_address_form;
        // A hotspot's gateway is the phone itself, and mDNS often stays quiet on
        // the AP side, so the form opens with it ready to go.
        if app.connect.show_address_form && app.connect.manual_addr.trim().is_empty() {
            if let Some(gw) = state.gateway.clone() {
                app.connect.manual_addr = format!("{gw}:{}", mochy_link::PAIR_PORT);
            }
        }
    }
    if app.connect.show_address_form {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
        let addr = Rect::from_min_max(pos2(rect.left(), rect.top() + 6.0), pos2(rect.right() - 240.0, rect.bottom() - 6.0));
        let code = Rect::from_min_max(pos2(addr.right() + 8.0, addr.top()), pos2(addr.right() + 118.0, addr.bottom()));
        let go = Rect::from_min_max(pos2(code.right() + 8.0, code.top()), pos2(rect.right(), code.bottom()));
        let mut sub1 = false;
        let mut sub2 = false;
        text_field(ui, egui::Id::new("dev-manual-addr"), &mut app.connect.manual_addr, "192.168.1.42:47802", 64, addr, &mut sub1);
        text_field(ui, egui::Id::new("dev-manual-code"), &mut app.connect.manual_code, "Code", 6, code, &mut sub2);
        if sub1 || sub2 || action_pill_at(ui, egui::Id::new("dev-manual-go"), go, "Link", false, true).clicked() {
            let address = app.connect.manual_addr.trim().to_owned();
            let code = app.connect.manual_code.trim().to_owned();
            if address.is_empty() || code.len() != 6 {
                app.connect.pair_note = Some(("Enter both the device's address and 6-digit code.".into(), true));
            } else {
                app.connect.pair_note = Some((format!("Connecting to {address}..."), false));
                app.connect.link.pair(None, Some(address), code);
            }
        }
    }

    if let Some((msg, err)) = app.connect.pair_note.clone() {
        ui.add_space(10.0);
        let color = if err { RED } else { theme::text_dim() };
        ui.label(RichText::new(msg).font(theme::regular(12.5)).color(color));
    }
    let _ = has_code;

    // The other pairing: BitChord Android's PIN and QR, in the same dress.
    let snap = app.connect.host.snapshot();
    section_label_devices(ui, "BitChord Android");
    if !snap.enabled {
        settings_card(ui, |ui| {
            ui.add_space(10.0);
            ui.label(
                RichText::new("Remote control from the BitChord Android app is off. Turn on \"BitChord Android remote control\" in Options to pair one.")
                    .font(theme::regular(13.0))
                    .color(theme::text_dim()),
            );
            ui.add_space(10.0);
        });
        return;
    }
    settings_card(ui, |ui| {
        ui.add_space(12.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - 168.0).max(240.0));
                ui.label(
                    RichText::new("Open BitChord Android → Settings → Connect (LAN Remote) or Player → Audio Output → BitChord PC, then enter this PIN.")
                        .font(theme::regular(13.0))
                        .color(theme::text_dim()),
                );
                ui.add_space(10.0);
                ui.label(
                    RichText::new("PAIRING PIN (SAVED ACROSS RESTARTS)")
                        .font(theme::semibold(11.0))
                        .color(theme::text_faint()),
                );
                ui.add_space(2.0);
                let spaced_pin = format_pin_display(&snap.pin);
                ui.label(RichText::new(spaced_pin).font(theme::bold(28.0)).color(theme::text()));
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    input_box(ui, &mut app.connect.pin_input, "4–6 digit PIN", 6, 120.0);
                    let dirty = app.connect.pin_input.trim() != snap.pin;
                    if pill(ui, tr!("settings-save"), None, dirty).clicked() {
                        let raw = app.connect.pin_input.clone();
                        match app.connect.host.set_custom_pin(&raw) {
                            Ok(saved) => {
                                app.connect.pin_input = saved;
                                app.connect.pin_feedback = Some(("Saved custom PIN".to_owned(), true));
                            }
                            Err(msg) => {
                                app.connect.pin_feedback = Some((msg, false));
                            }
                        }
                    }
                    if pill(ui, "Random", None, false).clicked() {
                        match app.connect.host.regenerate_pin() {
                            Ok(next) => {
                                app.connect.pin_input = next;
                                app.connect.pin_feedback = Some(("Generated new saved PIN".to_owned(), true));
                            }
                            Err(msg) => {
                                app.connect.pin_feedback = Some((msg, false));
                            }
                        }
                    }
                });

                if let Some((msg, ok)) = &app.connect.pin_feedback {
                    ui.add_space(4.0);
                    let color = if *ok { GREEN } else { RED };
                    ui.label(RichText::new(msg).font(theme::regular(12.0)).color(color));
                }

                ui.add_space(10.0);
                ui.label(
                    RichText::new("Manual address (LAN / Tailscale):")
                        .font(theme::regular(12.5))
                        .color(theme::text_dim()),
                );
                ui.add_space(4.0);
                if snap.addresses.is_empty() {
                    ui.label(
                        RichText::new(format!("No LAN IP detected (port {})", snap.port))
                            .font(theme::regular(13.0))
                            .color(theme::text_dim()),
                    );
                } else {
                    for addr in &snap.addresses {
                        let full = format!("{addr}:{}", snap.port);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&full).font(theme::semibold(13.5)).color(theme::text()));
                            if pill(ui, tr!("settings-copy"), Some(icon::COPY), false).clicked() {
                                ui.ctx().copy_text(full);
                                app.toast("Copied address");
                            }
                        });
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if let Some(link) = snap.pairing_link()
                        && pill(ui, "Copy pairing link", Some(icon::LINK), true).clicked()
                    {
                        ui.ctx().copy_text(link);
                        app.toast("Copied pairing link");
                    }
                    if pill(ui, "Refresh IPs", None, false).clicked() {
                        app.connect.host.refresh_addresses();
                    }
                });
            });

            if let Some(link) = snap.pairing_link() {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    draw_qr_card(ui, &mut app.connect.qr_cache, &link, 144.0);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Pairing QR")
                            .font(theme::regular(11.5))
                            .color(theme::text_faint()),
                    );
                });
            }
        });
        ui.add_space(12.0);
    });
}

fn render_detail(app: &mut App, ui: &mut Ui, dev_id: &str) {
    let state = app.connect.link.state();
    let Some(dev) = state.devices.iter().find(|d| d.id == dev_id).cloned() else {
        app.connect.reset_sub();
        return;
    };
    let steering = state.remote.as_ref().is_some_and(|r| r.id == dev.id);

    // The head: the device in a circle, its name, and whether it's around.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 100.0), Sense::hover());
    let painter = ui.painter();
    let center = pos2(rect.center().x, rect.top() + 34.0);
    painter.circle_filled(center, 28.0, theme::glass(0.08));
    link_icon(ui, pos2(center.x, center.y), "swap", 24.0, theme::text());
    let name_g = painter.layout_no_wrap(dev.name.clone(), theme::bold(20.0), theme::text());
    painter.galley(pos2(rect.center().x - name_g.size().x / 2.0, center.y + 34.0), name_g, theme::text());
    let status_line = match (&dev.live, &dev.host) {
        (true, Some(h)) => format!("Live · {h}"),
        (true, None) => "Live on Wi-Fi".to_owned(),
        (false, _) => "Offline".to_owned(),
    };
    painter.text(
        pos2(rect.center().x, rect.top() + 88.0),
        egui::Align2::CENTER_TOP,
        status_line,
        theme::regular(13.0),
        if dev.live { GREEN } else { theme::text_dim() },
    );
    ui.add_space(6.0);

    // Control playback / Sync library now.
    ui.horizontal(|ui| {
        let ctrl_label = if steering { "Stop controlling" } else { "Control playback" };
        if action_pill(ui, egui::Id::new("devd-ctrl"), ctrl_label, false, !steering).clicked() {
            if steering {
                app.connect.link.remote_stop();
            } else {
                app.connect.link.remote_start_async(&dev.id);
            }
        }
        if action_pill(ui, egui::Id::new("devd-sync"), "Sync library", false, false).clicked() {
            app.connect.link.sync_now(&dev.id);
            app.toast(format!("Syncing library with {}...", dev.name));
        }
    });

    if let Some(sync) = &dev.sync {
        ui.add_space(4.0);
        let line = sync.message.clone().unwrap_or_else(|| format!("Sync: {}", sync.phase));
        ui.label(RichText::new(line).font(theme::regular(12.0)).color(theme::text_dim()));
    }

    // The permissions, one switch each.
    section_label_devices(ui, "Permissions");
    settings_card(ui, |ui| {
        let mut rc = dev.remote_control;
        let mut ac = dev.auto_control;
        let mut ml = dev.mirror_library;
        let mut sl = dev.stream_local;
        ui.add_space(6.0);
        toggle_row(ui, egui::Id::new("devd-rc"), Some("play"), "Remote control", &mut rc);
        row_divider(ui);
        toggle_row(ui, egui::Id::new("devd-ac"), Some("sparkles"), "Auto-control when nearby", &mut ac);
        row_divider(ui);
        toggle_row(ui, egui::Id::new("devd-ml"), Some("library"), "Mirror library & playlists", &mut ml);
        row_divider(ui);
        toggle_row(ui, egui::Id::new("devd-sl"), Some("music"), "Stream local audio files", &mut sl);
        ui.add_space(6.0);
        if rc != dev.remote_control {
            app.connect.link.update_device(&dev.id, serde_json::json!({ "remoteControl": rc }));
        }
        if ac != dev.auto_control {
            app.connect.link.update_device(&dev.id, serde_json::json!({ "autoControl": ac }));
        }
        if ml != dev.mirror_library {
            app.connect.link.update_device(&dev.id, serde_json::json!({ "mirrorLibrary": ml }));
        }
        if sl != dev.stream_local {
            app.connect.link.update_device(&dev.id, serde_json::json!({ "streamLocal": sl }));
        }
    });

    section_label_devices(ui, "Danger zone");
    settings_card(ui, |ui| {
        ui.add_space(6.0);
        if app.connect.confirm_unlink.as_deref() == Some(dev.id.as_str()) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Unlink {}?", dev.name)).font(theme::semibold(13.5)).color(theme::text()));
                if action_pill(ui, egui::Id::new("devd-unlink-cancel"), "Cancel", false, false).clicked() {
                    app.connect.confirm_unlink = None;
                }
                if action_pill(ui, egui::Id::new("devd-unlink-yes"), "Unlink", true, false).clicked() {
                    app.connect.link.unlink(&dev.id);
                    app.connect.reset_sub();
                    app.toast(format!("Unlinked {}.", dev.name));
                }
            });
        } else if action_pill(ui, egui::Id::new("devd-unlink-ask"), "Unlink device", true, false).clicked() {
            app.connect.confirm_unlink = Some(dev.id.clone());
        }
        ui.add_space(6.0);
    });
}

fn render_android_detail(app: &mut App, ui: &mut Ui, client_id: &str) {
    let snap = app.connect.host.snapshot();
    let Some(client) = snap.paired_clients.iter().find(|c| c.client_id == client_id).cloned() else {
        app.connect.reset_sub();
        return;
    };
    let live = snap.connected_clients.iter().find(|c| c.client_id == client_id);

    // The head: the phone in a circle, its name, and whether it's around.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 100.0), Sense::hover());
    let painter = ui.painter();
    let center = pos2(rect.center().x, rect.top() + 34.0);
    painter.circle_filled(center, 28.0, theme::glass(0.08));
    link_icon(ui, pos2(center.x, center.y), "phone", 24.0, theme::text());
    let name_g = painter.layout_no_wrap(client.client_name.clone(), theme::bold(20.0), theme::text());
    painter.galley(pos2(rect.center().x - name_g.size().x / 2.0, center.y + 34.0), name_g, theme::text());
    let (status_line, status_color) = match live {
        Some(active) => (format!("Connected · {}", active.remote_address), GREEN),
        None => ("Paired · offline".to_owned(), theme::text_dim()),
    };
    painter.text(
        pos2(rect.center().x, rect.top() + 88.0),
        egui::Align2::CENTER_TOP,
        status_line,
        theme::regular(13.0),
        status_color,
    );
    ui.add_space(6.0);

    // The danger zone, the same as a phone's.
    section_label_devices(ui, "Danger zone");
    settings_card(ui, |ui| {
        ui.add_space(6.0);
        if app.connect.confirm_unlink.as_deref() == Some(client_id) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Unlink {}?", client.client_name)).font(theme::semibold(13.5)).color(theme::text()));
                if action_pill(ui, egui::Id::new("and-unlink-cancel"), "Cancel", false, false).clicked() {
                    app.connect.confirm_unlink = None;
                }
                if action_pill(ui, egui::Id::new("and-unlink-yes"), "Unlink", true, false).clicked() {
                    match app.connect.host.revoke_client(client_id) {
                        Ok(()) => app.toast("Unpaired device"),
                        Err(err) => app.toast(format!("Disconnected device, but failed to save unpair: {err}")),
                    }
                    app.connect.reset_sub();
                }
            });
        } else if action_pill(ui, egui::Id::new("and-unlink-ask"), "Unlink device", true, false).clicked() {
            app.connect.confirm_unlink = Some(client_id.to_owned());
        }
        ui.add_space(6.0);
    });
}

// ------------------------------------------------------------------ drawing helpers

/// Mochy's section heading: a small bold line above a card.
fn section_label_devices(ui: &mut Ui, label: &str) {
    ui.add_space(18.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    ui.painter().text(pos2(rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, label, theme::bold(12.5), theme::text_dim());
    ui.add_space(8.0);
}

fn page_title(ui: &mut Ui, title: &str) {
    ui.add_space(14.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    ui.painter().text(pos2(rect.left(), rect.center().y), egui::Align2::LEFT_CENTER, title, theme::bold(26.0), theme::text());
    ui.add_space(4.0);
}

fn back_button(ui: &mut Ui, salt: &str, label: &str) -> bool {
    let id = egui::Id::new((salt, "back"));
    let (rect, resp) = ui.allocate_exact_size(vec2(150.0, 30.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(rect, 15.0, theme::glass(0.07 + 0.08 * hover));
    link_icon(ui, pos2(rect.left() + 16.0, rect.center().y), "arrowLeft", 14.0, theme::text());
    let g = painter.layout_no_wrap(label.to_owned(), theme::bold(13.0), theme::text());
    painter.galley(pos2(rect.left() + 30.0, rect.center().y - g.size().y / 2.0), g, theme::text());
    ui.add_space(14.0);
    resp.clicked()
}

/// One of the BitChord Android companion's clients in the shared device list:
/// the same badge, name and status line as a phone's row, with the chevron
/// opening its own page.
fn android_client_row(ui: &mut Ui, id: egui::Id, client: &crate::connect::PairedClient, live: Option<&crate::connect::ConnectedClient>, open_detail: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(rect, 20.0, theme::glass(0.04 * hover));
    let mid = rect.center().y;

    light_badge(ui, pos2(rect.left() + 31.0, mid), "phone");

    let name_g = painter.layout_no_wrap(client.client_name.clone(), theme::bold(14.0), theme::text());
    painter.galley(pos2(rect.left() + 60.0, mid - name_g.size().y - 2.0), name_g, theme::text());
    let status = match live {
        Some(active) => format!("Connected · {}", active.remote_address),
        None => "Paired · offline".to_owned(),
    };
    let dot_color = if live.is_some() { GREEN } else { theme::text_faint() };
    let status_g = painter.layout_no_wrap(status, theme::regular(12.0), theme::text_dim());
    painter.circle_filled(pos2(rect.left() + 64.0, mid + 13.0), 3.5, dot_color);
    painter.galley(pos2(rect.left() + 74.0, mid + 3.0), status_g, theme::text_dim());

    let chev = action_pill_circle_at(ui, id.with("det"), pos2(rect.right() - 26.0, mid));
    if chev.clicked() || resp.clicked() {
        *open_detail = true;
    }
}

/// One paired device: its badge, name, status line, control pill and a chevron
/// that opens it.
fn device_row(
    ui: &mut Ui,
    id: egui::Id,
    dev: &DeviceView,
    steered: bool,
    open_detail: &mut bool,
    flip_control: &mut bool,
) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(rect, 20.0, theme::glass(0.04 * hover));
    let mid = rect.center().y;

    light_badge(ui, pos2(rect.left() + 31.0, mid), if dev.kind == "desktop" { "expand" } else { "swap" });

    let name_g = painter.layout_no_wrap(dev.name.clone(), theme::bold(14.0), theme::text());
    painter.galley(pos2(rect.left() + 60.0, mid - name_g.size().y - 2.0), name_g, theme::text());
    let status = if dev.live {
        if dev.file_count > 0 {
            format!("Live · {} files", dev.file_count)
        } else {
            "Live on Wi-Fi".to_owned()
        }
    } else {
        "Offline".to_owned()
    };
    let dot_color = if dev.live { GREEN } else { theme::text_faint() };
    let status_g = painter.layout_no_wrap(status, theme::regular(12.0), theme::text_dim());
    painter.circle_filled(pos2(rect.left() + 64.0, mid + 13.0), 3.5, dot_color);
    painter.galley(pos2(rect.left() + 74.0, mid + 3.0), status_g, theme::text_dim());

    // The control pill: filled while this computer steers that device.
    let ctrl = Rect::from_min_max(pos2(rect.right() - 128.0, mid - 16.0), pos2(rect.right() - 46.0, mid + 16.0));
    let ctrl_resp = action_pill_at(ui, id.with("ctrl"), ctrl, if steered { "Controlling" } else { "Control" }, false, steered);
    if ctrl_resp.clicked() && dev.live && dev.remote_control {
        *flip_control = true;
    }

    let chev = action_pill_circle_at(ui, id.with("det"), pos2(rect.right() - 26.0, mid));
    if chev.clicked() {
        *open_detail = true;
    }
}

/// The wide "Add more devices here" button.
fn wide_button(ui: &mut Ui, id: egui::Id, icon_name: &'static str, label: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(rect, 22.0, theme::glass(0.04 + 0.06 * hover));
    painter.rect_stroke(rect, 22.0, egui::Stroke::new(1.25, theme::glass(0.18 + 0.14 * hover)), egui::StrokeKind::Middle);
    let g = painter.layout_no_wrap(label.to_owned(), theme::bold(14.0), theme::text());
    let run = 16.0 + 9.0 + g.size().x;
    let start = rect.center().x - run / 2.0;
    link_icon(ui, pos2(start + 8.0, rect.center().y), icon_name, 16.0, theme::text());
    painter.galley(pos2(start + 25.0, rect.center().y - g.size().y / 2.0), g, theme::text());
    resp.clicked()
}

/// Mochy's light badge: a pale disc with a dark glyph.
fn light_badge(ui: &Ui, center: Pos2, icon_name: &'static str) {
    ui.painter().circle_filled(center, 17.0, BADGE_BG);
    link_icon(ui, center, icon_name, 16.0, BADGE_INK);
}

/// Mochy's action pill, in a given rect: `solid` fills it, `danger` reddens it.
fn action_pill_at(ui: &mut Ui, id: egui::Id, rect: Rect, label: &str, danger: bool, solid: bool) -> egui::Response {
    let resp = ui.allocate_rect(rect, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    // The press bounces it down a little, the way Mochy's pills do.
    let press = theme::anim_bool(ui.ctx(), id.with("p"), !resp.is_pointer_button_down_on() || !resp.contains_pointer(), 0.1);
    let scale = 1.02 - 0.06 * (1.0 - press);
    let painter = ui.painter();
    let r = Rect::from_center_size(rect.center(), vec2(rect.width() * scale, rect.height() * scale));
    let (bg, fg) = if solid {
        (theme::with_alpha(theme::text(), 0.92 + 0.08 * hover), theme::on_text())
    } else if danger {
        (Color32::from_rgba_premultiplied(255, 89, 89, ((0.14 + 0.08 * hover) * 255.0) as u8), RED)
    } else {
        (theme::glass(0.09 + 0.08 * hover), theme::text())
    };
    painter.rect_filled(r, r.height() / 2.0, bg);
    let g = painter.layout_no_wrap(label.to_owned(), theme::bold(13.0), fg);
    painter.galley(pos2(r.center().x - g.size().x / 2.0, r.center().y - g.size().y / 2.0), g, fg);
    resp
}

fn action_pill(ui: &mut Ui, id: egui::Id, label: &str, danger: bool, solid: bool) -> egui::Response {
    let w = 14.0 + label.len() as f32 * 7.5 + 18.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 40.0), Sense::click());
    let _ = resp;
    let rect = Rect::from_min_max(pos2(rect.left(), rect.center().y - 19.0), pos2(rect.left() + w, rect.center().y + 19.0));
    action_pill_at(ui, id, rect, label, danger, solid)
}

/// The little round chevron button that opens a device's own page.
fn action_pill_circle_at(ui: &mut Ui, id: egui::Id, center: Pos2) -> egui::Response {
    let rect = Rect::from_center_size(center, vec2(30.0, 30.0));
    let resp = ui.allocate_rect(rect, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    ui.painter().rect_filled(rect, 15.0, theme::glass(0.06 * hover));
    link_icon(ui, center, "chevron", 14.0, theme::text_dim());
    resp
}

/// A text link, like Mochy's "Link by IP address instead".
fn text_link(ui: &mut Ui, id: egui::Id, label: &str) -> bool {
    let g = ui.painter().layout_no_wrap(label.to_owned(), theme::bold(13.0), theme::text());
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 8.0, 30.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let color = theme::with_alpha(theme::text(), 0.62 + 0.38 * hover);
    ui.painter().galley(pos2(rect.left() + 4.0, rect.center().y - g.size().y / 2.0), g, color);
    resp.clicked()
}

/// One of Mochy's permission rows: a badge, a title and the switch.
fn toggle_row(ui: &mut Ui, id: egui::Id, icon_name: Option<&'static str>, title: &str, on: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(rect, 20.0, theme::glass(0.05 * hover));
    let mut left = rect.left() + 14.0;
    if let Some(name) = icon_name {
        light_badge(ui, pos2(left + 17.0, rect.center().y), name);
        left += 47.0;
    }
    let g = painter.layout_no_wrap(title.to_owned(), theme::bold(14.0), theme::text());
    painter.galley(pos2(left, rect.center().y - g.size().y / 2.0), g, theme::text());
    if resp.clicked() {
        *on = !*on;
    }
    switch(ui, id, *on, pos2(rect.right() - 36.0, rect.center().y));
}

/// A toggle row with a second line of note under the title.
fn toggle_row_with_note(ui: &mut Ui, id: egui::Id, icon_name: Option<&'static str>, title: &str, note: &str, on: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(rect, 20.0, theme::glass(0.05 * hover));
    let mut left = rect.left() + 14.0;
    if let Some(name) = icon_name {
        light_badge(ui, pos2(left + 17.0, rect.center().y), name);
        left += 47.0;
    }
    let g = painter.layout_no_wrap(title.to_owned(), theme::bold(14.0), theme::text());
    painter.galley(pos2(left, rect.top() + 14.0), g, theme::text());
    let note_g = painter.layout_no_wrap(note.to_owned(), theme::regular(11.5), theme::text_dim());
    painter.galley(pos2(left, rect.top() + 34.0), note_g, theme::text_dim());
    if resp.clicked() {
        *on = !*on;
    }
    switch(ui, id, *on, pos2(rect.right() - 36.0, rect.center().y));
}

/// Mochy's switch: 44 by 26, the knob slides over 0.26s.
fn switch(ui: &mut Ui, id: egui::Id, on: bool, center: Pos2) {
    let t = theme::anim_bool(ui.ctx(), id.with("s"), on, 0.26);
    let lerp = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    let track = Color32::from_rgb(lerp(58, 245), lerp(58, 245), lerp(60, 247));
    let knob = Color32::from_rgb(lerp(255, 10), lerp(255, 10), lerp(255, 12));
    let rect = Rect::from_center_size(center, vec2(44.0, 26.0));
    let painter = ui.painter();
    painter.rect_filled(rect, 13.0, track);
    let thumb = pos2(rect.left() + 3.0 + 18.0 * t + 10.0, center.y);
    painter.circle_filled(thumb, 10.0, knob);
    painter.circle_filled(thumb + vec2(0.0, 1.0), 10.0, Color32::from_black_alpha(12));
}

/// The row divider inside a card: a hairline that keeps the card's own side padding.
fn row_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
    let inner = Rect::from_min_max(pos2(rect.left() + 16.0, rect.center().y), pos2(rect.right() - 16.0, rect.center().y + 0.5));
    ui.painter().rect_filled(inner, 0.0, theme::glass(0.05));
}

fn card_group(ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 0.0), Sense::hover());
    let _ = rect;
    egui::Frame::new()
        .fill(theme::glass(0.05))
        .corner_radius(26)
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            body(ui);
        });
}

/// One of Mochy's own icons, as a white mask tinted to `color`.
pub(crate) fn link_icon(ui: &Ui, center: Pos2, name: &'static str, size: f32, color: Color32) {
    let id = egui::Id::new(("mochy-link-icon", name));
    let tex = ui.ctx().data(|d| d.get_temp::<Option<egui::TextureHandle>>(id)).flatten();
    let tex = match tex {
        Some(tex) => tex,
        None => {
            let bytes: &'static [u8] = match name {
                "swap" => include_bytes!("../../assets/linkicons/swap.png"),
                "expand" => include_bytes!("../../assets/linkicons/expand.png"),
                "phone" => include_bytes!("../../assets/linkicons/phone.png"),
                "plus" => include_bytes!("../../assets/linkicons/plus.png"),
                "chevron" => include_bytes!("../../assets/linkicons/chevron.png"),
                "music" => include_bytes!("../../assets/linkicons/music.png"),
                "play" => include_bytes!("../../assets/linkicons/play.png"),
                "sparkles" => include_bytes!("../../assets/linkicons/sparkles.png"),
                "library" => include_bytes!("../../assets/linkicons/library.png"),
                "link" => include_bytes!("../../assets/linkicons/link.png"),
                "volume" => include_bytes!("../../assets/linkicons/volume.png"),
                "check" => include_bytes!("../../assets/linkicons/check.png"),
                "arrowLeft" => include_bytes!("../../assets/linkicons/arrowLeft.png"),
                _ => include_bytes!("../../assets/linkicons/swap.png"),
            };
            let image = image::load_from_memory(bytes).unwrap_or_else(|_| panic!("link icon {name}"));
            let size_px = [image.width() as usize, image.height() as usize];
            let pixels = image.to_rgba8();
            let tex = ui.ctx().load_texture(format!("mochy-link-{name}"), egui::ColorImage::from_rgba_unmultiplied(size_px, &pixels), egui::TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(id, Some(tex.clone())));
            tex
        }
    };
    let rect = Rect::from_center_size(center, vec2(size, size));
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    ui.painter().image(tex.id(), rect, uv, color);
}

/// The laptop, wave and phone drawing in the hero card.
fn draw_hero_graphic(painter: &egui::Painter, at: Pos2) {
    let cy = at.y + 29.0;
    let lx = at.x + 12.0;
    let ink = theme::with_alpha(theme::text(), 0.88);
    // Laptop screen + base.
    painter.rect_stroke(Rect::from_min_size(pos2(lx, cy - 18.0), vec2(48.0, 30.0)), 5.0, egui::Stroke::new(2.0, ink), egui::StrokeKind::Middle);
    painter.rect_filled(Rect::from_min_size(pos2(lx - 6.0, cy + 14.0), vec2(60.0, 3.5)), 1.75, ink);
    // The link dots between devices.
    for k in 0..3 {
        let dx = lx + 64.0 + k as f32 * 10.0;
        painter.rect_filled(Rect::from_min_size(pos2(dx, cy - 2.0), vec2(4.0, 4.0)), 2.0, theme::with_alpha(theme::text(), 0.45 + 0.2 * k as f32));
    }
    // The phone silhouette.
    let px = lx + 104.0;
    painter.rect_stroke(Rect::from_min_size(pos2(px, cy - 21.0), vec2(26.0, 42.0)), 6.0, egui::Stroke::new(2.0, theme::with_alpha(theme::text(), 0.92)), egui::StrokeKind::Middle);
    painter.rect_filled(Rect::from_min_size(pos2(px + 9.0, cy + 15.0), vec2(8.0, 2.0)), 1.0, theme::with_alpha(theme::text(), 0.6));
}

/// A barcode strip worked out from the 6 digit pairing code, so the same code always draws the same bars.
fn draw_barcode(painter: &egui::Painter, rect: Rect, code: &str) {
    let mut seed: u32 = 0x811c9dc5;
    for b in code.bytes() {
        seed ^= b as u32;
        seed = seed.wrapping_mul(0x01000193);
    }
    let mut x = rect.left();
    let end = rect.right();
    let ink = theme::with_alpha(theme::text(), 0.85);
    while x < end - 2.0 {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let w = (1.5 + (seed % 3) as f32 * 1.4).min(end - x);
        let gap = 2.0 + ((seed >> 4) % 3) as f32 * 1.3;
        painter.rect_filled(Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height())), 1.0, ink);
        x += w + gap;
    }
}

/// A small text field inside `rect`: Mochy's code entries and manual address.
fn text_field(ui: &mut Ui, id: egui::Id, text: &mut String, hint: &str, limit: usize, rect: Rect, submitted: &mut bool) {
    let _ = id;
    // A code field keeps only its digits, before the editor borrows the text.
    if hint.contains("code") || hint == "Code" {
        let clean: String = text.chars().filter(|c| c.is_ascii_digit()).take(limit).collect();
        *text = clean;
    }
    let field = egui::TextEdit::singleline(text)
        .hint_text(RichText::new(hint).color(theme::text_faint()))
        .font(theme::regular(13.5))
        .char_limit(limit)
        .frame(egui::Frame::new().fill(theme::glass(0.08)).corner_radius(rect.height() / 2.0).inner_margin(egui::Margin::symmetric(14, 0)))
        .align(egui::Align2::CENTER_CENTER)
        .clip_text(true)
        .desired_width(rect.width() - 6.0);
    let resp = ui.put(rect, field);
    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        *submitted = true;
    }
}

fn input_box(ui: &mut Ui, text: &mut String, hint: &str, limit: usize, width: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
    ui.painter().rect_filled(rect, 9.0, theme::glass(0.08));
    let inner = rect.shrink2(vec2(10.0, 4.0));
    ui.put(
        inner,
        egui::TextEdit::singleline(text)
            .hint_text(RichText::new(hint).color(theme::text_faint()))
            .font(theme::regular(13.5))
            .char_limit(limit)
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER)
            .desired_width(inner.width()),
    );
}

fn draw_qr_card(ui: &mut Ui, cache: &mut Option<(String, usize, Vec<bool>)>, data: &str, size: f32) {
    let need_build = cache.as_ref().is_none_or(|(s, _, _)| s != data);
    if need_build {
        if let Ok(code) = qrcode::QrCode::new(data.as_bytes()) {
            let w = code.width();
            let bits: Vec<bool> = code
                .to_colors()
                .into_iter()
                .map(|c| matches!(c, qrcode::Color::Dark))
                .collect();
            *cache = Some((data.to_owned(), w, bits));
        } else {
            *cache = None;
        }
    }

    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), Color32::WHITE);

    if let Some((_, modules, bits)) = cache.as_ref()
        && *modules > 0
    {
        let pad = 10.0;
        let inner = rect.shrink(pad);
        let cell = inner.width() / (*modules as f32);
        for row in 0..*modules {
            for col in 0..*modules {
                if bits[row * *modules + col] {
                    let min = pos2(inner.left() + col as f32 * cell, inner.top() + row as f32 * cell);
                    let max = pos2(min.x + cell + 0.35, min.y + cell + 0.35);
                    painter.rect_filled(Rect::from_min_max(min, max), 0.0, Color32::BLACK);
                }
            }
        }
    }
}

fn format_pin_display(pin: &str) -> String {
    if pin.len() == 6 {
        format!("{} {}", &pin[..3], &pin[3..])
    } else if pin.is_empty() {
        "—".to_owned()
    } else {
        pin.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_tracks(ids: &[&str]) -> Vec<Track> {
        ids.iter()
            .map(|id| Track { id: (*id).to_owned(), title: (*id).to_owned(), ..Track::default() })
            .collect()
    }

    fn mk_window(tracks: &[Track], start: usize, len: usize, cur: usize, rev: u64) -> PublishedWindow {
        let end = (start + len).min(tracks.len());
        PublishedWindow {
            revision: rev,
            start,
            len: end - start,
            total_len: tracks.len(),
            current_index: Some(cur),
            current_id: tracks.get(cur).map(|t| t.id.clone()),
            window_ids: tracks[start..end].iter().map(|t| t.id.clone()).collect(),
        }
    }

    #[test]
    fn jump_resolves_published_window_indices_and_duplicates() {
        let tracks = mk_tracks(&["a", "b", "c", "b", "d", "b"]);
        // Published window is desktop rows 1..6 (["b", "c", "b", "d", "b"]) containing three "b"s.
        let win = mk_window(&tracks, 1, 5, 2, 1);
        // Selecting the 2nd and 3rd "b" inside the window by relative index resolves to their exact slots.
        assert_eq!(resolve_jump_target(&tracks, Some(&win), "b", Some(2)), Some(3));
        assert_eq!(resolve_jump_target(&tracks, Some(&win), "b", Some(4)), Some(5));
        assert_eq!(resolve_jump_target(&tracks, Some(&win), "", Some(3)), Some(4));
    }

    #[test]
    fn jump_rejects_missing_named_track() {
        let tracks = mk_tracks(&["c", "d"]);
        let win = mk_window(&tracks, 0, 2, 0, 1);
        assert_eq!(resolve_jump_target(&tracks, Some(&win), "b", Some(1)), None);
    }

    #[test]
    fn jump_rejects_index_only_without_window_or_after_reorder_but_keeps_named_lookup() {
        let tracks = mk_tracks(&["x", "y", "z"]);
        assert_eq!(resolve_jump_target(&tracks, None, "", Some(1)), None);
        assert_eq!(resolve_jump_target(&tracks, None, "y", Some(0)), Some(1));

        let win = mk_window(&tracks, 0, 3, 0, 4);
        let reordered = mk_tracks(&["x", "z", "y"]);
        assert_eq!(resolve_jump_target(&reordered, Some(&win), "", Some(1)), None);
        assert_eq!(resolve_jump_target(&reordered, Some(&win), "y", Some(1)), Some(2));
    }

    #[test]
    fn upcoming_edit_requires_matching_revision_even_on_full_queue() {
        let mut tracks = mk_tracks(&["a", "b", "c"]);
        let win = mk_window(&tracks, 0, 3, 0, 5);
        assert!(!apply_upcoming_edit(&mut tracks, 0, Some(&win), None, mk_tracks(&["c"])));
        assert!(!apply_upcoming_edit(&mut tracks, 0, Some(&win), Some(4), mk_tracks(&["c"])));
        assert!(apply_upcoming_edit(&mut tracks, 0, Some(&win), Some(5), mk_tracks(&["c"])));
        let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c"]);
    }

    #[test]
    fn upcoming_edit_preserves_unseen_suffix_and_validates_window() {
        let mut tracks = mk_tracks(&["t0", "t1", "t2", "t3", "t4", "t5"]);
        // Advertised window only showed rows 0..4 (["t0", "t1", "t2", "t3"]); t4..t5 are unseen.
        let win = mk_window(&tracks, 0, 4, 0, 7);

        // Unversioned edit on a windowed/truncated queue must be rejected.
        assert!(!apply_upcoming_edit(&mut tracks, 0, Some(&win), None, mk_tracks(&["t1", "t3"])));
        // Mismatched revision must be rejected.
        assert!(!apply_upcoming_edit(&mut tracks, 0, Some(&win), Some(6), mk_tracks(&["t1", "t3"])));

        // Local drag moving unseen "t5" into row 1 while keeping length/current track unchanged must be rejected.
        let mut reordered = tracks.clone();
        let moved = reordered.remove(5);
        reordered.insert(1, moved);
        assert!(!apply_upcoming_edit(&mut reordered, 0, Some(&win), Some(7), mk_tracks(&["t1", "t3"])));

        // Matching revision on unchanged live window splices strictly rows 1..4, preserving t4..t5.
        assert!(apply_upcoming_edit(&mut tracks, 0, Some(&win), Some(7), mk_tracks(&["t1", "t3"])));
        let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["t0", "t1", "t3", "t4", "t5"]);

        // Applying again with the now-stale window must fail so the host resyncs instead of
        // overwriting the unseen suffix.
        assert!(!apply_upcoming_edit(&mut tracks, 0, Some(&win), Some(7), mk_tracks(&["t1"])));
    }

    #[test]
    fn upcoming_edit_rejects_changed_current_row_even_with_duplicate_id() {
        let mut tracks = mk_tracks(&["a", "a", "b", "c"]);
        let win = mk_window(&tracks, 0, 4, 0, 2);
        // Current row shifted from 0 to 1 (both have ID "a"): must reject instead of inserting duplicate.
        assert!(!apply_upcoming_edit(&mut tracks, 1, Some(&win), Some(2), mk_tracks(&["a", "b"])));
    }
}
