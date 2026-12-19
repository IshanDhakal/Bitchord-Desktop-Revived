//! The devices page and per-frame bridge for both device integrations: Mochy
//! Link (a Mochy phone pairs with this computer, they steer each other, swap
//! likes and stream each other's files) and BitChord LAN Connect (the BitChord
//! Android companion), drawn the way Mochy's device integration is.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use egui::{Color32, Pos2, Rect, RichText, Sense, Ui, pos2, vec2};

use super::pages::{divider, settings_card};
use super::widgets::pill;
use super::{App, Repeat};
use crate::connect::{
    ConnectAddon, ConnectControl, ConnectDevice, ConnectEvent, ConnectLoad, ConnectManager,
    ConnectQueue, ConnectState, ConnectTrack, PairingStatus, QUEUE_AHEAD, QUEUE_BEHIND, REPEAT_ALL,
    REPEAT_OFF, REPEAT_ONE, SessionMessage, is_portable,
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
}

/// How many phone commands one frame applies before leaving the rest queued: a phone
/// flooding controls must not hold local input and rendering hostage behind its backlog.
const COMMANDS_PER_FRAME: usize = 8;

/// In-flight remote request sent to a BitChord Connect phone.
#[derive(Clone, Debug)]
enum PendingHandoff {
    /// Handing speaker ownership to `peer` (either from desktop or from `prev_phone`).
    Transfer {
        peer: String,
        was_playing_desktop: bool,
        prev_phone: Option<String>,
        prev_mochy: bool,
        expected_id: Option<String>,
        expected_position_ms: i64,
        started_at: Instant,
    },
    /// Picking a new track/list on a phone that already owns playback (`remote_peer`).
    Pick {
        peer: String,
        expected_id: Option<String>,
    },
}

/// A newer pick made while a previous Load still awaits its reply. It is sent only once
/// that reply settles (or replaces it after an unplayable error), so an older reply can
/// never cancel the replacement.
#[derive(Clone, Debug)]
struct QueuedLoad {
    load: ConnectLoad,
    expected_id: Option<String>,
    playing: bool,
}

/// Local playback that must start before its source phone is released on take-back.
struct PendingTakeback {
    source: String,
    generation: u64,
    was_playing: bool,
    started_at: Instant,
}

/// A playing Load from a phone: report failure if local playback cannot start.
struct PendingIncoming {
    peer: String,
    generation: u64,
    started_at: Instant,
}

/// How long an unconfirmed transfer waits for the destination phone before rolling back.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long an optimistic Play/Pause toggle stands in before the phone's next `State`.
const PLAY_INTENT_GRACE: Duration = Duration::from_millis(1500);

/// Maximum portable tracks sent in a single `Load` frame (well under Ktor's 2 MiB frame limit).
const MAX_LOAD_TRACKS: usize = 500;

pub struct ConnectUi {
    pub manager: ConnectManager,
    /// The Mochy Link hub, always running so a phone finds this computer whenever they share a Wi-Fi.
    pub link: std::sync::Arc<mochy_link::LinkHub>,
    sub: DevicesSub,
    device_name_draft: String,
    device_name_synced: bool,
    /// A name the Android manager saved but Mochy couldn't write out: Save stays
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
    phone_name_draft: String,
    phone_name_synced: bool,
    /// The BitChord Android phone that handed its queue to this desktop (`Load`).
    serving_for: Option<String>,
    /// The BitChord Android phone this desktop handed playback to (`transfer_to_phone`).
    remote_peer: Option<String>,
    /// Pending handoff or remote pick, so rejection/disconnect recovers cleanly.
    pending_handoff: Option<PendingHandoff>,
    /// Optimistic play/pause state sent to a remote phone so rapid double-toggles don't repeat.
    pending_play_intent: Option<(String, bool, Instant)>,
    /// Target Mochy phone ID when initiating a switch from Connect; Connect is released
    /// only once that Mochy target exposes its remote view.
    release_on_mochy_accept: Option<String>,
    /// Start index in `app.queue.tracks` of the last `Queue` window published to phones.
    window_start: usize,
    last_state: Option<ConnectState>,
    last_state_at: Option<Instant>,
    last_queue_key: Option<String>,
    force_resync: bool,
    last_autoplay: Option<bool>,
    connect_liked_ids: Option<HashSet<String>>,
    /// Phone favorite edits waiting for a busy local write to settle.
    deferred_favorites: HashMap<String, bool>,
    /// One queued replacement Load per phone, serialized behind the in-flight one.
    queued_loads: HashMap<String, QueuedLoad>,
    pending_takeback: Option<PendingTakeback>,
    pending_incoming: Option<PendingIncoming>,
    /// The liked library as it last went to the link, pushed again when it changes.
    liked_mark: Option<u64>,
}

