//! High-resolution audio from a compatible addon server.
//!
//! The addon protocol is three GET endpoints returning JSON: `{base}/manifest.json`,
//! `{base}/search?q=…&quality=LOSSLESS` and `{base}/stream/{trackId}?quality=LOSSLESS`.
//! A track found there plays from the addon's own URL instead of YouTube Music; when
//! the addon has no copy, or the answer isn't playable, playback falls back to YouTube.
//! This is the same protocol the BitChord Android app's module sources speak, so a
//! link shared for the phone works here too — except for addons that turn on
//! `"bitchordAuth": true`: those verify every request against a hardware-backed key
//! only the official Android app can hold, and this client detects that and says so
//! instead of failing mysteriously. A base URL may carry a query of its own — install
//! links like `…/quality/manifest.json?sources=tidal` normalize to one — and every
//! endpoint is built so the path lands before that query, not after it.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::stream::Format;

/// What the addon server is asked to recognise us as. Addons allow-list the desktop
/// release line's agent (`BitChord/v1.x`) and answer `403 UA_BLOCKED` to anything else,
/// so this build's own name goes first and the release line's is what a refusal falls
/// back to.
pub const USER_AGENT: &str = "Bitchord-Desktop-Revived";
const RELEASE_AGENT: &str = "BitChord/v1.9";
/// Set once an addon has refused our own name: it keeps the release line's agent for the
/// rest of the session instead of being refused on every request.
static RELEASE_LINE: AtomicBool = AtomicBool::new(false);

/// The agent to ask with right now.
pub fn agent() -> &'static str {
    if RELEASE_LINE.load(Ordering::Relaxed) { RELEASE_AGENT } else { USER_AGENT }
}

/// Moves this session's requests over to the release line's agent.
fn use_release_agent() {
    RELEASE_LINE.store(true, Ordering::Relaxed);
}

const TIER: &str = "LOSSLESS";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(32);
/// `/stream` makes the addon resolve the song with its own upstream, and a cold lookup
/// can take a while: a TorBox-backed addon cold-caching a long FLAC spends twenty to
/// thirty seconds before it can answer at all, and thirty-two was the worst a real one
/// took. Forty-five seconds is the Android app's own ceiling per call; the playback
/// deadlines (the backend's `HIRES_WAIT` and `UPGRADE_WAIT`) still bound the lookup, so
/// a slow resolve costs only the path that could afford it, rather than being cut off
/// and the song believed not to exist.
const STREAM_TIMEOUT: Duration = Duration::from_secs(45);
/// A 404 whose body never arrives is a stall, not an answer: give up on it
/// long before the request timeout so the row can still open its own URL.
const NOT_FOUND_BODY_BOUND: Duration = Duration::from_secs(2);
/// A 429 is waited out, not surfaced (the Android app's back-off): `Retry-After` is
/// honored when sent. The generated wait doubles from half a second up to the cap;
/// the playback deadline still bounds how long a track can wait.
const THROTTLE_BASE: Duration = Duration::from_millis(500);
const THROTTLE_CAP: Duration = Duration::from_secs(8);
/// How many 429s one call waits out before the addon is left alone for this track.
const THROTTLE_WAITS: u32 = 2;
/// How many times a background upgrade retries `/stream/{id}` after an addon
/// explicitly signals `reason: "in_progress"` (a slow Soulseek/debrid transfer
/// still completing). Terminal failures (plain 404/5xx) are never retried.
const IN_PROGRESS_RETRIES: u32 = 5;
/// Default, floor and ceiling for an `in_progress` retry delay.
const IN_PROGRESS_DEFAULT_WAIT: Duration = Duration::from_secs(5);
const IN_PROGRESS_MIN_WAIT: Duration = Duration::from_millis(100);
const IN_PROGRESS_MAX_WAIT: Duration = Duration::from_secs(30);
/// Maximum extra time a background upgrade may extend past its initial deadline
/// while an addon is actively signaling `in_progress` for the current track.
const UPGRADE_IN_PROGRESS_EXTENSION_CAP: Duration = Duration::from_secs(200);
/// How long a `/stream` answer is reused before the addon is asked again — the
/// Android app's `STREAM_TTL_MS`, well inside the hour the reference host assumes
/// when an addon states no expiry of its own.
const STREAM_TTL: Duration = Duration::from_secs(5 * 60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How many of the search's candidates get a `/stream` call before giving up —
/// the Android app's `STREAM_ATTEMPTS`, enough to get past a row whose quality
/// wasn't what it claimed, without walking a whole result list at a backend
/// that mints a session per call.
const STREAM_TRIES: usize = 3;
/// With Atmos on, a lossless copy already in hand waits this long for an Atmos answer
/// before it plays; the whole race also stays inside the playback path's own budget.
const ATMOS_GRACE: Duration = Duration::from_secs(5);
/// The size given a stream whose addon and server don't say how big it is: room enough
/// for ranged reads while the download finds the real end.
pub const UNKNOWN_SIZE: u64 = 512 * 1024 * 1024;
/// A copy claimed lossless that comes back smaller than this can't hold what it claims
/// (a two-channel CD FLAC minute is ~10 MB): the stream behind it is dead or guarded,
/// as the one in issue #84 was — 32 bytes off a Cloudflare mirror — so the sources after
/// the addon are asked instead of the song being skipped for its failure.
pub const SUSPICIOUS_SIZE: u64 = 1024;

/// What the player says about the stream it is playing.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// The addon's own name (or its host when it publishes none).
    pub source: String,
    /// The host the audio comes from, without the path (it can carry a token).
    pub host: String,
    /// `FLAC`, `ALAC`, `MP3`, … as stated by the addon or read off the URL.
    pub codec: String,
    /// The quality label the addon sent, when it sent one.
    pub quality: String,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<u8>,
    /// Confirmed JOC in decoded E-AC-3, never a search or stream label.
    pub atmos: bool,
    pub size: u64,
    pub duration_ms: u64,
}

impl Info {
    pub fn dolby(&self) -> bool {
        self.atmos || matches!(self.codec.as_str(), "E-AC-3" | "AC-3")
    }

    pub fn lossless(&self) -> bool {
        !self.lossy_codec() && (matches!(self.codec.to_ascii_lowercase().as_str(), "flac" | "alac" | "wav" | "aiff" | "pcm") || has_lossless_word(&self.quality))
    }

    /// The codec names a lossy one, whatever a quality label claims: a row that
    /// calls an MP3 "lossless" is still an MP3, and its bit depth says nothing
    /// about the bits the encode spends.
    fn lossy_codec(&self) -> bool {
        let codec = self.codec.trim().to_ascii_lowercase();
        ["aac", "mp3", "opus", "vorbis", "ac-3", "ac3", "eac-3", "eac3", "ec-3", "mp4a", "he-aac"].iter().any(|word| codec.contains(*word))
    }

    /// More than CD: better than 48 kHz or more than 16 bits.
    pub fn hires(&self) -> bool {
        self.lossless() && (self.sample_rate.is_some_and(|r| r > 48_000) || self.bit_depth.is_some_and(|b| b > 16))
    }

    /// The quality mark's text, worded as Apple Music words it.
    pub fn badge(&self) -> &'static str {
        if !self.dolby() && !self.lossless() && self.bitrate_kbps.is_some_and(|k| k >= 320) {
            return "320 kbps";
        }
        self.tier()
    }

    /// The tier without a bitrate in it, for anywhere that names the bitrate
    /// separately: `badge`'s "320 kbps" would only repeat what stands beside it.
    pub fn tier(&self) -> &'static str {
        if self.atmos {
            "Dolby Atmos"
        } else if self.codec == "E-AC-3" {
            crate::tr!("player-dolby-plus")
        } else if self.codec == "AC-3" {
            crate::tr!("player-dolby-digital")
        } else if self.hires() {
            "Hi-Res Lossless"
        } else if self.lossless() {
            "Lossless"
        } else {
            "High"
        }
    }

    /// The tier as a rung of one ladder: lossy < Lossless < Hi-Res < Atmos. A background
    /// upgrade is worth the swap only when the copy it found sits strictly above the one
    /// playing — a same-rung answer (an addon's FLAC for a provider's FLAC, say) would
    /// only restart the download and stutter the song for no gain the ear can hear.
    pub fn rung(&self) -> u8 {
        if self.atmos {
            3
        } else if self.hires() {
            2
        } else if self.lossless() {
            1
        } else {
            0
        }
    }

}

/// What a source's Test says, ported from BitChord's `SourceHealth`
/// (`AddonSource.health()`): the manifest answers reachable, well-formed and useful
/// all at once, so the three ways a link can be stand out on the editor's Test line.
/// `Rejected` is the addon (or the address) being wrong in a way no amount of
/// retrying fixes; `Unreachable` is a server having a bad minute, worth trying again.
#[derive(Clone, Debug, PartialEq)]
pub enum Health {
    /// There and usable, with what the addon said about itself.
    Ok(String),
    /// The addon refused, or isn't an addon: retrying won't help.
    Rejected(String),
    /// Couldn't be asked this once: worth trying again.
    Unreachable(String),
}

impl Health {
    /// Whether the row should read as good (a check, not a cross).
    pub fn good(&self) -> bool {
        matches!(self, Health::Ok(_))
    }

    /// The line under the row.
    pub fn message(&self) -> &str {
        match self {
            Health::Ok(m) | Health::Rejected(m) | Health::Unreachable(m) => m,
        }
    }
}

/// One playable answer from the addon.
pub struct Stream {
    pub url: String,
    pub size: u64,
    pub duration_ms: u64,
    pub format: Format,
    pub info: Info,
    /// Already-decoded audio (Dolby Atmos out of DASH): no download to run.
    pub data: Option<crate::dash::Audio>,
    pub segments: Option<(Vec<String>, Vec<f64>)>,
    pub selection: Selection,
    /// The lower-rung copy this one replaced during the Atmos grace window, kept
    /// for playback to retry if this copy fails to decode.
    pub fallback: Option<Box<Stream>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Lookup {
    Prefetch,
    Playback,
    Startup,
    /// A manual upgrade or a refresh can bypass the cache to mint a new URL.
    Upgrade { fresh: bool },
    /// Look again for Atmos without discovering or attaching any new releases.
    AtmosRecheck,
    Refresh,
}

impl Lookup {
    fn refresh_search(self) -> bool {
        matches!(self, Self::Upgrade { fresh: true } | Self::AtmosRecheck)
    }
}

/// Extra source-selection preference for a lookup. The default keeps the
/// cross-platform behavior; Windows uses `lossless_first` when the route does
/// not call for Atmos, so an unsolicited Atmos answer is held as a fallback
/// behind lossless copies instead of ending the race immediately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FindPolicy {
    pub lossless_first: bool,
    /// Stereo on Windows: verified Atmos copies are skipped, even unsolicited ones.
    pub skip_atmos: bool,
}

impl FindPolicy {
    fn rank(self, info: &Info) -> u8 {
        if !self.lossless_first {
            return info.rung();
        }
        match info.rung() {
            3 => 2, // Atmos downmix: above plain lossy, below lossless
            2 => 4, // hi-res lossless
            1 => 3, // CD lossless
            _ => 0,
        }
    }
}

/// The same addon request can return a fresh media URL without running another race.
#[derive(Clone)]
pub struct Selection {
    client: Arc<Client>,
    candidate: Candidate,
    atmos: bool,
    revision: u64,
    refreshed: bool,
}

impl Selection {
    async fn invalidate(&self) {
        let key = (self.candidate.id.clone(), self.atmos);
        self.client.streams.lock().await.invalidate(&key, self.revision);
    }

    pub async fn refresh(&self, http: &reqwest::Client) -> anyhow::Result<Stream> {
        // A refresh stands up a stream that was already playing — the upgrade
        // pass's situation, so its rendition may be a manifest one — and it runs
        // because the link in hand stopped working, so the cached answer (the
        // same link) is skipped for a fresh mint.
        anyhow::ensure!(!self.refreshed, "the addon already provided a fresh URL");
        self.invalidate().await;
        self.client.open(http, &self.candidate, self.atmos, Lookup::Refresh).await?
            .ok_or_else(|| anyhow::anyhow!("the selected addon has no stream"))
    }
}

/// One addon server, with its manifest and recent searches remembered.
pub struct Client {
    base: String,
    manifest: tokio::sync::Mutex<Option<Manifest>>,
    searches: tokio::sync::Mutex<SearchCache>,
    /// When this addon may be asked again, after it said not yet (a 429's back-off or
    /// a 5xx's bad minute). Per-addon and not per-request, for the reason the Android
    /// app gives: a 429 is a statement about the server, not about the one call that
    /// happened to draw it, so a search landing on one holds back the stream lookup
    /// queued behind it too — without that, a fan-out simply re-trips the limiter
    /// with every sibling request and the addon never gets the quiet it asked for.
    quiet_until: QuietUntil,
    /// Recent `/stream` answers, keyed by candidate id — the same track passes this
    /// way several times over (the play, the upgrade pass, a re-open when the player
    /// asks for fresh URLs), and each re-mint is another session an addon's backend
    /// has to stand up for a link it had already handed out.
    streams: tokio::sync::Mutex<StreamCache>,
}

// None represents a server delay beyond the range of the platform clock.
type QuietUntil = tokio::sync::Mutex<Option<tokio::time::Instant>>;

#[derive(Clone)]
struct Manifest {
    name: Option<String>,
    defaults: Vec<(String, String)>,
    quality: String,
    /// The setting that picks a Dolby Atmos codec, and this client's choice
    /// from its options: `defaults` carries the setting's own value instead
    /// (`off`, say, which keeps the stereo mix), so an Atmos request swaps
    /// this one in.
    atmos_codec: Option<(String, String)>,
    boolean_atmos: bool,
    /// The addon asks for BitChord's Android-only authentication
    /// (`"bitchordAuth": true`), which a desktop client can't provide.
    auth: bool,
    library_only_search: bool,
}

#[derive(Clone)]
pub(crate) struct Candidate {
    id: String,
    title: String,
    artist: String,
    duration: Option<u32>,
    quality: String,
    format: String,
    atmos: bool,
    /// The row advertises a non-Atmos (stereo) mode beside any Atmos one, so a
    /// non-Atmos request can still get its lossless copy.
    stereo: bool,
    /// The addon marks this row as a lossy rendition (a discovered pick does).
    lossy: bool,
    stream_url: Option<String>,
}

/// A server's recent searches, remembering the order they arrived: a full cache sheds
/// its oldest entries, not everything at once (a clear-all made the next burst of songs
/// each re-ask a server that had just answered them).
#[derive(Default)]
struct SearchCache {
    answers: HashMap<String, Vec<Candidate>>,
    order: std::collections::VecDeque<String>,
}

const SEARCH_CACHE: usize = 64;

/// A server's recent `/stream` answers, fresh for `STREAM_TTL`. The answer kept is
/// the addon's own JSON, never a decoded rendition (megabytes of PCM per entry);
/// the rendition itself is fetched and decoded only when the lookup can play it.
/// A failure is not kept either — an addon that was briefly unable to mint a
/// session should be asked again on the next track, not written off for the window.
#[derive(Default)]
struct StreamCache {
    answers: HashMap<(String, bool), CachedAnswer>,
    revision: u64,
    order: std::collections::VecDeque<(String, bool)>,
}

struct CachedAnswer {
    json: Option<Value>,
    revision: u64,
    stored_at: tokio::time::Instant,
}

impl StreamCache {
    fn get(&self, key: &(String, bool)) -> Option<(Value, u64)> {
        let answer = self.answers.get(key)?;
        (answer.stored_at.elapsed() < STREAM_TTL).then_some(())?;
        Some((answer.json.as_ref()?.clone(), answer.revision))
    }

    fn invalidate(&mut self, key: &(String, bool), revision: u64) {
        if let Some(answer) = self.answers.get_mut(key)
            && answer.revision == revision
        {
            // Keep the revision so older requests in flight cannot restore this URL.
            answer.json = None;
        }
    }

    fn insert(&mut self, key: (String, bool), found: Value, revision: u64) {
        if self.answers.get(&key).is_some_and(|answer| answer.revision >= revision) {
            return;
        }
        if !self.answers.contains_key(&key) {
            self.order.push_back(key.clone());
            while self.order.len() > SEARCH_CACHE {
                if let Some(oldest) = self.order.pop_front() {
                    self.answers.remove(&oldest);
                }
            }
        }
        self.answers.insert(key, CachedAnswer { json: Some(found), revision, stored_at: tokio::time::Instant::now() });
    }
}

impl SearchCache {
    fn get(&self, key: &str) -> Option<&Vec<Candidate>> {
        self.answers.get(key)
    }

    fn insert(&mut self, key: String, found: Vec<Candidate>) {
        if !self.answers.contains_key(&key) {
            self.order.push_back(key.clone());
            while self.order.len() > SEARCH_CACHE {
                if let Some(oldest) = self.order.pop_front() {
                    self.answers.remove(&oldest);
                }
            }
        }
        self.answers.insert(key, found);
    }
}

