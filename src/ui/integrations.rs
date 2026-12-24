//! Discord, Last.fm, the system media controls, the app icon, updates and the tray.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use crate::backend;

use super::{App, dev_var, notes, updatable};

/// A close request this soon after launch is not the user: cancel it and stay up.
/// (Reports have seen the window vanish into the tray within half a second of
/// starting, behind an icon that was never drawn.)
const TRAY_GRACE: Duration = Duration::from_secs(2);
/// How often the tray icon is registered again: Shell_NotifyIcon can succeed and
/// the icon still never show (Windows), and a fresh registration heals that. Also
/// how long a failed registration waits before trying again.
const TRAY_REREGISTER: Duration = Duration::from_secs(15);
/// How many frames a show is re-asserted over, for shells that drop the first one.
const SHOW_ASSERTS: u8 = 8;

/// Outcome of verifying a pasted Discord fallback token against `/users/@me`.
pub(super) enum LinkOutcome {
    Connected(String, Option<crate::discord_link::User>),
    Failed(String),
}

/// Which Discord Rich Presence transport should carry playback right now.
///
/// Local desktop IPC is always preferred when a local Discord client is
/// answering; the linked account gateway only activates as a fallback when no
/// local desktop client is available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DiscordRoute {
    #[default]
    Off,
    WaitingForIpc,
    LocalIpc,
    AccountGateway,
}

pub(super) fn choose_discord_route(
    enabled: bool,
    has_ipc_worker: bool,
    ipc_probed: bool,
    ipc_connected: bool,
    has_token: bool,
) -> DiscordRoute {
    if !enabled {
        return DiscordRoute::Off;
    }
    if has_ipc_worker && !ipc_probed {
        return DiscordRoute::WaitingForIpc;
    }
    if ipc_connected {
        return DiscordRoute::LocalIpc;
    }
    if has_token {
        return DiscordRoute::AccountGateway;
    }
    if has_ipc_worker {
        return DiscordRoute::LocalIpc;
    }
    DiscordRoute::Off
}

pub(super) fn spawn_discord_ipc(backend: &backend::Backend) -> Option<crate::discord::Discord> {
    let wake = backend.clone();
    crate::discord::Discord::spawn(Some(Arc::new(move || wake.wake())))
}

static LINK_RESULT: std::sync::Mutex<Option<LinkOutcome>> = std::sync::Mutex::new(None);

/// What Connect does with the account lookup's answer: link the token — checked
/// when the account answered, as the gateway reports a link made while the lookup
/// couldn't run — or refuse it.
fn connect_verdict(lookup: crate::discord_link::Lookup, token: String) -> LinkOutcome {
    match lookup {
        crate::discord_link::Lookup::Account(user) => LinkOutcome::Connected(token, Some(user)),
        crate::discord_link::Lookup::Unanswered => LinkOutcome::Connected(token, None),
        crate::discord_link::Lookup::Refused => LinkOutcome::Failed(crate::discord_link::TOKEN_REFUSED_MSG.into()),
    }
}

fn new_update_notice(
    state: crate::update::State,
    announced: &mut std::collections::HashSet<String>,
    last_available: &mut Option<String>,
) -> Option<String> {
    use crate::update::State;
    let (version, key, persist) = match state {
        State::Ready { version, .. } => (version.clone(), format!("ready:{version}"), false),
        State::Available { version, missing, .. } => {
            let key = match missing {
                Some(crate::update::MissingAsset::AppImage) => format!("appimage-missing:{version}"),
                Some(crate::update::MissingAsset::Rpm) => format!("rpm-missing:{version}"),
                None => version.clone(),
            };
            (version, key, true)
        }
        _ => return None,
    };
    if !announced.insert(key.clone()) { return None }
    if persist { *last_available = Some(key); }
    Some(version)
}

#[cfg(test)]
mod update_notice_tests {
    #[test]
    fn notices_follow_the_release_and_asset_availability() {
        let mut last = Some("1".to_owned());
        let mut seen = last.clone().into_iter().collect();
        let mut notice = |version: &str, missing: bool| super::new_update_notice(
            crate::update::State::Available {
                version: version.into(),
                missing: missing.then_some(crate::update::MissingAsset::AppImage),
                url: String::new(),
            },
            &mut seen, &mut last,
        ).is_some();
        assert!(!notice("1", false));
        assert!(notice("2", true));
        assert!(!notice("2", true));
        assert!(notice("2", false));
        assert!(notice("3", true));
        assert!(!notice("2", true));
        assert!(!notice("2", false));
        assert_eq!(last.as_deref(), Some("appimage-missing:3"));
    }
}

#[cfg(test)]
mod connect_verdict_tests {
    use super::{DiscordRoute, LinkOutcome, choose_discord_route, connect_verdict};
    use crate::discord_link::{Lookup, TOKEN_REFUSED_MSG, User};

    #[test]
    fn only_a_token_discord_takes_is_linked_and_a_refusal_never_is() {
        let user = User { name: "Denji".into(), username: "denji".into(), avatar_url: None };
        assert!(matches!(
            connect_verdict(Lookup::Account(user), "token".into()),
            LinkOutcome::Connected(t, Some(u)) if t == "token" && u.name == "Denji"
        ));
        // The lookup couldn't run: link as before, the gateway says later.
        assert!(matches!(
            connect_verdict(Lookup::Unanswered, "token".into()),
            LinkOutcome::Connected(t, None) if t == "token"
        ));
        // The token is refused: a failure in the same words as the gateway's.
        assert!(matches!(
            connect_verdict(Lookup::Refused, "token".into()),
            LinkOutcome::Failed(e) if e == TOKEN_REFUSED_MSG
        ));
    }

    #[test]
    fn discord_route_prefers_local_ipc_and_falls_back_to_token_when_ipc_is_absent() {
        // Off disables both transports.
        assert_eq!(choose_discord_route(false, true, true, true, true), DiscordRoute::Off);
        // Wait for the quick initial local IPC probe before opening a token gateway.
        assert_eq!(choose_discord_route(true, true, false, false, true), DiscordRoute::WaitingForIpc);
        // Local IPC wins even when a fallback token is saved.
        assert_eq!(choose_discord_route(true, true, true, true, true), DiscordRoute::LocalIpc);
        // When local Discord desktop is closed, fall back to the saved account token.
        assert_eq!(choose_discord_route(true, true, true, false, true), DiscordRoute::AccountGateway);
        // Without a saved token, stay on the local IPC worker (will connect when Discord starts).
        assert_eq!(choose_discord_route(true, true, true, false, false), DiscordRoute::LocalIpc);
        // Builds without an IPC application id can still fall back to a saved token.
        assert_eq!(choose_discord_route(true, false, false, false, true), DiscordRoute::AccountGateway);
        assert_eq!(choose_discord_route(true, false, false, false, false), DiscordRoute::Off);
    }
}

impl App {
    pub(super) fn set_discord_enabled(&mut self, enabled: bool) {
        self.discord_enabled = enabled;
        if enabled {
            // Always bring up the local desktop IPC worker first; the account
            // gateway is only started on demand by `sync_discord` if local IPC
            // is unavailable and a fallback token is saved.
            if self.discord.is_none() {
                self.discord = spawn_discord_ipc(&self.backend);
            }
        } else {
            if let Some(discord) = self.discord.take() {
                discord.set(None);
            }
            if let Some(link) = self.discord_link.take() {
                link.shutdown();
            }
            self.discord_sent = None;
            self.discord_updates = Default::default();
            self.discord_route = DiscordRoute::Off;
        }
    }