impl ConnectUi {
    pub fn new(backend: &crate::backend::Backend) -> Self {
        let mut manager = ConnectManager::new(backend.data_dir().to_owned(), backend.wake_arc());
        manager.start(backend);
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
            manager,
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
            phone_name_draft: String::new(),
            phone_name_synced: false,
            serving_for: None,
            remote_peer: None,
            pending_handoff: None,
            pending_play_intent: None,
            release_on_mochy_accept: None,
            window_start: 0,
            last_state: None,
            last_state_at: None,
            last_queue_key: None,
            force_resync: false,
            last_autoplay: None,
            connect_liked_ids: None,
            deferred_favorites: HashMap::new(),
            queued_loads: HashMap::new(),
            pending_takeback: None,
            pending_incoming: None,
            liked_mark: None,
        }
    }

    pub fn active_remote_name(&self) -> Option<String> {
        self.manager
            .snapshot()
            .devices
            .into_iter()
            .find(|d| d.connected)
            .map(|d| d.name)
    }

    pub fn remote_peer_id(&self) -> Option<&str> {
        self.remote_peer.as_deref()
    }

    /// A transfer from Mochy isn't committed yet, so Mochy stays the visible steering source.
    pub(crate) fn transfer_from_mochy(&self) -> bool {
        matches!(
            self.pending_handoff,
            Some(PendingHandoff::Transfer {
                prev_mochy: true,
                ..
            })
        )
    }

    pub fn on_open_phone_page(&mut self) {
        self.phone_name_synced = false;
        self.manager.rescan();
    }

    /// Defers releasing the active Connect phone until `mochy_peer` exposes its remote view.
    pub fn defer_release_for_mochy(&mut self, mochy_peer: &str) {
        if self.remote_peer.is_some() {
            self.release_on_mochy_accept = Some(mochy_peer.to_owned());
        }
    }

    fn set_pending_handoff(&mut self, next: Option<PendingHandoff>) {
        match &next {
            Some(PendingHandoff::Transfer {
                peer,
                expected_id,
                expected_position_ms,
                started_at,
                ..
            }) => {
                self.manager.watch_transfer(
                    peer,
                    expected_id.as_deref(),
                    *expected_position_ms,
                    *started_at,
                    *started_at + TRANSFER_TIMEOUT,
                );
            }
            _ => {
                self.manager.clear_transfer_watch();
            }
        }
        self.pending_handoff = next;
    }

    fn take_pending_handoff(&mut self) -> Option<PendingHandoff> {
        self.manager.clear_transfer_watch();
        self.pending_handoff.take()
    }

    /// Releases any active BitChord Connect remote phone without importing playback locally.
    pub fn release_remote_phone(&mut self) {
        self.release_on_mochy_accept = None;
        self.pending_play_intent = None;
        self.queued_loads.clear();
        self.pending_takeback = None;
        self.pending_incoming = None;
        if let Some(PendingHandoff::Transfer { prev_phone: Some(prev), .. }) =
            self.take_pending_handoff()
        {
            self.manager.send(&prev, SessionMessage::Release { stop: true });
        }
        if let Some(id) = self.remote_peer.take() {
            self.manager.send(&id, SessionMessage::Release { stop: true });
            self.force_resync = true;
        }
    }

    pub(super) fn note_remote_play_intent(&mut self, peer_id: &str, want_playing: bool) {
        self.pending_play_intent = Some((peer_id.to_owned(), want_playing, Instant::now()));
    }

    pub(super) fn effective_remote_playing(&self, peer_id: &str, reported: bool) -> bool {
        if let Some((id, wanted, at)) = &self.pending_play_intent
            && id == peer_id
            && at.elapsed() <= PLAY_INTENT_GRACE
        {
            *wanted
        } else {
            reported
        }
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
    // Bounded event drain per frame so a burst of messages never stalls rendering.
    let events = app.connect.manager.take_events(COMMANDS_PER_FRAME);
    for event in events {
        handle_connect_event(app, event);
    }
    if app.connect.manager.has_pending_events() {
        ctx.request_repaint();
    }

    flush_deferred_favorites(app);

    if !app.connect.manager.has_connected() {
        let should_resume = matches!(
            app.connect.take_pending_handoff(),
            Some(PendingHandoff::Transfer { was_playing_desktop: true, .. })
        );
        app.connect.last_state = None;
        app.connect.last_state_at = None;
        app.connect.last_queue_key = None;
        app.connect.serving_for = None;
        app.connect.remote_peer = None;
        app.connect.pending_play_intent = None;
        app.connect.release_on_mochy_accept = None;
        app.connect.queued_loads.clear();
        app.connect.pending_takeback = None;
        app.connect.pending_incoming = None;
        app.end_steer_now();
        if should_resume && !app.playing() && !app.buffering {
            app.toggle();
        }
        return;
    }

    check_pending_local_handoffs(app);

    // Only apply the fallback connectivity check after queued events (including `Disconnected`)
    // have been drained so pending-handoff recovery is never silently discarded.
    if !app.connect.manager.has_pending_events()
        && let Some(peer) = app.connect.remote_peer.clone()
        && !app.connect.manager.is_connected(&peer)
    {
        recover_handoff_failure(app, &peer, true);
    }

    check_pending_pick(app);

    // Enforce the transfer confirmation deadline independently of `has_pending_events()` so an
    // unrelated event backlog cannot extend the deadline. On-time confirmations recorded by the
    // manager before the deadline still count when the destination is still connected.
    if let Some(PendingHandoff::Transfer {
        peer,
        started_at,
        ..
    }) = app.connect.pending_handoff.clone()
    {
        if try_commit_transfer(app, &peer) {
            // committed: the destination's live session confirmed it
        } else if started_at.elapsed() >= TRANSFER_TIMEOUT {
            if refresh_queued_transfer(app, &peer) {
                log::info!("connect: sending queued replacement Load to {peer}");
            } else {
                let name = peer_name(app, &peer);
                log::warn!("connect: transfer to {peer} timed out after {TRANSFER_TIMEOUT:?}");
                app.connect.queued_loads.remove(&peer);
                app.connect
                    .manager
                    .send(&peer, SessionMessage::Release { stop: true });
                recover_handoff_failure(app, &peer, false);
                app.connect.force_resync = true;
                app.toast(format!("Didn't hear back from {name}."));
            }
        }
    }

    publish_connect_playback(app);
    sync_connect_favorites_and_autoplay(app);

    if app.playing()
        || app.buffering
        || app.connect.remote_peer.is_some()
        || app.connect.pending_handoff.is_some()
    {
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

fn tick_link(app: &mut App, ctx: &egui::Context) {
    // Close Mochy Link pairing whenever the Add view is no longer on screen
    // (e.g., Settings sheet dismissed, tab switched, or navigated away).
    if matches!(app.connect.sub, DevicesSub::Add) {
        let on_devices_tab = app.settings_open
            && app.settings_tab == super::pages::SettingsTab::Devices;
        let on_connect_page = matches!(app.page, super::Page::Connect);
        if !on_devices_tab && !on_connect_page {
            app.connect.link.close_pairing();
            app.connect.sub = DevicesSub::Main;
        }
    }
    // If a Mochy Link handoff was initiated while Connect was active, release Connect
    // only now that the addressed Mochy target has accepted and exposed its remote view.
    if let Some(target) = app.connect.release_on_mochy_accept.as_deref()
        && app.connect.link.remote_view().is_some_and(|v| v.id == target)
    {
        app.connect.release_remote_phone();
    }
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
            LinkEvent::RemotePlay { offer, phone, ok } => {
                app.steer_play_answered(offer, &phone, ok);
            }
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
            app.queue_source = None;
            app.queue_list = None;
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

fn handle_connect_event(app: &mut App, event: ConnectEvent) {
    match event {
        ConnectEvent::Connected { id } => {
            app.connect.force_resync = true;
            // Sync current autoplay to the newly connected phone without dropping any pending
            // desktop change that hasn't been broadcast to existing phones yet.
            app.connect.manager.send(
                &id,
                SessionMessage::Control(ConnectControl {
                    action: "autoplay".to_owned(),
                    autoplay: Some(app.autoplay),
                    ..ConnectControl::default()
                }),
            );
            if app.connect.last_autoplay.is_none() {
                app.connect.last_autoplay = Some(app.autoplay);
            }
            if app.connect.connect_liked_ids.is_none() {
                app.connect.connect_liked_ids = current_liked_ids(app);
            }
        }
        ConnectEvent::Paired { name } => {
            app.toast(format!("Paired with {name}."));
        }
        ConnectEvent::Disconnected { id } => {
            if app.connect.serving_for.as_deref() == Some(id.as_str()) {
                app.connect.serving_for = None;
            }
            if app.connect.pending_incoming.as_ref().is_some_and(|p| p.peer == id) {
                app.connect.pending_incoming = None;
            }
            if app.connect.pending_takeback.as_ref().is_some_and(|p| p.source == id) {
                app.connect.pending_takeback = None;
            }
            app.connect.queued_loads.remove(&id);
            if app.connect.pending_play_intent.as_ref().is_some_and(|(p, _, _)| p == &id) {
                app.connect.pending_play_intent = None;
            }
            recover_handoff_failure(app, &id, true);
        }
        ConnectEvent::Message {
            from,
            session_id,
            message,
            received_at,
        } => {
            // Re-verify session authority at UI application time so events already queued
            // before Forget, disconnect, disable, or re-pair cannot mutate playback or likes.
            if !app.connect.manager.is_session_current(&from, session_id) {
                return;
            }
            match message {
                SessionMessage::State(st) => {
                    if let Some((peer, wanted, _)) = &app.connect.pending_play_intent
                        && peer == &from
                        && (st.playing && !st.buffering) == *wanted
                    {
                        app.connect.pending_play_intent = None;
                    }
                    if st.active && !st.buffering {
                        let pick_ok = matches!(
                            &app.connect.pending_handoff,
                            Some(PendingHandoff::Pick { peer, expected_id })
                                if peer == &from
                                    && expected_id
                                        .as_ref()
                                        .is_none_or(|exp| st.track.as_ref().is_some_and(|t| t.id == *exp))
                        );
                        let transfer_here = matches!(
                            &app.connect.pending_handoff,
                            Some(PendingHandoff::Transfer { peer, .. }) if peer == &from
                        );
                        if pick_ok {
                            app.connect.set_pending_handoff(None);
                            flush_queued_load(app, &from);
                        } else if transfer_here {
                            let _ = received_at;
                            try_commit_transfer(app, &from);
                        }
                    }
                }
                SessionMessage::Load(load) => apply_load(app, &from, load),
                SessionMessage::Control(ctrl) => apply_control(app, &from, ctrl),
                SessionMessage::Queue(q) => apply_phone_queue(app, &from, q),
                SessionMessage::Release { stop } => {
                    if app.connect.serving_for.as_deref() == Some(from.as_str()) {
                        app.connect.serving_for = None;
                        if stop {
                            pause_local_playback(app);
                        }
                        app.connect.force_resync = true;
                    }
                }
                SessionMessage::Favorite { id, liked } => {
                    apply_phone_favorite(app, id, liked);
                }
                SessionMessage::AddonsRequest {} => {
                    let addons = local_connect_addons(app);
                    app.connect
                        .manager
                        .send(&from, SessionMessage::Addons { addons });
                }
                SessionMessage::Error { code, .. } => {
                    if code == "unplayable" && app.connect.remote_peer.as_deref() == Some(from.as_str()) {
                        // Loads are serialized per phone, so an error belongs to the one
                        // in-flight Load. Promote a replacement instead of cancelling it.
                        enum K { Transfer, Pick, None }
                        let kind = match &app.connect.pending_handoff {
                            Some(PendingHandoff::Transfer { peer, .. }) if peer == &from => K::Transfer,
                            Some(PendingHandoff::Pick { peer, .. }) if peer == &from => K::Pick,
                            _ => K::None,
                        };
                        let promoted = match kind {
                            K::Transfer => refresh_queued_transfer(app, &from),
                            K::Pick => refresh_queued_pick(app, &from),
                            K::None => false,
                        };
                        if !promoted {
                            app.connect.queued_loads.remove(&from);
                            recover_handoff_failure(app, &from, false);
                            app.connect.force_resync = true;
                            let name = peer_name(app, &from);
                            app.toast(format!("That track can't play on {name}."));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn recover_handoff_failure(app: &mut App, peer_id: &str, disconnected: bool) {
    match app.connect.pending_handoff.clone() {
        Some(PendingHandoff::Pick { peer, .. }) if peer == peer_id && !disconnected => {
            // A replacement pick on an already-active phone failed: keep steering that phone.
            app.connect.set_pending_handoff(None);
            return;
        }
        Some(PendingHandoff::Transfer {
            peer,
            was_playing_desktop,
            prev_phone,
            prev_mochy,
            ..
        }) if peer == peer_id => {
            app.connect.set_pending_handoff(None);
            app.connect.queued_loads.remove(peer_id);
            if app
                .connect
                .pending_play_intent
                .as_ref()
                .is_some_and(|(p, _, _)| p == peer_id)
            {
                app.connect.pending_play_intent = None;
            }
            if prev_mochy {
                // Mochy steering was kept alive until acceptance; just drop the Connect target.
                if app.connect.remote_peer.as_deref() == Some(peer_id) {
                    app.connect.remote_peer = None;
                }
                return;
            }
            if let Some(prev) = prev_phone.filter(|p| app.connect.manager.is_connected(p)) {
                app.connect.remote_peer = Some(prev);
                return;
            }
            if app.connect.remote_peer.as_deref() == Some(peer_id) {
                app.connect.remote_peer = None;
            }
            app.end_steer_now();
            if was_playing_desktop && !app.playing() && !app.buffering {
                app.toggle();
            }
            return;
        }
        _ => {}
    }
    if disconnected && app.connect.remote_peer.as_deref() == Some(peer_id) {
        app.connect.remote_peer = None;
        app.end_steer_now();
    }
}

/// Commits a transfer only when the destination's current live session is the one that
/// confirmed it, and sends the source release from the same manager-checked path.
fn try_commit_transfer(app: &mut App, peer: &str) -> bool {
    let Some(PendingHandoff::Transfer {
        peer: dest,
        prev_phone,
        prev_mochy,
        ..
    }) = app.connect.pending_handoff.clone()
    else {
        return false;
    };
    if dest != peer || !app.connect.manager.transfer_confirmed(peer) {
        return false;
    }
    if let Some(prev) = prev_phone.filter(|p| app.connect.manager.is_connected(p))
        && !app.connect.manager.release_after_transfer(&prev, peer)
    {
        return false;
    }
    app.connect.take_pending_handoff();
    if prev_mochy {
        // The destination confirmed, so Mochy steering can end now.
        app.connect.link.remote_stop();
    }
    app.connect.remote_peer = Some(peer.to_owned());
    app.connect.force_resync = true;
    flush_queued_load(app, peer);
    true
}

/// Sends the newest pick queued behind a settled Load as the next in-flight Pick.
fn flush_queued_load(app: &mut App, peer: &str) -> bool {
    let Some(q) = app.connect.queued_loads.remove(peer) else {
        return false;
    };
    if !app.connect.manager.is_connected(peer) {
        return false;
    }
    app.connect.set_pending_handoff(Some(PendingHandoff::Pick {
        peer: peer.to_owned(),
        expected_id: q.expected_id,
    }));
    app.connect.manager.send(peer, SessionMessage::Load(q.load));
    app.connect.note_remote_play_intent(peer, q.playing);
    true
}

/// Replaces a failed Transfer's Load with the queued pick while keeping the same source.
fn refresh_queued_transfer(app: &mut App, peer: &str) -> bool {
    let Some(PendingHandoff::Transfer {
        was_playing_desktop,
        prev_phone,
        prev_mochy,
        ..
    }) = app.connect.pending_handoff.clone()
    else {
        return false;
    };
    let Some(q) = app.connect.queued_loads.remove(peer) else {
        return false;
    };
    if !app.connect.manager.is_connected(peer) {
        return false;
    }
    let expected_position_ms = q.load.position_ms;
    app.connect.set_pending_handoff(Some(PendingHandoff::Transfer {
        peer: peer.to_owned(),
        was_playing_desktop,
        prev_phone,
        prev_mochy,
        expected_id: q.expected_id,
        expected_position_ms,
        started_at: Instant::now(),
    }));
    app.connect.manager.send(peer, SessionMessage::Load(q.load));
    app.connect.note_remote_play_intent(peer, q.playing);
    true
}

fn refresh_queued_pick(app: &mut App, peer: &str) -> bool {
    let Some(q) = app.connect.queued_loads.remove(peer) else {
        return false;
    };
    if !app.connect.manager.is_connected(peer) {
        return false;
    }
    app.connect.set_pending_handoff(Some(PendingHandoff::Pick {
        peer: peer.to_owned(),
        expected_id: q.expected_id,
    }));
    app.connect.manager.send(peer, SessionMessage::Load(q.load));
    app.connect.note_remote_play_intent(peer, q.playing);
    true
}

/// Clears a Pick once the phone's live state shows the picked track actually started.
fn check_pending_pick(app: &mut App) {
    let Some(PendingHandoff::Pick { peer, expected_id }) = app.connect.pending_handoff.clone() else {
        return;
    };
    if !app.connect.manager.is_connected(&peer) {
        return;
    }
    let ready = app.connect.manager.device(&peer).and_then(|d| d.state).is_some_and(|s| {
        s.active
            && !s.buffering
            && expected_id
                .as_ref()
                .is_none_or(|exp| s.track.as_ref().is_some_and(|t| t.id == *exp))
    });
    if ready {
        app.connect.set_pending_handoff(None);
        app.connect.force_resync = true;
        flush_queued_load(app, &peer);
    }
}

fn apply_phone_favorite(app: &mut App, id: String, liked: bool) {
    if !is_portable(&id) || !app.logged_in {
        return;
    }
    if app.ratings.writing(&id) {
        app.connect.deferred_favorites.insert(id, liked);
        return;
    }
    let track = app
        .queue
        .tracks
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .unwrap_or_else(|| Track {
            id: id.clone(),
            ..Track::default()
        });
    app.apply(super::Action::LikeMany(vec![track], liked));
    if app.song_is_liked(&id) == liked {
        // Only update baseline when Liked Music is loaded so a pending like before
        // initial load is never diffed as an unlike on the same tick.
        if app.lists.get(super::lists::LIKED_MUSIC).is_some()
            && let Some(ids) = app.connect.connect_liked_ids.as_mut()
        {
            if liked {
                ids.insert(id);
            } else {
                ids.remove(&id);
            }
        }
    } else {
        // The local write did not land (e.g. another write took the slot): retry when free.
        app.connect.deferred_favorites.insert(id, liked);
    }
}

fn flush_deferred_favorites(app: &mut App) {
    let ready: Vec<(String, bool)> = app
        .connect
        .deferred_favorites
        .iter()
        .filter(|(id, _)| !app.ratings.writing(id))
        .map(|(id, liked)| (id.clone(), *liked))
        .collect();
    for (id, liked) in ready {
        app.connect.deferred_favorites.remove(&id);
        apply_phone_favorite(app, id, liked);
    }
}

/// Releases a take-back's source once local playback has actually started, or puts the
/// source phone back if the local track never starts.
fn restore_takeback_source(app: &mut App, tb: PendingTakeback) {
    if tb.was_playing {
        app.connect.manager.send(
            &tb.source,
            SessionMessage::Control(ConnectControl {
                action: "play".to_owned(),
                ..ConnectControl::default()
            }),
        );
    }
    app.connect.remote_peer = Some(tb.source.clone());
    app.connect.pending_play_intent = None;
    app.connect.force_resync = true;
    let name = peer_name(app, &tb.source);
    app.toast(format!("Couldn't play on this computer. Kept playback on {name}."));
}

fn fail_incoming_handoff(app: &mut App, peer: &str) {
    app.connect.manager.send(
        peer,
        SessionMessage::Error {
            code: "unplayable".to_owned(),
            message: Some("Could not start playback on this computer.".to_owned()),
        },
    );
    if app.connect.serving_for.as_deref() == Some(peer) {
        app.connect.serving_for = None;
    }
    app.connect.force_resync = true;
    let name = peer_name(app, peer);
    app.toast(format!("Couldn't play on this computer. {name} keeps the source."));
}

/// Runs each frame for playing local handoffs so a start releases the source only after
/// audio begins, and a stall/failure restores the source before the timeout gives up.
fn check_pending_local_handoffs(app: &mut App) {
    if let Some(tb) = app.connect.pending_takeback.take() {
        if app.audio.status.started(tb.generation) {
            app.connect
                .manager
                .send(&tb.source, SessionMessage::Release { stop: true });
        } else if app.generation != tb.generation {
            // The listener moved on locally; the paused source is no longer the fallback.
            app.connect
                .manager
                .send(&tb.source, SessionMessage::Release { stop: true });
        } else if !app.buffering || tb.started_at.elapsed() >= Duration::from_secs(30) {
            restore_takeback_source(app, tb);
        } else {
            app.connect.pending_takeback = Some(tb);
        }
    }
    if let Some(inc) = app.connect.pending_incoming.take() {
        if app.audio.status.started(inc.generation) {
            // started: normal active State publishing takes over
        } else if app.generation != inc.generation {
            // moved on locally
        } else if !app.buffering || inc.started_at.elapsed() >= Duration::from_secs(30) {
            fail_incoming_handoff(app, &inc.peer);
        } else {
            app.connect.pending_incoming = Some(inc);
        }
    }
}

/// Called from playback error handling before auto-skip: handles terminal local handoff
/// failures by preserving/restoring the phone source and returning true when consumed.
pub(super) fn handle_local_play_error(app: &mut App, generation: u64) -> bool {
    if let Some(tb) = app.connect.pending_takeback.take() {
        if tb.generation == generation {
            app.buffering = false;
            app.skip_streak = 0;
            restore_takeback_source(app, tb);
            return true;
        }
        app.connect.pending_takeback = Some(tb);
    }
    if let Some(inc) = app.connect.pending_incoming.take() {
        if inc.generation == generation {
            app.buffering = false;
            app.skip_streak = 0;
            fail_incoming_handoff(app, &inc.peer);
            return true;
        }
        app.connect.pending_incoming = Some(inc);
    }
    false
}

fn peer_name(app: &App, id: &str) -> String {
    app.connect
        .manager
        .snapshot()
        .devices
        .into_iter()
        .find(|d| d.id == id)
        .map(|d| d.name)
        .unwrap_or_else(|| "your phone".to_owned())
}

fn pause_local_playback(app: &mut App) {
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

fn repeat_from_wire(mode: &str) -> Repeat {
    match mode.to_ascii_lowercase().as_str() {
        REPEAT_ONE => Repeat::One,
        REPEAT_ALL => Repeat::All,
        _ => Repeat::Off,
    }
}

fn repeat_to_wire(r: Repeat) -> &'static str {
    match r {
        Repeat::Off => REPEAT_OFF,
        Repeat::One => REPEAT_ONE,
        Repeat::All => REPEAT_ALL,
    }
}

/// Filters `tracks` to portable YouTube IDs and maps `index` into the filtered list (`None` if excluded).
fn filter_portable(tracks: Vec<ConnectTrack>, index: i32) -> (Vec<ConnectTrack>, Option<usize>) {
    let mut out = Vec::with_capacity(tracks.len());
    let mut mapped = None;
    for (i, t) in tracks.into_iter().enumerate() {
        if !is_portable(&t.id) {
            continue;
        }
        if i as i32 == index {
            mapped = Some(out.len());
        }
        out.push(t);
    }
    (out, mapped)
}

/// Prepares incoming wire tracks for local adoption: filters to portable YouTube IDs,
/// substitutes cached local `Track` metadata, and enforces `hide_explicit`.
/// Returns `None` if the selected track itself is excluded (non-portable or explicit when hidden).
fn prepare_load_tracks(
    app: &App,
    tracks: Vec<ConnectTrack>,
    index: i32,
) -> Option<(Vec<Track>, usize)> {
    let (portable, mapped_idx) = filter_portable(tracks, index);
    let selected_idx = mapped_idx?;

    let existing: std::collections::HashMap<String, Track> = app
        .queue
        .tracks
        .iter()
        .map(|t| (t.id.clone(), t.clone()))
        .collect();
    let mut songs: Vec<Track> = portable
        .into_iter()
        .map(|wire| {
            existing
                .get(&wire.id)
                .cloned()
                .unwrap_or_else(|| wire.into_track())
        })
        .collect();

    let mut safe_index = selected_idx;
    if app.queue.hide_explicit {
        // Reject when the selected track itself is explicit so we never start a different
        // track at the selected track's timestamp.
        if songs.get(safe_index).is_some_and(|t| t.explicit) {
            return None;
        }
        safe_index = songs.iter().take(safe_index).filter(|t| !t.explicit).count();
        songs.retain(|t| !t.explicit);
        if songs.is_empty() || safe_index >= songs.len() {
            return None;
        }
    }
    Some((songs, safe_index))
}

fn adopt_prepared_load(
    app: &mut App,
    songs: Vec<Track>,
    safe_index: usize,
    position_ms: i64,
    playing: bool,
    repeat: &str,
    shuffle: bool,
    serving_for: Option<String>,
) -> u64 {
    app.connect.remote_peer = None;
    app.connect.set_pending_handoff(None);
    app.connect.serving_for = serving_for;
    // Drop any active remote mirror BEFORE adopting into `app.queue`, or `steer_follow`
    // would overwrite the adopted queue with the previously saved desktop queue.
    if app.steer.take().is_some() {
        app.connect.link.remote_watch(false);
    }
    app.drop_pending_play();
    app.queue_source = None;
    app.queue_list = None;
    app.played_title = None;
    // Preserve the incoming shuffle flag without shuffling the phone's order a second time.
    let unshuffled = if shuffle { Some(songs.clone()) } else { None };
    app.queue.adopt(songs, safe_index, unshuffled);
    app.queue.repeat = repeat_from_wire(repeat);

    let at = Duration::from_millis(position_ms.max(0) as u64);
    app.audio.status.set_position(at.as_millis() as u64);
    if playing {
        app.play_current_at(at, true);
    } else {
        app.hold_paused_at(at, false);
    }
    app.connect.force_resync = true;
    app.generation
}

fn apply_load(app: &mut App, from: &str, load: ConnectLoad) {
    if app.jam.locked() {
        app.connect.manager.send(
            from,
            SessionMessage::Error {
                code: "unplayable".to_owned(),
                message: Some("Cannot take playback while locked in a Jam.".to_owned()),
            },
        );
        return;
    }
    let Some((songs, safe_index)) = prepare_load_tracks(app, load.tracks, load.index) else {
        app.connect.manager.send(
            from,
            SessionMessage::Error {
                code: "unplayable".to_owned(),
                message: None,
            },
        );
        return;
    };
    let generation = adopt_prepared_load(
        app,
        songs,
        safe_index,
        load.position_ms,
        load.playing,
        &load.repeat,
        load.shuffle,
        Some(from.to_owned()),
    );
    if load.playing {
        app.connect.pending_incoming = Some(PendingIncoming {
            peer: from.to_owned(),
            generation,
            started_at: Instant::now(),
        });
    }
    let name = peer_name(app, from);
    app.toast(format!("Playing here, from {name}."));
}

fn apply_control(app: &mut App, from: &str, ctrl: ConnectControl) {
    if ctrl.action == "autoplay" {
        if let Some(want) = ctrl.autoplay {
            app.autoplay = want;
            app.connect.last_autoplay = Some(want);
            // Forward phone-originated autoplay change to any other connected phones.
            app.connect.manager.broadcast_except(
                from,
                SessionMessage::Control(ConnectControl {
                    action: "autoplay".to_owned(),
                    autoplay: Some(want),
                    ..ConnectControl::default()
                }),
            );
        }
        return;
    }
    // Only apply transport controls to this desktop when it is the active speaker
    // (never forward BitChord Connect controls to a steered Mochy or Connect phone).
    if app.steered().is_some() || app.is_connect_remote() {
        return;
    }
    match ctrl.action.as_str() {
        "play" => {
            if !app.playing() && !app.buffering {
                app.toggle();
            }
        }
        "pause" | "stop" => {
            pause_local_playback(app);
        }
        "seek" => {
            if app.jam.locked() {
                return;
            }
            if let Some(ms) = ctrl.position_ms {
                app.seek_to(Duration::from_millis(ms.max(0) as u64));
            }
        }
        "next" => {
            app.next();
        }
        "previous" => {
            app.prev();
        }
        "jump" => {
            if app.jam.locked() {
                return;
            }
            let target = resolve_v111_jump_target(
                &app.queue.tracks,
                app.connect.window_start,
                ctrl.id.as_deref(),
                ctrl.index,
            );
            if let Some(idx) = target {
                log::info!(
                    "connect: jump resolved to idx={} (id={:?}, rel={:?}, win_start={})",
                    idx,
                    ctrl.id,
                    ctrl.index,
                    app.connect.window_start
                );
                app.drop_pending_play();
                app.queue.index = Some(idx);
                app.audio.status.set_position(0);
                app.play_current_at(Duration::ZERO, true);
            } else if let Some(want) = ctrl.id.as_deref().filter(|id| is_portable(id)) {
                // Phone's sentWindow() diverged from our local queue (e.g. song picked from
                // Home/Search): resolve metadata from the phone's latest Queue/State and play it.
                let track = app
                    .connect
                    .manager
                    .device(from)
                    .and_then(|dev| {
                        dev.queue
                            .and_then(|q| q.tracks.into_iter().find(|t| t.id == want))
                            .or_else(|| dev.state.and_then(|s| s.track).filter(|t| t.id == want))
                    })
                    .map(ConnectTrack::into_track)
                    .unwrap_or_else(|| Track {
                        id: want.to_owned(),
                        ..Track::default()
                    });
                if app.queue.hide_explicit && track.explicit {
                    log::info!("connect: jump fallback skipped explicit track {}", want);
                    return;
                }
                let insert_at = app
                    .queue
                    .index
                    .map(|i| (i + 1).min(app.queue.tracks.len()))
                    .unwrap_or(0);
                app.drop_pending_play();
                app.queue.tracks.insert(insert_at, track);
                app.queue.index = Some(insert_at);
                app.audio.status.set_position(0);
                app.play_current_at(Duration::ZERO, true);
                log::info!(
                    "connect: jump fallback inserted portable track {} at idx={}",
                    want,
                    insert_at
                );
            } else {
                log::warn!(
                    "connect: jump unresolved (id={:?}, rel={:?}, win_start={}, queue_len={})",
                    ctrl.id,
                    ctrl.index,
                    app.connect.window_start,
                    app.queue.tracks.len()
                );
            }
        }
        "volume" => {
            if let Some(v) = ctrl.volume {
                app.audio.set_volume(v.clamp(0.0, 1.0));
            }
        }
        "repeat" => {
            if !app.jam.locked()
                && let Some(mode) = ctrl.repeat.as_deref()
            {
                app.queue.repeat = repeat_from_wire(mode);
            }
        }
        "shuffle" => {
            if let Some(want) = ctrl.shuffle {
                if app.connect.serving_for.as_deref() == Some(from) {
                    // Flag alone (matching BitChord-PC): the phone already reordered its queue
                    // and sends the new order as a `Queue` frame; re-shuffling locally causes a
                    // queue/shuffle ping-pong loop.
                    app.queue.set_shuffle_flag(want);
                } else if app.queue.shuffled() != want {
                    app.shuffle_toggle();
                }
            }
        }
        _ => {}
    }
    app.connect.force_resync = true;
}

/// Phone's queue changed while this desktop is serving playback for it: mirror its upcoming tracks.
fn apply_phone_queue(app: &mut App, from: &str, q: ConnectQueue) {
    if app.jam.locked()
        || app.connect.serving_for.as_deref() != Some(from)
        || app.connect.remote_peer.is_some()
    {
        return;
    }
    let Some(cur_idx) = app.queue.index else {
        return;
    };
    let Some(playing_id) = app.queue.tracks.get(cur_idx).map(|t| t.id.as_str()) else {
        return;
    };
    let Ok(wire_idx) = usize::try_from(q.index) else {
        return;
    };
    if q.tracks.get(wire_idx).map(|t| t.id.as_str()) != Some(playing_id) {
        return;
    }

    let raw_upcoming_len = q.tracks.len().saturating_sub(wire_idx + 1);
    let bounded_window = raw_upcoming_len >= QUEUE_AHEAD;
    let existing: std::collections::HashMap<String, Track> = app
        .queue
        .tracks
        .iter()
        .map(|t| (t.id.clone(), t.clone()))
        .collect();
    let upcoming: Vec<Track> = q
        .tracks
        .into_iter()
        .skip(wire_idx + 1)
        .filter(|t| is_portable(&t.id))
        .map(|wire| {
            existing
                .get(&wire.id)
                .cloned()
                .unwrap_or_else(|| wire.into_track())
        })
        .filter(|t| !app.queue.hide_explicit || !t.explicit)
        .collect();

    // Avoid queue ping-pong when the phone's upcoming IDs already match our covered prefix.
    let current_upcoming = &app.queue.tracks[cur_idx + 1..];
    let covered_len = if bounded_window {
        upcoming.len().min(current_upcoming.len())
    } else {
        current_upcoming.len()
    };
    if current_upcoming.len() >= upcoming.len()
        && covered_len == upcoming.len()
        && (bounded_window || current_upcoming.len() == upcoming.len())
        && current_upcoming[..upcoming.len()]
            .iter()
            .zip(upcoming.iter())
            .all(|(a, b)| a.id == b.id)
    {
        return;
    }

    // The phone's edit reorders the songs straight in the queue, so their playlist rows
    // are taken out first and put back on their own songs after it.
    let rows = app.queue.rows_snapshot();
    if bounded_window && current_upcoming.len() > upcoming.len() {
        // The phone sent a bounded QUEUE_AHEAD window: preserve desktop tracks beyond its tail.
        let keep_from = (cur_idx + 1 + raw_upcoming_len).min(app.queue.tracks.len());
        let tail = app.queue.tracks.split_off(keep_from);
        app.queue.tracks.truncate(cur_idx + 1);
        app.queue.tracks.extend(upcoming);
        app.queue.tracks.extend(tail);
    } else {
        app.queue.tracks.truncate(cur_idx + 1);
        app.queue.tracks.extend(upcoming);
    }
    app.queue.rows_followed(rows);
    app.sync_staged();
    app.prefetch_next();
    app.connect.force_resync = true;
}

fn queue_window(tracks: &[Track], index: usize) -> (usize, Vec<ConnectTrack>, i32) {
    let start = index.saturating_sub(QUEUE_BEHIND);
    let end = (index + QUEUE_AHEAD + 1).min(tracks.len());
    let items: Vec<ConnectTrack> = tracks[start..end]
        .iter()
        .map(ConnectTrack::from_track)
        .collect();
    (start, items, (index - start) as i32)
}

fn publish_connect_playback(app: &mut App) {
    // Treat both BitChord Connect and Mochy Link steering as remote so a mirrored phone's
    // track is never advertised to other Connect phones as active desktop playback.
    let remote = app.steered().is_some() || app.is_connect_remote();
    let is_playing = app.playing();
    let buffering = app.buffering;
    let hold = app.mix_hold();
    // Use the listed queue track (`app.current()`) rather than an alternate upload (`playing_as`)
    // so `State.track.id` matches `Queue` and Android `PcSpeaker`'s `sentWindow()` id check.
    let shown = hold.map(|h| h.track.clone()).or_else(|| app.current().cloned());
    let pos_ms = app
        .resume_at
        .unwrap_or_else(|| {
            if hold.is_some() {
                app.audio.status.outgoing_position()
            } else {
                app.audio.status.position_smooth()
            }
        })
        .as_millis() as i64;
    let dur_ms = hold
        .map(|h| (h.total * 1000.0) as i64)
        .or_else(|| app.audio.status.duration().map(|d| d.as_millis() as i64))
        .or_else(|| shown.as_ref().and_then(|t| t.duration).map(|s| s as i64 * 1000))
        .unwrap_or(0);
    let rate = if remote { 1.0 } else { app.audio.status.speed() };

    // A playing local handoff must not look active to phones until audio actually starts.
    let handoff_buffering = buffering && (app.connect.serving_for.is_some() || app.connect.pending_takeback.is_some());
    let state = ConnectState {
        active: !remote && shown.is_some() && !handoff_buffering,
        playing: !remote && (is_playing || buffering),
        buffering: !remote && buffering,
        ended: false,
        track: shown.as_ref().map(ConnectTrack::from_track),
        position_ms: pos_ms.max(0),
        duration_ms: dur_ms.max(0),
        volume: app.audio.volume().clamp(0.0, 1.0),
        repeat: repeat_to_wire(app.queue.repeat).to_owned(),
        shuffle: app.queue.shuffled(),
        rate,
    };

    let force = std::mem::take(&mut app.connect.force_resync);
    let now = Instant::now();
    let should_send_state = if force {
        true
    } else if let (Some(prev), Some(prev_at)) = (&app.connect.last_state, app.connect.last_state_at) {
        let elapsed_ms = prev_at.elapsed().as_secs_f64() * 1000.0;
        let expected = if prev.playing && !prev.buffering {
            prev.position_ms as f64 + elapsed_ms * f64::from(prev.rate.max(0.1))
        } else {
            prev.position_ms as f64
        };
        let mut prev_cmp = prev.clone();
        prev_cmp.position_ms = 0;
        let mut next_cmp = state.clone();
        next_cmp.position_ms = 0;
        prev_cmp != next_cmp
            || (expected - state.position_ms as f64).abs() > 250.0
            || elapsed_ms >= 15_000.0
    } else {
        true
    };

    if should_send_state {
        app.connect.last_state = Some(state.clone());
        app.connect.last_state_at = Some(now);
        app.connect.manager.broadcast(SessionMessage::State(state));
    }

    if remote {
        return;
    }
    // During an Automix overlap, `State.track` still describes the outgoing track; keep
    // `Queue.index` on that outgoing track (or defer queue advancement until overlap releases)
    // so `State` and `Queue` always identify the same track.
    let mut cur_idx = match app.queue.index {
        Some(i) if i < app.queue.tracks.len() => i,
        _ => return,
    };
    if let Some(h) = app.mix_hold()
        && app.queue.tracks[cur_idx].id != h.track.id
    {
        if let Some(prev) = cur_idx.checked_sub(1)
            && app.queue.tracks[prev].id == h.track.id
        {
            cur_idx = prev;
        } else {
            return;
        }
    }
    let (start, items, rel_idx) = queue_window(&app.queue.tracks, cur_idx);
    let key = {
        use std::fmt::Write as _;
        let mut s = String::with_capacity(items.len() * 12 + 16);
        let _ = write!(&mut s, "{start}:");
        for t in &items {
            s.push_str(&t.id);
            s.push(',');
        }
        let _ = write!(&mut s, "@{rel_idx}");
        s
    };
    if force || app.connect.last_queue_key.as_deref() != Some(key.as_str()) {
        app.connect.window_start = start;
        app.connect.last_queue_key = Some(key);
        app.connect
            .manager
            .broadcast(SessionMessage::Queue(ConnectQueue {
                tracks: items,
                index: rel_idx,
            }));
    }
}

fn current_liked_ids(app: &App) -> Option<HashSet<String>> {
    app.lists.get(super::lists::LIKED_MUSIC).map(|o| {
        o.c.tracks
            .iter()
            .filter(|t| is_portable(&t.id))
            .map(|t| t.id.clone())
            .collect()
    })
}

fn sync_connect_favorites_and_autoplay(app: &mut App) {
    if app.connect.last_autoplay != Some(app.autoplay) {
        let was_init = app.connect.last_autoplay.is_some();
        app.connect.last_autoplay = Some(app.autoplay);
        if was_init {
            app.connect.manager.broadcast(SessionMessage::Control(ConnectControl {
                action: "autoplay".to_owned(),
                autoplay: Some(app.autoplay),
                ..ConnectControl::default()
            }));
        }
    }

    let Some(now_liked) = current_liked_ids(app) else {
        return;
    };
    if let Some(prev) = app.connect.connect_liked_ids.as_ref() {
        if prev != &now_liked {
            for id in now_liked.difference(prev) {
                app.connect.manager.broadcast(SessionMessage::Favorite {
                    id: id.clone(),
                    liked: true,
                });
            }
            for id in prev.difference(&now_liked) {
                app.connect.manager.broadcast(SessionMessage::Favorite {
                    id: id.clone(),
                    liked: false,
                });
            }
            app.connect.connect_liked_ids = Some(now_liked);
        }
    } else {
        app.connect.connect_liked_ids = Some(now_liked);
    }
}

/// Reconciles a phone's `Queue` against its latest `State.track.id` without guessing on duplicates.
pub(super) fn reconcile_queue_index(
    tracks: &[ConnectTrack],
    q_index: i32,
    state_track_id: Option<&str>,
) -> Option<usize> {
    let idx = usize::try_from(q_index).ok().filter(|&i| i < tracks.len());
    match state_track_id {
        Some(want) => {
            if let Some(i) = idx
                && tracks[i].id == want
            {
                return Some(i);
            }
            let mut matches = tracks.iter().enumerate().filter(|(_, t)| t.id == want);
            let (first, _) = matches.next()?;
            if matches.next().is_some() {
                // Ambiguous duplicate in a stale queue: don't line up the wrong suffix.
                return None;
            }
            Some(first)
        }
        None => idx,
    }
}

/// Builds a matched `(tracks, index)` pair from a phone's latest `queue` and `state`
/// (reconciling when `State(B)` arrives slightly before `Queue(B)`).
/// Returns `None` when the phone explicitly reports `active: false` (idle).
fn phone_playback_candidate(dev: &ConnectDevice) -> Option<(Vec<ConnectTrack>, i32)> {
    if dev.state.as_ref().is_some_and(|s| !s.active) {
        return None;
    }
    let state_track = dev.state.as_ref().and_then(|s| s.track.clone());
    match (dev.queue.clone(), state_track) {
        (Some(q), Some(st_track)) => {
            if let Some(idx) = reconcile_queue_index(&q.tracks, q.index, Some(&st_track.id)) {
                Some((q.tracks, idx as i32))
            } else {
                Some((vec![st_track], 0))
            }
        }
        (Some(q), None) => Some((q.tracks, q.index)),
        (None, Some(st_track)) => Some((vec![st_track], 0)),
        (None, None) => None,
    }
}

/// Builds the portable track slice for a `Load` message, preserving long playlists up to
/// `MAX_LOAD_TRACKS` centered around `selected_idx`.
fn load_portable_slice(tracks: &[Track], selected_idx: usize) -> Option<(Vec<ConnectTrack>, usize)> {
    let start = selected_idx.saturating_sub(QUEUE_BEHIND);
    let end = (start + MAX_LOAD_TRACKS).min(tracks.len());
    let raw: Vec<ConnectTrack> = tracks[start..end]
        .iter()
        .map(ConnectTrack::from_track)
        .collect();
    let rel = (selected_idx - start) as i32;
    let (portable, mapped) = filter_portable(raw, rel);
    mapped.map(|at| (portable, at))
}

/// Sends a freshly picked track/list from the desktop UI to the active remote phone.
pub(super) fn send_remote_tracks(app: &mut App, phone_id: &str, tracks: &[Track], index: usize) {
    if tracks.is_empty() {
        return;
    }
    let name = peer_name(app, phone_id);
    if !app.connect.manager.is_connected(phone_id) {
        app.toast(format!("Couldn't reach {name}."));
        return;
    }
    let safe_idx = index.min(tracks.len() - 1);
    let Some((portable, at)) = load_portable_slice(tracks, safe_idx) else {
        app.toast(format!("This track can't play on {name}."));
        return;
    };
    let expected_id = portable.get(at).map(|t| t.id.clone());
    let repeat = app
        .connect
        .manager
        .device(phone_id)
        .and_then(|d| d.state)
        .map(|s| s.repeat)
        .unwrap_or_else(|| repeat_to_wire(app.queue.repeat).to_owned());
    let shuffle = app
        .connect
        .manager
        .device(phone_id)
        .and_then(|d| d.state)
        .is_some_and(|s| s.shuffle);
    let load = ConnectLoad {
        tracks: portable,
        index: at as i32,
        position_ms: 0,
        playing: true,
        repeat,
        shuffle,
    };
    // One Load per phone is awaited at a time. A newer pick waits behind it so an
    // earlier State/Error can never settle or cancel the replacement.
    let in_flight = app
        .connect
        .pending_handoff
        .as_ref()
        .is_some_and(|p| p.peer() == phone_id);
    if in_flight {
        app.connect.queued_loads.insert(
            phone_id.to_owned(),
            QueuedLoad {
                load,
                expected_id,
                playing: true,
            },
        );
        return;
    }
    app.connect.set_pending_handoff(Some(PendingHandoff::Pick {
        peer: phone_id.to_owned(),
        expected_id,
    }));
    app.connect.manager.send(phone_id, SessionMessage::Load(load));
    app.connect.note_remote_play_intent(phone_id, true);
}

impl PendingHandoff {
    fn peer(&self) -> &str {
        match self {
            Self::Transfer { peer, .. } | Self::Pick { peer, .. } => peer,
        }
    }
}

fn mochy_connect_load(app: &App) -> Option<ConnectLoad> {
    let view = app.connect.link.remote_view()?;
    let mut tracks = Vec::new();
    if let Some(song) = &view.song {
        tracks.push(song.clone());
    }
    tracks.extend(view.up_next.iter().map(|(_, t)| t.clone()));
    if tracks.is_empty() {
        return None;
    }
    let (portable, at) = load_portable_slice(&tracks, 0)?;
    let repeat = match view.repeat {
        1 => REPEAT_ONE,
        2 => REPEAT_ALL,
        _ => REPEAT_OFF,
    };
    Some(ConnectLoad {
        tracks: portable,
        index: at as i32,
        position_ms: (view.position.max(0.0) * 1000.0) as i64,
        playing: view.playing,
        repeat: repeat.to_owned(),
        shuffle: view.shuffle,
    })
}

fn desktop_source_load(app: &App, playing: bool) -> Option<(ConnectLoad, bool)> {
    let desktop_q = app.steer_saved_queue().unwrap_or(&app.queue);
    let cur_idx = desktop_q.index.filter(|&i| i < desktop_q.tracks.len())?;
    let (tracks, at) = load_portable_slice(&desktop_q.tracks, cur_idx)?;
    let pos_ms = app
        .resume_at
        .unwrap_or_else(|| app.audio.status.position_smooth())
        .as_millis() as i64;
    let load = ConnectLoad {
        tracks,
        index: at as i32,
        position_ms: pos_ms.max(0),
        playing,
        repeat: repeat_to_wire(desktop_q.repeat).to_owned(),
        shuffle: desktop_q.shuffled(),
    };
    Some((load, app.playing() || app.buffering))
}

fn send_transfer_load(
    app: &mut App,
    phone_id: &str,
    load: ConnectLoad,
    was_playing_desktop: bool,
    prev_phone: Option<String>,
    prev_mochy: bool,
    cancel_peer: Option<&str>,
    toast: String,
) {
    let expected_id = load.tracks.get(load.index as usize).map(|t| t.id.clone());
    let expected_position_ms = load.position_ms;
    let playing_intent = load.playing;
    app.connect.queued_loads.remove(phone_id);
    app.connect.set_pending_handoff(Some(PendingHandoff::Transfer {
        peer: phone_id.to_owned(),
        was_playing_desktop,
        prev_phone,
        prev_mochy,
        expected_id,
        expected_position_ms,
        started_at: Instant::now(),
    }));
    if let Some(cancel) = cancel_peer {
        app.connect
            .manager
            .send(cancel, SessionMessage::Release { stop: true });
        app.connect.queued_loads.remove(cancel);
    }
    app.connect
        .manager
        .send(phone_id, SessionMessage::Load(load));
    app.connect.serving_for = None;
    app.connect.remote_peer = Some(phone_id.to_owned());
    app.connect.note_remote_play_intent(phone_id, playing_intent);
    app.connect.force_resync = true;
    app.toast(toast);
}

/// Hands current playback (from desktop, Mochy Link, or another active remote phone) to `phone_id`.
pub(super) fn transfer_to_phone(app: &mut App, phone_id: &str) {
    let name = peer_name(app, phone_id);
    if !app.connect.manager.is_connected(phone_id) {
        app.toast(format!("Couldn't reach {name}."));
        return;
    }
    app.connect.release_on_mochy_accept = None;
    let prev_remote = app.connect.remote_peer.clone().filter(|p| p != phone_id);

    let pending_transfer = match &app.connect.pending_handoff {
        Some(PendingHandoff::Transfer {
            peer,
            was_playing_desktop,
            prev_phone,
            prev_mochy,
            ..
        }) if prev_remote.as_deref() == Some(peer.as_str()) => Some((
            peer.clone(),
            *was_playing_desktop,
            prev_phone.clone(),
            *prev_mochy,
        )),
        _ => None,
    };

    // Case 1: Switching away from an unconfirmed Transfer (e.g. A -> B -> C, Mochy -> B -> C or Desktop -> B -> C).
    // Build the new transfer from the actual live source and only release B after validation.
    if let Some((unconfirmed_peer, orig_was_playing_desktop, orig_prev_phone, orig_prev_mochy)) =
        pending_transfer
    {
        if orig_prev_mochy {
            if let Some(load) = mochy_connect_load(app) {
                send_transfer_load(
                    app,
                    phone_id,
                    load,
                    false,
                    None,
                    true,
                    Some(&unconfirmed_peer),
                    format!("Sent playback to {name}."),
                );
                return;
            }
        }
        if let Some(orig_phone) = orig_prev_phone {
            if orig_phone == phone_id {
                app.connect
                    .manager
                    .send(&unconfirmed_peer, SessionMessage::Release { stop: true });
                app.connect.queued_loads.remove(&unconfirmed_peer);
                app.connect.set_pending_handoff(None);
                if app
                    .connect
                    .pending_play_intent
                    .as_ref()
                    .is_some_and(|(p, _, _)| p == &unconfirmed_peer)
                {
                    app.connect.pending_play_intent = None;
                }
                app.connect.remote_peer = Some(orig_phone);
                app.connect.force_resync = true;
                app.toast(format!("Kept playback on {name}."));
                return;
            }
            let snap = app.connect.manager.snapshot();
            if let Some(orig_dev) = snap.devices.into_iter().find(|d| d.id == orig_phone)
                && orig_dev.state.as_ref().is_some_and(|s| s.active)
                && let Some((raw_tracks, raw_idx)) = phone_playback_candidate(&orig_dev)
            {
                let (tracks, mapped) = filter_portable(raw_tracks, raw_idx);
                let Some(at) = mapped else {
                    app.toast(format!("That track can't play on {name}."));
                    return;
                };
                let playing = orig_dev.state.as_ref().map_or(true, |s| s.playing);
                let load = ConnectLoad {
                    tracks,
                    index: at as i32,
                    position_ms: orig_dev.position_ms_now().max(0),
                    playing,
                    repeat: orig_dev
                        .state
                        .as_ref()
                        .map(|s| s.repeat.clone())
                        .unwrap_or_else(|| REPEAT_OFF.to_owned()),
                    shuffle: orig_dev.state.as_ref().is_some_and(|s| s.shuffle),
                };
                send_transfer_load(
                    app,
                    phone_id,
                    load,
                    false,
                    Some(orig_phone),
                    false,
                    Some(&unconfirmed_peer),
                    format!("Sent playback to {name}."),
                );
                return;
            }
        }

        // Validate the saved desktop queue BEFORE cancelling the unconfirmed destination B.
        let desktop_q = app.steer_saved_queue().unwrap_or(&app.queue);
        if desktop_q.index.is_some_and(|i| i < desktop_q.tracks.len()) {
            let Some((load, _)) = desktop_source_load(app, true) else {
                app.toast(format!("This track can't play on {name}."));
                return;
            };
            send_transfer_load(
                app,
                phone_id,
                load,
                orig_was_playing_desktop,
                None,
                false,
                Some(&unconfirmed_peer),
                format!("Sent playback to {name}."),
            );
            return;
        }
        app.connect
            .manager
            .send(&unconfirmed_peer, SessionMessage::Release { stop: true });
        app.connect.queued_loads.remove(&unconfirmed_peer);
        app.connect.serving_for = None;
        app.connect.remote_peer = Some(phone_id.to_owned());
        app.connect.set_pending_handoff(None);
        app.toast(format!("Controlling {name}."));
        return;
    }

    // Mochy Link currently steers playback: build the Load from its live view, keep Mochy
    // steering alive through validation/rejection, and stop it only after acceptance.
    let mochy_active = prev_remote.is_none()
        && app.connect.remote_peer.is_none()
        && app.steered().is_some()
        && app.connect.link.remote_view().is_some();
    if mochy_active {
        let Some(load) = mochy_connect_load(app) else {
            app.toast(format!("This track can't play on {name}."));
            return;
        };
        send_transfer_load(
            app,
            phone_id,
            load,
            false,
            None,
            true,
            None,
            format!("Sent playback to {name}."),
        );
        return;
    }

    if let Some(prev_id) = prev_remote {
        // Case 2: Another confirmed phone currently owns playback; build the transfer from THAT
        // phone's live state and defer releasing it until the destination confirms the transfer.
        let snap = app.connect.manager.snapshot();
        if let Some(prev_dev) = snap.devices.into_iter().find(|d| d.id == prev_id)
            && prev_dev.state.as_ref().is_some_and(|s| s.active)
            && let Some((raw_tracks, raw_idx)) = phone_playback_candidate(&prev_dev)
        {
            let (tracks, mapped) = filter_portable(raw_tracks, raw_idx);
            let Some(at) = mapped else {
                app.toast(format!("That track can't play on {name}."));
                return;
            };
            let playing = prev_dev.state.as_ref().map_or(true, |s| s.playing);
            let load = ConnectLoad {
                tracks,
                index: at as i32,
                position_ms: prev_dev.position_ms_now().max(0),
                playing,
                repeat: prev_dev
                    .state
                    .as_ref()
                    .map(|s| s.repeat.clone())
                    .unwrap_or_else(|| REPEAT_OFF.to_owned()),
                shuffle: prev_dev.state.as_ref().is_some_and(|s| s.shuffle),
            };
            send_transfer_load(
                app,
                phone_id,
                load,
                false,
                Some(prev_id),
                false,
                None,
                format!("Sent playback to {name}."),
            );
            return;
        }
        // The controlled phone is idle: prepare the desktop fallback BEFORE releasing it so a
        // local-only desktop track cannot cost the user control of the phone they had.
        let desktop_q = app.steer_saved_queue().unwrap_or(&app.queue);
        if desktop_q.index.is_some_and(|i| i < desktop_q.tracks.len()) {
            let Some((load, was_playing)) = desktop_source_load(app, true) else {
                app.toast(format!("This track can't play on {name}."));
                return;
            };
            send_transfer_load(
                app,
                phone_id,
                load,
                was_playing,
                Some(prev_id),
                false,
                None,
                format!("Sent playback to {name}."),
            );
            return;
        }
        // Empty desktop queue: control-only switch is still allowed.
        app.connect
            .manager
            .send(&prev_id, SessionMessage::Release { stop: true });
        app.connect.remote_peer = Some(phone_id.to_owned());
        app.connect.set_pending_handoff(None);
        app.connect.serving_for = None;
        app.connect.force_resync = true;
        app.toast(format!("Controlling {name}."));
        return;
    }

    let desktop_q = app.steer_saved_queue().unwrap_or(&app.queue);
    let Some(cur_idx) = desktop_q.index.filter(|&i| i < desktop_q.tracks.len()) else {
        app.connect.serving_for = None;
        app.connect.remote_peer = Some(phone_id.to_owned());
        app.connect.set_pending_handoff(None);
        app.toast(format!("Controlling {name}."));
        return;
    };
    let _ = cur_idx;
    let Some((load, was_playing)) = desktop_source_load(app, true) else {
        app.toast(format!("This track can't play on {name}."));
        return;
    };
    send_transfer_load(
        app,
        phone_id,
        load,
        was_playing,
        None,
        false,
        None,
        format!("Sent playback to {name}."),
    );
    pause_local_playback(app);
}

/// Takes playback back from a connected BitChord Android phone onto this PC.
/// Prepares and validates the exact final desktop queue BEFORE releasing the source.
/// Returns `true` if take-back succeeded (or phone was idle), `false` if refused.
pub(super) fn take_back_from_phone(app: &mut App, phone_id: &str) -> bool {
    // If a Transfer to `phone_id` has not been confirmed yet, take back from the actual source
    // rather than importing `phone_id`'s stale cache.
    if let Some(PendingHandoff::Transfer {
        peer,
        was_playing_desktop,
        prev_phone,
        prev_mochy,
        ..
    }) = app.connect.pending_handoff.clone()
        && peer == phone_id
    {
        if prev_mochy {
            return take_back_mochy_source(app, phone_id);
        }
        if let Some(prev) = prev_phone {
            return take_back_from_phone_with_cancel(app, &prev, Some(phone_id));
        }
        app.connect
            .manager
            .send(phone_id, SessionMessage::Release { stop: true });
        app.connect.queued_loads.remove(phone_id);
        app.connect.remote_peer = None;
        app.connect.set_pending_handoff(None);
        app.connect.pending_play_intent = None;
        app.connect.force_resync = true;
        app.end_steer_now();
        if was_playing_desktop && !app.playing() && !app.buffering {
            app.toggle();
        }
        return true;
    }

    take_back_from_phone_with_cancel(app, phone_id, None)
}

/// Takes back a Mochy-sourced transfer: imports the Mochy track locally before cancelling the
/// unconfirmed Connect destination. Returns false and preserves the handoff if it can't play.
fn take_back_mochy_source(app: &mut App, cancel_peer: &str) -> bool {
    let Some(view) = app.connect.link.remote_view() else {
        return false;
    };
    if app.jam.locked() {
        app.toast("Cannot take playback while in a Jam.");
        return false;
    }
    let mut tracks = Vec::new();
    if let Some(song) = &view.song {
        tracks.push(song.clone());
    }
    tracks.extend(view.up_next.iter().map(|(_, t)| t.clone()));
    let wire: Vec<ConnectTrack> = tracks.iter().map(ConnectTrack::from_track).collect();
    let Some((songs, safe_index)) = prepare_load_tracks(app, wire, 0) else {
        app.toast("That track can't play on this computer.");
        return false;
    };
    let pos_ms = (app.steer_position().max(0.0) * 1000.0) as i64;
    let play = view.playing;
    let repeat = match view.repeat {
        1 => REPEAT_ONE,
        2 => REPEAT_ALL,
        _ => REPEAT_OFF,
    };
    let shuffle = view.shuffle;

    app.connect
        .manager
        .send(cancel_peer, SessionMessage::Release { stop: true });
    app.connect.queued_loads.remove(cancel_peer);
    app.connect.set_pending_handoff(None);
    app.connect.pending_play_intent = None;
    app.connect.link.remote_stop();
    app.connect.remote_peer = None;
    app.connect.serving_for = None;
    adopt_prepared_load(app, songs, safe_index, pos_ms, play, repeat, shuffle, None);
    app.toast(format!("Playing here, from {}.", view.name));
    true
}

fn take_back_from_phone_with_cancel(
    app: &mut App,
    source_id: &str,
    cancel_peer: Option<&str>,
) -> bool {
    let snap = app.connect.manager.snapshot();
    let Some(dev) = snap.devices.into_iter().find(|d| d.id == source_id) else {
        if let Some(cancel) = cancel_peer {
            app.connect
                .manager
                .send(cancel, SessionMessage::Release { stop: true });
        }
        app.connect.queued_loads.remove(source_id);
        app.connect.remote_peer = None;
        app.connect.set_pending_handoff(None);
        app.connect.pending_play_intent = None;
        app.end_steer_now();
        return true;
    };

    let Some((raw_tracks, raw_idx)) = phone_playback_candidate(&dev) else {
        // Leaving an idle phone session does not need a track import: release cleanly.
        if let Some(cancel) = cancel_peer {
            app.connect
                .manager
                .send(cancel, SessionMessage::Release { stop: true });
        }
        app.connect.queued_loads.remove(source_id);
        app.connect.remote_peer = None;
        app.connect.set_pending_handoff(None);
        app.connect.pending_play_intent = None;
        app.connect.force_resync = true;
        app.end_steer_now();
        return true;
    };

    if app.jam.locked() {
        app.toast("Cannot take playback while in a Jam.");
        return false;
    }

    let Some((songs, safe_index)) = prepare_load_tracks(app, raw_tracks, raw_idx) else {
        app.toast("That track can't play on this computer.");
        return false;
    };

    let pos_ms = dev.position_ms_now();
    let play = dev.state.as_ref().map_or(true, |s| s.playing);
    let repeat = dev
        .state
        .as_ref()
        .map(|s| s.repeat.clone())
        .unwrap_or_else(|| REPEAT_OFF.to_owned());
    let shuffle = dev.state.as_ref().is_some_and(|s| s.shuffle);

    // Validated: cancel any unconfirmed destination. A playing source is paused (not
    // released) until local audio starts so a local failure can hand playback back.
    app.connect.pending_play_intent = None;
    if let Some(cancel) = cancel_peer {
        app.connect
            .manager
            .send(cancel, SessionMessage::Release { stop: true });
        app.connect.queued_loads.remove(cancel);
    }
    if play {
        app.connect.manager.send(
            source_id,
            SessionMessage::Control(ConnectControl {
                action: "pause".to_owned(),
                ..ConnectControl::default()
            }),
        );
    } else {
        app.connect
            .manager
            .send(source_id, SessionMessage::Release { stop: true });
    }
    let generation = adopt_prepared_load(app, songs, safe_index, pos_ms, play, &repeat, shuffle, None);
    if play {
        app.connect.pending_takeback = Some(PendingTakeback {
            source: source_id.to_owned(),
            generation,
            was_playing: true,
            started_at: Instant::now(),
        });
    }
    app.toast(format!("Playing here, from {}.", dev.name));
    true
}

fn local_connect_addons(app: &App) -> Vec<ConnectAddon> {
    app.hires_sources
        .iter()
        .enumerate()
        .filter_map(|(i, raw)| {
            let on = app.hires_enabled.get(i).copied().unwrap_or(true);
            let url = raw.trim();
            if !on || url.is_empty() {
                return None;
            }
            Some(ConnectAddon {
                url: url.to_owned(),
                name: addon_display_name(url),
                kind: "addon".to_owned(),
            })
        })
        .collect()
}

fn addon_display_name(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.to_owned())
}

/// Normalizes scheme & host (lowercased by `url::Url`) and strips trailing slashes
/// on the path only, preserving case in path and exact query/fragment values.
fn normalize_addon_url(raw: &str) -> String {
    let trimmed = raw.trim();
    match url::Url::parse(trimmed) {
        Ok(mut u) => {
            let trimmed_path = u.path().trim_end_matches('/').to_owned();
            if trimmed_path.is_empty() {
                u.set_path("");
            } else {
                u.set_path(&trimmed_path);
            }
            u.into()
        }
        Err(_) => trimmed.trim_end_matches('/').to_owned(),
    }
}

fn is_valid_addon_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    url::Url::parse(trimmed)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

fn has_desktop_addon(app: &App, url: &str) -> bool {
    let needle = normalize_addon_url(url);
    app.hires_sources
        .iter()
        .any(|s| normalize_addon_url(s) == needle)
}

fn install_phone_addon(app: &mut App, addon: &ConnectAddon) {
    if addon.kind == "module" {
        app.toast(format!("{} only runs on the phone.", addon.name));
        return;
    }
    if !is_valid_addon_url(&addon.url) {
        app.toast(format!("Rejected invalid addon URL for {}.", addon.name));
        return;
    }
    let url = addon.url.trim();
    if has_desktop_addon(app, url) {
        app.toast(format!("{} is already added.", addon.name));
        return;
    }
    app.hires_sources.push(url.to_owned());
    app.hires_enabled.push(true);
    let live: String = app
        .hires_sources
        .iter()
        .enumerate()
        .filter(|(i, s)| app.hires_enabled.get(*i).copied().unwrap_or(true) && !s.trim().is_empty())
        .map(|(_, s)| s.trim())
        .collect::<Vec<_>>()
        .join("\n");
    app.backend.set_hires_source(&live);
    app.toast(format!("Added addon {}.", addon.name));
}

fn resolve_v111_jump_target(
    tracks: &[Track],
    window_start: usize,
    id: Option<&str>,
    rel_index: Option<i32>,
) -> Option<usize> {
    // Require a track ID so a stale index-only jump can never land on the wrong song
    // after `window_start` shifts.
    let want = id.filter(|s| !s.is_empty())?;
    let rel = rel_index.and_then(|i| usize::try_from(i).ok());
    if let Some(r) = rel
        && let Some(abs) = window_start.checked_add(r)
        && let Some(t) = tracks.get(abs)
        && t.id == want
    {
        return Some(abs);
    }
    // Fallback matching BitChord-PC (`session.ts`): locate the requested track ID in the queue,
    // preferring the occurrence closest to `window_start + rel` when a track appears more than once.
    let expected = rel.map(|r| window_start.saturating_add(r));
    tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.id == want)
        .min_by_key(|(idx, _)| expected.map_or(*idx, |e| idx.abs_diff(e)))
        .map(|(idx, _)| idx)
}

/// Settings › Connect to Phone (full-page fallback for `Page::PhoneConnect`).
pub fn phone_page(app: &mut App, ui: &mut Ui) {
    let avail = ui.available_width();
    let w = avail.min(720.0);
    ui.horizontal(|ui| {
        ui.add_space(((avail - w) / 2.0).max(0.0));
        ui.vertical(|ui| {
            ui.set_width(w);
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if circle_back_button(ui, egui::Id::unique("phone-connect-back")) {
                    app.actions.push(super::Action::Go(super::Page::Settings));
                }
                ui.add_space(10.0);
                ui.label(
                    RichText::new("Connect to Phone")
                        .font(theme::bold(28.0))
                        .color(theme::text()),
                );
            });
            ui.add_space(14.0);
            phone_settings(app, ui);
        });
    });
}

/// Settings › Connect to Phone inside the Settings modal: 1-to-1 with
/// `TeamBitChord/BitChord-PC`'s `ConnectSettingsPage.tsx`.
pub fn phone_settings(app: &mut App, ui: &mut Ui) {
    let snap = app.connect.manager.snapshot();

    if !app.connect.phone_name_synced {
        app.connect.phone_name_draft = snap.device_name.clone();
        app.connect.phone_name_synced = true;
    }

    let accent = app.accent_color();
    let paired: Vec<ConnectDevice> = snap.devices.iter().filter(|d| d.paired).cloned().collect();
    let found: Vec<ConnectDevice> = snap.devices.iter().filter(|d| !d.paired).cloned().collect();
    let busy = snap
        .pairing
        .as_ref()
        .is_some_and(|p| matches!(p.status, PairingStatus::Connecting | PairingStatus::Waiting));

    let header_w = ui.available_width();
    let (hdr_rect, _) = ui.allocate_exact_size(vec2(header_w, 32.0), Sense::hover());
    let title_g = ui.painter().layout_no_wrap(
        "Connect to Phone".to_owned(),
        theme::bold(17.0),
        theme::text(),
    );
    ui.painter().galley(
        pos2(hdr_rect.left(), hdr_rect.center().y - title_g.size().y / 2.0),
        title_g,
        theme::text(),
    );
    if snap.enabled {
        let btn_w = 88.0;
        let btn_rect = Rect::from_min_max(
            pos2(hdr_rect.right() - btn_w, hdr_rect.center().y - 14.0),
            pos2(hdr_rect.right(), hdr_rect.center().y + 14.0),
        );
        if phone_refresh_button(ui, egui::Id::unique("phone-refresh"), btn_rect).clicked() {
            app.connect.manager.rescan();
        }
    }
    ui.add_space(10.0);

    // Main Options card: Find Phones on This Network / Name / Show As
    settings_card(ui, |ui| {
        // Row 1: Find Phones on This Network
        let mut enabled = snap.enabled;
        phone_setting_row(
            ui,
            "Find Phones on This Network",
            "Play on BitChord for Android over the same Wi-Fi or Ethernet, the phone's hotspot, or USB tethering. Only phones you pair can be controlled.",
            theme::text_dim(),
            56.0,
            Some(|ui: &mut Ui, c: Pos2| draw_wifi_icon(ui.painter(), c, theme::text_dim())),
            |ui| {
                phone_switch(ui, egui::Id::unique("phone-find-toggle"), &mut enabled);
            },
        );
        if enabled != snap.enabled {
            if let Err(err) = app.connect.manager.set_enabled(enabled) {
                app.toast(format!("Could not save Connect setting: {err}"));
            }
        }

        divider(ui);

        // Row 2: Name
        let is_desktop = snap.form == "desktop";
        let input_w = 210.0_f32.min((ui.available_width() * 0.42).max(130.0));
        phone_setting_row(
            ui,
            "Name",
            "What phones call this computer.",
            theme::text_dim(),
            input_w + 8.0,
            Some(|ui: &mut Ui, c: Pos2| {
                if is_desktop {
                    draw_desktop_icon(ui.painter(), c, theme::text_dim());
                } else {
                    draw_laptop_icon(ui.painter(), c, theme::text_dim());
                }
            }),
            |ui| {
                let resp = phone_name_box(ui, &mut app.connect.phone_name_draft, &snap.device_name, input_w);
                let enter = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let dirty = app.connect.phone_name_draft.trim() != snap.device_name.trim()
                    || app.connect.device_name_owed;
                if (resp.lost_focus() || enter) && dirty {
                    let raw = app.connect.phone_name_draft.clone();
                    match app.connect.manager.set_device_name(&raw) {
                        Ok(saved) => {
                            app.connect.phone_name_draft = saved.clone();
                            app.connect.device_name_draft = saved.clone();
                            if app.connect.link.update_self(Some(saved), None) {
                                app.connect.device_name_owed = false;
                            } else {
                                app.connect.device_name_owed = true;
                                app.toast("Saved for BitChord Connect; Mochy Link will retry on next save.");
                            }
                        }
                        Err(err) => {
                            app.connect.device_name_owed = true;
                            app.toast(format!("Failed to save computer name: {err}"));
                        }
                    }
                }
            },
        );

        divider(ui);

        // Row 3: Show As (Laptop / Desktop)
        phone_setting_row(
            ui,
            "Show As",
            "The icon phones show for it.",
            theme::text_dim(),
            174.0,
            None::<fn(&mut Ui, Pos2)>,
            |ui| {
                if accent_pill_btn(
                    ui,
                    egui::Id::unique("phone-form-desktop"),
                    "Desktop",
                    is_desktop,
                    accent,
                )
                .clicked()
                    && !is_desktop
                {
                    if let Err(err) = app.connect.manager.set_form("desktop") {
                        app.toast(format!("Could not save icon style: {err}"));
                    }
                }
                ui.add_space(6.0);
                if accent_pill_btn(
                    ui,
                    egui::Id::unique("phone-form-laptop"),
                    "Laptop",
                    !is_desktop,
                    accent,
                )
                .clicked()
                    && is_desktop
                {
                    if let Err(err) = app.connect.manager.set_form("laptop") {
                        app.toast(format!("Could not save icon style: {err}"));
                    }
                }
            },
        );
    });

    if let Some(err) = &snap.last_error {
        ui.add_space(8.0);
        ui.label(RichText::new(format!("Error: {err}")).font(theme::regular(12.5)).color(RED));
    }

    // YOUR PHONES
    phone_section_heading(ui, "YOUR PHONES");
    settings_card(ui, |ui| {
        if paired.is_empty() {
            phone_setting_row(
                ui,
                "No phones paired yet",
                "Open BitChord on your phone on this network, then pair it below.",
                theme::text_dim(),
                0.0,
                Some(|ui: &mut Ui, c: Pos2| link_icon(ui, c, "phone", 18.0, theme::text_dim())),
                |_| {},
            );
        } else {
            for (idx, phone) in paired.iter().enumerate() {
                if idx > 0 {
                    divider(ui);
                }
                let is_remote = app.connect.remote_peer.as_deref() == Some(phone.id.as_str());
                let sub = if phone.connected {
                    if let Some(st) = &phone.state
                        && st.active
                        && let Some(track) = &st.track
                    {
                        let verb = if st.playing { "Playing" } else { "Paused" };
                        format!("{verb} {}", track.title)
                    } else {
                        "Connected".to_owned()
                    }
                } else {
                    "Not on this network".to_owned()
                };
                let sub_color = if phone.connected { GREEN } else { theme::text_dim() };
                let icon_col = if phone.connected { theme::text() } else { theme::text_dim() };
                let right_w = if phone.connected { 210.0 } else { 88.0 };

                let mut do_forget = false;
                let mut do_handoff = false;
                phone_setting_row(
                    ui,
                    &phone.name,
                    &sub,
                    sub_color,
                    right_w,
                    Some(|ui: &mut Ui, c: Pos2| link_icon(ui, c, "phone", 18.0, icon_col)),
                    |ui| {
                        if accent_pill_btn(
                            ui,
                            egui::Id::unique(("phone-forget", &phone.id)),
                            "Forget",
                            false,
                            accent,
                        )
                        .clicked()
                        {
                            do_forget = true;
                        }
                        if phone.connected {
                            ui.add_space(6.0);
                            let lbl = if is_remote { "Take back" } else { "Play on phone" };
                            if accent_pill_btn(
                                ui,
                                egui::Id::unique(("phone-handoff", &phone.id)),
                                lbl,
                                is_remote,
                                accent,
                            )
                            .clicked()
                            {
                                do_handoff = true;
                            }
                        }
                    },
                );
                if do_forget {
                    match app.connect.manager.forget(&phone.id) {
                        Ok(true) => app.toast(format!("Forgot {}.", phone.name)),
                        Ok(false) => {}
                        Err(err) => app.toast(format!("Could not forget {}: {err}", phone.name)),
                    }
                } else if do_handoff {
                    if is_remote {
                        take_back_from_phone(app, &phone.id);
                    } else {
                        transfer_to_phone(app, &phone.id);
                    }
                }

                if phone.connected
                    && let Some(st) = &phone.state
                    && st.active
                {
                    ui.horizontal(|ui| {
                        ui.add_space(34.0);
                        if pill(ui, "Prev", None, false).clicked() {
                            app.connect.manager.send(
                                &phone.id,
                                SessionMessage::Control(ConnectControl {
                                    action: "previous".to_owned(),
                                    ..ConnectControl::default()
                                }),
                            );
                        }
                        let play_lbl = if st.playing { "Pause" } else { "Play" };
                        if pill(ui, play_lbl, None, false).clicked() {
                            app.connect.manager.send(
                                &phone.id,
                                SessionMessage::Control(ConnectControl {
                                    action: if st.playing { "pause" } else { "play" }.to_owned(),
                                    ..ConnectControl::default()
                                }),
                            );
                        }
                        if pill(ui, "Next", None, false).clicked() {
                            app.connect.manager.send(
                                &phone.id,
                                SessionMessage::Control(ConnectControl {
                                    action: "next".to_owned(),
                                    ..ConnectControl::default()
                                }),
                            );
                        }
                    });
                    ui.add_space(6.0);
                }

                if let Some(addons) = &phone.addons
                    && !addons.is_empty()
                {
                    ui.horizontal(|ui| {
                        ui.add_space(34.0);
                        ui.vertical(|ui| {
                            ui.set_width((ui.available_width() - 8.0).max(160.0));
                            ui.label(
                                RichText::new(format!("Addons on {}", phone.name))
                                    .font(theme::semibold(12.0))
                                    .color(theme::text_dim()),
                            );
                            ui.add_space(4.0);
                            for addon in addons {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(&addon.name)
                                                .font(theme::regular(13.0))
                                                .color(theme::text()),
                                        );
                                        if addon.kind != "module" {
                                            ui.label(
                                                RichText::new(addon.url.trim())
                                                    .font(theme::regular(11.0))
                                                    .color(theme::text_faint()),
                                            );
                                        }
                                    });
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if addon.kind == "module" {
                                            ui.label(
                                                RichText::new("Phone only")
                                                    .font(theme::regular(12.0))
                                                    .color(theme::text_faint()),
                                            );
                                        } else if !is_valid_addon_url(&addon.url) {
                                            ui.label(
                                                RichText::new("Invalid URL")
                                                    .font(theme::regular(12.0))
                                                    .color(RED),
                                            );
                                        } else if has_desktop_addon(app, &addon.url) {
                                            ui.label(
                                                RichText::new("Added")
                                                    .font(theme::regular(12.0))
                                                    .color(theme::text_dim()),
                                            );
                                        } else if pill(ui, "+ Add", None, false).clicked() {
                                            install_phone_addon(app, addon);
                                        }
                                    });
                                });
                                ui.add_space(3.0);
                            }
                        });
                    });
                    ui.add_space(6.0);
                }
            }
        }
    });

    // PHONES ON THIS NETWORK
    if !found.is_empty() {
        phone_section_heading(ui, "PHONES ON THIS NETWORK");
        settings_card(ui, |ui| {
            for (idx, dev) in found.iter().enumerate() {
                if idx > 0 {
                    divider(ui);
                }
                let this_pairing = snap
                    .pairing
                    .as_ref()
                    .filter(|p| p.device_id == dev.id && matches!(p.status, PairingStatus::Connecting | PairingStatus::Waiting));
                let sub = if let Some(p) = this_pairing {
                    if let Some(code) = &p.code {
                        format!("Code {} — accept it on the phone", format_code_display(code))
                    } else {
                        "Connecting…".to_owned()
                    }
                } else {
                    "BitChord for Android".to_owned()
                };
                let sub_color = if this_pairing.and_then(|p| p.code.as_ref()).is_some() {
                    theme::text()
                } else {
                    theme::text_dim()
                };
                let mut do_cancel = false;
                let mut do_pair = false;
                phone_setting_row(
                    ui,
                    &dev.name,
                    &sub,
                    sub_color,
                    88.0,
                    Some(|ui: &mut Ui, c: Pos2| link_icon(ui, c, "phone", 18.0, theme::text_dim())),
                    |ui| {
                        if this_pairing.is_some() {
                            if accent_pill_btn(
                                ui,
                                egui::Id::unique(("phone-cancel", &dev.id)),
                                "Cancel",
                                false,
                                accent,
                            )
                            .clicked()
                            {
                                do_cancel = true;
                            }
                        } else if accent_pill_btn(
                            ui,
                            egui::Id::unique(("phone-pair", &dev.id)),
                            "Pair",
                            !busy,
                            accent,
                        )
                        .clicked()
                            && !busy
                        {
                            do_pair = true;
                        }
                    },
                );
                if do_cancel {
                    app.connect.manager.cancel_pairing();
                } else if do_pair {
                    app.connect.manager.pair_device(&dev.id);
                }
            }
        });
    }

    if let Some(p) = &snap.pairing
        && matches!(p.status, PairingStatus::Declined | PairingStatus::Failed)
    {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let msg = p.message.as_deref().unwrap_or("Pairing failed.");
            ui.label(RichText::new(msg).font(theme::regular(12.5)).color(RED));
            if text_link(ui, egui::Id::unique("phone-pair-dismiss"), "Dismiss") {
                app.connect.manager.cancel_pairing();
            }
        });
    }

    ui.add_space(12.0);
    ui.label(
        RichText::new("A paired phone reconnects by itself, after a restart or a new IP address. Its address is looked up again each time: by name on the network, where it was last, and as the gateway when this computer is on its hotspot or USB tether.")
            .font(theme::regular(12.5))
            .color(theme::text_dim()),
    );
}