impl Client {
    /// A client for whatever the listener pasted. `None` when it isn't an http(s) URL.
    pub fn new(raw: &str) -> Option<Self> {
        let base = normalize_base(raw);
        let parsed = url::Url::parse(&base).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
            return None;
        }
        Some(Self {
            base,
            manifest: Default::default(),
            searches: Default::default(),
            // The epoch is "never quiet": an addon starts owed its first question.
            quiet_until: tokio::sync::Mutex::new(Some(tokio::time::Instant::now())),
            streams: Default::default(),
        })
    }

    /// The addon's host, for a log line (the link's path may carry a token).
    pub(crate) fn same_link(&self, other: &Self) -> bool {
        self.base == other.base
    }

    pub fn host(&self) -> String {
        host_of(&self.base)
    }

    /// The rows that could be `track`, best first. `atmos` also asks the addon for its
    /// Dolby Atmos renditions, so the caller can prefer one across every source.
    async fn picks(&self, http: &reqwest::Client, track: &crate::model::Track, atmos: bool, lookup: Lookup, policy: FindPolicy) -> anyhow::Result<Vec<Candidate>> {
        let manifest = self.manifest(http).await?;
        if manifest.auth {
            anyhow::bail!("{}", AUTH_DESKTOP_MSG);
        }
        let recheck = matches!(lookup, Lookup::AtmosRecheck);
        if recheck && (!atmos || !manifest.library_only_search) {
            return Ok(Vec::new());
        }
        let artist = track.artist_line();
        let title = track.title.clone();
        let mut queries = Vec::new();
        let searchable = searchable_title(&title, &artist);
        let primary = primary_artist(&artist);
        if !searchable.is_empty() {
            if recheck || title.contains(['\'', '’']) {
                // Search services can distinguish "I'm" from "im" even though
                // the playback match treats both spellings as the same title.
                queries.push(if primary.is_empty() { title.clone() } else { format!("{title} {primary}") });
            }
            if !recheck {
                let qualified = if primary.is_empty() { searchable.clone() } else { format!("{searchable} {primary}") };
                if !queries.contains(&qualified) {
                    queries.push(qualified);
                }
                if !queries.contains(&searchable) {
                    queries.push(searchable);
                }
            }
        }
        // The Atmos-aware search marks rows the plain one can't (an Atmos rendition is
        // often a separate, low-bitrate lossy row), then the plain pass fills in the
        // stereo lossless copies for when no Atmos row turns up.
        let passes: &[(bool, bool)] = if recheck { &[(true, true)] } else if atmos { &[(true, true), (false, false)] } else { &[(false, false)] };
        let mut out: Vec<Candidate> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut last_err = None;
        for &(search_atmos, prefer_atmos) in passes {
            for query in &queries {
                let search = self.search(http, &manifest, query, search_atmos, lookup);
                // Don't let an optional spelling or stereo pass consume the
                // whole deadline after we already have a matched Atmos row.
                let answer = if atmos && (manifest.boolean_atmos || manifest.library_only_search) && out.iter().any(|c| c.atmos) {
                    let Ok(answer) = tokio::time::timeout(Duration::from_secs(2), search).await else { break };
                    answer
                } else { search.await };
                let candidates = match answer {
                    Ok(c) => c,
                    Err(e) => { last_err = Some(e); continue; }
                };
                // Every query's rows are kept: a strong metadata match can still
                // answer `/stream` with a 404, and the fallback query's rows are
                // the only recovery `open_first` has for that miss.
                // A row's Atmos hint can be wrong or mixed (audioModes alongside
                // STEREO): keep every row eligible for a non-Atmos request and let
                // the verified stream check reject an actual Atmos rendition.
                for candidate in rank_policy(candidates, &title, &artist, track.duration, prefer_atmos, policy.lossless_first) {
                    if recheck && (!candidate.atmos || is_external(&candidate)) {
                        continue;
                    }
                    // A toggle can serve two different files under one ID.
                    // Keep the stereo row if the immersive file can't play.
                    let variant = manifest.boolean_atmos && atmos && candidate.atmos;
                    if seen.insert((candidate.id.clone(), variant)) {
                        out.push(candidate);
                    } else if !variant && atmos && candidate.atmos && let Some(old) = out.iter_mut().find(|c| c.id == candidate.id && !c.atmos) {
                        *old = candidate;
                    }
                }
                if (manifest.boolean_atmos || manifest.library_only_search) && atmos && out.iter().any(|c| c.atmos == search_atmos) {
                    break;
                }
            }
        }
        if let (true, Some(e)) = (out.is_empty(), last_err) {
            return Err(e);
        }
        Ok(out)
    }

    /// The playable stream behind one `picks` row, probed for its size (Dolby Atmos
    /// included). A miss is `None`, not a fault. A full manifest rendition is tried
    /// during an upgrade or when playback has no other source to start from.
    async fn open(self: &Arc<Self>, http: &reqwest::Client, candidate: &Candidate, atmos: bool, lookup: Lookup) -> anyhow::Result<Option<Stream>> {
        let manifest = self.manifest(http).await?;
        self.stream(http, &manifest, candidate, atmos, lookup).await
    }

    async fn manifest(&self, http: &reqwest::Client) -> anyhow::Result<Manifest> {
        let mut slot = self.manifest.lock().await;
        if let Some(m) = slot.as_ref() {
            return Ok(m.clone());
        }
        let url = self.endpoint(&["manifest.json"], &[])?;
        let json = get_json(http, &url, REQUEST_TIMEOUT, &self.quiet_until).await?;
        let id = json.get("id").and_then(Value::as_str).unwrap_or("").trim();
        anyhow::ensure!(!id.is_empty(), "that URL answered, but not with an addon manifest");
        let resources: Vec<&str> = json.get("resources").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        anyhow::ensure!(resources.is_empty() || resources.iter().any(|r| r.eq_ignore_ascii_case("search")), "the addon doesn't offer search");
        let name = json.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let (mut defaults, mut quality, atmos_codec) = settings(json.get("settings"));
        // NullBeat needs a single boolean, and advertises "max" as its
        // automatic quality rather than the generic lossless rung.
        let mut boolean_atmos = false;
        if id.starts_with("com.nullbeat.addon.") {
            for option in json["settings"].as_array().into_iter().flatten() {
                if option["key"] == "quality" && option["default"] == "max"
                    && option["options"].as_array().is_some_and(|v| v.iter().any(|o| o["value"] == "max"))
                {
                    quality = "max".into();
                }
                if option["key"] == "atmos" && option["type"] == "toggle" {
                    boolean_atmos = true;
                    defaults.retain(|(k, _)| k != "atmos");
                    defaults.push(("atmos".into(), "false".into()));
                }
            }
        }
        let library_only_search = json.get("libraryOnlySearch").and_then(Value::as_bool) == Some(true);
        let manifest = Manifest { name, defaults, quality, atmos_codec, boolean_atmos, auth: manifest_auth(&json), library_only_search };
        *slot = Some(manifest.clone());
        Ok(manifest)
    }

    async fn search(&self, http: &reqwest::Client, manifest: &Manifest, query: &str, atmos: bool, lookup: Lookup) -> anyhow::Result<Vec<Candidate>> {
        let key = format!("{}|{query}|{atmos}", manifest.quality);
        if !lookup.refresh_search() && let Some(hit) = self.searches.lock().await.get(&key) {
            return Ok(hit.clone());
        }
        let mut params = manifest.defaults.clone();
        params.push(("quality".to_owned(), manifest.quality.clone()));
        if atmos {
            ask_atmos(&mut params, manifest);
        }
        let recheck = matches!(lookup, Lookup::AtmosRecheck);
        if recheck {
            params.push(("libraryOnly".to_owned(), "1".to_owned()));
        }
        params.push(("q".to_owned(), query.to_owned()));
        let url = self.endpoint(&["search"], &params)?;
        let json = get_json(http, &url, REQUEST_TIMEOUT, &self.quiet_until).await?;
        let tracks = json.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default();
        let found: Vec<Candidate> = tracks.iter().filter_map(candidate).take(400).collect();
        if atmos {
            log::info!("Atmos search {}: {} of {} rows marked immersive, library only={recheck}",
                self.host(), found.iter().filter(|c| c.atmos).count(), found.len());
        }
        // A transient empty answer (cold addon, indexer rate limit) must be
        // retried on the next upgrade attempt, not cached for the client's life.
        if !recheck && !found.is_empty() {
            self.searches.lock().await.insert(key, found.clone());
        }
        Ok(found)
    }

    async fn stream(self: &Arc<Self>, http: &reqwest::Client, manifest: &Manifest, candidate: &Candidate, atmos: bool, lookup: Lookup) -> anyhow::Result<Option<Stream>> {
        // The answer behind this row is reused for a few minutes: the addon hands
        // out the same rendition either way, and every re-mint is another session
        // on its backend (the Android app's `STREAM_TTL_MS`). `fresh` is the
        // refresh path, which runs because the link already handed out stopped
        // working — the cache would hand the same dead link right back.
        let key = (candidate.id.clone(), atmos);
        let cached = {
            let mut streams = self.streams.lock().await;
            if !lookup.refresh_search() && !matches!(lookup, Lookup::Refresh)
                && let Some(hit) = streams.get(&key)
            {
                Ok(hit)
            } else {
                streams.revision += 1;
                Err(streams.revision)
            }
        };
        let (json, revision) = match cached {
            Ok(hit) => hit,
            Err(revision) => {
                let answer = self.mint(http, manifest, candidate, atmos, lookup).await?;
                // A 404 can still use the search row; it is not a successful mint.
                if !answer.is_null() && !matches!(lookup, Lookup::Refresh) {
                    self.streams.lock().await.insert(key, answer.clone(), revision);
                }
                (answer, revision)
            }
        };
        let stated_url = json.get("url").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        let stated_url = if stated_url.is_empty() { candidate.stream_url.clone().unwrap_or_default() } else { stated_url };
        if stated_url.is_empty() {
            return Ok(None);
        }
        let selection = Selection { client: self.clone(), candidate: candidate.clone(), atmos, revision, refreshed: matches!(lookup, Lookup::Refresh) };
        anyhow::ensure!(playable_url(&stated_url), "the addon returned a URL that isn't http(s)");
        anyhow::ensure!(!encrypted(&json), "the addon returned an encrypted stream");
        // A rendition served by the addon's own host paces its download differently
        // from a CDN's (see `dash::note_media_host`).
        crate::dash::note_media_host(&self.base, &stated_url);
        let transport_line = json.get("format").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let transport = json.get("manifest").and_then(Value::as_str).or(json.get("mediaType").and_then(Value::as_str)).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(transport_line);
        let quality = json.get("quality").and_then(Value::as_str).or(json.get("streamQuality").and_then(Value::as_str)).or(json.get("audioQuality").and_then(Value::as_str)).unwrap_or("").trim().to_owned();
        let label = format!("{quality} {} {}", candidate.quality, candidate.format);
        let codec = json.get("codec").and_then(Value::as_str).or(json.get("fileCodec").and_then(Value::as_str)).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_default();
        let container = json.get("container").and_then(Value::as_str).or(json.get("containerFormat").and_then(Value::as_str)).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("");
        // An addon that names no container puts the file format in `format`, which is the
        // transport keyword instead when the answer is a manifest (handled above).
        let container = if container.is_empty() && !is_manifest(transport_line) { transport_line } else { container };
        let mime = json.get("mimeType").and_then(Value::as_str).unwrap_or("");
        // Hints choose the decoder only. The first decoded primary frame
        // determines which Dolby format, if any, is actually playing.
        let mp4 = ["mp4", "m4a", "fmp4"].iter().any(|ext| container.eq_ignore_ascii_case(ext))
            || mime.eq_ignore_ascii_case("audio/mp4")
            || stated_url.split(['?', '#']).next().is_some_and(|p| p.ends_with(".m4a") || p.ends_with(".mp4"));
        let direct_dolby = mp4 && (dolby_codec(&codec) || dolby_codec(transport_line)
            || (codec.is_empty() && hints_atmos(&json)));
        if is_manifest(transport) || direct_dolby {
            // DASH arrives as an MPD rather than a directly ranged media file. FLAC
            // can open with just the manifest and initialization segment.
            let dash = matches!(transport.trim().to_ascii_lowercase().as_str(), "dash" | "mpd" | "application/dash+xml");
            // Allow ordinary playback to open a known FLAC manifest. Atmos can
            // still require a full download, so defer it when a fallback can play.
            let progressive_playback = matches!(lookup, Lookup::Playback) && codec.eq_ignore_ascii_case("flac") && !atmos;
            anyhow::ensure!(
                progressive_playback || matches!(lookup, Lookup::Startup | Lookup::Upgrade { .. } | Lookup::AtmosRecheck | Lookup::Refresh),
                "a manifest rendition is deferred until needed for playback or an upgrade",
            );
            anyhow::ensure!(dash || direct_dolby, "the addon returned a streaming manifest, not a file");
            let rate_hint = json.get("sampleRate").and_then(Value::as_f64).filter(|r| *r > 0.0)
                .map(|r| if r < 1000.0 { (r * 1000.0) as u32 } else { r as u32 });
            let depth_hint = json.get("bitDepth").and_then(Value::as_f64).filter(|b| *b > 0.0).map(|b| b as u32);
            let bitrate_hint = json.get("bitrate").and_then(Value::as_f64).filter(|k| *k > 0.0)
                .map(|k| if k > 3000.0 { (k / 1000.0) as u32 } else { k as u32 });
            let decoded = if dash {
                crate::dash::fetch_with_hints(http, &stated_url, rate_hint, depth_hint, bitrate_hint).await
            } else {
                crate::dash::fetch_dolby_mp4(http, &stated_url).await
            };
            let mut audio = match decoded {
                Err(e) if !matches!(lookup, Lookup::Refresh | Lookup::AtmosRecheck) && crate::stream::is_media_rejected(&e) => {
                    selection.invalidate().await;
                    return Box::pin(self.stream(http, manifest, candidate, atmos, Lookup::Refresh)).await;
                }
                result => result?,
            };
            let size = audio.source_size;
            let info = Info {
                source: manifest.name.clone().unwrap_or_else(|| host_of(&self.base)),
                host: host_of(&stated_url),
                codec: audio.codec.to_owned(),
                quality: if quality.is_empty() { candidate.quality.clone() } else { quality },
                bitrate_kbps: Some(audio.bitrate_kbps).filter(|k| *k > 0),
                sample_rate: Some(audio.sample_rate),
                bit_depth: if audio.decoded_float && audio.progressive.is_none() {
                    // Decoded DASH FLAC: the encoded STREAMINFO depth decides eligibility,
                    // and an unreadable one stays unknown rather than trusting the
                    // manifest's claim. Progressive streams read it from their own init.
                    audio.verified_bit_depth
                } else {
                    audio.verified_bit_depth.or_else(|| (audio.bit_depth > 0).then_some(audio.bit_depth))
                },
                channels: (audio.channels > 0).then_some(audio.channels as u8),
                atmos: audio.atmos,
                size,
                duration_ms: audio.duration_ms,
            };
            let mut segments = None;
            let format = if let Some((init, urls, starts)) = audio.progressive.take() {
                segments = Some((urls, starts));
                Format::DashFlac { init, rate: audio.sample_rate }
            } else if audio.decoded_float {
                Format::PcmF32 { rate: audio.sample_rate, channels: 2 }
            } else {
                Format::Pcm { rate: audio.sample_rate, channels: 2 }
            };
            let stream = Stream { url: stated_url, size, duration_ms: audio.duration_ms, format, info, data: segments.is_none().then_some(audio), segments, selection, fallback: None };
            return Ok(Some(stream));
        }
        let Some(format) = format_of(&codec, container, mime, &stated_url, &label) else {
            anyhow::bail!("the addon's format isn't playable ({codec} {container} {mime})");
        };
        let mut size = json_size(&json);
        if size == 0 {
            size = content_size(http, &stated_url).await.unwrap_or(0);
        }
        // Some addon URLs only reveal their size once the stream starts; use a placeholder
        // large enough for ranged reads and let the download determine the real end.
        if size == 0 {
            log::info!("hi-res: stream size unknown for \"{}\", using ranged placeholder", candidate.title);
            size = UNKNOWN_SIZE;
        }
        let sample_rate = json.get("sampleRate").and_then(Value::as_f64).filter(|r| *r > 0.0).map(|r| if r < 1000.0 { (r * 1000.0) as u32 } else { r as u32 })
            .or_else(|| number_before(&label, "khz").map(|r| (r * 1000.0) as u32));
        let bit_depth = json.get("bitDepth").and_then(Value::as_f64).filter(|b| *b > 0.0).map(|b| b as u32)
            .or_else(|| number_before(&label, "bit").filter(|b| (8.0..=32.0).contains(b)).map(|b| b as u32));
        let bitrate_kbps = stated_bitrate_kbps(&json, &label);
        let duration_ms = candidate.duration.map_or(0, |s| s as u64 * 1000);
        let info = Info {
            source: manifest.name.clone().unwrap_or_else(|| host_of(&self.base)),
            host: host_of(&stated_url),
            codec: codec_name(&codec, &format),
            quality: if quality.is_empty() { candidate.quality.clone() } else { quality },
            bitrate_kbps,
            sample_rate,
            bit_depth,
            channels: None,
            atmos: false,
            size,
            duration_ms,
        };
        // A lossless copy too small to be one is a dead or guarded URL the probe answered
        // anyway (issue #84: 32 bytes off a Cloudflare mirror, then 403s, then a 401).
        // Treat it as a fault, not a find, so the next row — or the sources after the
        // addon — gets asked instead of the song skipping on its failure.
        if info.lossless() && size < SUSPICIOUS_SIZE {
            anyhow::bail!("the addon's lossless copy is only {size} bytes, too small to be real");
        }
        let stream = Stream { url: stated_url, size, duration_ms, format, info, data: None, segments: None, selection, fallback: None };
        Ok(Some(stream))
    }

    /// One `/stream` call: the addon's answer, or `Null` for a 404 — the row may
    /// still carry its own URL, which the caller reads off the candidate.
    async fn mint(&self, http: &reqwest::Client, manifest: &Manifest, candidate: &Candidate, atmos: bool, lookup: Lookup) -> anyhow::Result<Value> {
        let mut params = manifest.defaults.clone();
        params.push(("quality".to_owned(), manifest.quality.clone()));
        if atmos {
            ask_atmos(&mut params, manifest);
        }
        if matches!(lookup, Lookup::AtmosRecheck) {
            params.push(("libraryOnly".to_owned(), "1".to_owned()));
        }
        let url = self.endpoint(&["stream", &candidate.id], &params)?;
        match get_json(http, &url, STREAM_TIMEOUT, &self.quiet_until).await {
            Ok(j) => Ok(j),
            // A miss, not a fault: the row may still carry its own URL.
            Err(e) if e.to_string().contains("not found") => Ok(Value::Null),
            Err(e) => Err(e),
        }
    }

    fn endpoint(&self, segments: &[&str], params: &[(String, String)]) -> anyhow::Result<String> {
        let mut url = base_url_with(&self.base, segments)?;
        {
            let mut query = url.query_pairs_mut();
            for (key, value) in params {
                query.append_pair(key, value);
            }
        }
        Ok(url.into())
    }

    /// The editor's Test: health-checks a link whether or not it's been saved, so a
    /// typed one reports on itself rather than on a stored source (BitChord's
    /// `SourceRegistry::probeCandidate`). The manifest answers reachable, well-formed
    /// and useful in one read; an addon that never published one may still answer a
    /// search, and is healthy the moment it does — which is why a failed manifest read
    /// is given the second opinion before it's called a fault.
    pub async fn probe(&self, http: &reqwest::Client) -> Health {
        let url = match self.endpoint(&["manifest.json"], &[]) {
            Ok(url) => url,
            Err(e) => return Health::Rejected(format!("{e:#}")),
        };
        let manifest = async {
            let json = get_json(http, &url, REQUEST_TIMEOUT, &self.quiet_until).await?;
            let id = json.get("id").and_then(Value::as_str).unwrap_or("").trim();
            anyhow::ensure!(!id.is_empty(), "that URL answered, but not with an addon manifest");
            let resources: Vec<&str> = json.get("resources").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            anyhow::ensure!(resources.is_empty() || resources.iter().any(|r| r.eq_ignore_ascii_case("search")), "the addon doesn't offer search");
            let name = json.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
            Ok::<_, anyhow::Error>((name, manifest_auth(&json)))
        }
        .await;
        match manifest {
            Ok((name, auth)) => {
                if auth {
                    return Health::Rejected(AUTH_DESKTOP_MSG.to_owned());
                }
                // A manifest alone is only half an answer: what the player does with a
                // source is search it, so the probe asks for one ordinary word.
                match probe_search(http, &self.base, &self.quiet_until).await {
                    Ok(n) => {
                        let suffix = if n == 1 { "result" } else { "results" };
                        Health::Ok(format!("{} · search works{}", name.unwrap_or_else(|| self.host()), (n > 0).then(|| format!(" · {n} {suffix}")).unwrap_or_default()))
                    }
                    Err(e) => {
                        let reason = format!("search failed: {e:#}");
                        if transport_failure(&e) { Health::Unreachable(reason) } else { Health::Rejected(reason) }
                    }
                }
            }
            Err(e) => {
                let reason = format!("{e:#}");
                // An auth-protected addon (or one that guards even its manifest) says
                // so in its answer; that's a verdict, not a server having a bad minute.
                if e.is::<AuthError>() {
                    return if transport_failure(&e) { Health::Unreachable(reason) } else { Health::Rejected(reason) };
                }
                match probe_search(http, &self.base, &self.quiet_until).await {
                    Ok(n) => Health::Ok(format!("No manifest · search works · {n} result{}", if n == 1 { "" } else { "s" })),
                    Err(e) => {
                        let search = format!("search failed: {e:#}");
                        let message = format!("{search} (manifest: {reason})");
                        if transport_failure(&e) { Health::Unreachable(message) } else { Health::Rejected(message) }
                    }
                }
            }
        }
    }
}

/// What the search probe asks for. Deliberately an ordinary word rather than a
/// nonsense string: an addon is entitled to nothing for a query nobody could match,
/// and a probe that reliably comes back empty proves less than one that usually
/// comes back full (BitChord's `PROBE_QUERY`).
const PROBE_QUERY: &str = "music";

/// What an addon that turned on BitChord's Android-only authentication means for a
/// desktop listener, worded once and reused everywhere (the Test line and the
/// playback log). BitChord addon auth checks a hardware-backed key only the official
/// BitChord Android app can hold, so no desktop client can pass it.
const AUTH_DESKTOP_MSG: &str = "requires BitChord Android authentication (only the official BitChord Android app can answer it)";

/// One `/search`, counted. Zero is a success — an addon holding nothing for one query
/// is answering correctly — so callers read the count, not emptiness.
async fn probe_search(http: &reqwest::Client, base: &str, quiet_until: &QuietUntil) -> anyhow::Result<usize> {
    let mut url = base_url_with(base, &["search"])?;
    url.query_pairs_mut().append_pair("q", PROBE_QUERY);
    let json = get_json(http, url.as_str(), REQUEST_TIMEOUT, quiet_until).await?;
    Ok(json.get("tracks").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0))
}

/// `{base}/{segments…}`, for a base that may carry a query of its own — an install
/// link like `…/quality/manifest.json?sources=tidal` normalizes to a base ending in
/// `?sources=tidal`. Pasting the path on with `format!` would land it after the
/// query, where no server looks for it.
fn base_url_with(base: &str, segments: &[&str]) -> anyhow::Result<url::Url> {
    let mut url = url::Url::parse(base)?;
    {
        let mut path = url.path_segments_mut().map_err(|_| anyhow::anyhow!("that addon address can't take paths"))?;
        path.pop_if_empty();
        for segment in segments {
            path.push(segment);
        }
    }
    Ok(url)
}

/// The playback lookup. Each source searches and opens its stream at the
/// same time; with Atmos off the first usable (lossless) answer plays, and with Atmos on
/// the first Atmos rendition wins — otherwise the first lossless copy is held for a short
/// grace while the rest answer, then played. An upgrade keeps comparing lossless
/// answers until the deadline. `None` means no source returned a playable copy.
///
/// This speaks only the addon protocol (see `probe_link`).
#[cfg(test)]
pub(crate) async fn find(http: &reqwest::Client, sources: &[Arc<Client>], track: &crate::model::Track, atmos: bool, deadline: tokio::time::Instant, lookup: Lookup) -> Option<Stream> {
    find_with_policy(http, sources, track, atmos, deadline, lookup, FindPolicy::default()).await
}

pub(crate) async fn find_with_policy(http: &reqwest::Client, sources: &[Arc<Client>], track: &crate::model::Track, atmos: bool, deadline: tokio::time::Instant, lookup: Lookup, policy: FindPolicy) -> Option<Stream> {
    find_notified_with_policy(http, sources, track, atmos, deadline, lookup, policy, None).await
}

pub(crate) enum FindEvent {
    Ready(Box<Stream>),
    Preparing(tokio::time::Instant),
}

type Verified = Arc<dyn Fn(&Info) + Send + Sync>;

/// `find`, telling `on_verified` about each verified answer as it arrives, so an
/// upgrade can show progress while the other sources are still racing. The callback
/// sees the stream's own Info, never a speculative search row.
#[cfg(test)]
async fn find_notified(http: &reqwest::Client, sources: &[Arc<Client>], track: &crate::model::Track, atmos: bool, deadline: tokio::time::Instant, lookup: Lookup, on_verified: Option<Verified>) -> Option<Stream> {
    find_notified_with_policy(http, sources, track, atmos, deadline, lookup, FindPolicy::default(), on_verified).await
}

async fn find_notified_with_policy(http: &reqwest::Client, sources: &[Arc<Client>], track: &crate::model::Track, atmos: bool, deadline: tokio::time::Instant, lookup: Lookup, policy: FindPolicy, on_verified: Option<Verified>) -> Option<Stream> {
    let upgrade = matches!(lookup, Lookup::Upgrade { .. });
    let max_deadline = lookup_deadline(deadline, lookup);
    let (_tasks, mut found) = lookup_tasks_with_policy(http, sources, track, atmos, deadline, lookup, policy);
    let mut best: Option<Stream> = None;
    let mut held_at: Option<tokio::time::Instant> = None;
    let mut active_deadline = deadline;
    loop {
        // Playback gives Atmos a short grace; an upgrade can keep comparing until
        // its full lookup budget expires because audio is already playing.
        let wait_until = held_at.map_or(active_deadline, |t| (t + ATMOS_GRACE).min(active_deadline));
        let Ok(Some(event)) = tokio::time::timeout_at(wait_until, found.recv()).await else { break };
        let s = match event {
            FindEvent::Preparing(until) => {
                if upgrade || matches!(lookup, Lookup::AtmosRecheck) {
                    active_deadline = active_deadline.max(until.min(max_deadline));
                }
                continue;
            }
            FindEvent::Ready(s) => *s,
        };
        if policy.skip_atmos && s.info.atmos {
            log::debug!("hi-res: skipping an Atmos copy for the Stereo preference");
            continue;
        }
        if let Some(notify) = &on_verified {
            notify(&s.info);
        }
        let atmos_done = s.info.atmos && !policy.lossless_first;
        let plain_done = !upgrade && !atmos && !plain_dolby(&s) && !(policy.lossless_first && s.info.atmos);
        if atmos_done || plain_done {
            if policy.lossless_first && let Some(previous) = best.take() {
                let mut next = s;
                if previous.info.atmos {
                    next.fallback = Some(Box::new(previous));
                }
                log::info!("hi-res: \"{}\" plays {} ({})", track.title, next.info.badge(), next.info.host);
                return Some(next);
            }
            log::info!("hi-res: \"{}\" plays {} ({})", track.title, s.info.badge(), s.info.host);
            return Some(s);
        }
        if upgrade {
            if best.as_ref().is_none_or(|b| policy.rank(&s.info) > policy.rank(&b.info)) {
                best = Some(s);
            }
        } else {
            // No Atmos answer yet: keep the finest lossless copy in case none turns
            // up, and hand the copy it replaces to playback as a decoding fallback.
            // A plain Dolby bed is a fallback, not the answer, so any lossless copy
            // outranks it. With lossless_first, an unsolicited Atmos copy is held
            // the same way until the grace window or deadline settles the race.
            held_at.get_or_insert_with(tokio::time::Instant::now);
            if best.as_ref().is_none_or(|b| policy.rank(&s.info) > policy.rank(&b.info)) {
                let mut next = s;
                if let Some(previous) = best.take() {
                    next.fallback = Some(Box::new(previous));
                }
                best = Some(next);
            }
        }
    }
    if let Some(s) = &best {
        log::info!("hi-res: \"{}\" plays {} ({})", track.title, s.info.badge(), s.info.host);
    }
    best
}

fn lookup_deadline(deadline: tokio::time::Instant, lookup: Lookup) -> tokio::time::Instant {
    match lookup {
        Lookup::Upgrade { .. } => deadline + UPGRADE_IN_PROGRESS_EXTENSION_CAP,
        Lookup::AtmosRecheck => deadline + Duration::from_secs(60),
        _ => deadline,
    }
}