    /// A notification when a new song starts while the window is hidden, minimized or
    /// behind other windows (the mini player on show counts as seen). Not for the song
    /// picked in the app, nor the same song again (Repeat one).
    pub(super) fn sync_song_notification(&mut self, ctx: &egui::Context) {
        if !self.song_notifications || !self.playing() || self.buffering || !crate::notify::available() {
            return;
        }
        if self.notified.as_ref().is_some_and(|(g, _)| *g == self.generation) {
            return;
        }
        let Some(t) = self.current().cloned() else { return };
        let again = self.notified.as_ref().is_some_and(|(_, id)| *id == t.id);
        self.notified = Some((self.generation, t.id.clone()));
        let focused = ctx.input(|i| i.viewport().focused) != Some(false);
        let seen = !self.window_hidden && (focused || self.mini.showing());
        if again || seen {
            return;
        }
        if self.notifier.is_none() {
            self.notifier = crate::notify::Notifier::spawn();
        }
        let Some(n) = self.notifier.clone() else { return };
        let song = crate::notify::Song {
            title: t.title.clone(),
            artist: t.artist_line(),
            cover: None,
        };
        // A local song's cover is a file already; there's nothing to download for it.
        let local = crate::local::cover_file(&t.id);
        let (art, id, generation) = (backend::art_url(&t), t.id, self.generation);
        n.expect(generation);
        let dir = self.backend.data_dir().join("notification-cover");
        let http = self.backend.http();
        self.backend.spawn(async move {
            let cover = match local {
                Some(file) => Some(file),
                None => match art {
                    Some(url) => async {
                        let bytes = http.get(&url).timeout(Duration::from_secs(5)).send().await?.error_for_status()?.bytes().await?;
                        // A new name per song: Windows keeps showing an older picture by its path.
                        let _ = std::fs::remove_dir_all(&dir);
                        std::fs::create_dir_all(&dir)?;
                        let path = dir.join(format!("{id}.jpg"));
                        std::fs::write(&path, &bytes)?;
                        anyhow::Ok(path)
                    }
                    .await
                    .inspect_err(|e| log::debug!("notification cover: {e:#}"))
                    .ok(),
                    None => None,
                },
            };
            n.show(generation, crate::notify::Song { cover, ..song });
        });
    }

    /// What's playing, as Discord would get it, paused or not.
    pub(super) fn discord_presence(&self) -> Option<crate::discord::Presence> {
        if self.finished_generation == Some(self.generation)
            && (self.resume_at.is_none() || self.sleep_blocked_generation == Some(self.generation))
        {
            return None;
        }
        let t = self.playing_track()?;
        let now = crate::unix_ms() as i64;
        // In real time: a song at 2x is over in half its length.
        let speed = self.audio.status.speed().max(0.1);
        let seek = self.audio.status.seek_revision.load(Ordering::Acquire);
        let paused = !self.playing() || self.buffering;
        let position = if paused { self.audio.status.position() } else { self.audio.status.position_smooth() };
        let position_ms = position.as_millis() as u64;
        let duration_ms = match self.audio.status.duration_ms.load(Ordering::Relaxed) {
            0 => t.duration.map_or(0, |d| u64::from(d) * 1000),
            value => value,
        };
        let start_ms = now - (position_ms as f64 / f64::from(speed)) as i64;
        let dur = (duration_ms as f64 / f64::from(speed)) as i64;
        // The stream's own sample rate can differ from the audio device's output rate.
        // The line says the tier, the bitrate and the rate: the stream's measured
        // numbers when the decoder reported them, the addon's own when it's the
        // source of truth, and the tier off the addon's info — a plain YouTube
        // stream has none, so it plays as High.
        let stats = self.stream_stats.as_ref().filter(|(g, _)| *g == self.generation).map(|(_, s)| s);
        let info = self.audio_info.as_ref().filter(|(g, _)| *g == self.generation).map(|(_, i)| i);
        let quality = match (stats, info) {
            (Some(s), Some(i)) => Some(crate::discord::quality_summary(i.tier(), s.bitrate_kbps, Some(s.sample_rate))),
            (Some(s), None) => Some(crate::discord::quality_summary("High", s.bitrate_kbps, Some(s.sample_rate))),
            (None, Some(i)) => Some(crate::discord::quality_summary(i.tier(), i.bitrate_kbps, i.sample_rate)),
            (None, None) => Some("High".to_owned()),
        };
        let code = self.jam.code();
        Some(crate::discord::Presence {
            video_id: t.id.clone(),
            title: t.title.clone(),
            artist: t.artist_line(),
            artist_id: t.first_artist_id().map(str::to_owned),
            album: t.album.as_ref().map(|a| a.name.clone()),
            album_id: t.album.as_ref().and_then(|a| a.id.clone()),
            art: backend::art_url(t),
            artist_art: self
                .artist
                .as_ref()
                .filter(|a| Some(a.id.as_str()) == t.first_artist_id())
                .and_then(|a| crate::model::pick(&a.banner, 160))
                .map(|u| crate::model::sized(u, 512)),
            quality,
            start_ms,
            end_ms: (dur > 0).then_some(start_ms + dur),
            paused,
            duration_ms,
            position_ms,
            clock: (self.generation, seek, speed.to_bits()),
            jam: (!code.is_empty()).then(|| crate::jam::share_link(&self.jam_server, &code)),
        })
    }