/// Settings › Device integration inside the Settings modal (Mochy Link).
pub fn devices_settings(app: &mut App, ui: &mut Ui) {
    if !app.connect.device_name_synced {
        app.connect.device_name_draft = app.connect.link.name();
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
    }
}

/// Settings › Device integration (full-page fallback for `Page::Connect`).
pub fn page(app: &mut App, ui: &mut Ui) {
    let avail = ui.available_width();
    let w = avail.min(720.0);

    ui.horizontal(|ui| {
        ui.add_space(((avail - w) / 2.0).max(0.0));
        ui.vertical(|ui| {
            ui.set_width(w);
            devices_settings(app, ui);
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

    let state = app.connect.link.state();
    let steering = state.remote.as_ref().map(|r| r.id.clone());
    if !state.devices.is_empty() {
        section_label_devices(ui, "my cool device");
        card_group(ui, |ui| {
            for (idx, dev) in state.devices.iter().enumerate() {
                if idx > 0 {
                    row_divider(ui);
                }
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
                        app.connect.defer_release_for_mochy(&dev.id);
                        app.connect.link.remote_start_async(&dev.id);
                    }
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

    section_label_devices(ui, tr!("ui-options"));
    settings_card(ui, |ui| {
        let link_name = app.connect.link.name();
        let phone_name = app.connect.manager.snapshot().device_name;
        ui.add_space(8.0);
        let row_w = ui.available_width();
        let (row_rect, _) = ui.allocate_exact_size(vec2(row_w, 40.0), Sense::hover());
        let label_g = ui.painter().layout_no_wrap(
            tr!("settings-this-computer").to_owned(),
            theme::semibold(13.5),
            theme::text(),
        );
        ui.painter().galley(
            pos2(row_rect.left() + 14.0, row_rect.center().y - label_g.size().y / 2.0),
            label_g.clone(),
            theme::text(),
        );
        let save_w = 76.0;
        let gap = 12.0;
        let input_left = row_rect.left() + 14.0 + label_g.size().x + gap;
        let input_right = (row_rect.right() - 14.0 - save_w - gap).max(input_left + 120.0);
        let input_rect = Rect::from_min_max(
            pos2(input_left, row_rect.center().y - 17.0),
            pos2(input_right, row_rect.center().y + 17.0),
        );
        ui.painter().rect_filled(input_rect, 9.0, theme::glass(0.08));
        let inner = input_rect.shrink2(vec2(10.0, 4.0));
        ui.put(
            inner,
            egui::TextEdit::singleline(&mut app.connect.device_name_draft)
                .hint_text(RichText::new(&link_name).color(theme::text_faint()))
                .font(theme::regular(13.5))
                .char_limit(40)
                .frame(egui::Frame::NONE)
                .align(egui::Align2::LEFT_CENTER)
                .desired_width(inner.width()),
        );
        let changed = app.connect.device_name_draft.trim() != link_name.trim()
            || app.connect.device_name_draft.trim() != phone_name.trim()
            || app.connect.device_name_owed;
        let save_rect = Rect::from_min_max(
            pos2(row_rect.right() - 14.0 - save_w, row_rect.center().y - 17.0),
            pos2(row_rect.right() - 14.0, row_rect.center().y + 17.0),
        );
        if action_pill_at(
            ui,
            egui::Id::unique("dev-name-save"),
            save_rect,
            tr!("settings-save"),
            false,
            changed,
        )
        .clicked()
            && changed
        {
            let name = app.connect.device_name_draft.trim().to_owned();
            let link_ok = app.connect.link.update_self(Some(name.clone()), None);
            let mgr_res = app.connect.manager.set_device_name(&name);
            match (link_ok, mgr_res) {
                (true, Ok(saved)) => {
                    app.connect.device_name_draft = saved.clone();
                    app.connect.phone_name_draft = saved;
                    app.connect.device_name_owed = false;
                    app.toast("Updated device name.");
                }
                (true, Err(err)) => {
                    app.connect.device_name_owed = true;
                    app.toast(format!("Saved for Mochy Link; Connect to Phone failed: {err}"));
                }
                (false, Ok(saved)) => {
                    app.connect.phone_name_draft = saved;
                    app.connect.device_name_owed = true;
                    app.toast("Saved for Connect to Phone; Mochy Link will retry on Save.");
                }
                (false, Err(err)) => {
                    app.connect.device_name_owed = true;
                    app.toast(format!("Failed to save PC name: {err}"));
                }
            }
        }
        ui.add_space(6.0);
        divider(ui);
        ui.add_space(4.0);
        let mut share = app.connect.link.share_local_files();
        toggle_row(ui, egui::Id::new("dev-share-local"), Some("music"), "Share local files", &mut share);
        if share != app.connect.link.share_local_files() {
            app.connect.link.update_self(None, Some(share));
        }
        ui.add_space(4.0);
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
                app.connect.defer_release_for_mochy(&dev.id);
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

// ------------------------------------------------------------------ Connect to Phone UI helpers

/// Subtle glass pill with Lucide `refresh-cw` icon for rescanning phones on the network.
fn phone_refresh_button(ui: &mut Ui, id: egui::Id, rect: Rect) -> egui::Response {
    const REFRESH_CW: &str = "M3 12a9 9 0 0 1 9-9a9.75 9.75 0 0 1 6.74 2.74L21 8M21 3v5h-5M21 12a9 9 0 0 1-9 9a9.75 9.75 0 0 1-6.74-2.74L3 16M8 16H3v5";
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Scan for phones on this network");
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(rect, rect.height() / 2.0, theme::glass(0.08 + 0.08 * hover));
    let color = theme::lerp_color(theme::text_dim(), theme::text(), hover);
    super::vector::lucide(ui, REFRESH_CW, pos2(rect.left() + 16.0, rect.center().y), 13.0, color);
    let g = painter.layout_no_wrap("Refresh".to_owned(), theme::semibold(12.5), color);
    painter.galley(pos2(rect.left() + 28.0, rect.center().y - g.size().y / 2.0), g, color);
    resp
}

/// A 3-column Connect to Phone row (`[icon] [title + subtitle] [right controls]`) where
/// icon, text block, and right-hand controls are all vertically centered against the row height.
fn phone_setting_row(
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    subtitle_color: Color32,
    control_w: f32,
    draw_icon: Option<impl FnOnce(&mut Ui, Pos2)>,
    controls: impl FnOnce(&mut Ui),
) {
    let w = ui.available_width();
    let icon_col = 34.0;
    let gap = if control_w > 0.0 { 16.0 } else { 0.0 };
    let text_w = (w - icon_col - control_w - gap).max(140.0);
    let title_g = ui
        .painter()
        .layout(title.to_owned(), theme::semibold(14.0), theme::text(), text_w);
    let sub_g = ui
        .painter()
        .layout(subtitle.to_owned(), theme::regular(12.5), subtitle_color, text_w);
    let text_h = title_g.size().y + 3.0 + sub_g.size().y;
    let h = (text_h + 24.0).max(58.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let cy = rect.center().y;

    if let Some(icon_fn) = draw_icon {
        icon_fn(ui, pos2(rect.left() + 14.0, cy));
    }

    let text_top = cy - text_h / 2.0;
    let title_h = title_g.size().y;
    ui.painter()
        .galley(pos2(rect.left() + icon_col, text_top), title_g, theme::text());
    ui.painter().galley(
        pos2(rect.left() + icon_col, text_top + title_h + 3.0),
        sub_g,
        subtitle_color,
    );

    if control_w > 0.0 {
        let right_rect = Rect::from_min_max(pos2(rect.right() - control_w, rect.top()), rect.max);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        controls(&mut child);
    }
}

fn phone_section_heading(ui: &mut Ui, label: &str) {
    ui.add_space(20.0);
    ui.label(
        RichText::new(label)
            .font(theme::bold(11.5))
            .color(theme::text_faint()),
    );
    ui.add_space(8.0);
}

fn circle_back_button(ui: &mut Ui, id: egui::Id) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 17.0, theme::glass(0.08 + 0.08 * hover));
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        icon::CHEVRON_LEFT,
        theme::icon_font(16.0),
        theme::text(),
    );
    resp.clicked()
}

fn phone_switch(ui: &mut Ui, id: egui::Id, on: &mut bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(46.0, 26.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    let t = theme::anim_bool(ui.ctx(), id, *on, 0.14).clamp(0.0, 1.0);
    let off_col = theme::glass(0.18);
    let on_col = Color32::from_rgb(0x34, 0xc7, 0x59);
    let track = Color32::from_rgba_unmultiplied(
        egui::lerp(off_col.r() as f32..=on_col.r() as f32, t) as u8,
        egui::lerp(off_col.g() as f32..=on_col.g() as f32, t) as u8,
        egui::lerp(off_col.b() as f32..=on_col.b() as f32, t) as u8,
        egui::lerp(off_col.a() as f32..=255.0, t) as u8,
    );
    let painter = ui.painter();
    painter.rect_filled(rect, 13.0, track);
    let kx = egui::lerp((rect.left() + 13.0)..=(rect.right() - 13.0), t);
    painter.circle_filled(pos2(kx, rect.center().y), 10.5, Color32::WHITE);
}

fn phone_name_box(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> egui::Response {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    ui.painter().rect_filled(rect, 8.0, theme::glass(0.09));
    let inner = rect.shrink2(vec2(10.0, 4.0));
    ui.put(
        inner,
        egui::TextEdit::singleline(text)
            .hint_text(RichText::new(hint).color(theme::text_faint()))
            .font(theme::regular(13.5))
            .char_limit(60)
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER)
            .desired_width(inner.width()),
    )
}

fn accent_pill_btn(
    ui: &mut Ui,
    id: egui::Id,
    label: &str,
    primary: bool,
    accent: Color32,
) -> egui::Response {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::semibold(13.0), Color32::WHITE);
    let w = (g.size().x + 28.0).max(64.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), id.with("h"), resp.hovered(), 0.12);
    let fill = if primary {
        accent.gamma_multiply(1.0 - 0.1 * hover)
    } else {
        theme::glass(0.10 + 0.08 * hover)
    };
    let ink = if primary { Color32::WHITE } else { theme::text() };
    let painter = ui.painter();
    painter.rect_filled(rect, 15.0, fill);
    let g = painter.layout_no_wrap(label.to_owned(), theme::semibold(13.0), ink);
    painter.galley(rect.center() - g.size() / 2.0, g, ink);
    resp
}

fn draw_wifi_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let base = pos2(c.x, c.y + 5.5);
    painter.circle_filled(base, 1.4, color);
    for r in [4.5_f32, 8.0, 11.5] {
        let pts: Vec<Pos2> = (0..=10)
            .map(|i| {
                let a = -std::f32::consts::FRAC_PI_4 * 3.0
                    + (std::f32::consts::FRAC_PI_2) * (i as f32 / 10.0);
                pos2(base.x + a.cos() * r, base.y + a.sin() * r)
            })
            .collect();
        painter.add(egui::Shape::line(pts, egui::Stroke::new(1.5, color)));
    }
}

fn draw_laptop_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let screen = Rect::from_center_size(pos2(c.x, c.y - 1.5), vec2(15.0, 10.0));
    painter.rect_stroke(screen, 2.0, egui::Stroke::new(1.5, color), egui::StrokeKind::Middle);
    painter.line_segment(
        [pos2(c.x - 9.5, c.y + 5.5), pos2(c.x + 9.5, c.y + 5.5)],
        egui::Stroke::new(1.6, color),
    );
}

fn draw_desktop_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let screen = Rect::from_center_size(pos2(c.x, c.y - 2.0), vec2(16.0, 11.0));
    painter.rect_stroke(screen, 2.0, egui::Stroke::new(1.5, color), egui::StrokeKind::Middle);
    painter.line_segment([pos2(c.x, c.y + 3.5), pos2(c.x, c.y + 6.5)], egui::Stroke::new(1.5, color));
    painter.line_segment([pos2(c.x - 4.5, c.y + 6.5), pos2(c.x + 4.5, c.y + 6.5)], egui::Stroke::new(1.5, color));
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

fn format_code_display(code: &str) -> String {
    if code.is_ascii() && code.len() == 6 {
        format!("{} {}", &code[..3], &code[3..])
    } else if code.is_empty() {
        "—".to_owned()
    } else {
        code.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_tracks(ids: &[&str]) -> Vec<Track> {
        ids.iter()
            .map(|id| Track {
                id: (*id).to_owned(),
                title: (*id).to_owned(),
                ..Track::default()
            })
            .collect()
    }

    #[test]
    fn filter_portable_skips_local_tracks_and_remaps_index() {
        let raw = vec![
            ConnectTrack { id: "local:1".to_owned(), ..ConnectTrack::default() },
            ConnectTrack { id: "dQw4w9WgXcQ".to_owned(), ..ConnectTrack::default() },
            ConnectTrack { id: "local:2".to_owned(), ..ConnectTrack::default() },
            ConnectTrack { id: "9bZkp7q19f0".to_owned(), ..ConnectTrack::default() },
        ];
        let (kept, idx) = filter_portable(raw.clone(), 3);
        assert_eq!(kept.len(), 2);
        assert_eq!(idx, Some(1));

        let (_, excluded) = filter_portable(raw, 2);
        assert_eq!(excluded, None);
    }

    #[test]
    fn jump_target_resolves_window_relative_and_closest_duplicate() {
        let tracks = mk_tracks(&["a", "b", "c", "b", "d", "b"]);
        // Window starts at 1: ["b", "c", "b", "d", "b"]
        assert_eq!(resolve_v111_jump_target(&tracks, 1, Some("b"), Some(2)), Some(3));
        assert_eq!(resolve_v111_jump_target(&tracks, 1, Some("b"), Some(4)), Some(5));
        // Unambiguous ID ("a" appears once) still resolves even if window shifted.
        assert_eq!(resolve_v111_jump_target(&tracks, 1, Some("a"), Some(0)), Some(0));
        // Duplicate ID ("b") with shifted offset picks the closest occurrence instead of dropping.
        assert_eq!(resolve_v111_jump_target(&tracks, 1, Some("b"), Some(1)), Some(1));
        assert_eq!(resolve_v111_jump_target(&tracks, 1, Some("b"), Some(3)), Some(3));
        assert_eq!(resolve_v111_jump_target(&tracks, 1, Some("missing"), Some(0)), None);
    }

    #[test]
    fn reconcile_queue_index_avoids_ambiguous_duplicate_fallback() {
        let tracks: Vec<ConnectTrack> = ["A", "B", "A", "C"]
            .into_iter()
            .map(|id| ConnectTrack { id: id.to_owned(), ..ConnectTrack::default() })
            .collect();
        // Exact match at q_index works even for duplicates.
        assert_eq!(reconcile_queue_index(&tracks, 2, Some("A")), Some(2));
        // Unique ID reconciles even when queue index is stale.
        assert_eq!(reconcile_queue_index(&tracks, 1, Some("C")), Some(3));
        // Ambiguous duplicate in a stale queue refuses to guess the first occurrence.
        assert_eq!(reconcile_queue_index(&tracks, 1, Some("A")), None);
    }

    #[test]
    fn addon_url_validation_rejects_newlines_and_preserves_path_case() {
        assert!(is_valid_addon_url("https://example.com/addon/Music"));
        assert!(!is_valid_addon_url("https://example.com/a\nhttps://evil.test/b"));
        assert!(!is_valid_addon_url("https://example.com/a\rhttps://evil.test/b"));
        assert!(!is_valid_addon_url("javascript:alert(1)"));

        assert_eq!(
            normalize_addon_url("HTTPS://Example.COM/addon/Music/"),
            "https://example.com/addon/Music"
        );
        assert_ne!(
            normalize_addon_url("https://example.com/addon/Music"),
            normalize_addon_url("https://example.com/addon/music")
        );
        assert_ne!(
            normalize_addon_url("https://example.com/addon?key=abc"),
            normalize_addon_url("https://example.com/addon?key=abc/")
        );
    }

    #[test]
    fn queue_window_respects_behind_and_ahead_limits() {
        let ids: Vec<String> = (0..220).map(|i| format!("vid_{i:07}")).collect();
        let tracks: Vec<Track> = ids
            .iter()
            .map(|id| Track { id: id.clone(), ..Track::default() })
            .collect();
        let (start, items, rel) = queue_window(&tracks, 50);
        assert_eq!(start, 50 - QUEUE_BEHIND);
        assert_eq!(rel, QUEUE_BEHIND as i32);
        assert_eq!(items.len(), QUEUE_BEHIND + 1 + QUEUE_AHEAD);
    }
}