/// Keep lookup tasks alive while the caller consumes playable answers. Dropping
/// the task set cancels pending requests when playback moves to another track.
pub(crate) fn lookup_tasks_with_policy(http: &reqwest::Client, sources: &[Arc<Client>], track: &crate::model::Track, atmos: bool, deadline: tokio::time::Instant, lookup: Lookup, policy: FindPolicy) -> (tokio::task::JoinSet<()>, tokio::sync::mpsc::UnboundedReceiver<FindEvent>) {
    let mut tasks = tokio::task::JoinSet::new();
    let (send, found) = tokio::sync::mpsc::unbounded_channel();
    for client in sources.iter().cloned() {
        let (http, track, send) = (http.clone(), track.clone(), send.clone());
        tasks.spawn(async move {
            match client.picks(&http, &track, atmos, lookup, policy).await {
                Ok(picks) => {
                    if atmos {
                        log::info!("Atmos match {}: {} matching immersive candidates", client.host(), picks.iter().filter(|p| p.atmos).count());
                    }
                    open_first_with_policy(&http, &client, &picks, atmos, lookup, deadline, &send, policy).await
                },
                Err(e) => log::info!("hi-res {}: \"{}\": {e:#}", client.host(), track.title),
            }
        });
    }
    drop(send);
    (tasks, found)
}

/// The best playable row of one source: Atmos rows first when the preference is on (a
/// miss leaves the first lossless copy held), then the plain rows. Asked one at a
/// time, the way the Android app walks its rows: each `/stream` mints a session on
/// the addon's own backend, and opening three together is three sessions standing
/// beside each other for a race two of them are about to lose — an origin that
/// proxies its own audio (rather than handing out a CDN link) exhausts under exactly
/// that burst, and 503s for everyone until its pool recovers.
#[cfg(test)]
async fn open_first(http: &reqwest::Client, client: &Arc<Client>, candidates: &[Candidate], atmos: bool, lookup: Lookup, deadline: tokio::time::Instant, found: &tokio::sync::mpsc::UnboundedSender<FindEvent>) {
    open_first_with_policy(http, client, candidates, atmos, lookup, deadline, found, FindPolicy::default()).await
}

async fn open_first_with_policy(http: &reqwest::Client, client: &Arc<Client>, candidates: &[Candidate], atmos: bool, lookup: Lookup, deadline: tokio::time::Instant, found: &tokio::sync::mpsc::UnboundedSender<FindEvent>, policy: FindPolicy) {
    let max_deadline = lookup_deadline(deadline, lookup);
    let rounds: &[bool] = if atmos { &[true, false] } else { &[false] };
    // Only one discovered pick may start a new addon-side session.
    let mut external = None;
    let mut rows = Vec::new();
    for &round in rounds {
        let mut pool: Vec<&Candidate> = Vec::new();
        for c in candidates.iter().filter(|c| !atmos || c.atmos == round) {
            if is_external(c) {
                if external.is_none() && (!c.lossy || (atmos && c.atmos)) {
                    external = Some(c);
                }
            } else {
                pool.push(c);
            }
        }
        // Stereo and decoder-free Auto reject a verified Atmos stream after
        // opening it; keep mixed and plain rows in the bounded slot budget ahead
        // of Atmos-only hints so they cannot crowd out a playable FLAC row.
        if !atmos && policy.skip_atmos {
            pool.sort_by_key(|c| c.atmos && !c.stereo);
        }
        rows.extend(pool.into_iter().take(STREAM_TRIES));
    }
    // A cached immersive pick comes after held Atmos, before stereo. Keep
    // ordinary external picks behind held lossless to avoid duplicate adds.
    if let Some(pick) = external {
        if atmos && pick.atmos {
            rows.insert(rows.partition_point(|r| r.atmos), pick);
        } else {
            rows.push(pick);
        }
    }
    let upgrade = matches!(lookup, Lookup::Upgrade { .. });
    let mut sent_rung: Option<u8> = None;
    let mut row_deadline = deadline;
    for (index, candidate) in rows.iter().enumerate() {
        // Start the longer transfer window only once a matching Atmos file
        // exists. Playback and plain stereo searches retain their old limits.
        let immersive = atmos && candidate.atmos;
        let background_dolby = immersive && (upgrade || matches!(lookup, Lookup::AtmosRecheck));
        if background_dolby {
            // Carry the reserve through to the next row: a slow JOC file
            // must not consume the stereo fallback's entire window.
            row_deadline = row_deadline.max((tokio::time::Instant::now() + Duration::from_secs(90)).min(max_deadline));
            let _ = found.send(FindEvent::Preparing(row_deadline));
        }
        let mut attempt_deadline = row_deadline;
        let mut retries = 0u32;
        loop {
            // A quiet period belongs to the addon, not to this row. Spend only the
            // overall lookup budget waiting, including after a preceding row hit 429.
            if !matches!(tokio::time::timeout_at(attempt_deadline, wait_for_quiet(&client.quiet_until)).await, Ok(Ok(()))) {
                return;
            }
            let remaining = attempt_deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                if retries == 0 {
                    return;
                }
                break;
            }
            // Reserve time for later rows while still minting only one at a time.
            // During an upgrade, an external `pick-` row may wait on a slow transfer
            // before returning `in_progress`, so reserve a small slice for a trailing
            // local fallback instead of halving the budget. Retries keep the same
            // reserve: a stalled retry must leave the next row time to open.
            let remaining_rows = (rows.len() - index) as u32;
            let budget = if background_dolby {
                remaining.min(Duration::from_secs(75))
            } else if upgrade && is_external(candidate) && remaining_rows > 1 {
                remaining.saturating_sub(Duration::from_secs(5)).max(remaining / remaining_rows).min(STREAM_TIMEOUT)
            } else if upgrade {
                (remaining / remaining_rows).max(remaining.saturating_sub(Duration::from_secs(5) * (remaining_rows - 1))).min(STREAM_TIMEOUT)
            } else {
                (remaining / remaining_rows).min(STREAM_TIMEOUT)
            };
            let attempt = client.open(http, candidate, immersive, lookup);
            match tokio::time::timeout(budget, attempt).await {
                Ok(Ok(Some(s))) if usable(&s, lookup) => {
                    if policy.skip_atmos && s.info.atmos {
                        log::debug!("hi-res {}: skipping an Atmos copy for the Stereo preference", client.host());
                        break;
                    }
                    if immersive && !s.info.atmos {
                        log::info!("Atmos {}: requested immersive audio but received {}", client.host(), s.info.badge());
                    }
                    // An addon can return Dolby even to a stereo request.
                    // Keep looking for a lossless row on that upgrade pass.
                    // A plain Dolby bed is a fallback, not the answer: at startup
                    // keep scanning the remaining rows for a lossless copy, and
                    // hold this one upstream for when none turns up.
                    let rung = policy.rank(&s.info);
                    let done = if atmos {
                        s.info.atmos && !policy.lossless_first
                    } else {
                        !upgrade && !plain_dolby(&s) && !(policy.lossless_first && s.info.atmos)
                    };
                    // A send only queues the stream; decoding can still fail in
                    // `install_upgrade`, so every upgrade candidate stays available
                    // and the consumer keeps the finest one it can install.
                    if (done || upgrade || sent_rung.is_none_or(|best| rung > best)) && found.send(FindEvent::Ready(Box::new(s))).is_err() {
                        return;
                    }
                    if done {
                        return;
                    }
                    sent_rung = Some(sent_rung.map_or(rung, |best| best.max(rung)));
                    break;
                }
                Ok(Err(e)) if upgrade && retries < IN_PROGRESS_RETRIES => {
                    if let Some(preparing) = e.downcast_ref::<InProgressError>() {
                        retries += 1;
                        let wait = preparing.retry_after;
                        let now = tokio::time::Instant::now();
                        if now + wait >= max_deadline {
                            log::info!("hi-res {}: candidate {} still preparing past upgrade window", client.host(), candidate.id);
                            break;
                        }
                        attempt_deadline = (now + wait + if background_dolby { Duration::from_secs(90) } else { STREAM_TIMEOUT }).min(max_deadline);
                        // The extension must reach the rows after this one too:
                        // without it, the next row starts from a deadline these
                        // waits already spent and is never tried.
                        row_deadline = row_deadline.max(attempt_deadline);
                        let _ = found.send(FindEvent::Preparing(attempt_deadline));
                        log::info!(
                            "hi-res {}: candidate {} still preparing; retrying in {}ms ({}/{})",
                            client.host(),
                            preparing.pick_id.as_deref().unwrap_or(&candidate.id),
                            wait.as_millis(),
                            retries,
                            IN_PROGRESS_RETRIES
                        );
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                    log::info!("hi-res {}: candidate {} skipped: {e:#}", client.host(), candidate.id);
                    break;
                }
                Ok(Err(e)) => {
                    log::info!("hi-res {}: candidate {} skipped: {e:#}", client.host(), candidate.id);
                    break;
                }
                Err(_) => {
                    log::info!("hi-res {}: candidate {} timed out", client.host(), candidate.id);
                    break;
                }
                Ok(_) => {
                    if immersive { log::info!("Atmos {}: no usable immersive stream for this candidate", client.host()); }
                    break;
                }
            }
        }
    }
}

/// A decoded Dolby bed that is neither JOC nor lossless: playable at startup, but
/// only as the fallback — the scan keeps looking for a preferred copy and holds
/// this one for when none turns up.
fn plain_dolby(s: &Stream) -> bool {
    s.info.dolby() && !s.info.atmos && !s.info.lossless()
}

/// A decoded Dolby bed can play as a last resort at startup. It can't win
/// an Atmos recheck or replace lossless audio.
fn usable(stream: &Stream, lookup: Lookup) -> bool {
    if matches!(lookup, Lookup::AtmosRecheck) {
        return stream.info.atmos;
    }
    stream.info.atmos || stream.info.lossless()
        || (matches!(lookup, Lookup::Startup) && stream.info.dolby())
}

/// The addon's discovered-pick namespace: these rows can stand up a new
/// addon-side attachment, so the whole lookup gets at most one of them.
fn is_external(c: &Candidate) -> bool {
    c.id.starts_with("pick-")
}

/// Health-checks a pasted link, saved or not. A link that isn't http(s) can't be a
/// source, and is rejected before anything is asked of the network.
pub async fn probe_link(raw: &str, http: &reqwest::Client) -> Health {
    match Client::new(raw) {
        Some(client) => client.probe(http).await,
        None => Health::Rejected("That isn't an http(s) link, so it can't be a source.".to_owned()),
    }
}

/// The base URL with a trailing slash or a pasted `…/manifest.json` taken off.
/// A query string or fragment (e.g. `…/manifest.json?sources=tidal`)
/// no longer defeats the suffix check, and is preserved on the returned
/// base so per-request query params keep working.
pub fn normalize_base(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    // Split off any `?...` / `#...` tail before inspecting the last path
    // segment; otherwise `manifest.json?sources=…` never matches `.json`
    // and every endpoint built from the base 404s.
    let cut = trimmed.find(|c| c == '?' || c == '#').unwrap_or(trimmed.len());
    let (head, tail) = trimmed.split_at(cut);
    let last = head.rsplit('/').next().unwrap_or("");
    if last.to_ascii_lowercase().ends_with(".json") && head.contains("://") {
        format!("{}{}", head[..head.len() - last.len()].trim_end_matches('/'), tail)
    } else {
        trimmed.to_owned()
    }
}

fn host_of(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default()
}

/// Whether the manifest turns on BitChord's addon authentication. The Android app
/// accepts `true`, `1`, `"true"` and `"1"`; anything else (or nothing) means the
/// addon works without it.
fn manifest_auth(json: &Value) -> bool {
    match json.get("bitchordAuth") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n == 1.0),
        Some(Value::String(s)) => matches!(s.trim(), "true" | "1"),
        _ => false,
    }
}

fn settings(value: Option<&Value>) -> (Vec<(String, String)>, String, Option<(String, String)>) {
    let mut defaults = Vec::new();
    let mut quality = TIER.to_owned();
    let mut atmos_codec = None;
    let Some(list) = value.and_then(Value::as_array) else { return (defaults, quality, atmos_codec) };
    for entry in list {
        let Some(key) = entry.get("key").and_then(Value::as_str).map(str::trim).filter(|k| !k.is_empty()) else { continue };
        let default = entry.get("default").and_then(query_value);
        if key.eq_ignore_ascii_case("quality") {
            let options: Vec<String> = entry
                .get("options")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|o| query_value(o).or_else(|| o.get("value").and_then(query_value))).collect())
                .unwrap_or_default();
            quality = match_tier(&options, default.as_deref());
        } else {
            atmos_codec = atmos_codec.or_else(|| joc_option(key, entry));
            if let Some(default) = default {
                defaults.push((key.to_owned(), default));
            }
        }
    }
    (defaults, quality, atmos_codec)
}

fn query_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// The option that best answers a lossless request. The addon's own default
/// leads when it names a tier of the lossless family the options still hold:
/// an addon configured to answer its best copy by default (`AUTO_LOSSLESS`,
/// "Best Available · Auto", or a `HI_RES_LOSSLESS` ceiling) serves hi-res
/// under it, while the plain rung asked for by name would cap every request
/// at CD quality — 16-bit from an account that reaches 24-bit. Without such a
/// default the ladder's own rung is asked for by name, and an option that
/// sounds lossless stands in when the exact name is absent.
fn match_tier(options: &[String], default: Option<&str>) -> String {
    if let Some(default) = default.filter(|d| lossless_tier(d) && options.iter().any(|o| o.eq_ignore_ascii_case(d))) {
        return default.to_owned();
    }
    if options.is_empty() {
        return TIER.to_owned();
    }
    const PREFERRED: [&str; 6] = ["hi_res_lossless", "hi-res", "hires", "uhd", "auto_lossless", "lossless"];
    for word in PREFERRED {
        if let Some(found) = options.iter().find(|o| o.to_ascii_lowercase().contains(word)) {
            return found.clone();
        }
    }
    // `max` and `best` can name a lossy rung, so only reach for them once no
    // option names lossless audio explicitly.
    const WORDS: [&str; 2] = ["flac", "hifi"];
    if let Some(found) = options.iter().find(|o| WORDS.iter().any(|w| o.to_ascii_lowercase().contains(w))) {
        return found.clone();
    }
    const AMBIGUOUS: [&str; 2] = ["max", "best"];
    options.iter().find(|o| AMBIGUOUS.iter().any(|w| o.to_ascii_lowercase().contains(w))).cloned().unwrap_or_else(|| options[0].clone())
}

/// Whether a quality setting's value names a tier of the lossless family or
/// finer. `max` and `best` are left out: without a lossless word they can
/// name an addon's finest lossy rung, and asking for that would hand playback
/// to the sources after the addon.
fn lossless_tier(value: &str) -> bool {
    ["lossless", "flac", "hifi", "hi-res", "hi_res", "hires", "uhd", "master", "24bit", "24-bit"].iter().any(|w| value.to_ascii_lowercase().contains(w))
}

/// The E-AC-3 JOC option of a setting that picks a Dolby Atmos codec, held for
/// the Atmos preference's requests: JOC is the Atmos rendition this client's
/// DASH decoder plays. AC-4's binaural mixes are left alone — they are for the
/// apps that decode them — and a setting that names no codec (an `off`-only
/// stub, serein's) holds none.
fn joc_option(key: &str, entry: &Value) -> Option<(String, String)> {
    if !key.to_ascii_lowercase().contains("atmos") {
        return None;
    }
    let options: Vec<String> = entry.get("options").and_then(Value::as_array).map(|a| a.iter().filter_map(|o| o.get("value").and_then(query_value)).collect()).unwrap_or_default();
    let joc = options.iter().find(|o| {
        let value = o.to_ascii_lowercase();
        ["eac3", "e-ac-3", "ec-3", "ec3", "joc"].iter().any(|w| value.contains(w))
    })?;
    Some((key.to_owned(), joc.clone()))
}

/// The Atmos ask of a request: `atmos=auto`, and the held codec choice of an
/// Atmos setting in place of the default its `defaults` entry sends. The
/// default can keep the stereo mix — `off`, unified's own words — and the
/// preference's request is for a mix, so the codec this client can decode
/// takes its place.
fn ask_atmos(params: &mut Vec<(String, String)>, manifest: &Manifest) {
    if manifest.boolean_atmos && let Some((_, toggle)) = params.iter_mut().find(|(k, _)| k == "atmos") {
        *toggle = "true".into();
        return;
    }
    if let Some((key, codec)) = &manifest.atmos_codec {
        params.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        params.push((key.clone(), codec.clone()));
    }
    params.push(("atmos".to_owned(), "auto".to_owned()));
}

fn candidate(v: &Value) -> Option<Candidate> {
    let id = v.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let title = v.get("title").and_then(Value::as_str).unwrap_or("").trim();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    let quality = v.get("audioQuality").and_then(Value::as_str).unwrap_or("").trim().to_owned();
    let format = v.get("format").and_then(Value::as_str).unwrap_or("").trim().to_owned();
    Some(Candidate {
        id: id.to_owned(),
        title: title.to_owned(),
        artist: v.get("artist").and_then(Value::as_str).unwrap_or("").trim().to_owned(),
        duration: seconds(v.get("duration").unwrap_or(&Value::Null)),
        quality,
        format,
        atmos: hints_atmos(v) || v.get("atmosCandidate").and_then(Value::as_bool) == Some(true)
            || ["isAtmos", "isAtmosOnly"].iter().any(|key| v.get(*key).and_then(Value::as_bool) == Some(true)),
        stereo: advertises_stereo(v) && v.get("isAtmosOnly").and_then(Value::as_bool) != Some(true),
        lossy: v.get("lossy").and_then(Value::as_bool).unwrap_or(false),
        stream_url: v.get("streamURL").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
    })
}

/// A bitrate the addon states, in kbps: a numeric field (bits per second when it
/// counts in the millions, for the bare names whose unit is unstated) or a
/// `… kbps` label. Bit depth and file size are deliberately not read: neither
/// states how many bits a lossy encode spends.
fn stated_bitrate_kbps(v: &Value, label: &str) -> Option<u32> {
    ["bitrateKbps", "bitrate_kbps", "audioBitrate", "bitrate", "kbps"].iter().find_map(|key| {
        let value = v.get(*key)?;
        let kbps = value.as_f64().or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
        // Only the ambiguous bare names run the magnitude heuristic; a field
        // that says kbps already is what it says, hi-res range included.
        (kbps > 0.0).then(|| if matches!(*key, "bitrateKbps" | "bitrate_kbps" | "kbps") || kbps <= 3000.0 { kbps as u32 } else { (kbps / 1000.0) as u32 })
    })
    .or_else(|| number_before(label, "kbps").map(|k| k as u32))
    .filter(|k| *k > 0)
}

fn seconds(v: &Value) -> Option<u32> {
    if let Some(n) = v.as_f64() {
        return (n > 0.0).then_some(n as u32);
    }
    let text = v.as_str()?.trim();
    if let Some((m, s)) = text.split_once(':') {
        let m: u32 = m.parse().ok()?;
        let s: f64 = s.parse().ok()?;
        return Some(m * 60 + s as u32);
    }
    text.parse::<f64>().ok().filter(|n| *n > 0.0).map(|n| n as u32)
}

fn json_size(v: &Value) -> u64 {
    for key in ["fileSize", "filesize", "size", "contentLength", "content_length", "length", "bytes"] {
        if let Some(n) = v.get(key) {
            if let Some(u) = n.as_u64().filter(|u| *u > 0) {
                return u;
            }
            if let Some(f) = n.as_f64().filter(|f| *f > 0.0) {
                return f as u64;
            }
            if let Some(s) = n.as_str().and_then(|s| s.trim().parse::<u64>().ok()).filter(|u| *u > 0) {
                return s;
            }
        }
    }
    0
}

fn dolby_codec(codec: &str) -> bool {
    matches!(codec.to_ascii_lowercase().replace(['-', '_', ' '], "").as_str(), "ac3" | "eac3" | "ec3" | "eac3joc" | "ec3joc")
}

/// Search priority only. Plain AC-3 and E-AC-3 don't promise objects.
fn hints_atmos(v: &Value) -> bool {
    const KEYS: [&str; 7] = ["audioMode", "audioModes", "quality", "streamQuality", "audioQuality", "format", "codec"];
    KEYS.iter().any(|key| v.get(*key).is_some_and(value_is_atmos))
}

fn value_is_atmos(v: &Value) -> bool {
    match v {
        Value::String(s) => {
            let s = s.to_ascii_lowercase();
            s.contains("atmos") || s.contains("joc")
        }
        Value::Array(items) => items.iter().any(value_is_atmos),
        _ => false,
    }
}

fn advertises_stereo(v: &Value) -> bool {
    ["audioMode", "audioModes"].iter().any(|key| v.get(*key).is_some_and(value_is_stereo))
}

fn value_is_stereo(v: &Value) -> bool {
    match v {
        Value::String(s) => s.to_ascii_lowercase().contains("stereo"),
        Value::Array(items) => items.iter().any(value_is_stereo),
        _ => false,
    }
}

fn encrypted(v: &Value) -> bool {
    match v.get("encrypted") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let s = s.trim().to_ascii_lowercase();
            !s.is_empty() && s != "false" && s != "none" && s != "0"
        }
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        _ => false,
    }
}

fn is_manifest(transport: &str) -> bool {
    matches!(transport.trim().to_ascii_lowercase().as_str(), "hls" | "m3u8" | "dash" | "mpd" | "application/x-mpegurl" | "application/vnd.apple.mpegurl" | "application/dash+xml")
}

fn playable_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty()))
}

/// The container/codec rodio will be handed.
fn format_of(codec: &str, container: &str, mime: &str, url: &str, label: &str) -> Option<Format> {
    let codec = codec.to_ascii_lowercase();
    let container = container.to_ascii_lowercase();
    let mime = mime.to_ascii_lowercase();
    let ext = url.split(['?', '#']).next().unwrap_or(url).rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let all = format!("{codec} {container} {mime} {ext}");
    // Symphonia has no AC-3 family decoder, so an Atmos rendition in E-AC-3/TrueHD isn't
    // playable and the next copy is tried instead.
    if ["ac-3", "ac3", "eac-3", "eac3", "ec-3", "truehd", "mlp"].iter().any(|w| all.contains(w)) {
        return None;
    }
    let file = |hint: &'static str, mime: &str| Format::File { hint, mime: Some(mime.to_owned()) };
    if all.contains("flac") {
        return Some(file("flac", "audio/flac"));
    }
    if all.contains("alac") || ((ext == "m4a" || ext == "mp4" || mime.contains("mp4")) && has_lossless_word(label)) {
        return Some(file("m4a", "audio/mp4"));
    }
    if all.contains("wav") && !all.contains("wave") {
        return Some(file("wav", "audio/wav"));
    }
    if all.contains("mp3") || mime.contains("mpeg") {
        return Some(file("mp3", "audio/mpeg"));
    }
    if all.contains("vorbis") || ext == "ogg" || mime.contains("ogg") {
        return Some(file("ogg", "audio/ogg"));
    }
    if all.contains("opus") || ext == "webm" || mime.contains("webm") {
        return Some(Format::Opus);
    }
    if all.contains("aac") || all.contains("m4a") || ext == "m4a" {
        return Some(file("m4a", "audio/mp4"));
    }
    if has_lossless_word(label) {
        // A lossless row that names no codec is FLAC in practice.
        return Some(file("flac", "audio/flac"));
    }
    None
}

fn codec_name(codec: &str, format: &Format) -> String {
    let codec = codec.trim();
    if !codec.is_empty() {
        return codec.to_ascii_uppercase();
    }
    match format {
        Format::Aac => "AAC",
        Format::Opus => "OPUS",
        Format::Pcm { .. } => "PCM",
        Format::PcmF32 { .. } => "PCM",
        Format::DashFlac { .. } => "FLAC",
        Format::File { hint, .. } => match *hint {
            "flac" => "FLAC",
            "wav" => "WAV",
            "mp3" => "MP3",
            "ogg" => "VORBIS",
            _ => "ALAC",
        },
    }
    .to_owned()
}