    /// Mirror playback into Discord. Cheap enough to run every frame: it only sends when
    /// the card would look different, as on a new song, play/pause, a seek or new settings.
    /// Local Discord desktop IPC is always preferred; a saved account token only opens its
    /// gateway as a fallback while no local Discord desktop client is answering.
    pub(super) fn sync_discord(&mut self, ctx: &egui::Context) {
        if self.discord_link.as_ref().is_some_and(|l| l.is_refused()) {
            self.handle_discord_token_refused();
        }
        if !self.discord_enabled {
            return;
        }
        if self.discord.is_none() {
            self.discord = spawn_discord_ipc(&self.backend);
        }
        let has_ipc_worker = self.discord.is_some();
        let ipc_probed = self.discord.as_ref().is_some_and(|d| d.has_probed());
        let ipc_connected = self.discord.as_ref().is_some_and(|d| d.is_connected());
        let route = choose_discord_route(
            self.discord_enabled,
            has_ipc_worker,
            ipc_probed,
            ipc_connected,
            self.discord_link_token.is_some(),
        );
        match route {
            DiscordRoute::Off => return,
            DiscordRoute::WaitingForIpc => {
                ctx.request_repaint_after(Duration::from_millis(50));
                return;
            }
            DiscordRoute::LocalIpc => {
                // Local desktop Discord is preferred: close any fallback gateway so we
                // never keep an unnecessary user-token socket open alongside local IPC.
                if let Some(link) = self.discord_link.take() {
                    link.shutdown();
                }
            }
            DiscordRoute::AccountGateway => {
                if self.discord_link.is_none() {
                    self.discord_link = Some(Arc::new(crate::discord_link::Service::new(&self.backend)));
                }
            }
        }
        if self.discord_route != route {
            // Clear any card retained by the local IPC worker when leaving LocalIpc so
            // it cannot republish a stale song if playback stops before IPC reconnects.
            if self.discord_route == DiscordRoute::LocalIpc
                && route != DiscordRoute::LocalIpc
                && let Some(d) = &self.discord
            {
                d.set(None);
            }
            self.discord_route = route;
            self.discord_sent = None;
            self.discord_updates = Default::default();
        }
        let now = std::time::Instant::now();
        let prefs = &self.discord_prefs;
        if self.discord_edit.as_ref().is_none_or(|(wanted, _)| wanted != prefs) {
            self.discord_edit = Some((prefs.clone(), now));
        }
        let (wanted, edited) = self.discord_edit.as_ref().expect("settings were sampled above");
        let settle = std::time::Duration::from_millis(600).saturating_sub(now.duration_since(*edited));
        let applied = self.discord_applied.get_or_insert_with(|| wanted.clone());
        if applied != wanted {
            if settle.is_zero()
                || wanted.hide_details != applied.hide_details
                || wanted.when_paused != applied.when_paused
            {
                applied.clone_from(wanted);
            } else {
                ctx.request_repaint_after(settle);
            }
        }
        let prefs = self.discord_applied.as_ref().expect("settings were applied above");
        let presence = self.discord_presence().filter(|p| !p.paused || prefs.when_paused);
        let want = presence.map(|p| {
            let artwork = self.discord_artwork.pictures(&self.backend, &p, prefs, self.playing_track(), false);
            crate::discord::Card::new(&p, prefs, artwork)
        });
        let same = match (&want, &self.discord_sent) {
            (Some(a), Some(b)) => a.same(b, false),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !same {
            let badge_progress = want.as_ref().zip(self.discord_sent.as_ref()).is_some_and(|(a, b)| a.same(b, true));
            let delay = self.discord_updates.delay(now, prefs.refresh_seconds, badge_progress);
            let hiding = want.is_none()
                || (prefs.hide_details
                    && self
                        .discord_sent
                        .as_ref()
                        .is_some_and(|c| c.lines.iter().any(Option::is_some) || c.annotation.is_some() || c.art.is_some() || !c.buttons.is_empty() || c.times.is_some()));
            if !hiding && !delay.is_zero() {
                ctx.request_repaint_after(delay);
                return;
            }
            self.discord_updates.record(now);
            match route {
                DiscordRoute::AccountGateway => {
                    if let (Some(link), Some(token)) = (&self.discord_link, &self.discord_link_token) {
                        link.set_presence(token.clone(), want.clone());
                    }
                }
                DiscordRoute::LocalIpc => {
                    if let Some(d) = &self.discord {
                        d.set(want.clone());
                    }
                }
                DiscordRoute::Off | DiscordRoute::WaitingForIpc => return,
            }
            self.discord_sent = want;
        }
    }

    /// Save a fallback Discord account token: validates it against `/users/@me`
    /// and files it in the OS vault only when Discord accepts it.
    pub(super) fn link_discord_token(&mut self, raw: String) {
        if self.discord_link_busy {
            return;
        }
        let Some(token) = crate::discord_link::clean_token(&raw) else {
            let msg = tr!("discord-token-invalid").to_owned();
            self.discord_link_notice = Some(msg.clone());
            self.toast(msg);
            return;
        };
        self.discord_link_notice = None;
        self.discord_link_busy = true;
        let b = self.backend.clone();
        self.backend.spawn(async move {
            let service = crate::discord_link::Service::new(&b);
            let verdict = connect_verdict(service.user_info(&token).await, token);
            let result = match verdict {
                LinkOutcome::Connected(token, user) => match crate::vault::set("discord token", b.data_dir(), token.as_bytes()) {
                    Ok(()) => LinkOutcome::Connected(token, user),
                    Err(e) => {
                        log::warn!("saving the Discord sign-in: {e}");
                        if crate::vault::get("discord token", b.data_dir()).as_deref() == Some(token.as_bytes()) {
                            LinkOutcome::Connected(token, user)
                        } else {
                            LinkOutcome::Failed(tr!("discord-token-save-failed").to_owned())
                        }
                    }
                },
                other => other,
            };
            *LINK_RESULT.lock().unwrap() = Some(result);
            b.wake();
        });
    }

    /// Outcome of the fallback token check, if one landed since last asked.
    pub(super) fn take_discord_link_result(&mut self) -> Option<LinkOutcome> {
        let r = LINK_RESULT.lock().unwrap().take()?;
        self.discord_link_busy = false;
        Some(r)
    }

    /// Remove the saved fallback account token and shut down any fallback gateway.
    pub(super) fn unlink_discord(&mut self) {
        if let Some(link) = self.discord_link.take() {
            link.shutdown();
        }
        crate::vault::delete("discord token", self.backend.data_dir());
        self.discord_link_token = None;
        self.discord_link_user = None;
        self.discord_link_notice = None;
        self.discord_token_draft.clear();
        self.discord_show_token = false;
        // Preserve active local IPC tracking when only removing a standby fallback token
        // so stopping playback still sends a clear to the local Discord client.
        let keeping_ipc = self.discord_route == DiscordRoute::LocalIpc
            && self.discord_enabled
            && self.discord.as_ref().is_some_and(|d| d.is_connected());
        if !keeping_ipc {
            self.discord_sent = None;
            self.discord_updates = Default::default();
            self.discord_route = DiscordRoute::Off;
        }
        if self.discord_enabled && self.discord.is_none() {
            self.discord = spawn_discord_ipc(&self.backend);
        }
    }

    /// Discord rejected the saved fallback token (`4004`): clear the dead token from
    /// the vault, preserve the reason on the Settings row, and keep local IPC active.
    pub(super) fn handle_discord_token_refused(&mut self) {
        log::warn!("discord link: fallback gateway refused token (4004); clearing saved token");
        self.unlink_discord();
        self.discord_link_notice = Some(crate::discord_link::TOKEN_REFUSED_MSG.to_owned());
        self.toast(crate::discord_link::TOKEN_REFUSED_MSG);
    }

    /// Tell Last.fm what's playing, and scrobble it once it has played half its length
    /// or 4 minutes (songs under 30 s don't count). Runs every frame, like Discord's.
    pub(super) fn sync_lastfm(&mut self) {
        let result = self.lastfm_result.lock().unwrap().take();
        if let Some(r) = result {
            match r {
                Ok(name) => {
                    self.toast(format!("Scrobbling to Last.fm as {name}"));
                    self.lastfm_user = Some(name);
                    self.scrobble = None;
                }
                Err(e) => self.toast(format!("Last.fm sign-in failed: {e}")),
            }
        }
        if self.lastfm_user.is_none() {
            return;
        }
        // A song's music video picked on its switch is still that song.
        let Some(t) = self.heard_song().filter(|_| self.playing() && !self.buffering) else { return };
        let pos = self.audio.status.position();
        let dur = Duration::from_millis(self.audio.status.duration_ms.load(Ordering::Relaxed));
        let now = crate::unix_secs() as i64;
        let play = crate::lastfm::Scrobble {
            artist: t.artists.first().map(|a| a.name.clone()).unwrap_or_default(),
            // The song's own title, without the translation YouTube adds ("夜に駆ける (Yoru ni Kakeru)").
            track: crate::lyrics::scrobble_title(&t.title),
            album: t.album.as_ref().map(|a| a.name.clone()),
            duration: (!dur.is_zero()).then_some(dur.as_secs() as u32),
            // When it started, in real time.
            timestamp: now - (pos.as_secs_f64() / self.audio.status.speed() as f64) as i64,
        };
        if play.artist.is_empty() {
            return;
        }
        let http = self.backend.http();
        let due = dur >= Duration::from_secs(30) && pos >= (dur / 2).min(Duration::from_secs(240));
        if self.scrobble.is_none_or(|(g, _)| g != self.generation) {
            // A play that starts past the mark was counted when it got there before,
            // unless this generation is a new play or a timestamped link.
            let unscrobbled = self.scrobble_unscrobbled_generation == Some(self.generation);
            self.scrobble = Some((self.generation, due && !unscrobbled));
            let p = play.clone();
            self.backend.spawn(async move { crate::lastfm::now_playing(&http, &p).await });
            return;
        }
        if due && self.scrobble.is_some_and(|(_, done)| !done) {
            self.scrobble = Some((self.generation, true));
            self.backend.spawn(async move { crate::lastfm::scrobble(&http, play).await });
        }
    }

    /// How long until the playing song has played enough to scrobble, while it hasn't yet:
    /// the hidden window wakes for it then (`sync_scrobbles`).
    pub(super) fn scrobble_wait(&self) -> Option<Duration> {
        if (self.lastfm_user.is_none() && self.listenbrainz_user.is_none()) || !self.playing() || self.buffering {
            return None;
        }
        let (generation, done) = self.scrobble?;
        if generation != self.generation || done {
            return None;
        }
        let dur = Duration::from_millis(self.audio.status.duration_ms.load(Ordering::Relaxed));
        if dur < Duration::from_secs(30) {
            return None;
        }
        let left = (dur / 2).min(Duration::from_secs(240)).saturating_sub(self.audio.status.position());
        // The song's position moves at its speed; a little after, so it's past the mark.
        Some(left.div_f64(f64::from(self.audio.status.speed()).max(0.1)) + Duration::from_millis(50))
    }

    pub(super) fn lastfm_sign_in(&mut self) {
        if self.lastfm_busy.swap(true, Ordering::Relaxed) {
            return;
        }
        let (busy, result, http, backend) = (self.lastfm_busy.clone(), self.lastfm_result.clone(), self.backend.http(), self.backend.clone());
        self.backend.spawn(async move {
            let r = crate::lastfm::sign_in(&http).await.map_err(|e| format!("{e:#}"));
            *result.lock().unwrap() = Some(r);
            busy.store(false, Ordering::Relaxed);
            backend.wake();
        });
    }

    pub(super) fn lastfm_sign_out(&mut self) {
        crate::lastfm::sign_out();
        self.lastfm_user = None;
        self.scrobble = None;
    }

    /// Tell ListenBrainz what's playing, and submit a listen once it has actually been
    /// listened to for half its length or 4 minutes (songs under 30 s don't count).
    pub(super) fn sync_listenbrainz(&mut self) {
        let result = self.listenbrainz_result.lock().unwrap().take();
        if let Some(r) = result {
            self.listenbrainz_web_busy = false;
            match r {
                Ok(name) => {
                    self.toast(format!("Scrobbling to ListenBrainz as {name}"));
                    self.listenbrainz_user = Some(name);
                    self.listenbrainz_show_token = false;
                    self.listenbrainz_token_draft.clear();
                    self.lb_scrobble = None;
                }
                Err(e) => {
                    if !e.is_empty() {
                        self.toast(format!("ListenBrainz sign-in failed: {e}"));
                    }
                }
            }
        }
        if self.listenbrainz_user.is_some() && !crate::listenbrainz::session_present() {
            self.listenbrainz_user = None;
            self.lb_scrobble = None;
        }
        if self.listenbrainz_user.is_none() {
            return;
        }
        let Some((track_id, artist, track, album)) = self
            .heard_song()
            .filter(|_| self.playing() && !self.buffering)
            .map(|t| {
                (
                    t.id.clone(),
                    t.artists.first().map(|a| a.name.clone()).unwrap_or_default(),
                    // The song's own title, like the Last.fm scrobble's.
                    crate::lyrics::scrobble_title(&t.title),
                    t.album.as_ref().map(|a| a.name.clone()),
                )
            })
        else {
            if let Some(st) = &mut self.lb_scrobble {
                st.pause();
            }
            return;
        };
        if artist.trim().is_empty() || track.trim().is_empty() {
            return;
        }
        let (pos, seek_rev) = self.audio.status.position_and_seek_revision();
        let dur = Duration::from_millis(self.audio.status.duration_ms.load(Ordering::Relaxed));
        let http = self.backend.http();
        let now_inst = std::time::Instant::now();
        if self.lb_scrobble.as_ref().is_none_or(|s| s.generation != self.generation) {
            let is_new_play = self.scrobble_unscrobbled_generation == Some(self.generation);
            // Transport-only restarts (quality revert, song/video switch, recovery)
            // keep the same play: carry the tracking state, updating the track id.
            let carry = !is_new_play && self.lb_scrobble.is_some();
            if carry {
                let st = self.lb_scrobble.as_mut().expect("checked above");
                st.generation = self.generation;
                st.track_id = track_id.clone();
                st.last_pos = Some(pos);
                st.last_tick = Some(now_inst);
                st.seek_revision = seek_rev;
            } else {
                let started_at = crate::unix_secs() as i64;
                self.lb_scrobble = Some(LbScrobbleState::new(
                    self.generation,
                    started_at,
                    pos,
                    now_inst,
                    seek_rev,
                    track_id.clone(),
                ));
                let play = crate::listenbrainz::Scrobble {
                    artist: artist.clone(),
                    track: track.clone(),
                    album: album.clone(),
                    duration: (!dur.is_zero()).then_some(dur.as_secs() as u32),
                    timestamp: started_at,
                };
                let snapshot = crate::listenbrainz::session_snapshot();
                self.backend.spawn(async move {
                    crate::listenbrainz::now_playing(&http, &play, snapshot).await
                });
                return;
            }
        }
        let speed = self.audio.status.speed();
        let Some(st) = &mut self.lb_scrobble else { return };
        st.advance(pos, now_inst, speed, seek_rev);
        if st.should_submit(dur, speed) {
            st.submitted = true;
            let play = crate::listenbrainz::Scrobble {
                artist,
                track,
                album,
                duration: (!dur.is_zero()).then_some(dur.as_secs() as u32),
                timestamp: st.started_at,
            };
            let snapshot = crate::listenbrainz::session_snapshot();
            self.backend.spawn(async move { crate::listenbrainz::scrobble(&http, play, snapshot).await });
        }
    }

    /// Sign in to ListenBrainz via embedded webview (captures `auth_token` after login).
    pub(super) fn listenbrainz_sign_in_web(&mut self) {
        if self.listenbrainz_busy.swap(true, Ordering::Relaxed) {
            return;
        }
        self.listenbrainz_web_busy = true;
        let profile = self.backend.data_dir().join("webview-listenbrainz");
        let profile_cleanup = profile.clone();
        let (busy, result, http, backend) = (
            self.listenbrainz_busy.clone(),
            self.listenbrainz_result.clone(),
            self.backend.http(),
            self.backend.clone(),
        );
        crate::login::spawn(crate::login::Site::ListenBrainz, profile, move |outcome| {
            let b = backend.clone();
            backend.spawn(async move {
                let res = match outcome {
                    crate::login::Outcome::Token(token) => crate::listenbrainz::sign_in_with_token(&http, &token)
                        .await
                        .map_err(|e| format!("{e:#}")),
                    crate::login::Outcome::Cancelled => Err(String::new()),
                    crate::login::Outcome::Failed(e) => Err(e),
                    crate::login::Outcome::Cookie(_) => Err("Unexpected sign-in response.".to_owned()),
                };
                *result.lock().unwrap() = Some(res);
                busy.store(false, Ordering::Relaxed);
                b.wake();
            });
            std::thread::spawn(move || crate::login::forget(&profile_cleanup));
        });
    }

    /// Sign in to ListenBrainz by validating and saving a pasted User Token.
    pub(super) fn listenbrainz_sign_in_token(&mut self, token: String) {
        if self.listenbrainz_busy.swap(true, Ordering::Relaxed) {
            return;
        }
        self.listenbrainz_web_busy = false;
        let (busy, result, http, backend) = (
            self.listenbrainz_busy.clone(),
            self.listenbrainz_result.clone(),
            self.backend.http(),
            self.backend.clone(),
        );
        self.backend.spawn(async move {
            let r = crate::listenbrainz::sign_in_with_token(&http, &token)
                .await
                .map_err(|e| format!("{e:#}"));
            *result.lock().unwrap() = Some(r);
            busy.store(false, Ordering::Relaxed);
            backend.wake();
        });
    }

    pub(super) fn listenbrainz_sign_out(&mut self) {
        crate::listenbrainz::sign_out();
        self.listenbrainz_user = None;
        self.lb_scrobble = None;
        self.listenbrainz_show_token = false;
        self.listenbrainz_token_draft.clear();
        let profile = self.backend.data_dir().join("webview-listenbrainz");
        std::thread::spawn(move || crate::login::forget(&profile));
    }

    /// Update checks: shortly after launch, then every six hours. A downloaded update is
    /// only offered as a notice; nothing installs until the user restarts for it.
    pub(super) fn tick_updates(&mut self, ctx: &egui::Context, now: f64) {
        use crate::update::{State, Updater};
        if self.updater.is_none() {
            let c = ctx.clone();
            self.updater = Some(Updater::new(self.backend.data_dir(), self.update_nightly, move || c.request_repaint()));
        }
        let Some(u) = self.updater.clone() else { return };
        let due = match self.update_checked {
            None => now > 8.0,
            Some(t) => now - t > 6.0 * 3600.0 && !matches!(u.state(), State::Ready { .. }),
        };
        let enabled = updatable() && dev_var("YTM_BACKGROUND").is_none_or(|_| dev_var("YTM_UPDATE_FORCE").is_some() || dev_var("YTM_UPDATE_FEED").is_some());
        if enabled && due {
            self.update_checked = Some(now);
            u.check();
        } else if enabled {
            // An idle app doesn't repaint on its own: wake up when the next check is due.
            let next = self.update_checked.map_or(8.0, |t| t + 6.0 * 3600.0);
            ctx.request_repaint_after(Duration::from_secs_f64((next - now).max(0.5) + 0.1));
        }
        if let Some(version) = new_update_notice(u.state(), &mut self.update_announced, &mut self.update_seen) {
            self.notes_dialog = Some(notes::NotesDialog { version, ready: true });
        }
    }

    /// Switch between the stable and nightly update channels, and look for an update
    /// on the new one right away.
    pub(super) fn set_update_nightly(&mut self, nightly: bool) {
        if nightly == self.update_nightly {
            return;
        }
        self.update_nightly = nightly;
        log::info!("update channel: {}", if nightly { "nightly" } else { "stable" });
        if let Some(u) = &self.updater {
            u.set_nightly(nightly);
            if updatable() {
                u.check();
            }
        }
    }

    /// Close the app so the downloaded update installs, then relaunch it.
    pub(super) fn restart_to_update(&mut self, ctx: &egui::Context) {
        if !self.updater.as_ref().is_some_and(|u| matches!(u.state(), crate::update::State::Ready { .. })) {
            return;
        }
        self.restart_for_update = true;
        self.quit(ctx);
    }

    /// Close and start again, e.g. so a new proxy setting takes effect.
    pub(super) fn restart(&mut self, ctx: &egui::Context) {
        self.restart_app = true;
        self.quit(ctx);
    }

    /// Close the app for real, even with "Close to tray" on.
    pub(super) fn quit(&mut self, ctx: &egui::Context) {
        self.exiting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// "Close to tray": × hides the window behind the tray icon; the icon brings it
    /// back or quits. eframe keeps running `logic` while the window is hidden.
    ///
    /// The icon itself is always up (ForkChord's tray: Open, transport, Launch at
    /// login, Quit), from the first frame, so the transport buttons work with the
    /// window open too. The hidden window must still never become unreachable, so
    /// three things hold here: a close that arrives moments after launch is treated
    /// as stale (reports have seen the window vanish into a tray whose icon was
    /// never drawn); the icon is re-registered every so often, because on Windows
    /// the shell can accept it and then never display it (taskbar replacements, a
    /// busy tray cache); and if the icon can't be had at all, a close just quits
    /// instead of hiding.
    /// Settle one expired single tray click: toggle playback (accounting for any
    /// toggle this same pass already sent, which the audio thread hasn't applied
    /// yet) or, with nothing queued, bring the window back.
    fn tray_single_click(&mut self, ctx: &egui::Context, frame: &eframe::Frame, assumed: &mut Option<bool>) {
        if self.queue.index.is_some() {
            let playing = assumed.unwrap_or_else(|| self.playing());
            if self.toggle_from(playing) {
                *assumed = Some(!playing);
            }
        } else {
            self.bring_back(ctx, is_wayland(frame));
        }
    }

    pub(super) fn tray_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        // Shells mid-refresh have been seen to drop a single show request: keep
        // re-asserting it for a few frames, focus last, once. (Before the early
        // returns below: after a show, `hidden_to_tray` is false and the rest of
        // the hide bookkeeping must not run.)
        if self.show_asserts > 0 {
            if ctx.input(|i| i.viewport().minimized == Some(true)) {
                // The user minimized it again meanwhile: their call wins.
                self.show_asserts = 0;
            } else {
                self.show_asserts -= 1;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                if self.show_asserts == 0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            }
        }
        // The icon, from the first frame on (--no-tray sessions never get one).
        // A failed registration isn't retried every frame; the next try comes at
        // the re-register interval.
        if self.tray.is_none() && !self.tray_off && !self.exiting && self.tray_error.is_none() && self.tray_retry_at.is_none_or(|t| t.elapsed() >= TRAY_REREGISTER) {
            let c = ctx.clone();
            match crate::tray::Tray::new(crate::appicon::get(self.app_icon), self.playing() || self.buffering, crate::autostart::enabled(), move || c.request_repaint()) {
                Ok(t) => {
                    log::info!("tray icon up (Open, transport, Launch at login, Quit)");
                    self.tray = Some(t);
                    self.tray_registered_at = Some(std::time::Instant::now());
                    self.tray_retry_at = None;
                }
                Err(e) => {
                    log::warn!("tray icon unavailable: {e:#}");
                    if let Some(u) = e.downcast_ref::<crate::tray::Unsupported>() {
                        // It can't work here: no retries, and the reason shows under the
                        // setting. Without an icon there'd be no way back: × just closes.
                        self.tray_error = Some(u.0.clone());
                    } else {
                        self.tray_retry_at = Some(std::time::Instant::now());
                    }
                }
            }
        }
        // The menu shows the song, with Play/Pause, Next and Previous under it, and
        // hovering the icon shows the song too; they follow the player.
        let playing = self.playing() || self.buffering;
        let song = self.current().map(|t| (t.title.clone(), t.artist_line()));
        if let Some(t) = &mut self.tray {
            t.set_now(song.as_ref().map(|(title, artist)| (title.as_str(), artist.as_str())), playing);
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.close_to_tray && !self.exiting {
            // A real click on × needs the app to have been up for a moment. The
            // upgrade/install path has been seen to deliver a close request right at
            // startup; hiding on it leaves just the (possibly undrawn) icon behind.
            if self.started_at.elapsed() < TRAY_GRACE {
                log::warn!(
                    "ignoring a close request {:.1}s after launch (too early to hide to the tray); keeping the window visible",
                    self.started_at.elapsed().as_secs_f32()
                );
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else if self.tray.is_some() {
                log::info!("closing to the tray");
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.hidden_to_tray = true;
            }
            // Without an icon there'd be no way back: the close runs as a quit.
        }
        // While the icon is up, re-register it now and then: Shell_NotifyIcon can
        // succeed and the icon still never show (the report behind this fix), and
        // a fresh registration is the only way to heal it. Windows only — macOS's
        // menu bar item and the GTK icon don't vanish like this, and re-creating
        // them would only flicker.
        #[cfg(windows)]
        if self.tray.is_some() && self.tray_registered_at.is_none_or(|t| t.elapsed() >= TRAY_REREGISTER) {
            let c = ctx.clone();
            match crate::tray::Tray::new(crate::appicon::get(self.app_icon), playing, crate::autostart::enabled(), move || c.request_repaint()) {
                Ok(t) => {
                    log::info!("re-registered the tray icon");
                    self.tray = Some(t);
                    self.tray_registered_at = Some(std::time::Instant::now());
                }
                Err(e) => {
                    log::warn!("tray icon could not be re-registered: {e:#}; bringing the window back");
                    self.show_window(ctx);
                }
            }
        }
        if self.tray.is_none() {
            return;
        }
        // The tray's clicks, handled like the keyboard's own transport keys.
        let mut assumed_playing: Option<bool> = None;
        for cmd in crate::tray::take() {
            match cmd {
                crate::tray::Cmd::Click(_) if !self.tray_click_plays => {
                    self.tray_click = None;
                    self.bring_back(ctx, is_wayland(frame));
                }
                // Playing or pausing waits to see it isn't a double-click, which shows
                // the window. The stamps are the clicks' own, not this frame's, so a
                // delayed frame draining two clicks 600 ms apart doesn't fuse them.
                crate::tray::Cmd::Click(at) => {
                    let interval = crate::tray::double_click_time();
                    if let Some(prev) = self.tray_click.take() {
                        if at.saturating_duration_since(prev) < interval {
                            self.bring_back(ctx, is_wayland(frame));
                            continue;
                        }
                        // The pending click expired at its own stamp: settle it as
                        // the single click it was before this one becomes pending.
                        self.tray_single_click(ctx, frame, &mut assumed_playing);
                    }
                    self.tray_click = Some(at);
                }
                crate::tray::Cmd::Show => self.bring_back(ctx, is_wayland(frame)),
                crate::tray::Cmd::PlayPause => {
                    let playing = assumed_playing.unwrap_or_else(|| self.playing());
                    if self.toggle_from(playing) {
                        assumed_playing = Some(!playing);
                    }
                }
                // A track change starts the successor playing whatever the assumption
                // about this track was: the next toggle reads the state fresh.
                crate::tray::Cmd::Next => {
                    self.next();
                    assumed_playing = None;
                }
                crate::tray::Cmd::Prev => {
                    self.prev();
                    assumed_playing = None;
                }
                crate::tray::Cmd::Recognize => super::recognize::toggle(self),
                crate::tray::Cmd::Autostart => {
                    let on = crate::autostart::toggle();
                    if let Some(t) = &self.tray {
                        t.set_autostart(on);
                    }
                }
                crate::tray::Cmd::Quit => {
                    self.quit(ctx);
                    break;
                }
            }
        }
        if let Some(at) = self.tray_click
            && tray_click_due(ctx, at, crate::tray::double_click_time())
        {
            self.tray_click = None;
            self.tray_single_click(ctx, frame, &mut assumed_playing);
        }
    }

    /// macOS: the red button and ⌘W hide the window and the music plays on, as Mac apps
    /// do, tray icon or not; the Dock icon brings it back (see `macos_menu`). With "Close
    /// to tray" on, `tray_window` hides it already, so this is the without-a-tray-setting
    /// case — and the tray icon itself stays up either way.
    #[cfg(target_os = "macos")]
    pub(super) fn mac_window(&mut self, ctx: &egui::Context) {
        if !self.close_to_tray && !self.exiting && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden_to_tray = true;
        }
    }

    /// Mirror player state into the macOS menu bar and run any menu commands clicked.
    #[cfg(target_os = "macos")]
    pub(super) fn sync_macos_menu(&mut self, ctx: &egui::Context) {
        use super::macos_menu::{self, Cmd, State};

        let liked = self.current().is_some_and(|t| self.liked.contains(&t.id));
        macos_menu::sync(State {
            logged_in: self.logged_in,
            account_name: self.account_name.clone(),
            has_track: self.current().is_some(),
            playing: self.playing(),
            liked,
            shuffle: self.queue.shuffled(),
            repeat: self.queue.repeat,
            muted: self.audio.volume() <= 0.0,
            queue_shown: self.queue_shown(),
            lyrics_shown: self.np_open && self.np_tab == super::NpTab::Lyrics,
            mini: self.mini.target(),
            fullscreen_player: self.fullscreen,
        });

        let cmds = macos_menu::take();
        let any_cmd = !cmds.is_empty();
        for cmd in cmds {
            let nav_page = |app: &mut Self, page: super::Page| {
                if app.fullscreen {
                    app.set_fullscreen(ctx, false);
                }
                if app.mini.target() {
                    app.actions.push(super::Action::Mini(false));
                }
                app.np_open = false;
                app.go(page);
                app.show_window(ctx);
            };
            let nav_settings = |app: &mut Self, tab: super::pages::SettingsTab| {
                nav_page(app, super::Page::Settings);
                app.settings_search.clear();
                app.settings_tab = tab;
                app.settings_page = true;
            };
            match cmd {
                Cmd::Settings => {
                    nav_page(self, super::Page::Settings);
                    self.settings_search.clear();
                    // The window may be hidden (close-to-hide): the menu bar still works
                    // there, so Settings… brings it back.
                    self.show_window(ctx);
                }
                Cmd::SettingsAccount => nav_settings(self, super::pages::SettingsTab::Account),
                Cmd::SettingsConnections => nav_settings(self, super::pages::SettingsTab::Connections),
                Cmd::SettingsDiscord => nav_settings(self, super::pages::SettingsTab::Discord),
                Cmd::SettingsPlayback => nav_settings(self, super::pages::SettingsTab::Playback),
                Cmd::SettingsEqualizer => {
                    nav_settings(self, super::pages::SettingsTab::Playback);
                    self.settings_search = tr!("settings-equalizer").to_owned();
                }
                Cmd::SettingsSources => nav_settings(self, super::pages::SettingsTab::Sources),
                Cmd::SettingsLyrics => nav_settings(self, super::pages::SettingsTab::Lyrics),
                Cmd::SettingsAppearance => nav_settings(self, super::pages::SettingsTab::Appearance),
                Cmd::SettingsGeneral => nav_settings(self, super::pages::SettingsTab::General),
                Cmd::SettingsShortcuts => nav_settings(self, super::pages::SettingsTab::Shortcuts),
                Cmd::CheckUpdates => {
                    nav_settings(self, super::pages::SettingsTab::About);
                    self.settings_search = tr!("settings-updates").to_owned();
                }
                Cmd::OpenGitHub => ctx.open_url(egui::OpenUrl::new_tab("https://github.com/LoserDenji/Bitchord-Desktop-Revived")),
                Cmd::ReportIssue => ctx.open_url(egui::OpenUrl::new_tab("https://github.com/LoserDenji/Bitchord-Desktop-Revived/issues")),
                Cmd::Quit => {
                    self.quit(ctx);
                    break;
                }
                // What the red button does: the close-to-hide of `mac_window` turns it
                // into a hide, as on the Mac.
                Cmd::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Cmd::Reopen => self.show_window(ctx),
                Cmd::NewPlaylist => self.actions.push(super::Action::NewPlaylist(Vec::new())),
                Cmd::CommandPalette => super::palette::open(self),
                Cmd::ImportFiles => self.pick_local(ctx),
                Cmd::ImportFolder => self.pick_local_folder(ctx),
                Cmd::UploadMusic => self.pick_uploads(ctx),
                Cmd::Transfer => nav_page(self, super::Page::Transfer),
                Cmd::ShowDownloads => crate::downloads::open_folder(),
                Cmd::Recognize => super::recognize::toggle(self),
                Cmd::ListenTogether => nav_page(self, super::Page::Jam),
                Cmd::Search => {
                    if self.fullscreen {
                        self.set_fullscreen(ctx, false);
                    }
                    if self.mini.target() {
                        self.actions.push(super::Action::Mini(false));
                    }
                    self.np_open = false;
                    if !matches!(self.page, super::Page::Search(_)) {
                        let q = self.search_text.trim().to_owned();
                        self.go(super::Page::Search(q));
                    }
                    self.search_refocus = true;
                    self.show_window(ctx);
                }
                Cmd::Home => nav_page(self, super::Page::Home),
                Cmd::Explore => nav_page(self, super::Page::New),
                Cmd::LibPlaylists => nav_page(self, super::Page::Library(super::LibTab::Playlists)),
                Cmd::LibLiked => nav_page(self, super::Page::Library(super::LibTab::Songs)),
                Cmd::LibSaved => nav_page(self, super::Page::Library(super::LibTab::Saved)),
                Cmd::LibAlbums => nav_page(self, super::Page::Library(super::LibTab::Albums)),
                Cmd::LibArtists => nav_page(self, super::Page::Library(super::LibTab::Artists)),
                Cmd::LibHistory => nav_page(self, super::Page::Library(super::LibTab::History)),
                Cmd::LibUploads => nav_page(self, super::Page::Library(super::LibTab::Uploads)),
                Cmd::Downloads => nav_page(self, super::Page::Downloads),
                Cmd::Back => {
                    if !self.mini.busy() {
                        self.nav_back(ctx);
                    }
                }
                Cmd::Forward => {
                    if !self.mini.busy() {
                        self.nav_forward();
                    }
                }
                Cmd::NowPlaying => {
                    if !self.mini.busy() && self.current().is_some() {
                        self.np_open = !self.np_open;
                        if self.fullscreen && !self.np_open {
                            self.set_fullscreen(ctx, false);
                        }
                        self.show_window(ctx);
                    }
                }
                Cmd::Lyrics => {
                    if !self.mini.busy() && self.current().is_some() {
                        self.toggle_lyrics();
                        self.show_window(ctx);
                    }
                }
                Cmd::Queue => {
                    if !self.mini.busy() {
                        self.toggle_queue();
                        self.show_window(ctx);
                    }
                }
                Cmd::FullScreenPlayer => {
                    if !self.mini.busy() && self.current().is_some() {
                        self.toggle_fullscreen(ctx);
                    }
                }
                Cmd::MiniPlayer => self.actions.push(super::Action::Mini(!self.mini.target())),
                Cmd::PlayPause => self.toggle(),
                Cmd::Next => self.next(),
                Cmd::Prev => self.prev(),
                Cmd::SeekForward => {
                    if self.current().is_some() {
                        let at = self.audio.status.position().as_secs_f32() + 5.0;
                        self.seek_to(Duration::from_secs_f32(at.max(0.0)));
                    }
                }
                Cmd::SeekBackward => {
                    if self.current().is_some() {
                        let at = self.audio.status.position().as_secs_f32() - 5.0;
                        self.seek_to(Duration::from_secs_f32(at.max(0.0)));
                    }
                }
                Cmd::Like => {
                    if let Some(t) = self.current().cloned() {
                        let like = !self.liked.contains(&t.id);
                        self.actions.push(super::Action::Like(t, like));
                    }
                }
                Cmd::AddToPlaylist => {
                    if let Some(t) = self.current().cloned() {
                        self.actions.push(super::Action::AddToPlaylist(vec![t]));
                    }
                }
                Cmd::SongRadio => {
                    if let Some(t) = self.current().cloned() {
                        self.actions.push(super::Action::Radio(t));
                    }
                }
                Cmd::DownloadSong => {
                    if let Some(t) = self.current().cloned() {
                        self.actions.push(super::Action::Download(t));
                    }
                }
                Cmd::ShareSong => {
                    if let Some(t) = self.current().cloned() {
                        self.actions.push(super::Action::Share(crate::model::Target::Song(t)));
                    }
                }
                Cmd::ShuffleOn => {
                    if !self.queue.shuffled() {
                        self.shuffle_toggle();
                    }
                }
                Cmd::ShuffleOff => {
                    if self.queue.shuffled() {
                        self.shuffle_toggle();
                    }
                }
                Cmd::RepeatOff => self.queue.repeat = super::Repeat::Off,
                Cmd::RepeatAll => self.queue.repeat = super::Repeat::All,
                Cmd::RepeatOne => self.queue.repeat = super::Repeat::One,
                Cmd::ClearQueue => self.actions.push(super::Action::QueueClear),
                Cmd::VolumeUp => {
                    let step = self.volume_step as f32 / 100.0;
                    let v = (self.audio.volume() + step).clamp(0.0, 1.0);
                    self.audio.set_volume(v);
                }
                Cmd::VolumeDown => {
                    let step = self.volume_step as f32 / 100.0;
                    let v = (self.audio.volume() - step).clamp(0.0, 1.0);
                    self.audio.set_volume(v);
                }
                Cmd::Mute => super::shell::toggle_mute(self, ctx),
                Cmd::SignInOut => {
                    if self.logged_in {
                        self.settle_now();
                        self.backend.request(crate::backend::Req::Logout);
                    } else {
                        self.start_sign_in(ctx);
                    }
                }
            }
        }
        if any_cmd {
            ctx.request_repaint();
        }
    }

    /// The window back for the tray's Show or a later launch. Wayland ignores Visible,
    /// un-minimizing and Focus, so there it can only ask for attention (see `tray_window`).
    pub(super) fn bring_back(&mut self, ctx: &egui::Context, wayland: bool) {
        if wayland {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        } else {
            if std::mem::take(&mut self.hidden_to_tray) {
                log::info!("bringing the window back from the tray");
            }
            // Re-asserted over the next few frames (see `tray_window`), so one dropped
            // request doesn't strand the window.
            self.show_asserts = SHOW_ASSERTS;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    /// Hidden (minimized or in the tray) for a while: give back the memory that only
    /// drawing needs. The pictures' textures and their downloaded copies go, then Windows
    /// is asked to page out what's left unused. Shown again, the covers come back from the
    /// disk cache. `YTM_TRIM_AFTER=<secs>` changes the wait. Not while the song-recognition
    /// card is up: it's a window of its own, shown with the app's hidden, and its cover
    /// would go blank.
    pub(super) fn trim_hidden(&mut self, ctx: &egui::Context) {
        if !self.window_hidden || self.recognize.phase().is_some() {
            self.hidden_since = None;
            self.trim = super::Trim::No;
            return;
        }
        // Not the pass's time: no pass runs for a minimized window, so that one stands still.
        let since = *self.hidden_since.get_or_insert_with(std::time::Instant::now);
        match self.trim {
            super::Trim::No => {
                let after = dev_var("YTM_TRIM_AFTER").and_then(|v| v.parse().ok()).unwrap_or(crate::trim::AFTER.as_secs_f64());
                let left = after - since.elapsed().as_secs_f64();
                if left > 0.0 {
                    ctx.request_repaint_after(Duration::from_secs_f64(left));
                    return;
                }
                ctx.forget_all_images();
                super::comments::forget_gifs();
                // Covered, the frame painted for it is what would show when uncovered, until
                // that's noticed: the textures go with the next frame drawn instead.
                if self.occluded {
                    self.trim = super::Trim::Page;
                    ctx.request_repaint();
                    return;
                }
                // eframe paints nothing for a minimized window, and the textures would only
                // go with the next painted frame: when it's back.
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
                ctx.request_repaint();
                self.trim = super::Trim::Paint;
            }
            super::Trim::Page => {
                crate::trim::working_set();
                self.trim = super::Trim::Done;
            }
            super::Trim::Paint | super::Trim::Done => {}
        }
    }

    /// Bring the window back (from the tray, or minimized) and to the front. The
    /// tray icon stays up, transport buttons and all.
    pub(super) fn show_window(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.hidden_to_tray) {
            log::info!("bringing the window back from the tray");
        }
        // Bring it back from being covered too: the occlusion look goes again at once.
        self.occlusion.recheck();
        // Re-asserted over the next few frames (see `tray_window`), so one dropped
        // request doesn't strand the window.
        self.show_asserts = SHOW_ASSERTS;
        self.focus_mini_switch_at = None;
        if self.focus_mini_active {
            self.focus_mini_active = false;
            self.focus_mini_interacted = false;
            self.mini.request(false);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Download the media controls' cover through our own client, into a file.
    pub(super) fn fetch_media_cover(&self, video_id: String, url: String) {
        let (slot, b) = (self.media_cover.clone(), self.backend.clone());
        let dir = self.backend.data_dir().join("media-cover");
        self.backend.spawn(async move {
            let res = async {
                let bytes = b.http().get(&url).send().await?.error_for_status()?.bytes().await?;
                // A new name per song, so Windows doesn't show a cached older cover.
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir)?;
                let path = dir.join(format!("{video_id}.jpg"));
                std::fs::write(&path, &bytes)?;
                anyhow::Ok(path)
            }
            .await;
            match res {
                Ok(path) => {
                    *slot.lock().unwrap() = Some((video_id, format!("file://{}", path.display())));
                    b.wake();
                }
                Err(e) => log::debug!("media cover: {e:#}"),
            }
        });
    }
}

/// Whether the window runs under Wayland (it can't be raised or focused there).
pub(super) fn is_wayland(frame: &eframe::Frame) -> bool {
    use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    frame.display_handle().is_ok_and(|h| matches!(h.as_raw(), RawDisplayHandle::Wayland(_)))
}

/// Per-play ListenBrainz tracking: preserves the playback-start timestamp across
/// pauses/seeks/speed changes and accumulates actual listening time while excluding
/// seek jumps, pauses, and buffering.
pub(super) struct LbScrobbleState {
    pub(super) generation: u64,
    pub(super) started_at: i64,
    pub(super) track_id: String,
    listened: Duration,
    last_pos: Option<Duration>,
    last_tick: Option<std::time::Instant>,
    seek_revision: u64,
    pub(super) submitted: bool,
}

impl LbScrobbleState {
    /// Maximum extra playback-position advance over wall-clock time before treating
    /// a jump as a forward seek rather than normal audio-buffer chunking.
    const SEEK_TOLERANCE: Duration = Duration::from_millis(750);

    pub(super) fn new(
        generation: u64,
        started_at: i64,
        pos: Duration,
        now: std::time::Instant,
        seek_revision: u64,
        track_id: String,
    ) -> Self {
        Self {
            generation,
            started_at,
            track_id,
            listened: Duration::ZERO,
            last_pos: Some(pos),
            last_tick: Some(now),
            seek_revision,
            submitted: false,
        }
    }

    pub(super) fn pause(&mut self) {
        self.last_pos = None;
        self.last_tick = None;
    }

    pub(super) fn advance(&mut self, pos: Duration, now: std::time::Instant, speed: f32, seek_revision: u64) {
        if seek_revision != self.seek_revision {
            self.seek_revision = seek_revision;
            self.last_pos = Some(pos);
            self.last_tick = Some(now);
            return;
        }
        if let (Some(prev_pos), Some(prev_tick)) = (self.last_pos, self.last_tick)
            && pos >= prev_pos
        {
            let pos_dt = pos - prev_pos;
            let wall_dt = now.saturating_duration_since(prev_tick);
            let speed = speed.max(0.25);
            let max_normal = wall_dt.mul_f64(f64::from(speed)) + Self::SEEK_TOLERANCE;
            if pos_dt <= max_normal {
                // Convert the accepted media-position delta to wall-clock time.
                self.listened += pos_dt.div_f32(speed);
            }
        }
        self.last_pos = Some(pos);
        self.last_tick = Some(now);
    }

    pub(super) fn should_submit(&self, duration: Duration, speed: f32) -> bool {
        let speed = speed.max(0.25);
        let media_threshold = (duration / 2).min(Duration::from_secs(240));
        let wall_threshold = media_threshold.div_f32(speed);
        !self.submitted
            && duration >= Duration::from_secs(30)
            && self.listened >= wall_threshold
    }
}

#[cfg(test)]
mod lb_tests {
    use super::*;

    #[test]
    fn seek_jump_and_midpoint_resume_do_not_trigger_submit() {
        let dur = Duration::from_secs(240);
        let t0 = std::time::Instant::now();
        let mut st = LbScrobbleState::new(1, 1_766_100_000, Duration::ZERO, t0, 0, String::new());

        // Play 5s normally, then seek forward to 130s in one 16ms frame.
        st.advance(Duration::from_secs(5), t0 + Duration::from_secs(5), 1.0, 0);
        st.advance(Duration::from_secs(130), t0 + Duration::from_millis(5_016), 1.0, 0);
        assert_eq!(st.listened, Duration::from_secs(5));
        assert!(!st.should_submit(dur, 1.0));

        // Explicit fractional seek (500ms) with bumped seek_revision must not add listening time.
        let mut near = LbScrobbleState::new(3, 1_766_100_200, Duration::ZERO, t0, 1, String::new());
        near.advance(Duration::from_millis(119_500), t0 + Duration::from_millis(119_500), 1.0, 1);
        near.advance(Duration::from_millis(120_000), t0 + Duration::from_millis(119_516), 1.0, 2);
        assert_eq!(near.listened, Duration::from_millis(119_500));
        assert!(!near.should_submit(dur, 1.0));

        // Resuming a 240s track past its midpoint starts at zero listening time.
        let resumed = LbScrobbleState::new(2, 1_766_100_100, Duration::from_secs(150), t0, 0, String::new());
        assert!(!resumed.should_submit(dur, 1.0));
    }

    #[test]
    fn pauses_preserve_started_at_and_exclude_paused_time() {
        let dur = Duration::from_secs(240);
        let t0 = std::time::Instant::now();
        let mut st = LbScrobbleState::new(1, 1_766_100_000, Duration::ZERO, t0, 0, String::new());

        // Listen 60s, pause for 60s, then listen another 60s -> threshold reached, started_at unchanged.
        st.advance(Duration::from_secs(60), t0 + Duration::from_secs(60), 1.0, 0);
        assert!(!st.should_submit(dur, 1.0));
        st.pause();
        st.advance(Duration::from_secs(60), t0 + Duration::from_secs(120), 1.0, 0);
        assert_eq!(st.listened, Duration::from_secs(60));
        assert!(!st.should_submit(dur, 1.0));
        st.advance(Duration::from_secs(120), t0 + Duration::from_secs(180), 1.0, 0);
        assert_eq!(st.listened, Duration::from_secs(120));
        assert!(st.should_submit(dur, 1.0));
        assert_eq!(st.started_at, 1_766_100_000);
    }
}

/// Whether a tray click made `at` has waited out `wait` (the double-click time). Until
/// then it asks for a repaint when it will have, on every pass: one asked for in the pass
/// the tray's wake runs gets lost, as egui only passes on a delay shorter than the one
/// already due, and a paused app in the tray has nothing else to wake it (#661).
fn tray_click_due(ctx: &egui::Context, at: std::time::Instant, wait: std::time::Duration) -> bool {
    let left = wait.saturating_sub(at.elapsed());
    if !left.is_zero() {
        ctx.request_repaint_after(left);
    }
    left.is_zero()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The repaint delays egui asks the window for after the tray's wake, once an idle app
    /// (paused, in the tray) runs `pass` in the pass that sees the click and the ones after.
    fn asked_after_tray_wake(pass: impl Fn(&egui::Context, usize)) -> Vec<std::time::Duration> {
        use std::sync::{Arc, Mutex};
        let ctx = egui::Context::default();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let a = asked.clone();
        ctx.set_request_repaint_callback(move |info| a.lock().unwrap().push(info.delay));
        let run = |n| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| pass(ui.ctx(), n));
            out.textures_delta.clear();
        };
        // Settle until nothing asks for a repaint any more.
        for _ in 0..20 {
            asked.lock().unwrap().clear();
            run(usize::MAX);
            if asked.lock().unwrap().is_empty() {
                break;
            }
        }
        assert!(asked.lock().unwrap().is_empty(), "never idle");
        ctx.request_repaint();
        for n in 0..3 {
            run(n);
        }
        asked.lock().unwrap().clone()
    }

    /// A tray click waits out the double-click time before it plays or pauses, and the
    /// app has to be woken then even when nothing else repaints (paused, in the tray) (#661).
    #[test]
    fn a_waiting_tray_click_wakes_the_app_when_it_is_due() {
        let (at, wait) = (std::time::Instant::now(), std::time::Duration::from_secs(60));
        let asked = asked_after_tray_wake(|ctx, n| assert!(n == usize::MAX || !tray_click_due(ctx, at, wait)));
        assert!(asked.iter().any(|d| !d.is_zero() && *d <= wait), "asked: {asked:?}");
    }
}