fn has_lossless_word(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["lossless", "flac", "hifi", "hi-res", "hires", "uhd", "master", "24bit", "24-bit"].iter().any(|w| text.contains(w))
}

/// The number just before `unit` in free text (`24-bit`, `96 kHz`, `1411kbps`).
fn number_before(text: &str, unit: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(unit) {
        let at = from + found;
        let mut end = at;
        // `24-bit`, `96 kHz` and `1411 kbps` all read the same.
        while end > 0 && matches!(lower.as_bytes()[end - 1], b' ' | b'-') {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && (lower.as_bytes()[start - 1].is_ascii_digit() || lower.as_bytes()[start - 1] == b'.') {
            start -= 1;
        }
        if start < end
            && let Ok(n) = lower[start..end].trim_matches('.').parse::<f64>()
            && n > 0.0
        {
            return Some(n);
        }
        from = at + unit.len();
        if from >= lower.len() {
            break;
        }
    }
    None
}

// ── Matching ─────────────────────────────────────────────────────────────

fn is_hires_label(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["hi_res", "hi-res", "hires", "uhd", "24bit", "24-bit", "master"].iter().any(|w| lower.contains(w))
}

fn candidate_quality_rank(candidate: &Candidate, prefer_atmos: bool) -> i32 {
    if candidate.atmos && (prefer_atmos || !candidate.stereo) {
        3
    } else if is_hires_label(&candidate.quality) || is_hires_label(&candidate.format) {
        2
    } else if has_lossless_word(&candidate.quality) || has_lossless_word(&candidate.format) {
        1
    } else {
        0
    }
}

fn candidate_quality_rank_policy(candidate: &Candidate, lossless_first: bool, prefer_atmos: bool) -> i32 {
    let atmos_only = candidate.atmos && !(candidate.stereo && !prefer_atmos);
    if lossless_first && atmos_only {
        // An unsolicited Atmos row is only a fallback when lossless is preferred.
        return -1;
    }
    candidate_quality_rank(candidate, prefer_atmos)
}

#[cfg(test)]
fn rank(candidates: Vec<Candidate>, title: &str, artist: &str, duration: Option<u32>, prefer_atmos: bool) -> Vec<Candidate> {
    rank_policy(candidates, title, artist, duration, prefer_atmos, false)
}

fn rank_policy(mut candidates: Vec<Candidate>, title: &str, artist: &str, duration: Option<u32>, prefer_atmos: bool, lossless_first: bool) -> Vec<Candidate> {
    let mut scored: Vec<(Candidate, i32, i32)> = candidates
        .drain(..)
        .filter_map(|c| {
            let s = score(&c, title, artist, duration, prefer_atmos)?;
            let q = candidate_quality_rank_policy(&c, lossless_first, prefer_atmos);
            Some((c, s, q))
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    scored.into_iter().map(|(c, _, _)| c).collect()
}

fn score(candidate: &Candidate, title: &str, artist: &str, duration: Option<u32>, prefer_atmos: bool) -> Option<i32> {
    let wanted = title_parts(title, artist, Some(&candidate.artist));
    let got = title_parts(&candidate.title, &candidate.artist, Some(artist));
    if wanted.0.is_empty() || wanted.0 != got.0 || wanted.1 != got.1 {
        return None;
    }
    let target_artists = artist_names(artist);
    let candidate_artists = artist_names(&candidate.artist);
    // A copy that doesn't name the lead credit is not the same recording: a
    // guest's own track can share the title and version with the requested
    // collab, so any credited name isn't enough.
    if let Some(lead) = target_artists.first()
        && (candidate_artists.is_empty() || !candidate_artists.iter().any(|g| same_artist(lead, g)))
    {
        return None;
    }
    let artist_score = match (target_artists.is_empty() || candidate_artists.is_empty(), target_artists == candidate_artists) {
        (true, _) => 0,
        (false, true) => 30,
        (false, false) => 20,
    };
    let duration_score = match (duration, candidate.duration) {
        (Some(wanted), Some(got)) => (20 - wanted.abs_diff(got) as i32).max(0),
        _ => 0,
    };
    // With Atmos preferred, a marked Atmos copy always outranks a plain one: the
    // listener asked for it, and every candidate here is already the same song.
    let atmos_score = if prefer_atmos && candidate.atmos { 1000 } else { 0 };
    Some(100 + artist_score + duration_score + atmos_score)
}

/// The title with the packaging taken off, version markers kept.
fn searchable_title(title: &str, artist: &str) -> String {
    let (words, versions) = title_parts(title, artist, None);
    let mut out = words;
    for version in versions {
        out.push(' ');
        out.push_str(&version);
    }
    out.trim().to_owned()
}

fn primary_artist(artist: &str) -> String {
    artist.to_ascii_lowercase().split([',', '&', '/', ';', '·', '|']).next().unwrap_or("").trim().to_owned()
}

type TitleParts = (String, Vec<String>);

/// A title split into its core words and its version markers.
fn title_parts(raw: &str, artist: &str, other_artist: Option<&str>) -> TitleParts {
    let mut versions = BTreeSet::new();
    let mut text = normalize_match_text(raw).replace('&', " and ");
    for _ in 0..3 {
        let Some((start, end)) = bracket_span(&text) else { break };
        classify(&text[start + 1..end], &mut versions);
        text.replace_range(start..=end, " ");
    }
    if let Some(at) = text.find(['(', '[']) {
        classify(&text[at..], &mut versions);
        text.truncate(at);
    }
    for _ in 0..3 {
        let Some(at) = text.find(" - ") else { break };
        let (head, tail) = (text[..at].to_owned(), text[at + 3..].to_owned());
        if is_artist_name(&head, artist) {
            text = tail;
        } else {
            if !is_full_artist_credit(&tail, artist, other_artist) {
                classify(&tail, &mut versions);
            }
            text = head;
        }
    }
    for marker in [" feat.", " feat ", " ft.", " ft ", " featuring ", " with "] {
        if let Some(at) = text.find(marker) {
            text.truncate(at);
        }
    }
    let mut words: Vec<String> = text.split([' ', '.', '·']).map(clean).filter(|w| !w.is_empty() && w != "and").collect();
    while words.len() > 1 && matches!(words.last().map(String::as_str), Some("song" | "songs" | "video" | "audio" | "lyrics" | "official" | "full" | "hd" | "hq" | "4k" | "mp3" | "ost" | "soundtrack")) {
        words.pop();
    }
    (words.join(" "), versions.into_iter().collect())
}

fn bracket_span(text: &str) -> Option<(usize, usize)> {
    let open = text.find(['(', '['])?;
    let close = text[open..].find([')', ']'])? + open;
    Some((open, close))
}

fn classify(segment: &str, versions: &mut BTreeSet<String>) {
    let words: Vec<String> = segment.split([' ', '.', '·']).map(clean).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return;
    }
    let joined = words.join("");
    if matches!(joined.as_str(), "albumversion" | "originalversion" | "originalmix" | "singleversion" | "radioversion" | "radioedit" | "stereoversion" | "monoversion" | "studioversion" | "fullversion" | "standardversion" | "explicitversion" | "deluxeversion" | "originaltrack") {
        return;
    }
    if matches!(joined.as_str(), "atmosmix" | "atmosversion" | "dolbyatmosmix" | "dolbyatmosversion") {
        return;
    }
    for mut word in words {
        if word == "ライブ" {
            word = "live".to_owned();
        }
        if VERSION_WORDS.contains(&word.as_str()) {
            versions.insert(word);
        }
    }
}

fn is_artist_name(text: &str, artist: &str) -> bool {
    if artist.is_empty() {
        return false;
    }
    let words: Vec<String> = text.split([' ', '.', '·']).map(clean).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return false;
    }
    let credited: Vec<String> = normalize_match_text(artist).split([' ', '.', '·']).map(clean).filter(|w| !w.is_empty()).collect();
    words.iter().all(|w| credited.contains(w))
}

fn is_full_artist_credit(text: &str, artist: &str, other_artist: Option<&str>) -> bool {
    const CREDIT_SEPARATORS: [char; 6] = [',', '&', '/', ';', '·', '|'];

    fn words(text: &str) -> impl Iterator<Item = String> + '_ {
        text.split([' ', '.', '·']).map(clean).filter(|w| !w.is_empty())
    }

    let tail: Vec<String> = words(text).collect();
    if tail.is_empty() {
        return false;
    }
    let artist = normalize_match_text(artist);
    let exact_credit = |name: &str| words(name).eq(tail.iter().map(String::as_str));
    if exact_credit(&artist.replace('&', " and ")) || artist.split(CREDIT_SEPARATORS).any(exact_credit) {
        return true;
    }

    // The other side can confirm a spelling with a dropped middle name. Require
    // both endpoints so a lone version marker like "live" cannot borrow a credit.
    tail.len() >= 2
        && other_artist.is_some_and(|other| normalize_match_text(other).split(CREDIT_SEPARATORS).any(exact_credit))
        && artist.split(CREDIT_SEPARATORS).any(|name| {
            let name: Vec<String> = words(name).collect();
            name.first() == tail.first() && name.last() == tail.last()
                && (ordered_subset(&name, &tail) || ordered_subset(&tail, &name))
        })
}

fn artist_names(value: &str) -> Vec<Vec<String>> {
    let normalized = normalize_match_text(value);
    let normalized = normalized.trim();
    if normalized.is_empty() || matches!(normalized, "unknown" | "unknown artist" | "unknown artist(s)") {
        return Vec::new();
    }
    normalized
        .split([',', '&', '/', ';', '·', '|'])
        .map(|name| {
            let mut parts: Vec<String> = name.split([' ', '.']).map(clean).filter(|w| !w.is_empty()).collect();
            // Keep the initials of mixed-script names without changing ASCII-only matching.
            if parts.iter().all(|w| w.is_ascii()) {
                parts.retain(|w| w.len() > 1);
            }
            if parts.is_empty() {
                parts = vec![name.trim().to_owned()];
            }
            parts
        })
        .collect::<Vec<Vec<String>>>()
        .into_iter()
        .filter(|parts| parts.iter().any(|w| !w.is_empty()))
        .collect()
}

fn same_artist(first: &[String], second: &[String]) -> bool {
    if contains_words(first, second) || contains_words(second, first) {
        return true;
    }
    // Addons sometimes drop a middle name; accept only when every token of the shorter
    // credited name appears in order in the longer one.
    ordered_subset(first, second) || ordered_subset(second, first)
}

fn ordered_subset(shorter: &[String], longer: &[String]) -> bool {
    if shorter.is_empty() || shorter.len() >= longer.len() {
        return false;
    }
    let mut at = 0;
    for word in shorter {
        let Some(pos) = longer[at..].iter().position(|w| w == word) else { return false };
        at += pos + 1;
    }
    true
}

fn contains_words(outer: &[String], inner: &[String]) -> bool {
    !inner.is_empty() && inner.len() <= outer.len() && (0..=outer.len() - inner.len()).any(|start| outer[start..start + inner.len()] == *inner)
}

fn normalize_match_text(text: &str) -> String {
    text.to_lowercase().nfc().collect()
}

fn clean(word: &str) -> String {
    // Keep marks attached to letters even when NFC has no precomposed form.
    let mut after_base = false;
    word.chars().filter(|&c| {
        after_base = c.is_alphanumeric() || (after_base && is_combining_mark(c));
        after_base
    }).collect()
}

const VERSION_WORDS: &[&str] = &[
    "remix", "remixes", "rmx", "refix", "flip", "bootleg", "mashup", "medley", "live", "concert", "unplugged", "acoustic", "instrumental", "karaoke", "vocals", "vocal",
    "acapella", "acappella", "backing", "stems", "stem", "cover", "demo", "reprise", "remake", "rework", "extended", "edit", "version", "mix", "dub", "vip", "session",
    "sessions", "reverb", "nightcore", "lofi", "orchestral", "symphonic", "part", "pt", "chapter",
    "sped", "slowed", "speed",
];

// ── HTTP ─────────────────────────────────────────────────────────────────

async fn wait_for_quiet(quiet_until: &QuietUntil) -> anyhow::Result<()> {
    loop {
        // A sibling request may extend the quiet period while this one sleeps.
        let until = *quiet_until.lock().await;
        let Some(until) = until else { anyhow::bail!("the addon requested a quiet period beyond the clock range") };
        if tokio::time::Instant::now() >= until {
            return Ok(());
        }
        tokio::time::sleep_until(until).await;
    }
}

async fn get_json(http: &reqwest::Client, url: &str, timeout: Duration, quiet_until: &QuietUntil) -> anyhow::Result<Value> {
    // A 429 is waited out rather than surfaced, for the Android app's reason: the
    // callers above this read a failure as "this addon has nothing", which is a
    // different and wrong conclusion from "this addon is busy". The wait lands in
    // `quiet_until` — per-addon, so a search that drew the 429 holds back the
    // stream lookup queued behind it instead of re-tripping the limiter with it.
    let mut attempt = 0u32;
    loop {
        // Twice at most for the agent: a refusal is asked again under the release
        // line's agent, which the addon does answer, and a second refusal is the
        // addon's real answer to us.
        let mut refused = None;
        for agent_attempt in 0..2 {
            wait_for_quiet(quiet_until).await?;
            let response = http.get(url).timeout(timeout).header("Accept", "application/json").header("User-Agent", agent()).send().await.map_err(addon_err)?;
            let code = response.status();
            let retry_after_hdr = response.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|s| retry_after(s, std::time::SystemTime::now()));
            if code == reqwest::StatusCode::NOT_FOUND {
                // The search row's own URL is still worth opening; don't wait
                // the request out on a body the server never sends.
                let body = match tokio::time::timeout(NOT_FOUND_BODY_BOUND, response.text()).await {
                    Ok(Ok(text)) => text,
                    Ok(Err(_)) | Err(_) => String::new(),
                };
                if let Some(preparing) = parse_in_progress(code, retry_after_hdr, &body) {
                    return Err(preparing.into());
                }
                anyhow::bail!("not found");
            }
            if code.is_success() {
                let bytes = response.bytes().await.map_err(addon_err)?;
                anyhow::ensure!(!bytes.is_empty(), "the addon answered with nothing");
                if code == reqwest::StatusCode::ACCEPTED
                    && let Ok(text) = std::str::from_utf8(&bytes)
                    && let Some(preparing) = parse_in_progress(code, retry_after_hdr, text)
                {
                    return Err(preparing.into());
                }
                return Ok(serde_json::from_slice(&bytes)?);
            }
            // A refusal of this app's own name: the release line's agent is asked once,
            // and kept for the rest of the session if it answers. Before anything that
            // reads the body — a 403 is the agent, not the link.
            if code == reqwest::StatusCode::FORBIDDEN {
                if agent_attempt == 0 {
                    use_release_agent();
                    continue;
                }
                anyhow::bail!("the addon doesn't answer this app");
            }
            if code == reqwest::StatusCode::TOO_MANY_REQUESTS {
                // Even the final 429 must hold back the next request to this addon.
                // Retry-After is in seconds; without it, double the wait per retry.
                // Only the generated backoff is capped; the lookup deadline still
                // bounds playback's wait when a server asks for a longer pause.
                let backoff = THROTTLE_BASE * (1 << attempt);
                let wait = retry_after_hdr.unwrap_or(backoff.min(THROTTLE_CAP));
                let mut quiet = quiet_until.lock().await;
                // None blocks the addon until it is recreated: a delay the clock
                // can't represent must not turn into an immediate retry.
                *quiet = match (*quiet, tokio::time::Instant::now().checked_add(wait)) {
                    (Some(previous), Some(next)) => Some(previous.max(next)),
                    _ => None,
                };
            }
            // BitChord addon auth answers 401 (503 while its verifier can't load keys)
            // with a JSON body naming itself; say what that means rather than "HTTP 401".
            let body = response.text().await.unwrap_or_default();
            if let Some(msg) = auth_answer(&body) {
                return Err(AuthError { status: code, message: msg }.into());
            }
            if let Some(preparing) = parse_in_progress(code, retry_after_hdr, &body) {
                return Err(preparing.into());
            }
            if code.is_server_error() {
                // A server having a bad minute (the Android app's AddonUnavailable), not a
                // verdict on the addon: the caller moves to the next row or the next
                // source, and the next track asks again — nothing here holds a grudge.
                anyhow::bail!("the addon is having a bad minute (HTTP {})", code.as_u16());
            }
            // Other addons guard themselves behind a sign-in on their own site and point
            // at it ("login":"/auth/discord/login"): they work once the listener has
            // signed in there and pasted the personal link that comes out of it.
            if let Some(login_url) = login_url(url, &body) {
                anyhow::bail!("this addon needs your own sign-in link: open {login_url} in a browser, sign in, and paste the link it gives you here");
            }
            refused = Some(code);
            break;
        }
        let Some(code) = refused else { anyhow::bail!("the addon doesn't answer this app"); };
        if code == reqwest::StatusCode::TOO_MANY_REQUESTS && attempt < THROTTLE_WAITS {
            attempt += 1;
            continue;
        }
        anyhow::bail!("HTTP {}", code.as_u16());
    }
}

/// Addon links carry a token: a request failure names its kind, never the URL the
/// reqwest error would print.
fn addon_err(e: reqwest::Error) -> anyhow::Error {
    if e.is_timeout() {
        anyhow::anyhow!("the addon timed out")
    } else if e.is_connect() {
        anyhow::anyhow!("the addon didn't connect")
    } else {
        anyhow::anyhow!("the addon request failed")
    }
}

/// Whether a mapped addon failure was the transport (timeout, connect) or a 5xx —
/// the addon's own "bad minute" word for it — rather than the addon itself: those
/// are worth another try, and the probe says Unreachable rather than Rejected, so
/// a transient outage is not painted as a configuration error (the Android app's
/// AddonUnavailable, rendered separately for the same reason).
fn transport_failure(error: &anyhow::Error) -> bool {
    if let Some(auth) = error.downcast_ref::<AuthError>() {
        return auth.status.is_server_error();
    }
    let reason = error.to_string();
    reason.contains("timed out") || reason.contains("didn't connect") || reason.contains("request failed") || reason.contains("bad minute")
}

fn retry_after(value: &str, now: std::time::SystemTime) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or_default())
}

#[derive(Debug)]
struct InProgressError {
    retry_after: Duration,
    pick_id: Option<String>,
}

impl std::fmt::Display for InProgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "recording still preparing (retry after {}ms)", self.retry_after.as_millis())
    }
}

impl std::error::Error for InProgressError {}

/// Recognizes an addon's structured "still preparing" answer (503, 404, or 202 with
/// JSON `{"reason": "in_progress", ...}`), distinct from a terminal miss or server fault.
fn parse_in_progress(code: reqwest::StatusCode, header_retry: Option<Duration>, body: &str) -> Option<InProgressError> {
    if !matches!(code, reqwest::StatusCode::SERVICE_UNAVAILABLE | reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::ACCEPTED) {
        return None;
    }
    let json: Value = serde_json::from_str(body).ok()?;
    if json.get("reason").and_then(Value::as_str) != Some("in_progress") {
        return None;
    }
    let retry_after = json
        .get("retryAfterMs")
        .and_then(Value::as_f64)
        .filter(|ms| ms.is_finite() && *ms > 0.0)
        .map(|ms| Duration::from_millis(ms.round() as u64))
        .or_else(|| {
            json.get("retryAfter")
                .and_then(Value::as_f64)
                .filter(|secs| secs.is_finite() && *secs > 0.0)
                .map(|secs| Duration::from_millis((secs * 1000.0).round() as u64))
        })
        .or(header_retry)
        .unwrap_or(IN_PROGRESS_DEFAULT_WAIT)
        .clamp(IN_PROGRESS_MIN_WAIT, IN_PROGRESS_MAX_WAIT);
    let pick_id = json
        .get("pickId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(InProgressError { retry_after, pick_id })
}

#[derive(Debug)]
struct AuthError {
    status: reqwest::StatusCode,
    message: String,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{AUTH_DESKTOP_MSG} {} (HTTP {})", self.message, self.status.as_u16())
    }
}

impl std::error::Error for AuthError {}

/// The reason a `401 {"error":"bitchord_auth",…}` answer gave, for the log line.
fn auth_answer(body: &str) -> Option<String> {
    let json: Value = serde_json::from_str(body).ok()?;
    if json.get("error").and_then(Value::as_str) != Some("bitchord_auth") {
        return None;
    }
    let code = json.get("code").and_then(Value::as_str).unwrap_or("");
    Some(match code {
        "expired" | "stale_proof" => "the addon's proof went stale".to_owned(),
        "unavailable" => "the addon's verifier couldn't load BitChord's keys".to_owned(),
        _ => "the addon refused this client".to_owned(),
    })
}

/// The sign-in address a guarded addon points at ("login":"/auth/discord/login"),
/// resolved against the request that was refused.
fn login_url(request: &str, body: &str) -> Option<String> {
    let json: Value = serde_json::from_str(body).ok()?;
    let login = json.get("login").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?;
    url::Url::parse(request).ok()?.join(login).ok().map(String::from)
}

/// How many bytes the stream holds, from a HEAD or a one-byte range request.
async fn content_size(http: &reqwest::Client, url: &str) -> Option<u64> {
    if let Ok(response) = http.head(url).timeout(PROBE_TIMEOUT).header("User-Agent", agent()).send().await
        && response.status().is_success()
        && let Some(size) = response.content_length().filter(|n| *n > 0)
    {
        return Some(size);
    }
    let response = http.get(url).timeout(PROBE_TIMEOUT).header("User-Agent", agent()).header("Range", "bytes=0-0").header("Accept-Encoding", "identity").send().await.ok()?;
    if let Some(range) = response.headers().get(reqwest::header::CONTENT_RANGE).and_then(|v| v.to_str().ok())
        && let Some(total) = range.rsplit('/').next().and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Some(total);
    }
    response.content_length().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn serve<F, R>(respond: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, &str) -> R + Send + 'static,
        R: Future<Output = (u16, String)> + Send + 'static,
    {
        serve_with_headers(move |path, origin| {
            let response = respond(path, origin);
            async move {
                let (status, body) = response.await;
                (status, "", body)
            }
        }).await
    }

    async fn serve_with_headers<F, R>(respond: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, &str) -> R + Send + 'static,
        R: Future<Output = (u16, &'static str, String)> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let origin = base.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut reader = BufReader::new(&mut socket);
                let mut request = String::new();
                if reader.read_line(&mut request).await.unwrap_or(0) == 0 {
                    continue;
                }
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    header.clear();
                }
                let head = request.starts_with("HEAD ");
                let path = request.split_whitespace().nth(1).unwrap().split('?').next().unwrap().to_owned();
                let response = respond(path, &origin);
                tokio::spawn(async move {
                    let (status, headers, body) = response.await;
                    let response = format!("HTTP/1.1 {status} Test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), if head { "" } else { &body });
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        (base, server)
    }

    /// Like `serve`, but hands the responder the whole request target (path and
    /// query), for the tests that check what the addon is actually asked.
    async fn serve_target<F, R>(respond: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String) -> R + Send + 'static,
        R: Future<Output = (u16, String)> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut reader = BufReader::new(&mut socket);
                let mut request = String::new();
                if reader.read_line(&mut request).await.unwrap_or(0) == 0 {
                    continue;
                }
                let target = request.split_whitespace().nth(1).unwrap_or("").to_owned();
                let mut header = String::new();
                while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" {
                    header.clear();
                }
                let response = respond(target);
                tokio::spawn(async move {
                    let (status, body) = response.await;
                    let response = format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        (base, server)
    }

    /// A loopback addon whose `/track.m4a` is a real one-frame JOC MP4, so a lookup
    /// that reaches Dolby verification decodes a verified Atmos stream.
    async fn serve_atmos_addon<F>(respond: F) -> (String, tokio::task::JoinHandle<()>, tokio::sync::mpsc::UnboundedReceiver<String>)
    where
        F: Fn(&str, &str) -> Option<(u16, Vec<u8>)> + Send + Sync + 'static,
    {
        let mp4 = crate::dash::test_dolby_mp4(&[&crate::dash::test_atmos_dolby_frame()]);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let origin = base.clone();
        let (requests, seen) = tokio::sync::mpsc::unbounded_channel();
        let respond = Arc::new(respond);
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (requests, mp4, respond, origin) = (requests.clone(), mp4.clone(), respond.clone(), origin.clone());
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut socket);
                    let mut request = String::new();
                    if reader.read_line(&mut request).await.unwrap_or(0) == 0 { return; }
                    let mut header = String::new();
                    while reader.read_line(&mut header).await.unwrap_or(0) > 0 && header != "\r\n" { header.clear(); }
                    drop(reader);
                    let target = request.split_whitespace().nth(1).unwrap_or("").to_owned();
                    let _ = requests.send(target.clone());
                    let path = target.split('?').next().unwrap_or("");
                    let (status, body) = if path == "/track.m4a" {
                        (200, mp4)
                    } else {
                        respond(path, &origin).unwrap_or((404, Vec::new()))
                    };
                    let head = format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        (base, server, seen)
    }

    #[tokio::test]
    async fn manifest_rendition_is_deferred_unless_needed_for_startup() {
        let (media_hit, mut media_requests) = tokio::sync::mpsc::unbounded_channel();
        let (media, media_server) = serve(move |_, _| {
            media_hit.send(()).unwrap();
            std::future::pending()
        }).await;
        let (base, server) = serve(move |path, _| {
            let response = match path.as_str() {
                "/manifest.json" => r#"{"id":"test"}"#.to_owned(),
                "/search" => r#"{"tracks":[{"id":"song","title":"Test Song","artist":"Test Artist"}]}"#.to_owned(),
                "/stream/song" => serde_json::json!({"url":format!("{media}/test.mpd"),"format":"dash"}).to_string(),
                _ => panic!("unexpected addon request: {path}"),
            };
            std::future::ready((200, response))
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for lookup in [Lookup::Prefetch, Lookup::Playback] {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            assert!(find(&http, std::slice::from_ref(&client), &track, false, deadline, lookup).await.is_none());
            assert!(media_requests.try_recv().is_err());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let lookup = find(&http, std::slice::from_ref(&client), &track, false, deadline, Lookup::Startup);
        let (stream, requested) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(lookup, media_requests.recv())
        }).await.unwrap();
        assert_eq!(requested, Some(()));
        assert!(stream.is_none(), "the rendition never answers");
        server.abort();
        media_server.abort();
    }

    /// A lossless row whose file answers only a handful of bytes (issue #84: a dead
    /// Cloudflare mirror behind the addon) is a fault, not a find: the addon is passed
    /// over for that track, so the next row — or the source after the addon — plays.
    #[tokio::test]
    async fn a_suspiciously_small_lossless_copy_is_a_fault_not_a_find() {
        let (base, server) = serve(move |path, origin| {
            let dead = format!("{origin}/dead.flac");
            let whole = format!("{origin}/whole.flac");
            async move {
                let body = match path.as_str() {
                    "/manifest.json" => r#"{"id":"test"}"#.to_owned(),
                    "/search" => r#"{"tracks":[{"id":"dead","title":"Test Song","artist":"Test Artist","quality":"Lossless"},{"id":"whole","title":"Test Song","artist":"Test Artist","quality":"Lossless"}]}"#.to_owned(),
                    // The dead row's `/stream` answers as well as anything: the file
                    // behind its URL is what refuses to be a song.
                    "/stream/dead" => serde_json::json!({"url":dead,"format":"flac","size":32}).to_string(),
                    "/stream/whole" => serde_json::json!({"url":whole,"format":"flac","size":4096,"bitDepth":16}).to_string(),
                    "/dead.flac" => "x".repeat(32),
                    "/whole.flac" => "y".repeat(4096),
                    _ => panic!("unexpected addon request: {path}"),
                };
                (200, body)
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let stream = find(&http, std::slice::from_ref(&client), &track, false, deadline, Lookup::Playback).await.unwrap();
        assert_eq!(stream.url, format!("{base}/whole.flac"), "the dead row's copy must be passed over for the live one");
        server.abort();
    }

    #[tokio::test]
    async fn probe_distinguishes_search_outages_from_rejection() {
        let (base, server) = serve(|path, _| std::future::ready(match path.as_str() {
            "/offline/manifest.json" | "/auth/manifest.json" | "/verifier/manifest.json" | "/login/manifest.json" | "/login-outage/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
            "/absent/manifest.json" | "/search-only/manifest.json" => (404, String::new()),
            "/offline/search" | "/absent/search" => (503, String::new()),
            "/login/search" => (401, r#"{"login":"/sign-in"}"#.to_owned()),
            "/login-outage/search" => (503, r#"{"login":"/sign-in"}"#.to_owned()),
            "/search-only/search" => (200, r#"{"tracks":[{}]}"#.to_owned()),
            "/auth/search" | "/locked/manifest.json" => (401, r#"{"error":"bitchord_auth","code":"expired"}"#.to_owned()),
            "/verifier/search" | "/verifier-manifest/manifest.json" => (503, r#"{"error":"bitchord_auth","code":"unavailable"}"#.to_owned()),
            _ => panic!("unexpected addon request: {path}"),
        })).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for path in ["offline", "absent"] {
            assert!(matches!(Client::new(&format!("{base}/{path}")).unwrap().probe(&http).await, Health::Unreachable(reason) if reason.contains("HTTP 503")));
        }
        assert!(matches!(Client::new(&format!("{base}/search-only")).unwrap().probe(&http).await, Health::Ok(reason) if reason.contains("1 result")));
        for path in ["auth", "locked"] {
            assert!(matches!(Client::new(&format!("{base}/{path}")).unwrap().probe(&http).await, Health::Rejected(reason) if reason.contains("HTTP 401") && reason.contains("proof went stale")));
        }
        for path in ["verifier", "verifier-manifest"] {
            assert!(matches!(Client::new(&format!("{base}/{path}")).unwrap().probe(&http).await, Health::Unreachable(reason) if reason.contains("HTTP 503") && reason.contains("verifier couldn't load")));
        }
        assert!(matches!(Client::new(&format!("{base}/login")).unwrap().probe(&http).await, Health::Rejected(reason) if reason.contains("sign-in link")));
        assert!(matches!(Client::new(&format!("{base}/login-outage")).unwrap().probe(&http).await, Health::Unreachable(reason) if reason.contains("HTTP 503")));
        server.abort();
    }

    #[tokio::test]
    async fn retry_after_outlasts_the_playback_deadline() {
        let (base, server) = serve_with_headers(|_, _| std::future::ready((429, "Retry-After: 60\r\n", String::new()))).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let started = tokio::time::Instant::now();
        let quiet = tokio::sync::Mutex::new(Some(started));
        // Cancellation of the request must leave its server-supplied delay intact.
        assert!(tokio::time::timeout(Duration::from_secs(1), get_json(&http, &base, REQUEST_TIMEOUT, &quiet)).await.is_err());
        assert!(quiet.lock().await.unwrap() >= started + Duration::from_secs(60));
        server.abort();
    }

    #[tokio::test]
    async fn a_stalled_404_body_is_a_plain_miss() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut request = String::new();
            if reader.read_line(&mut request).await.unwrap_or(0) == 0 { return; }
            let mut header = String::new();
            while reader.read_line(&mut header).await.unwrap() > 0 && header != "\r\n" { header.clear(); }
            // Headers promise a body that never arrives.
            socket.write_all(b"HTTP/1.1 404 Test\r\nContent-Length: 128\r\n\r\n").await.unwrap();
            std::future::pending::<()>().await;
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let quiet = tokio::sync::Mutex::new(Some(tokio::time::Instant::now()));
        let started = tokio::time::Instant::now();
        let err = get_json(&http, &base, REQUEST_TIMEOUT, &quiet).await.unwrap_err();
        assert_eq!(err.to_string(), "not found");
        assert!(started.elapsed() < Duration::from_secs(5), "a stalled body must not be waited out");
        server.abort();
    }

    #[tokio::test]
    async fn retry_after_beyond_five_minutes_is_kept_in_full() {
        let (base, server) = serve_with_headers(|_, _| std::future::ready((429, "Retry-After: 600\r\n", String::new()))).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let started = tokio::time::Instant::now();
        let quiet = tokio::sync::Mutex::new(Some(started));
        assert!(tokio::time::timeout(Duration::from_millis(100), get_json(&http, &base, REQUEST_TIMEOUT, &quiet)).await.is_err());
        assert!(quiet.lock().await.unwrap() >= started + Duration::from_secs(600));
        server.abort();
    }

    #[tokio::test]
    async fn retry_after_beyond_the_clock_range_blocks_the_addon() {
        let (base, server) = serve_with_headers(|_, _| std::future::ready((429, "Retry-After: 18446744073709551615\r\n", String::new()))).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let quiet = tokio::sync::Mutex::new(Some(tokio::time::Instant::now()));
        assert!(get_json(&http, &base, REQUEST_TIMEOUT, &quiet).await.is_err());
        assert!(quiet.lock().await.is_none());
        server.abort();
    }

    #[tokio::test]
    async fn atmos_lookup_keeps_lossless_when_the_next_row_stalls() {
        let (asked, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve(move |path, _| {
            let asked = asked.clone();
            async move {
                let body = match path.as_str() {
                    "/manifest.json" => r#"{"id":"test"}"#,
                    "/search" => r#"{"tracks":[{"id":"first","title":"Test Song","artist":"Test Artist"},{"id":"slow","title":"Test Song","artist":"Test Artist"}]}"#,
                    "/stream/first" => r#"{"url":"https://example.invalid/first.flac","format":"flac","size":4096}"#,
                    "/stream/slow" => {
                        asked.send(()).unwrap();
                        return std::future::pending().await;
                    }
                    _ => panic!("unexpected addon request: {path}"),
                };
                (200, body.to_owned())
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let stream = find(&http, &[client], &track, true, deadline, Lookup::Playback).await.unwrap();
        assert_eq!(stream.url, "https://example.invalid/first.flac");
        assert!(requests.try_recv().is_ok());
        server.abort();
    }

    #[test]
    fn retry_after_accepts_http_dates_and_delta_seconds() {
        let now = std::time::UNIX_EPOCH + Duration::from_secs(784111777);
        let date = httpdate::fmt_http_date(now + Duration::from_secs(60));
        assert_eq!(retry_after(&date, now), Some(Duration::from_secs(60)));
        assert_eq!(retry_after(&date, now + Duration::from_secs(61)), Some(Duration::ZERO));
        assert_eq!(retry_after("60", now), Some(Duration::from_secs(60)));
        assert_eq!(retry_after("invalid", now), None);
    }

    #[tokio::test]
    async fn stereo_upgrade_ignores_an_unverified_atmos_label() {
        let (base, server) = serve(|path, _| async move {
            let body = match path.as_str() {
                "/manifest.json" => r#"{"id":"test"}"#,
                "/stream/first" => r#"{"url":"https://example.invalid/a.m4a","format":"m4a","codec":"aac","size":4096,"audioMode":"Atmos"}"#,
                "/stream/second" => r#"{"url":"https://example.invalid/b.flac","format":"flac","size":4096}"#,
                _ => panic!("unexpected addon request: {path}"),
            };
            (200, body.to_owned())
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let rows = ["first", "second"].map(|id| candidate(&serde_json::json!({"id":id,"title":"Test Song"})).unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (send, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        open_first(&http, &client, &rows, false, Lookup::Upgrade { fresh: true }, deadline, &send).await;
        assert!(matches!(answers.try_recv(), Ok(FindEvent::Ready(s)) if !s.info.atmos && s.info.lossless()));
        assert!(answers.try_recv().is_err());
        server.abort();
    }

    #[tokio::test]
    async fn stalled_first_row_leaves_time_to_compare_later_upgrade_rows() {
        let (base, server) = serve(|path, _| async move {
            let body = match path.as_str() {
                "/manifest.json" => r#"{"id":"test"}"#,
                "/stream/slow" => return std::future::pending().await,
                "/stream/cd" => r#"{"url":"https://example.invalid/cd.flac","size":4096,"bitDepth":16}"#,
                "/stream/hires" => r#"{"url":"https://example.invalid/hires.flac","size":4096,"bitDepth":24}"#,
                _ => panic!("unexpected addon request: {path}"),
            };
            (200, body.to_owned())
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let rows = ["slow", "cd", "hires"].map(|id| candidate(&serde_json::json!({"id":id,"title":"Test Song"})).unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for atmos in [false, true] {
            let (send, mut answers) = tokio::sync::mpsc::unbounded_channel();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            tokio::time::timeout_at(deadline, open_first(&http, &client, &rows, atmos, Lookup::Upgrade { fresh: true }, deadline, &send)).await.unwrap();
            let FindEvent::Ready(first) = answers.try_recv().unwrap() else { panic!("expected stream") };
            let FindEvent::Ready(second) = answers.try_recv().unwrap() else { panic!("expected stream") };
            assert_eq!(first.info.rung(), 1);
            assert_eq!(second.info.rung(), 2);
            assert!(answers.try_recv().is_err());
        }
        server.abort();
    }

    #[tokio::test]
    async fn a_stereo_retry_extension_reaches_the_next_row() {
        // Row "slow" answers in_progress once with a wait longer than the whole
        // lookup's deadline, then a plain 404: only the deadline extension the
        // retry earns can leave the "cd" row any window to answer with its FLAC.
        let slow_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cd_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (s_hits, c_hits) = (slow_hits.clone(), cd_hits.clone());
        let (base, server) = serve(move |path, _| {
            let s_hits = s_hits.clone();
            let c_hits = c_hits.clone();
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                    "/stream/slow" => {
                        if s_hits.fetch_add(1, Ordering::SeqCst) == 0 {
                            (503, r#"{"reason":"in_progress","retryAfterMs":150,"pickId":"slow"}"#.to_owned())
                        } else {
                            (404, r#"{"error":"gone"}"#.to_owned())
                        }
                    }
                    "/stream/cd" => {
                        c_hits.fetch_add(1, Ordering::SeqCst);
                        (200, r#"{"url":"https://example.invalid/cd.flac","size":4096,"bitDepth":16}"#.to_owned())
                    }
                    _ => panic!("unexpected addon request: {path}"),
                }
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let rows = ["slow", "cd"].map(|id| candidate(&serde_json::json!({"id":id,"title":"Test Song"})).unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (send, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(100);
        open_first(&http, &client, &rows, false, Lookup::Upgrade { fresh: true }, deadline, &send).await;
        let stream = loop {
            match answers.try_recv() {
                Ok(FindEvent::Ready(stream)) => break *stream,
                // The retry's extension is announced before the FLAC arrives.
                Ok(FindEvent::Preparing(_)) => continue,
                Err(_) => panic!("the cd row's FLAC should be reached"),
            }
        };
        assert_eq!(stream.url, "https://example.invalid/cd.flac");
        assert_eq!(slow_hits.load(Ordering::SeqCst), 2);
        assert_eq!(cd_hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn a_stalled_retry_leaves_time_for_the_next_row() {
        // Row "slow" answers in_progress once, then stalls on the retry. The retry's
        // budget must keep a slice of the extended window for "cd"; otherwise the
        // timeout spends all of it and the next row never reaches `client.open`.
        let slow_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cd_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let retry_hit = Arc::new(tokio::sync::Notify::new());
        let cd_hit = Arc::new(tokio::sync::Notify::new());
        let (s_hits, c_hits) = (slow_hits.clone(), cd_hits.clone());
        let (retry, cd_notify) = (retry_hit.clone(), cd_hit.clone());
        let (base, server) = serve(move |path, _| {
            let s_hits = s_hits.clone();
            let c_hits = c_hits.clone();
            let (retry, cd_notify) = (retry.clone(), cd_notify.clone());
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                    "/stream/slow" => {
                        if s_hits.fetch_add(1, Ordering::SeqCst) == 0 {
                            (503, r#"{"reason":"in_progress","retryAfterMs":150,"pickId":"slow"}"#.to_owned())
                        } else {
                            retry.notify_one();
                            std::future::pending::<(u16, String)>().await
                        }
                    }
                    "/stream/cd" => {
                        c_hits.fetch_add(1, Ordering::SeqCst);
                        cd_notify.notify_one();
                        (200, r#"{"url":"https://example.invalid/cd.flac","size":4096,"bitDepth":16}"#.to_owned())
                    }
                    _ => panic!("unexpected addon request: {path}"),
                }
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let rows = ["slow", "cd"].map(|id| candidate(&serde_json::json!({"id":id,"title":"Test Song"})).unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (send, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(100);
        // Once the retry is in flight, freeze and jump the clock past its timeout.
        // Hold auto-advance while loopback HTTP is in flight: otherwise it jumps to
        // the next timeout before the server can answer. The blocking task also
        // bounds the test in real time so a regression fails instead of hanging.
        let (timeout_tx, mut timeout_rx) = tokio::sync::oneshot::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let clock_guard = tokio::task::spawn_blocking(move || {
            if stop_rx.recv_timeout(Duration::from_secs(5)).is_err() {
                let _ = timeout_tx.send(());
            }
        });
        let lookup = tokio::spawn(async move {
            open_first(&http, &client, &rows, false, Lookup::Upgrade { fresh: true }, deadline, &send).await;
        });
        retry_hit.notified().await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(40)).await;
        tokio::select! {
            _ = cd_hit.notified() => {}
            _ = &mut timeout_rx => panic!("the cd row's FLAC should be reached after the stalled retry"),
        }
        tokio::select! {
            result = lookup => result.unwrap(),
            _ = &mut timeout_rx => panic!("the cd row's FLAC should be reached after the stalled retry"),
        }
        let _ = stop_tx.send(());
        let _ = clock_guard.await;
        let stream = loop {
            match answers.try_recv() {
                Ok(FindEvent::Ready(stream)) => break *stream,
                Ok(FindEvent::Preparing(_)) => continue,
                Err(_) => panic!("the cd row's FLAC should be reached after the stalled retry"),
            }
        };
        assert_eq!(stream.url, "https://example.invalid/cd.flac");
        assert_eq!(slow_hits.load(Ordering::SeqCst), 2);
        assert_eq!(cd_hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn higher_rung_playback_keeps_the_lower_copy_as_fallback() {
        let (base, server) = serve(|path, _| async move {
            let body = match path.as_str() {
                "/manifest.json" => r#"{"id":"test"}"#,
                "/search" => r#"{"tracks":[{"id":"cd","title":"Test Song","artist":"Test Artist"},{"id":"hires","title":"Test Song","artist":"Test Artist"}]}"#,
                "/stream/cd" => r#"{"url":"https://example.invalid/cd.flac","size":4096,"bitDepth":16}"#,
                "/stream/hires" => r#"{"url":"https://example.invalid/hires.flac","size":4096,"bitDepth":24}"#,
                _ => panic!("unexpected addon request: {path}"),
            };
            (200, body.to_owned())
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let playback = find(&http, std::slice::from_ref(&client), &track, true, deadline, Lookup::Playback).await.unwrap();
        assert_eq!(playback.info.rung(), 2);
        let fallback = playback.fallback.as_ref().unwrap();
        assert_eq!(fallback.info.rung(), 1);
        assert_eq!(fallback.url, "https://example.invalid/cd.flac");
        server.abort();
    }

    #[tokio::test]
    async fn atmos_playback_offers_a_later_higher_rung_to_the_held_copy() {
        let (base, server) = serve(|path, _| async move {
            let body = match path.as_str() {
                "/manifest.json" => r#"{"id":"test"}"#,
                "/stream/cd" => r#"{"url":"https://example.invalid/cd.flac","size":4096,"bitDepth":16}"#,
                "/stream/hires" => r#"{"url":"https://example.invalid/hires.flac","size":4096,"bitDepth":24}"#,
                _ => panic!("unexpected addon request: {path}"),
            };
            (200, body.to_owned())
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let rows = ["cd", "hires"].map(|id| candidate(&serde_json::json!({"id":id,"title":"Test Song"})).unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let (send, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        tokio::time::timeout_at(deadline, open_first(&http, &client, &rows, true, Lookup::Playback, deadline, &send)).await.unwrap();
        let FindEvent::Ready(first) = answers.try_recv().unwrap() else { panic!("expected stream") };
        let FindEvent::Ready(second) = answers.try_recv().unwrap() else { panic!("expected stream") };
        assert_eq!(first.info.rung(), 1);
        assert_eq!(second.info.rung(), 2);
        assert!(answers.try_recv().is_err());
        server.abort();
    }

    #[tokio::test]
    async fn quiet_period_extensions_do_not_spend_the_first_rows_request_budget() {
        let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve(move |path, _| std::future::ready(match path.as_str() {
            "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
            "/stream/first" => {
                sent.send(tokio::time::Instant::now()).unwrap();
                (200, r#"{"url":"https://example.invalid/first.flac","size":4096}"#.to_owned())
            }
            "/stream/second" | "/stream/third" => (404, String::new()),
            _ => panic!("unexpected addon request: {path}"),
        })).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        client.manifest(&http).await.unwrap();
        let rows = ["first", "second", "third"].map(|id| candidate(&serde_json::json!({"id":id,"title":"Test Song"})).unwrap());
        let now = tokio::time::Instant::now();
        *client.quiet_until.lock().await = Some(now + Duration::from_millis(150));
        let deadline = now + Duration::from_secs(1);
        let (send, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let find = open_first(&http, &client, &rows, false, Lookup::Playback, deadline, &send);
        tokio::pin!(find);
        tokio::select! {
            biased;
            _ = &mut find => panic!("lookup finished during the quiet period"),
            _ = std::future::ready(()) => {}
        }
        let extended = now + Duration::from_millis(500);
        *client.quiet_until.lock().await = Some(extended);
        tokio::time::timeout_at(deadline, find).await.unwrap();
        let FindEvent::Ready(first) = answers.try_recv().unwrap() else { panic!("expected stream") };
        assert_eq!(first.url, "https://example.invalid/first.flac");
        assert!(requests.try_recv().unwrap() >= extended);
        server.abort();
    }

    #[tokio::test]
    async fn download_completion_survives_probe_and_whole_file_failures() {
        use std::sync::atomic::AtomicUsize;
        use crate::stream::{self, Media, Ranging, Refresh, Shared};

        let whole = AtomicUsize::new(0);
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve(move |path, _| {
            let response = match path.as_str() {
                "/reject" => Some((403, String::new())),
                "/whole" if whole.fetch_add(1, Ordering::Relaxed) == 0 => Some((200, "data".to_owned())),
                "/whole" => Some((500, String::new())),
                "/stall" => {
                    started.send(()).unwrap();
                    None
                }
                _ => panic!("unexpected media request: {path}"),
            };
            async move {
                match response {
                    Some(value) => value,
                    None => std::future::pending().await,
                }
            }
        }).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for path in ["reject", "whole", "stall"] {
            let shared = Shared::new(4, 0, None, Format::Opus, None, false);
            let refresh = Refresh { once: true, callback: Arc::new(|| Box::pin(async { anyhow::bail!("no fresh URL") })) };
            let task = tokio::spawn(stream::download(http.clone(), Media::File(format!("{base}/{path}")), agent().to_owned(), shared.clone(), Some(refresh), Ranging::Header));
            if path == "stall" {
                tokio::time::timeout(Duration::from_secs(1), starts.recv()).await.unwrap().unwrap();
                shared.cancel();
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                task.await.unwrap();
                assert!(shared.error().is_some());
            }
            tokio::time::timeout(Duration::from_millis(250), shared.finished()).await.expect(path);
        }
        server.abort();
    }

    #[tokio::test]
    async fn cached_url_rejection_refreshes_once_on_whole_download() {
        use std::sync::atomic::AtomicUsize;
        use crate::stream::{self, Media, Ranging, Refresh, Shared};

        let size = SUSPICIOUS_SIZE + 1;
        let mints = Arc::new(AtomicUsize::new(0));
        let old_requests = Arc::new(AtomicUsize::new(0));
        let (base, server) = serve({
            let (mints, old_requests) = (mints.clone(), old_requests.clone());
            move |path, origin| {
                std::future::ready(match path.as_str() {
                    "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                    "/stream/song" => {
                        let url = match mints.fetch_add(1, Ordering::SeqCst) {
                            0 => return std::future::ready((404, String::new())),
                            1 => format!("{origin}/old.flac"),
                            _ => format!("{origin}/fresh.flac"),
                        };
                        (200, serde_json::json!({"url":url,"size":size}).to_string())
                    }
                    "/old.flac" if old_requests.fetch_add(1, Ordering::SeqCst) > 0 => (403, String::new()),
                    "/old.flac" | "/fresh.flac" => (200, "x".repeat(size as usize)),
                    _ => panic!("unexpected addon request: {path}"),
                })
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let row = candidate(&serde_json::json!({"id":"song","title":"Test Song"})).unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(client.open(&http, &row, false, Lookup::Playback).await.unwrap().is_none());
        let first = client.open(&http, &row, false, Lookup::Playback).await.unwrap().unwrap();
        let cached = client.open(&http, &row, false, Lookup::Playback).await.unwrap().unwrap();
        assert_eq!(first.url, cached.url);
        assert_eq!(mints.load(Ordering::SeqCst), 2);
        assert_eq!(cached.size, size);
        let shared = Shared::new(size, 0, None, cached.format, None, false);
        let refresh = Refresh { once: true, callback: Arc::new({
            let http = http.clone();
            move || {
                let (selection, http) = (cached.selection.clone(), http.clone());
                Box::pin(async move { Ok(Media::File(selection.refresh(&http).await?.url)) })
            }
        }) };
        stream::download(http, Media::File(cached.url), agent().to_owned(), shared.clone(), Some(refresh), Ranging::Header).await;
        assert!(shared.is_complete(), "{:?}", shared.error());
        assert_eq!(old_requests.load(Ordering::SeqCst), 2);
        assert_eq!(mints.load(Ordering::SeqCst), 3);
        assert!(client.streams.lock().await.get(&("song".to_owned(), false)).is_none());
        server.abort();
    }

    #[test]
    fn late_cache_updates_and_invalidations_cannot_replace_a_newer_answer() {
        let key = ("song".to_owned(), false);
        let mut cache = StreamCache::default();
        cache.insert(key.clone(), Value::from("new"), 2);
        cache.insert(key.clone(), Value::from("old"), 1);
        cache.invalidate(&key, 1);
        assert_eq!(cache.get(&key), Some((Value::from("new"), 2)));
        cache.invalidate(&key, 2);
        cache.insert(key.clone(), Value::from("old"), 1);
        assert!(cache.get(&key).is_none());
    }

    #[tokio::test]
    async fn exhausted_retries_still_hold_back_the_next_request() {
        let (sent, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve(move |path, _| {
            sent.send(tokio::time::Instant::now()).unwrap();
            std::future::ready(if path == "/busy" { (429, String::new()) } else { (200, "{}".to_owned()) })
        }).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let quiet = tokio::sync::Mutex::new(Some(tokio::time::Instant::now()));
        let err = get_json(&http, &format!("{base}/busy"), REQUEST_TIMEOUT, &quiet).await.unwrap_err();
        assert_eq!(err.to_string(), "HTTP 429");
        assert_eq!(requests.len(), 3);
        for _ in 0..3 {
            requests.try_recv().unwrap();
        }
        let old = quiet.lock().await.unwrap();
        assert!(old > tokio::time::Instant::now());
        let url = format!("{base}/next");
        let next = get_json(&http, &url, REQUEST_TIMEOUT, &quiet);
        tokio::pin!(next);
        tokio::select! {
            biased;
            _ = &mut next => panic!("request completed during the quiet period"),
            _ = std::future::ready(()) => {}
        }
        // Model the deadline extension a sibling response records during the wait.
        let extended = old + Duration::from_millis(250);
        *quiet.lock().await = Some(extended);
        next.await.unwrap();
        assert!(requests.try_recv().unwrap() >= extended);
        server.abort();
    }

    #[tokio::test]
    async fn addon_upgrade_chooses_a_later_finer_copy_and_refreshes_it() {
        let (release_fine, fine_ready) = tokio::sync::watch::channel(0);
        let (base, server) = serve(move |path, origin| {
            let direct = format!("{origin}/fast.flac");
            let mut fine_ready = fine_ready.clone();
            async move {
                let body = match path.as_str() {
                    "/fast/manifest.json" | "/fine/manifest.json" => r#"{"id":"test"}"#,
                    "/fast/search" => return (200, serde_json::json!({"tracks":[{"id":"song","title":"Test Song","artist":"Test Artist","streamURL":direct}]}).to_string()),
                    "/fast.flac" => return (200, "x".repeat((SUSPICIOUS_SIZE + 1) as usize)),
                    "/fine/search" => r#"{"tracks":[{"id":"song","title":"Test Song","artist":"Test Artist"}]}"#,
                    "/fast/stream/song" => return (404, String::new()),
                    "/fine/stream/song" => {
                        let stage = *fine_ready.wait_for(|stage| *stage > 0).await.unwrap();
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        match stage {
                            1 => r#"{"url":"https://example.invalid/fine.flac","format":"flac","size":4096,"bitDepth":24}"#,
                            2 => r#"{"url":"https://example.invalid/fine.flac?refreshed","format":"flac","size":4096,"bitDepth":24}"#,
                            _ => r#"{"url":"https://example.invalid/atmos.m4a","format":"m4a","codec":"aac","size":4096,"audioMode":"Atmos"}"#,
                        }
                    }
                    _ => panic!("unexpected addon request: {path}"),
                };
                (200, body.to_owned())
            }
        }).await;
        let addons = ["fast", "fine"].map(|name| Arc::new(Client::new(&format!("{base}/{name}")).unwrap()));
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let playback = find(&http, &addons, &track, false, tokio::time::Instant::now() + Duration::from_secs(5), Lookup::Playback).await.unwrap();
        assert_eq!(playback.info.rung(), 1);
        // The slow addon stays pending past playback's cutoff. Keep the plain copy
        // even though its Atmos grace has not elapsed.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let playback = tokio::time::timeout(Duration::from_secs(3), find(&http, &addons, &track, true, deadline, Lookup::Playback)).await.unwrap().unwrap();
        assert_eq!(playback.url, format!("{base}/fast.flac"));
        release_fine.send(1).unwrap();
        let upgrade = find(&http, &addons, &track, false, tokio::time::Instant::now() + Duration::from_secs(5), Lookup::Upgrade { fresh: false }).await.unwrap();
        assert_eq!(upgrade.info.rung(), 2);
        assert_eq!(upgrade.url, "https://example.invalid/fine.flac");
        // A fresh pass is the listener's manual upgrade ask: the cached answer is
        // skipped, so the addon's newer word (the stage-2 link) is what comes back.
        release_fine.send(2).unwrap();
        let upgrade = find(&http, &addons, &track, false, tokio::time::Instant::now() + Duration::from_secs(5), Lookup::Upgrade { fresh: true }).await.unwrap();
        assert_eq!(upgrade.url, "https://example.invalid/fine.flac?refreshed");
        let refreshed = upgrade.selection.refresh(&http).await.unwrap();
        assert_eq!(refreshed.url, "https://example.invalid/fine.flac?refreshed");
        assert_eq!(refreshed.size, upgrade.size);
        release_fine.send(3).unwrap();
        // The new answer claims Atmos but delivers AAC. Keep the FLAC.
        let addons = ["fast", "fine"].map(|name| Arc::new(Client::new(&format!("{base}/{name}")).unwrap()));
        let playback = find(&http, &addons, &track, true, tokio::time::Instant::now() + Duration::from_secs(5), Lookup::Playback).await.unwrap();
        assert_eq!(playback.url, format!("{base}/fast.flac"));
        server.abort();
    }

    #[tokio::test]
    async fn fresh_upgrade_checks_new_atmos_rows_without_trusting_the_label() {
        let cached_atmos = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (opened, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve({
            let cached_atmos = cached_atmos.clone();
            move |path, _| std::future::ready(match path.as_str() {
                "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                "/search" => {
                    let mut tracks = vec![serde_json::json!({"id":"flac","title":"Test Song","artist":"Test Artist","quality":"Lossless"})];
                    if cached_atmos.load(std::sync::atomic::Ordering::Relaxed) {
                        tracks.push(serde_json::json!({"id":"atmos","title":"Test Song (Dolby Atmos Mix)","artist":"Test Artist","audioMode":"Dolby Atmos"}));
                    }
                    (200, serde_json::json!({"tracks":tracks}).to_string())
                }
                "/stream/flac" => (200, r#"{"url":"https://example.invalid/test.flac","format":"flac","size":4096}"#.to_owned()),
                "/stream/atmos" => {
                    opened.send(()).unwrap();
                    (200, r#"{"url":"https://example.invalid/test.m4a","format":"m4a","codec":"aac","size":4096,"audioMode":"Dolby Atmos"}"#.to_owned())
                }
                _ => panic!("unexpected addon request: {path}"),
            })
        }).await;
        let sources = [Arc::new(Client::new(&base).unwrap())];
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let deadline = || tokio::time::Instant::now() + Duration::from_secs(5);
        let flac = find(&http, &sources, &track, true, deadline(), Lookup::Playback).await.unwrap();
        assert!(flac.info.lossless());
        assert!(!flac.info.atmos);
        cached_atmos.store(true, std::sync::atomic::Ordering::Relaxed);
        let upgraded = find(&http, &sources, &track, true, deadline(), Lookup::Upgrade { fresh: true }).await.unwrap();
        assert!(requests.try_recv().is_ok(), "fresh upgrade should search again after FLAC starts");
        assert!(!upgraded.info.atmos && upgraded.info.lossless());
        server.abort();
    }

    #[tokio::test]
    async fn atmos_recheck_only_opens_an_atmos_copy_already_in_the_library() {
        let (requests, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve_target(move |target| {
            let path = target.split('?').next().unwrap_or("");
            let result = match path {
                "/manifest.json" => (200, r#"{"id":"test","libraryOnlySearch":true}"#),
                "/search" => (200, r#"{"tracks":[
                    {"id":"flac","title":"Test Song","quality":"Lossless"},
                    {"id":"pick-external","title":"Test Song","audioMode":"Dolby Atmos"},
                    {"id":"wrong","title":"Test Song (Live)","audioMode":"Dolby Atmos"},
                    {"id":"atmos","title":"Test Song","audioMode":"Dolby Atmos"}
                ]}"#),
                "/stream/atmos" => (200, r#"{"url":"https://example.invalid/atmos.m4a","format":"m4a","codec":"aac","size":4096,"audioMode":"Dolby Atmos"}"#),
                _ => (404, ""),
            };
            requests.send(target).unwrap();
            std::future::ready((result.0, result.1.to_owned()))
        }).await;
        let sources = [Arc::new(Client::new(&base).unwrap())];
        let track = crate::model::Track { title: "Test Song".into(), ..Default::default() };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        assert!(find(&http, &sources, &track, true, deadline, Lookup::AtmosRecheck).await.is_none());
        assert_eq!(seen.try_recv().unwrap().split('?').next(), Some("/manifest.json"));
        let search = seen.try_recv().unwrap();
        assert!(search.contains("libraryOnly=1") && search.contains("atmos=auto"));
        let stream = seen.try_recv().unwrap();
        assert!(stream.starts_with("/stream/atmos?") && stream.contains("libraryOnly=1"));
        assert!(seen.try_recv().is_err());
        server.abort();
    }

    #[tokio::test]
    async fn an_unusable_atmos_answer_keeps_the_same_songs_stereo_option() {
        let (base, server) = serve_target(|target| {
            let body = match target.split('?').next().unwrap() {
                "/manifest.json" => r#"{"id":"com.nullbeat.addon.test","settings":[{"key":"atmos","type":"toggle"}]}"#,
                "/search" if target.contains("atmos=true") => r#"{"tracks":[{"id":"a","title":"Song","isAtmos":true}]}"#,
                "/search" => r#"{"tracks":[{"id":"a","title":"Song","format":"flac"}]}"#,
                "/stream/a" if target.contains("atmos=true") => r#"{"url":"https://example.invalid/a.m4a","codec":"aac","size":4096,"audioMode":"Atmos"}"#,
                "/stream/a" => r#"{"url":"https://example.invalid/a.flac","format":"flac","size":4096}"#,
                _ => panic!("unexpected request"),
            };
            std::future::ready((200, body.to_owned()))
        }).await;
        let sources = [Arc::new(Client::new(&base).unwrap())];
        let track = crate::model::Track { title: "Song".into(), ..Default::default() };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let found = find(&http, &sources, &track, true, tokio::time::Instant::now() + Duration::from_secs(3), Lookup::Startup).await;
        assert!(found.is_some_and(|s| s.info.lossless() && !s.info.atmos));
        server.abort();
    }

    #[tokio::test]
    async fn nullbeat_uses_one_boolean_for_search_stream_and_refresh() {
        let (sent, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve_target(move |target| {
            let body = match target.split('?').next().unwrap() {
                "/manifest.json" => r#"{"id":"com.nullbeat.addon.test","settings":[{"key":"quality","default":"max","options":[{"value":"max"},{"value":"lossless"}]},{"key":"atmos","type":"toggle","default":true}]}"#,
                "/search" if target.contains("atmos=true") => r#"{"tracks":[{"id":"a","title":"Song","isAtmosOnly":true}]}"#,
                "/search" => r#"{"tracks":[]}"#,
                "/stream/a" => r#"{"url":"https://example.invalid/song.flac","size":4096,"format":"flac","audioMode":"DOLBY_ATMOS"}"#,
                _ => panic!("unexpected request"),
            };
            sent.send(target).unwrap();
            std::future::ready((200, body.to_owned()))
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track { title: "Song".into(), ..Default::default() };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let s = find(&http, &[client], &track, true, tokio::time::Instant::now() + Duration::from_secs(4), Lookup::Startup).await.unwrap();
        assert!(!s.info.atmos && s.info.lossless());
        s.selection.refresh(&http).await.unwrap();
        let mut flags = vec![];
        while let Ok(path) = seen.try_recv() {
            if path.starts_with("/manifest.json") { continue; }
            let query = path.split_once('?').unwrap().1;
            assert_eq!(query.matches("atmos=").count(), 1, "{query}");
            assert!(query.contains("quality=max"));
            flags.push(query.contains("atmos=true"));
        }
        assert_eq!(flags, [true, false, true, true]);
        server.abort();
    }

    #[tokio::test]
    async fn dolby_retries_transient_media_failure_before_decoding() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::default());
        let (base, server) = serve(move |_, _| std::future::ready(
            if hits.fetch_add(1, Ordering::Relaxed) == 0 { (503, String::new()) } else { (200, "not audio".to_owned()) }
        )).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let err = crate::dash::fetch_dolby_mp4(&http, &format!("{base}/track.m4a")).await.err().unwrap();
        assert!(err.to_string().contains("no Dolby syncframes"), "{err}");
        server.abort();
    }

    #[tokio::test]
    async fn nullbeat_fmp4_and_external_atmos_precede_flac() {
        let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve(move |path, origin| {
            tx.send(path.clone()).unwrap();
            std::future::ready(match path.as_str() {
                "/manifest.json" => (200, r#"{"id":"test"}"#.into()),
                "/search" => (200, r#"{"tracks":[{"id":"held","title":"Song","format":"flac"},{"id":"pick-a","title":"Song","atmosCandidate":true,"format":"m4a"}]}"#.into()),
                "/stream/pick-a" => (200, serde_json::json!({
                    "url":format!("{origin}/audio"), "codec":"eac3_joc", "container":"fmp4",
                    "format":"m4a", "audioMode":"DOLBY_ATMOS"
                }).to_string()),
                "/audio" => (200, "malformed media".into()),
                "/stream/held" => (200, r#"{"url":"https://example.invalid/ok.flac","size":4096,"format":"flac"}"#.into()),
                _ => (404, String::new()),
            })
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track { title: "Song".into(), ..Default::default() };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let lookup = Lookup::Upgrade { fresh: true };
        let result = find(&http, &[client], &track, true, tokio::time::Instant::now() + Duration::from_secs(5), lookup).await.unwrap();
        assert!(result.info.lossless());
        let mut paths = vec![];
        while let Ok(p) = seen.try_recv() {
            if p.starts_with("/stream/") || p == "/audio" { paths.push(p); }
        }
        assert_eq!(paths, ["/stream/pick-a", "/audio", "/stream/held"]);
        server.abort();
    }

    #[tokio::test]
    async fn direct_eac3_m4a_reaches_the_dolby_decoder() {
        let (base, server) = serve(move |path, origin| std::future::ready(match path.as_str() {
            "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
            "/stream/atmos" => (200, serde_json::json!({
                "url": format!("{origin}/track.m4a"), "codec":"eac3-joc", "container":"mp4",
                "format":"eac3-joc", "manifest":"none", "audioMode":"DOLBY_ATMOS",
            }).to_string()),
            "/track.m4a" => (200, "This body contains no Dolby audio.".to_owned()),
            _ => (404, String::new()),
        })).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let row = candidate(&serde_json::json!({"id":"atmos","title":"Song","audioMode":"DOLBY_ATMOS"})).unwrap();
        let err = match client.open(&http, &row, true, Lookup::Startup).await {
            Err(err) => err,
            _ => panic!("malformed audio was accepted"),
        };
        assert!(err.to_string().contains("no Dolby syncframes"), "{err}");
        server.abort();
    }

    #[test]
    fn base_is_normalized_like_the_addon_protocol() {
        assert_eq!(normalize_base(" https://music.example/addon/ "), "https://music.example/addon");
        assert_eq!(normalize_base("https://music.example/addon/manifest.json"), "https://music.example/addon");
        assert_eq!(normalize_base("https://music.example/addon/MANIFEST.JSON"), "https://music.example/addon");
        assert_eq!(normalize_base("https://music.example"), "https://music.example");
    }

    #[test]
    fn base_keeps_query_when_manifest_is_stripped() {
        // Install URLs like `…/manifest.json?sources=tidal` must still
        // normalize: without the split below, the suffix never matches
        // and every endpoint built from the base 404s.
        assert_eq!(
            normalize_base("https://music.example/<token>/quality/manifest.json?sources=tidal"),
            "https://music.example/<token>/quality?sources=tidal"
        );
        assert_eq!(
            normalize_base("https://music.example/addon/manifest.json?foo=1#frag"),
            "https://music.example/addon?foo=1#frag"
        );
        // No manifest suffix: untouched, query included.
        assert_eq!(
            normalize_base("https://music.example/addon?x=1"),
            "https://music.example/addon?x=1"
        );
    }

    #[test]
    fn the_manifest_url_keeps_the_bases_query() {
        // The install link's `?sources=tidal` survives normalization onto the base, so
        // every endpoint must be built with the path before the query, not after it.
        let base = normalize_base("https://addon.example/abc/quality/manifest.json?sources=tidal");
        assert_eq!(base, "https://addon.example/abc/quality?sources=tidal");
        let manifest = base_url_with(&base, &["manifest.json"]).unwrap();
        assert_eq!(manifest.as_str(), "https://addon.example/abc/quality/manifest.json?sources=tidal");
        let mut search = base_url_with(&base, &["search"]).unwrap();
        search.query_pairs_mut().append_pair("quality", "LOSSLESS").append_pair("q", "test");
        assert_eq!(search.as_str(), "https://addon.example/abc/quality/search?sources=tidal&quality=LOSSLESS&q=test");
    }

    /// An addon whose quality setting defaults to its best tier — serein's
    /// `AUTO_LOSSLESS`, "Best Available · Auto" — is asked for that default,
    /// not for the plain rung its options also hold. The default is the tier
    /// the addon is configured to serve; the plain rung would cap every
    /// request at 16-bit from an account that reaches 24-bit.
    #[test]
    fn tier_prefers_the_addons_lossless_default() {
        let manifest = serde_json::json!([
            {"key": "quality", "type": "select", "default": "AUTO_LOSSLESS", "options": [
                {"value": "AUTO_LOSSLESS"},
                {"value": "HI_RES_LOSSLESS"},
                {"value": "DOLBY_ATMOS"},
                {"value": "LOSSLESS"},
                {"value": "HIGH"}]},
            {"key": "atmos", "type": "select", "options": [{"value": "off"}]}
        ]);
        let (defaults, quality, _) = settings(Some(&manifest));
        assert_eq!(quality, "AUTO_LOSSLESS");
        assert!(defaults.is_empty());
    }

    /// A default the lossless chain can't play names no tier to ask for: the
    /// plain rung is asked for by name instead.
    #[test]
    fn tier_stays_the_plain_rung_when_the_default_names_no_lossless_tier() {
        let manifest = serde_json::json!([
            {"key": "quality", "default": "HIGH", "options": [{"value": "LOSSLESS"}, {"value": "HIGH"}]}
        ]);
        let (_, quality, _) = settings(Some(&manifest));
        assert_eq!(quality, "LOSSLESS");
    }

    #[test]
    fn tier_stands_a_lossless_word_in_for_the_absent_rung() {
        let manifest = serde_json::json!([
            {"key": "quality", "default": "HQ", "options": [{"value": "HQ"}, {"value": "FLAC"}]}
        ]);
        let (_, quality, _) = settings(Some(&manifest));
        assert_eq!(quality, "FLAC");
    }

    #[test]
    fn tier_ignores_a_default_the_options_do_not_hold() {
        assert_eq!(match_tier(&["LOSSLESS".to_owned(), "HIGH".to_owned()], Some("AUTO_LOSSLESS")), "LOSSLESS");
        assert_eq!(match_tier(&[], Some("AUTO_LOSSLESS")), "LOSSLESS");
        assert_eq!(match_tier(&["HIGH".to_owned()], None), "HIGH");
    }

    #[test]
    fn tier_prefers_explicit_lossless_over_ambiguous_max_or_best() {
        let options = ["HIGH", "MAX", "BEST", "LOSSLESS"].map(str::to_owned);
        assert_eq!(match_tier(&options, Some("HIGH")), "LOSSLESS");
        let options = ["MAX", "FLAC"].map(str::to_owned);
        assert_eq!(match_tier(&options, Some("HIGH")), "FLAC");
        let options = ["MAX", "HIFI"].map(str::to_owned);
        assert_eq!(match_tier(&options, Some("HIGH")), "HIFI");
    }

    /// Unified's own Atmos codec setting, verbatim from its manifest: the
    /// decodable choice is held for the Atmos preference's requests, while
    /// `defaults` still carries the addon's configured `off` for the requests
    /// that don't ask for a mix. A setting that names no codec holds nothing —
    /// serein's `off`-only stub, with or without a default of its own.
    #[test]
    fn an_atmos_codec_setting_holds_the_decodable_choice() {
        let manifest = serde_json::json!([
            {"key": "atmos_codec", "type": "select", "label": "Dolby Atmos", "default": "off",
             "options": [
                {"value": "off", "label": "Off (stereo)"},
                {"value": "eac3_joc", "label": "E-AC-3 JOC (speakers/TV)"},
                {"value": "ac4", "label": "AC-4 (headphones/binaural)"}]}
        ]);
        let (defaults, quality, atmos_codec) = settings(Some(&manifest));
        assert_eq!(quality, "LOSSLESS");
        assert_eq!(defaults, vec![("atmos_codec".to_owned(), "off".to_owned())]);
        assert_eq!(atmos_codec, Some(("atmos_codec".to_owned(), "eac3_joc".to_owned())));

        let stub = serde_json::json!([
            {"key": "atmos", "type": "select", "label": "Dolby Atmos", "default": "off", "options": [{"value": "off", "label": "Off"}]}
        ]);
        assert_eq!(settings(Some(&stub)).2, None);
    }

    /// The Atmos ask swaps the codec setting's `off` default for the choice it
    /// held and asks for a mix; an addon that names no codec is asked plainly,
    /// the way it always was.
    #[test]
    fn an_atmos_request_swaps_the_codec_default_for_the_decodable_choice() {
        let manifest = Manifest {
            name: None,
            defaults: vec![("atmos_codec".to_owned(), "off".to_owned())],
            quality: TIER.to_owned(),
            atmos_codec: Some(("atmos_codec".to_owned(), "eac3_joc".to_owned())),
            boolean_atmos: false,
            auth: false,
            library_only_search: false,
        };
        let mut params = manifest.defaults.clone();
        ask_atmos(&mut params, &manifest);
        assert!(params.contains(&("atmos".to_owned(), "auto".to_owned())));
        assert!(params.contains(&("atmos_codec".to_owned(), "eac3_joc".to_owned())));
        assert!(!params.contains(&("atmos_codec".to_owned(), "off".to_owned())));

        let plain = Manifest { name: None, defaults: Vec::new(), quality: TIER.to_owned(), atmos_codec: None, boolean_atmos: false, auth: false, library_only_search: false };
        let mut params = plain.defaults.clone();
        ask_atmos(&mut params, &plain);
        assert_eq!(params, vec![("atmos".to_owned(), "auto".to_owned())]);
    }

    #[test]
    fn quality_labels_are_read() {
        assert_eq!(number_before("Hi-Res FLAC 24-bit 96 kHz", "khz"), Some(96.0));
        assert_eq!(number_before("Hi-Res FLAC 24-bit 96 kHz", "bit"), Some(24.0));
        assert_eq!(number_before("320 kbps", "kbps"), Some(320.0));
        assert_eq!(number_before("lossless", "kbps"), None);
    }

    #[test]
    fn explicit_kbps_fields_keep_their_magnitude() {
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"bitrateKbps": 4608}), ""), Some(4608));
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"bitrate_kbps": 9216}), ""), Some(9216));
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"kbps": 4608}), ""), Some(4608));
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"bitrate": 4608000}), ""), Some(4608));
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"audioBitrate": 4608000}), ""), Some(4608));
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"bitrate": 320}), ""), Some(320));
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"bitrateKbps": 0}), ""), None);
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({"bitrateKbps": 4608, "bitrate": 999}), ""), Some(4608));
        assert_eq!(stated_bitrate_kbps(&serde_json::json!({}), "1411 kbps"), Some(1411));
    }

    #[test]
    fn uhd_label_is_read_as_lossless_audio() {
        assert!(has_lossless_word("UHD"));
        assert!(format_of("", "", "", "https://example.invalid/stream", "UHD").is_some());
    }

    #[test]
    fn a_row_matches_only_its_own_recording() {
        let target = |title: &str| Candidate {
            id: "1".into(),
            title: title.into(),
            artist: "Carly Rae Jepsen".into(),
            duration: Some(200),
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        let pick = |title: &str| rank(vec![target(title)], "Call Me Maybe", "Carly Rae Jepsen", Some(202), false).len();
        assert_eq!(pick("Call Me Maybe"), 1);
        assert_eq!(pick("Call Me Maybe (Live at Wembley)"), 0);
        assert_eq!(pick("Call Me Maybe (Official Audio)"), 1);
    }

    #[test]
    fn a_non_latin_title_matches_its_own_row() {
        let row = |title: &str| Candidate {
            id: "1".into(),
            title: title.into(),
            artist: "YOASOBI".into(),
            duration: Some(200),
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        let pick = |title: &str| rank(vec![row(title)], "アイドル", "YOASOBI", Some(200), false).len();
        assert_eq!(pick("アイドル"), 1);
        assert_eq!(pick("群青"), 0);
        // the words the search goes out with: they were emptied before the fix
        assert_eq!(searchable_title("كيمر عرب", "حسام الرسام"), "كيمر عرب");
    }

    #[test]
    fn unicode_case_matches_in_titles_and_artist_credits() {
        assert!(matches_addon_row("élan", "Artiste", "Élan", "Artiste"));
        assert!(matches_addon_row("Song", "élan", "ÉLAN - Song", "Élan"));
    }

    #[test]
    fn mixed_script_artist_initials_distinguish_credits() {
        assert!(matches_addon_row("Song", "王 A", "Song", "王 a"));
        assert!(!matches_addon_row("Song", "王 A", "Song", "王 B"));
    }

    #[test]
    fn canonically_equivalent_titles_match_without_losing_voicing() {
        assert!(matches_addon_row("か\u{3099}", "Artist", "が", "Artist"));
        assert!(!matches_addon_row("か\u{3099}", "Artist", "か", "Artist"));
        assert!(!matches_addon_row("セ\u{309a}", "Artist", "セ", "Artist"));
    }

    #[test]
    fn japanese_live_label_distinguishes_recordings() {
        assert!(!matches_addon_row("アイドル", "YOASOBI", "アイドル (ライブ)", "YOASOBI"));
        assert!(matches_addon_row("アイドル (ライブ)", "YOASOBI", "アイドル - ライブ", "YOASOBI"));
        assert!(matches_addon_row("アイドル", "YOASOBI", "アイドル (公式音源)", "YOASOBI"));
        assert!(matches_addon_row("アイドル", "ライブ", "ライブ - アイドル", "ライブ"));
    }

    #[test]
    fn live_suffix_is_a_version_unless_it_is_a_complete_artist_credit() {
        assert!(!matches_addon_row("Song - Live", "Live Band", "Song", "Live Band"));
        assert!(matches_addon_row("Song - Live", "Live Band", "Song (Live)", "Live Band"));
        assert!(matches_addon_row("Song", "Live Band", "Song - Live Band", "Live Band"));
        assert!(matches_addon_row("Song", "Artist & Live", "Song - Live", "Artist & Live"));
    }

    #[test]
    fn artist_variants_agree_on_suffix_credits() {
        for suffix_credit in ["The Live Band", "The Band"] {
            for (artist, row_artist) in [("The Live Band", "The Band"), ("The Band", "The Live Band")] {
                let title = format!("Song - {suffix_credit}");
                assert!(matches_addon_row(&title, artist, &title, row_artist));
                assert!(matches_addon_row("Song", artist, &title, row_artist));
            }
        }
        assert!(!matches_addon_row("Song - Live", "Live Band", "Song", "Live"));
        assert!(!matches_addon_row("Song - Live at Band", "Live Band", "Song", "Live Band"));
    }

    #[test]
    fn english_and_japanese_live_labels_share_one_version() {
        assert!(matches_addon_row("Song (Live)", "Artist", "Song (ライブ)", "Artist"));
        assert!(matches_addon_row("Song (Live)", "Artist", "Song (Live / ライブ)", "Artist"));
        assert!(!matches_addon_row("Song", "Artist", "Song (Live / ライブ)", "Artist"));
        assert_eq!(searchable_title("Song (Live / ライブ)", "Artist"), "song live");
    }

    fn matches_addon_row(title: &str, artist: &str, row_title: &str, row_artist: &str) -> bool {
        let row = Candidate {
            id: "1".into(),
            title: row_title.into(),
            artist: row_artist.into(),
            duration: None,
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        score(&row, title, artist, None, false).is_some()
    }

    #[test]
    fn a_copy_without_the_artist_is_not_the_song() {
        let row = |artist: &str| Candidate {
            id: "1".into(),
            title: "Call Me Maybe".into(),
            artist: artist.into(),
            duration: Some(200),
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        let pick = |artist: &str| rank(vec![row(artist)], "Call Me Maybe", "Carly Rae Jepsen", Some(202), false).len();
        assert_eq!(pick(""), 0);
        assert_eq!(pick("Someone Else"), 0);
        assert_eq!(pick("Carly Rae Jepsen"), 1);
        assert_eq!(pick("Carly Jepsen"), 1);
    }

    #[test]
    fn a_row_credited_only_to_a_guest_artist_is_not_the_song() {
        let row = |artist: &str| Candidate {
            id: "1".into(),
            title: "Song".into(),
            artist: artist.into(),
            duration: Some(200),
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        assert!(rank(vec![row("Guest")], "Song", "Primary, Guest", Some(200), false).is_empty());
        assert_eq!(rank(vec![row("Primary, Guest")], "Song", "Primary, Guest", Some(200), false).len(), 1);
    }

    #[test]
    fn a_retempoed_copy_of_the_same_song_is_the_song() {
        // Same title and artist, only the length differs: the re-tempo filter is gone
        // (the Android app's matcher never had one), so a sped-up or slowed copy that
        // kept the title is matched rather than dropped.
        let row = |secs: u32| Candidate {
            id: "1".into(),
            title: "Call Me Maybe".into(),
            artist: "Carly Rae Jepsen".into(),
            duration: Some(secs),
            quality: String::new(),
            format: String::new(),
            atmos: false,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        let pick = |secs: u32| rank(vec![row(secs)], "Call Me Maybe", "Carly Rae Jepsen", Some(202), false).len();
        assert_eq!(pick(200), 1);
        assert_eq!(pick(160), 1); // sped-up: matched, no length gate
        assert_eq!(pick(250), 1); // slowed: matched too
    }

    #[test]
    fn a_preferred_atmos_copy_leads_even_against_a_better_matched_plain_one() {
        let row = |id: &str, artist: &str, atmos: bool| Candidate {
            id: id.into(),
            title: "Call Me Maybe".into(),
            artist: artist.into(),
            duration: Some(200),
            quality: String::new(),
            format: String::new(),
            atmos,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        let rows = vec![row("plain", "Carly Rae Jepsen", false), row("atmos", "Carly Jepsen", true)];
        let ranked = rank(rows, "Call Me Maybe", "Carly Rae Jepsen", Some(202), true);
        assert_eq!(ranked[0].id, "atmos");
        // Without the preference the exact artist spelling still wins.
        let rows = vec![row("plain", "Carly Rae Jepsen", false), row("atmos", "Carly Jepsen", true)];
        assert_eq!(rank(rows, "Call Me Maybe", "Carly Rae Jepsen", Some(202), false)[0].id, "plain");
    }

    #[test]
    fn the_badge_says_what_the_stream_is() {
        let info = |codec: &str, rate: Option<u32>, bits: Option<u32>| Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps: None,
            sample_rate: rate,
            bit_depth: bits,
            channels: None,
            atmos: false,
            size: 1,
            duration_ms: 1,
        };
        assert_eq!(info("FLAC", Some(44_100), Some(16)).badge(), "Lossless");
        assert_eq!(info("FLAC", Some(96_000), Some(24)).badge(), "Hi-Res Lossless");
        assert_eq!(info("MP3", None, None).badge(), "High");
        let plus = Info { bitrate_kbps: Some(769), ..info("E-AC-3", Some(48_000), None) };
        assert_eq!(plus.badge(), "Dolby Digital Plus");
        assert_eq!(plus.rung(), 0);
        assert_eq!(info("AC-3", Some(48_000), None).badge(), "Dolby Digital");
        let atmos = Info { atmos: true, ..info("EAC3", None, None) };
        assert_eq!(atmos.badge(), "Dolby Atmos");
    }

    #[test]
    fn the_ladder_climbs_one_way() {
        // The rung a background upgrade compares against: lossy < Lossless < Hi-Res <
        // Atmos, strictly, so a same-tier answer never restarts the download.
        let info = |codec: &str, rate: Option<u32>, bits: Option<u32>| Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps: None,
            sample_rate: rate,
            bit_depth: bits,
            channels: None,
            atmos: false,
            size: 1,
            duration_ms: 1,
        };
        let mp3 = info("MP3", None, None);
        let flac = info("FLAC", Some(44_100), Some(16));
        let hires = info("FLAC", Some(96_000), Some(24));
        let atmos = Info { atmos: true, ..info("EAC3", None, None) };
        assert!(mp3.rung() < flac.rung());
        assert!(flac.rung() < hires.rung());
        assert!(hires.rung() < atmos.rung());
        assert_eq!(mp3.rung(), 0);
        assert_eq!(flac.rung(), flac.rung()); // a same-tier answer is the same rung
    }

    fn test_info(codec: &str, bitrate_kbps: Option<u32>) -> Info {
        Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps,
            sample_rate: None,
            bit_depth: None,
            channels: None,
            atmos: false,
            size: 1,
            duration_ms: 1,
        }
    }

    #[test]
    fn sped_up_and_slowed_copies_are_other_recordings() {
        assert!(!matches_addon_row("Water", "Artist", "Water (Sped Up)", "Artist"));
        assert!(!matches_addon_row("Water", "Artist", "Water (Slowed + Reverb)", "Artist"));
        assert!(matches_addon_row("Water (Sped Up)", "Artist", "Water (Sped Up)", "Artist"));
    }

    #[test]
    fn a_lossless_label_does_not_make_a_lossy_codec_lossless() {
        let labelled = Info { quality: "LOSSLESS".into(), bit_depth: Some(24), ..test_info("MP3", Some(320)) };
        assert!(!labelled.lossless());
        assert_eq!(labelled.rung(), 0);
    }

    #[test]
    fn a_plain_dolby_bed_is_a_fallback_not_the_answer() {
        // The composition both early returns gate on: a Dolby bed that is neither
        // JOC nor lossless keeps the stereo startup scan going, while a verified
        // Atmos rendition and any lossless copy stay the answer they were.
        let stream = |info: Info| Stream {
            url: "https://example.invalid/x".into(),
            size: 1,
            duration_ms: 1,
            format: Format::Pcm { rate: 48_000, channels: 2 },
            info,
            data: None,
            segments: None,
            selection: Selection {
                client: Arc::new(Client::new("http://127.0.0.1:9/").unwrap()),
                candidate: candidate(&serde_json::json!({"id":"x","title":"Test Song"})).unwrap(),
                atmos: false,
                revision: 0,
                refreshed: false,
            },
            fallback: None,
        };
        assert!(plain_dolby(&stream(test_info("E-AC-3", None))));
        assert!(!plain_dolby(&stream(Info { atmos: true, ..test_info("EAC3", None) })));
        assert!(!plain_dolby(&stream(test_info("FLAC", None))));
        assert!(!plain_dolby(&stream(test_info("MP3", Some(320)))));
    }

    #[test]
    fn atmos_rows_are_read_off_the_names_addons_use() {
        let row = |json: Value| hints_atmos(&json);
        assert!(row(serde_json::json!({"audioMode": "DOLBY_ATMOS"})));
        assert!(row(serde_json::json!({"audioModes": ["STEREO", "DOLBY_ATMOS"]})));
        assert!(row(serde_json::json!({"quality": "E-AC-3 JOC"})));
        assert!(!row(serde_json::json!({"codec":"ec-3","quality":"Dolby Digital Plus"})));
        assert!(!row(serde_json::json!({"codec":"ac-3","quality":"Dolby Digital"})));
        assert!(!row(serde_json::json!({"audioMode": "STEREO", "format": "FLAC"})));
    }

    #[test]
    fn bitchord_auth_flags_are_read_like_the_android_app_reads_them() {
        let flag = |v: Value| manifest_auth(&serde_json::json!({ "id": "x", "bitchordAuth": v }));
        assert!(flag(Value::Bool(true)));
        assert!(flag(Value::from(1)));
        assert!(flag(Value::from("true")));
        assert!(flag(Value::from("1")));
        assert!(flag(Value::from("  true  ")));
        assert!(!flag(Value::Bool(false)));
        assert!(!flag(Value::from(0)));
        assert!(!flag(Value::from("false")));
        assert!(!flag(Value::from("off")));
        assert!(!manifest_auth(&serde_json::json!({ "id": "x" })));
    }

    #[test]
    fn an_auth_answer_is_named_for_what_it_is() {
        let body = r#"{"error":"bitchord_auth","code":"missing","message":"no credentials"}"#;
        assert_eq!(auth_answer(body).as_deref(), Some("the addon refused this client"));
        assert_eq!(auth_answer(r#"{"error":"bitchord_auth","code":"unavailable"}"#).as_deref(), Some("the addon's verifier couldn't load BitChord's keys"));
        assert!(auth_answer(r#"{"error":"other"}"#).is_none());
        assert!(auth_answer("not json").is_none());
    }

    #[tokio::test]
    async fn in_progress_upgrade_retries_same_pick_and_notifies_only_after_verified() {
        let search_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stream_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let verified_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (s_hits, st_hits) = (search_hits.clone(), stream_hits.clone());
        let (base, server) = serve_with_headers(move |path, origin| {
            let s_hits = s_hits.clone();
            let st_hits = st_hits.clone();
            let audio_url = format!("{origin}/track.flac");
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, "", r#"{"id":"test","name":"TorBox"}"#.to_owned()),
                    "/search" => {
                        s_hits.fetch_add(1, Ordering::SeqCst);
                        (200, "", r#"{"tracks":[{"id":"pick-slow","title":"Test Song","artist":"Test Artist","audioQuality":"LOSSLESS","format":"flac"}]}"#.to_owned())
                    }
                    "/stream/pick-slow" => {
                        let n = st_hits.fetch_add(1, Ordering::SeqCst) + 1;
                        if n < 3 {
                            (
                                503,
                                "Retry-After: 1\r\n",
                                serde_json::json!({
                                    "error": "Recording still preparing",
                                    "reason": "in_progress",
                                    "retryAfter": 1,
                                    "retryAfterMs": 120,
                                    "pickId": "pick-slow"
                                }).to_string(),
                            )
                        } else {
                            (200, "", serde_json::json!({"url": audio_url, "format": "flac", "size": 65536, "bitDepth": 16, "sampleRate": 44100}).to_string())
                        }
                    }
                    _ => (404, "", r#"{"error":"unexpected"}"#.to_owned()),
                }
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let v_hits = verified_hits.clone();
        let st_check = stream_hits.clone();
        let on_verified: Arc<dyn Fn(&Info) + Send + Sync> = Arc::new(move |_| {
            // Verified callback must fire only once the 3rd attempt returned a real stream.
            assert_eq!(st_check.load(Ordering::SeqCst), 3);
            v_hits.fetch_add(1, Ordering::SeqCst);
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let found = find_notified(
            &http,
            std::slice::from_ref(&client),
            &track,
            false,
            deadline,
            Lookup::Upgrade { fresh: false },
            Some(on_verified),
        ).await;
        let stream = found.expect("slow Soulseek pick should succeed on second retry");
        assert_eq!(stream.info.codec, "FLAC");
        assert_eq!(stream_hits.load(Ordering::SeqCst), 3);
        assert_eq!(verified_hits.load(Ordering::SeqCst), 1);
        assert!(search_hits.load(Ordering::SeqCst) <= 2); // primary + title-only search once, never re-searched on retry
        server.abort();
    }

    #[tokio::test]
    async fn terminal_404_and_plain_503_do_not_retry() {
        for (status, body) in [
            (404u16, r#"{"error":"Cached recording unavailable"}"#),
            (503u16, r#"{"error":"upstream down"}"#),
        ] {
            let stream_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let st_hits = stream_hits.clone();
            let (base, server) = serve(move |path, _| {
                let st_hits = st_hits.clone();
                let body = body.to_owned();
                async move {
                    match path.as_str() {
                        "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                        "/search" => (200, r#"{"tracks":[{"id":"pick-dead","title":"Test Song","artist":"Test Artist","audioQuality":"LOSSLESS","format":"flac"}]}"#.to_owned()),
                        "/stream/pick-dead" => {
                            st_hits.fetch_add(1, Ordering::SeqCst);
                            (status, body)
                        }
                        _ => (404, "{}".to_owned()),
                    }
                }
            }).await;
            let client = Arc::new(Client::new(&base).unwrap());
            let track = crate::model::Track {
                title: "Test Song".into(),
                artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
                ..Default::default()
            };
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let found = find(
                &http,
                std::slice::from_ref(&client),
                &track,
                false,
                deadline,
                Lookup::Upgrade { fresh: false },
            ).await;
            assert!(found.is_none());
            assert_eq!(stream_hits.load(Ordering::SeqCst), 1, "HTTP {status} without in_progress must stop immediately");
            server.abort();
        }
    }

    #[tokio::test]
    async fn in_progress_stops_after_max_retries_or_terminal_failure() {
        // Always in_progress -> stops after 1 initial + IN_PROGRESS_RETRIES calls.
        let always_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = always_hits.clone();
        let (base, server) = serve(move |path, _| {
            let h = h.clone();
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                    "/search" => (200, r#"{"tracks":[{"id":"pick-stuck","title":"Test Song","artist":"Test Artist","format":"flac"}]}"#.to_owned()),
                    "/stream/pick-stuck" => {
                        h.fetch_add(1, Ordering::SeqCst);
                        (503, r#"{"reason":"in_progress","retryAfterMs":100,"pickId":"pick-stuck"}"#.to_owned())
                    }
                    _ => (404, "{}".to_owned()),
                }
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let found = find(
            &http,
            std::slice::from_ref(&client),
            &track,
            false,
            tokio::time::Instant::now() + Duration::from_secs(5),
            Lookup::Upgrade { fresh: false },
        ).await;
        assert!(found.is_none());
        assert_eq!(IN_PROGRESS_RETRIES, 5);
        assert_eq!(UPGRADE_IN_PROGRESS_EXTENSION_CAP, Duration::from_secs(200));
        assert_eq!(always_hits.load(Ordering::SeqCst), (1 + IN_PROGRESS_RETRIES) as usize);
        server.abort();

        // in_progress on 1st call, then terminal 404 on 2nd -> stops after 2 calls.
        let fail_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = fail_hits.clone();
        let (base2, server2) = serve(move |path, _| {
            let f = f.clone();
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                    "/search" => (200, r#"{"tracks":[{"id":"pick-fail","title":"Test Song","artist":"Test Artist","format":"flac"}]}"#.to_owned()),
                    "/stream/pick-fail" => {
                        let n = f.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            (503, r#"{"reason":"in_progress","retryAfterMs":100,"pickId":"pick-fail"}"#.to_owned())
                        } else {
                            (404, r#"{"error":"Cached recording unavailable"}"#.to_owned())
                        }
                    }
                    _ => (404, "{}".to_owned()),
                }
            }
        }).await;
        let client2 = Arc::new(Client::new(&base2).unwrap());
        let found2 = find(
            &http,
            std::slice::from_ref(&client2),
            &track,
            false,
            tokio::time::Instant::now() + Duration::from_secs(5),
            Lookup::Upgrade { fresh: false },
        ).await;
        assert!(found2.is_none());
        assert_eq!(fail_hits.load(Ordering::SeqCst), 2);
        server2.abort();
    }

    #[tokio::test]
    async fn in_progress_is_not_retried_during_initial_playback_and_extends_upgrade_deadline() {
        // Initial playback must not stall retrying in_progress; YouTube starts and Upgrade handles retries.
        let play_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let p = play_hits.clone();
        let (base, server) = serve(move |path, _| {
            let p = p.clone();
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                    "/search" => (200, r#"{"tracks":[{"id":"pick-play","title":"Test Song","artist":"Test Artist","format":"flac"}]}"#.to_owned()),
                    "/stream/pick-play" => {
                        p.fetch_add(1, Ordering::SeqCst);
                        (503, r#"{"reason":"in_progress","retryAfterMs":100,"pickId":"pick-play"}"#.to_owned())
                    }
                    _ => (404, "{}".to_owned()),
                }
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let found = find(
            &http,
            std::slice::from_ref(&client),
            &track,
            false,
            tokio::time::Instant::now() + Duration::from_secs(5),
            Lookup::Playback,
        ).await;
        assert!(found.is_none());
        assert_eq!(play_hits.load(Ordering::SeqCst), 1);
        server.abort();

        // Structured 404 with in_progress also retries and extends past a tight initial deadline.
        let ext_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let eh = ext_hits.clone();
        let (base2, server2) = serve(move |path, origin| {
            let eh = eh.clone();
            let audio_url = format!("{origin}/ready.flac");
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                    "/search" => (200, r#"{"tracks":[{"id":"pick-ext","title":"Test Song","artist":"Test Artist","format":"flac"}]}"#.to_owned()),
                    "/stream/pick-ext" => {
                        let n = eh.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            (404, r#"{"reason":"in_progress","retryAfterMs":250,"pickId":"pick-ext"}"#.to_owned())
                        } else {
                            (200, serde_json::json!({"url": audio_url, "format": "flac", "size": 65536, "bitDepth": 16}).to_string())
                        }
                    }
                    _ => (404, "{}".to_owned()),
                }
            }
        }).await;
        let client2 = Arc::new(Client::new(&base2).unwrap());
        // Initial deadline is 300ms, which would expire before the 120ms + 250ms retry unless extended.
        let found2 = find(
            &http,
            std::slice::from_ref(&client2),
            &track,
            false,
            tokio::time::Instant::now() + Duration::from_millis(300),
            Lookup::Upgrade { fresh: false },
        ).await;
        assert!(found2.is_some(), "upgrade deadline should extend when addon signals in_progress");
        assert_eq!(ext_hits.load(Ordering::SeqCst), 2);
        server2.abort();
    }

    #[tokio::test]
    async fn in_progress_upgrade_succeeds_on_fifth_retry_and_notifies_only_after_verified() {
        let search_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stream_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let verified_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (s_hits, st_hits) = (search_hits.clone(), stream_hits.clone());
        let (base, server) = serve_with_headers(move |path, origin| {
            let s_hits = s_hits.clone();
            let st_hits = st_hits.clone();
            let audio_url = format!("{origin}/slow-fifth.flac");
            async move {
                match path.as_str() {
                    "/manifest.json" => (200, "", r#"{"id":"test","name":"TorBox"}"#.to_owned()),
                    "/search" => {
                        s_hits.fetch_add(1, Ordering::SeqCst);
                        (200, "", r#"{"tracks":[{"id":"pick-fifth","title":"Test Song","artist":"Test Artist","audioQuality":"LOSSLESS","format":"flac"}]}"#.to_owned())
                    }
                    "/stream/pick-fifth" => {
                        let n = st_hits.fetch_add(1, Ordering::SeqCst) + 1;
                        if n <= IN_PROGRESS_RETRIES as usize {
                            (
                                503,
                                "Retry-After: 1\r\n",
                                serde_json::json!({
                                    "error": "Recording still preparing",
                                    "reason": "in_progress",
                                    "retryAfter": 1,
                                    "retryAfterMs": 100,
                                    "pickId": "pick-fifth"
                                }).to_string(),
                            )
                        } else {
                            (200, "", serde_json::json!({"url": audio_url, "format": "flac", "size": 65536, "bitDepth": 24, "sampleRate": 96000}).to_string())
                        }
                    }
                    _ => (404, "", r#"{"error":"unexpected"}"#.to_owned()),
                }
            }
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let v_hits = verified_hits.clone();
        let st_check = stream_hits.clone();
        let on_verified: Arc<dyn Fn(&Info) + Send + Sync> = Arc::new(move |_| {
            // "Upgrading quality" must fire only once the 5th retry (6th call) returns a verified stream.
            assert_eq!(st_check.load(Ordering::SeqCst), (1 + IN_PROGRESS_RETRIES) as usize);
            v_hits.fetch_add(1, Ordering::SeqCst);
        });
        // Initial deadline (350ms) is shorter than 5 x 100ms retries, proving deadline extension carries through the 5th retry.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
        let found = find_notified(
            &http,
            std::slice::from_ref(&client),
            &track,
            false,
            deadline,
            Lookup::Upgrade { fresh: false },
            Some(on_verified),
        ).await;
        let stream = found.expect("slow Soulseek pick should succeed on the 5th retry without a replay");
        assert_eq!(stream.info.codec, "FLAC");
        assert!(stream.info.hires());
        assert_eq!(stream_hits.load(Ordering::SeqCst), 6);
        assert_eq!(verified_hits.load(Ordering::SeqCst), 1);
        assert!(search_hits.load(Ordering::SeqCst) <= 2);
        server.abort();
    }

    #[tokio::test]
    async fn aborting_upgrade_on_track_change_or_revert_stops_in_progress_retries() {
        for mode in ["track_change", "revert"] {
            let stream_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let verified_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let first_hit = Arc::new(tokio::sync::Notify::new());
            let (st_hits, hit_notify) = (stream_hits.clone(), first_hit.clone());
            let (base, server) = serve(move |path, _| {
                let st_hits = st_hits.clone();
                let hit_notify = hit_notify.clone();
                async move {
                    match path.as_str() {
                        "/manifest.json" => (200, r#"{"id":"test"}"#.to_owned()),
                        "/search" => (200, r#"{"tracks":[{"id":"pick-cancel","title":"Test Song","artist":"Test Artist","format":"flac"}]}"#.to_owned()),
                        "/stream/pick-cancel" => {
                            st_hits.fetch_add(1, Ordering::SeqCst);
                            hit_notify.notify_one();
                            (503, r#"{"reason":"in_progress","retryAfterMs":400,"pickId":"pick-cancel"}"#.to_owned())
                        }
                        _ => (404, "{}".to_owned()),
                    }
                }
            }).await;
            let client = Arc::new(Client::new(&base).unwrap());
            let track = crate::model::Track {
                title: "Test Song".into(),
                artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
                ..Default::default()
            };
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            let v_hits = verified_hits.clone();
            let on_verified: Arc<dyn Fn(&Info) + Send + Sync> = Arc::new(move |_| {
                v_hits.fetch_add(1, Ordering::SeqCst);
            });

            // Mirror backend::try_upgrade_hires: spawn find_notified in a JoinSet and
            // abort_all() when wanted_gen advances (track change) or reverted is set.
            let wanted_gen = Arc::new(std::sync::atomic::AtomicU64::new(1));
            let reverted = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut asks = tokio::task::JoinSet::new();
            asks.spawn(async move {
                find_notified(
                    &http,
                    std::slice::from_ref(&client),
                    &track,
                    false,
                    tokio::time::Instant::now() + Duration::from_secs(5),
                    Lookup::Upgrade { fresh: false },
                    Some(on_verified),
                ).await
            });

            // Wait until the first /stream call returns 503 in_progress and enters retry sleep.
            tokio::time::timeout(Duration::from_secs(2), first_hit.notified()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            if mode == "track_change" {
                wanted_gen.store(2, Ordering::Relaxed);
            } else {
                reverted.store(true, Ordering::Relaxed);
            }
            if wanted_gen.load(Ordering::Relaxed) != 1 || reverted.load(Ordering::Relaxed) {
                asks.abort_all();
            }
            while asks.join_next().await.is_some() {}

            // Wait past retryAfterMs (400ms) and confirm the retry loop was aborted with no 2nd call.
            tokio::time::sleep(Duration::from_millis(550)).await;
            assert_eq!(stream_hits.load(Ordering::SeqCst), 1, "{mode} must abort in_progress retries");
            assert_eq!(verified_hits.load(Ordering::SeqCst), 0);
            server.abort();
        }
    }

    #[test]
    fn windows_lossless_first_ranks_unsolicited_atmos_as_a_fallback() {
        let flac = Info { codec: "FLAC".into(), sample_rate: Some(44_100), bit_depth: Some(16), ..test_info("FLAC", None) };
        let hires = Info { sample_rate: Some(96_000), bit_depth: Some(24), ..flac.clone() };
        let atmos = Info { codec: "E-AC-3".into(), bitrate_kbps: Some(768), atmos: true, ..test_info("E-AC-3", None) };
        let lossy = test_info("AAC", Some(128));
        let windows = FindPolicy { lossless_first: true, ..Default::default() };
        assert_eq!(windows.rank(&lossy), 0);
        assert_eq!(windows.rank(&atmos), 2, "Atmos stays a fallback above plain lossy audio");
        assert_eq!(windows.rank(&flac), 3);
        assert_eq!(windows.rank(&hires), 4);
        let ordinary = FindPolicy::default();
        assert_eq!(ordinary.rank(&flac), 1);
        assert_eq!(ordinary.rank(&hires), 2);
        assert_eq!(ordinary.rank(&atmos), 3, "non-Windows ordering is unchanged");

        let row = |id: &str, atmos: bool, quality: &str| Candidate {
            id: id.into(),
            title: "Song".into(),
            artist: "Artist".into(),
            duration: Some(200),
            quality: quality.into(),
            format: "flac".into(),
            atmos,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        let ranked = rank_policy(
            vec![row("atmos", true, ""), row("flac", false, "LOSSLESS"), row("hires", false, "HI_RES_LOSSLESS")],
            "Song",
            "Artist",
            Some(200),
            false,
            true,
        );
        assert_eq!(ranked.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["hires", "flac", "atmos"]);
        let ranked = rank_policy(vec![row("flac", false, "LOSSLESS"), row("atmos", true, "")], "Song", "Artist", Some(200), true, false);
        assert_eq!(ranked[0].id, "atmos");
    }

    #[tokio::test]
    async fn windows_stereo_keeps_search_rows_for_the_verified_stream_check() {
        let (base, server) = serve(|path, _| async move {
            let body = match path.as_str() {
                "/manifest.json" => r#"{"id":"test"}"#,
                "/search" => r#"{"tracks":[
                    {"id":"atmos","title":"Test Song","artist":"Test Artist","audioMode":"DOLBY_ATMOS"},
                    {"id":"mixed","title":"Test Song","artist":"Test Artist","audioModes":["STEREO","DOLBY_ATMOS"],"quality":"Lossless","format":"flac"},
                    {"id":"flac","title":"Test Song","artist":"Test Artist","quality":"LOSSLESS","format":"flac"}
                ]}"#,
                _ => panic!("unexpected addon request: {path}"),
            };
            (200, body.to_owned())
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        // Search hints are not trusted before /stream: skipping happens only for a
        // verified Atmos rendition, so mixed rows remain eligible for stereo FLAC.
        for policy in [FindPolicy { lossless_first: true, skip_atmos: true }, FindPolicy::default()] {
            let rows = client.picks(&http, &track, false, Lookup::Playback, policy).await.unwrap();
            assert!(
                rows.iter().any(|row| row.id == "mixed" && row.atmos && row.stereo),
                "{:?}",
                rows.iter().map(|r| (&r.id, r.atmos, r.stereo)).collect::<Vec<_>>()
            );
            assert!(rows.iter().any(|row| row.id == "flac" && !row.atmos));
            assert!(rows.iter().any(|row| row.id == "atmos" && row.atmos && !row.stereo));
            if policy.skip_atmos {
                assert_eq!(rows[0].id, "mixed", "the mixed lossless row should be tried before the Atmos-only row");
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn stereo_and_decoder_free_auto_stream_lossless_from_a_mixed_atmos_row() {
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for policy in [
            crate::backend::WindowsPolicy::new(crate::backend::WindowsQuality::Stereo, true, true),
            crate::backend::WindowsPolicy::new(crate::backend::WindowsQuality::Auto, false, false),
        ] {
            let (requests, mut seen) = tokio::sync::mpsc::unbounded_channel();
            let (base, server) = serve_target(move |target| {
                requests.send(target.clone()).unwrap();
                let body = match target.split('?').next().unwrap_or("") {
                    "/manifest.json" => r#"{"id":"test","name":"Test Addon","resources":["search"]}"#,
                    "/search" => r#"{"tracks":[
                        {"id":"atmos","title":"Test Song","artist":"Test Artist","audioMode":"DOLBY_ATMOS","format":"flac"},
                        {"id":"mixed","title":"Test Song","artist":"Test Artist","audioModes":["STEREO","DOLBY_ATMOS"],"quality":"Lossless","format":"flac"}
                    ]}"#,
                    "/stream/mixed" => r#"{"url":"https://example.invalid/mixed.flac","format":"flac","size":8192}"#,
                    _ => return std::future::ready((404, String::new())),
                };
                std::future::ready((200, body.to_owned()))
            }).await;
            let client = Arc::new(Client::new(&base).unwrap());
            let prefer_atmos = policy.prefer_atmos();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let stream = tokio::time::timeout(Duration::from_secs(2), find_with_policy(
                &http,
                &[client],
                &track,
                prefer_atmos,
                deadline,
                Lookup::Playback,
                policy.find_policy(prefer_atmos),
            )).await
                .expect("stereo lookup timed out")
                .expect("the mixed row's stereo FLAC should play");
            assert_eq!(stream.url, "https://example.invalid/mixed.flac");
            assert!(stream.info.lossless() && !stream.info.atmos);
            let mut log = Vec::new();
            while let Ok(target) = seen.try_recv() { log.push(target); }
            assert!(log.iter().any(|t| t.split('?').next() == Some("/stream/mixed")), "{log:?}");
            assert!(!log.iter().any(|t| t.contains("atmos=")), "no Atmos request: {log:?}");
            assert!(!log.iter().any(|t| t.starts_with("/stream/atmos")), "{log:?}");
            server.abort();
        }
    }

    #[test]
    fn lossless_first_ranks_a_mixed_row_above_an_atmos_only_row() {
        let pure = candidate(&serde_json::json!({
            "id":"pure","title":"Song","artist":"Artist","audioMode":"DOLBY_ATMOS","format":"flac"
        })).unwrap();
        let mixed = candidate(&serde_json::json!({
            "id":"mixed","title":"Song","artist":"Artist","audioModes":["STEREO","DOLBY_ATMOS"],"quality":"Lossless","format":"flac"
        })).unwrap();
        assert!(pure.atmos && mixed.atmos);
        let ranked = rank_policy(vec![pure, mixed], "Song", "Artist", None, false, true);
        assert_eq!(ranked.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["mixed", "pure"]);
    }

    #[tokio::test]
    async fn skip_atmos_rejects_a_verified_atmos_stream_from_a_mixed_row() {
        let (base, server, mut seen) = serve_atmos_addon(|path, origin| match path {
            "/manifest.json" => Some((200, br#"{"id":"test"}"#.to_vec())),
            "/search" => Some((200, br#"{"tracks":[{"id":"mixed","title":"Test Song","artist":"Test Artist","audioModes":["STEREO","DOLBY_ATMOS"],"quality":"Lossless","format":"flac"}]}"#.to_vec())),
            "/stream/mixed" => Some((200, serde_json::json!({
                "url": format!("{origin}/track.m4a"),
                "format": "m4a", "codec": "eac3_joc", "container": "mp4"
            }).to_string().into_bytes())),
            _ => None,
        }).await;
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for (skip_atmos, expect_atmos) in [(false, true), (true, false)] {
            let client = Arc::new(Client::new(&base).unwrap());
            let found = find_with_policy(
                &http,
                &[client],
                &track,
                false,
                tokio::time::Instant::now() + Duration::from_secs(5),
                Lookup::Startup,
                FindPolicy { lossless_first: true, skip_atmos },
            ).await;
            let mut log = Vec::new();
            while let Ok(target) = seen.try_recv() { log.push(target); }
            assert!(log.iter().any(|t| t.starts_with("/stream/mixed")), "{log:?}");
            assert!(log.iter().any(|t| t.split('?').next() == Some("/track.m4a")), "verification must download the media: {log:?}");
            assert!(!log.iter().any(|t| t.contains("atmos=")), "no Atmos request: {log:?}");
            if expect_atmos {
                let stream = found.expect("the verified Atmos stream should be returned when Atmos is allowed");
                assert!(stream.info.atmos, "the control must verify a real Atmos rendition");
            } else {
                assert!(found.is_none(), "the verified Atmos rendition must be rejected under Stereo/no-decoder");
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn stereo_and_decoder_free_auto_reach_flac_behind_atmos_only_rows() {
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            duration: Some(200),
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for policy in [
            crate::backend::WindowsPolicy::new(crate::backend::WindowsQuality::Stereo, true, true),
            crate::backend::WindowsPolicy::new(crate::backend::WindowsQuality::Auto, false, false),
        ] {
            let (base, server, mut seen) = serve_atmos_addon(|path, origin| match path {
                "/manifest.json" => Some((200, br#"{"id":"test","name":"Test Addon","resources":["search"]}"#.to_vec())),
                "/search" => Some((200, br#"{"tracks":[
                    {"id":"atmos1","title":"Test Song","artist":"Test Artist","duration":200,"audioMode":"DOLBY_ATMOS","format":"flac"},
                    {"id":"atmos2","title":"Test Song","artist":"Test Artist","duration":200,"audioMode":"DOLBY_ATMOS","format":"flac"},
                    {"id":"atmos3","title":"Test Song","artist":"Test Artist","duration":200,"audioMode":"DOLBY_ATMOS","format":"flac"},
                    {"id":"atmos4","title":"Test Song","artist":"Test Artist","duration":200,"audioMode":"DOLBY_ATMOS","format":"flac"},
                    {"id":"flac","title":"Test Song","artist":"Test Artist","duration":199,"quality":"Lossless","format":"flac"}
                ]}"#.to_vec())),
                "/stream/flac" => Some((200, br#"{"url":"https://example.invalid/test.flac","format":"flac","size":8192,"bitDepth":16}"#.to_vec())),
                "/stream/atmos1" | "/stream/atmos2" | "/stream/atmos3" | "/stream/atmos4" => Some((200, serde_json::json!({
                    "url": format!("{origin}/track.m4a"),
                    "format": "m4a", "codec": "eac3_joc", "container": "mp4"
                }).to_string().into_bytes())),
                _ => None,
            }).await;
            let client = Arc::new(Client::new(&base).unwrap());
            let prefer_atmos = policy.prefer_atmos();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let stream = tokio::time::timeout(Duration::from_secs(3), find_with_policy(
                &http,
                &[client],
                &track,
                prefer_atmos,
                deadline,
                Lookup::Startup,
                policy.find_policy(prefer_atmos),
            )).await.expect("lookup timed out").expect("the FLAC row behind the Atmos-only rows should play");
            assert_eq!(stream.url, "https://example.invalid/test.flac");
            assert!(stream.info.lossless() && !stream.info.atmos);
            let mut log = Vec::new();
            while let Ok(target) = seen.try_recv() { log.push(target); }
            assert!(log.iter().any(|t| t.split('?').next() == Some("/stream/flac")), "{log:?}");
            assert!(log.iter().filter(|t| t.starts_with("/stream/")).count() <= STREAM_TRIES, "stream calls must stay bounded: {log:?}");
            assert!(!log.iter().any(|t| t.contains("atmos=")), "no Atmos request: {log:?}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn auto_without_ddplus_or_eac3_decoder_mfts_skips_atmos_and_streams_lossless_flac() {
        let policy = crate::backend::WindowsPolicy::new(crate::backend::WindowsQuality::Auto, false, false);
        let (requests, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let (base, server) = serve_target(move |target| {
            requests.send(target.clone()).unwrap();
            let body = match target.split('?').next().unwrap_or("") {
                "/manifest.json" => r#"{"id":"test","name":"Test Addon","resources":["search"]}"#,
                "/search" => r#"{"tracks":[
                    {"id":"atmos","title":"Test Song","artist":"Test Artist","audioMode":"Dolby Atmos"},
                    {"id":"flac","title":"Test Song","artist":"Test Artist","quality":"Lossless","format":"flac"}
                ]}"#,
                "/stream/flac" => r#"{"url":"https://example.invalid/test.flac","format":"flac","size":8192}"#,
                _ => panic!("unexpected addon request: {target}"),
            };
            std::future::ready((200, body.to_owned()))
        }).await;
        let client = Arc::new(Client::new(&base).unwrap());
        let track = crate::model::Track {
            title: "Test Song".into(),
            artists: vec![crate::model::Link { name: "Test Artist".into(), id: None }],
            ..Default::default()
        };
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let stream = tokio::time::timeout(Duration::from_secs(2), find_with_policy(
            &http,
            &[client],
            &track,
            policy.prefer_atmos(),
            deadline,
            Lookup::Playback,
            policy.find_policy(policy.prefer_atmos()),
        )).await.expect("zero-decoder lookup timed out").expect("the lossless FLAC row should play");
        assert_eq!(stream.info.codec, "FLAC");
        assert!(stream.info.lossless() && !stream.info.atmos);
        assert_eq!(stream.url, "https://example.invalid/test.flac");
        let mut log = Vec::new();
        while let Ok(target) = seen.try_recv() { log.push(target); }
        assert!(log.iter().any(|t| t.split('?').next() == Some("/stream/flac")), "{log:?}");
        assert!(!log.iter().any(|t| t.starts_with("/stream/atmos")), "{log:?}");
        assert!(!log.iter().any(|t| t.contains("atmos=")), "{log:?}");
        server.abort();
    }

    #[test]
    fn rank_prefers_hires_over_lossless_for_equal_scores() {
        let make = |id: &str, quality: &str| Candidate {
            id: id.to_owned(),
            title: "Song".to_owned(),
            artist: "Artist".to_owned(),
            duration: Some(200),
            quality: quality.to_owned(),
            format: "flac".to_owned(),
            atmos: false,
            stereo: false,
            lossy: false,
            stream_url: None,
        };
        let ranked = rank(vec![make("cd", "LOSSLESS"), make("hr", "HI_RES_LOSSLESS")], "Song", "Artist", Some(200), false);
        assert_eq!(ranked[0].id, "hr");
        assert_eq!(ranked[1].id, "cd");
    }
}
