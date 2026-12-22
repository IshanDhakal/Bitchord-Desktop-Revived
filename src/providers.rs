//! Music providers, ported from Mochy-Music's source module (modules/jiosaavn):
//! catalogs that can stand in for YouTube's stream.
//!
//! Like the hi-res addons, a provider that has the song plays its own copy — JioSaavn
//! as AAC up to 320 kbps straight off its public API, no account needed. When it hasn't
//! the song, playback falls through to YouTube exactly as before. Matching is Mochy's
//! own TrackMatcher: the same recording, or nothing.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

use crate::hires::Info;
use crate::model::Track;
use crate::stream::Format;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a search's answer is trusted before the same song asks again.
const MISS_MEMORY: Duration = Duration::from_secs(30 * 60);
/// How long a server that didn't answer is left alone before it's tried again.
const UNREACHABLE_RETRY: Duration = Duration::from_secs(10 * 60);
/// How many of a search's answers may be matched before the song counts as a miss.
const SEARCH_LIMIT: usize = 8;
/// A stream whose size stays unknown gets this placeholder; the download finds the real
/// end (the same trick the hi-res sources use).
const SIZE_PLACEHOLDER: u64 = 512 * 1024 * 1024;

const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";
/// JioSaavn's CDN hands the file to any browser; the searches want browser headers too.
pub const JIOSAAVN_UA: &str = BROWSER_UA;

/// One playable answer from a provider.
pub struct Found {
    pub url: String,
    pub size: u64,
    pub duration_ms: u64,
    pub format: Format,
    pub info: Info,
    /// The header the file itself is fetched with (the CDN's, not the search's).
    pub user_agent: &'static str,
    pub selection: Selection,
}

/// The request that selected the file, independent of a later search or settings change.
#[derive(Clone)]
pub enum Selection {
    // The decrypted CDN path names the recording and the actual bitrate selected,
    // including when the original lookup fell back to a different bitrate.
    Saavn { url: String },
}

impl Selection {
    pub async fn refresh(&self, http: &reqwest::Client) -> anyhow::Result<(String, Format, u64)> {
        let Self::Saavn { url } = self;
        let (available, size) = there(http, url, JIOSAAVN_UA).await;
        anyhow::ensure!(available, "JioSaavn's selected stream is unavailable");
        Ok((url.clone(), saavn_format(), size))
    }
}

fn saavn_format() -> Format {
    Format::File { hint: "m4a", mime: Some("audio/mp4".to_owned()) }
}

/// A song in a provider's catalog, as its search returns it (Mochy's `CatalogTrack`).
#[derive(Clone, Debug)]
pub struct Catalog {
    pub id: String,
    pub title: String,
    /// Every credited artist, as one line ("A. R. Rahman, Sunidhi Chauhan").
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
}

/// The query a provider matches against: what's playing, as the UI lists it.
pub struct Query<'a> {
    pub title: &'a str,
    pub artists: Vec<String>,
    pub duration_ms: Option<u64>,
}

impl<'a> Query<'a> {
    pub fn of(track: &'a Track) -> Self {
        Self {
            title: &track.title,
            artists: track.artists.iter().map(|a| a.name.clone()).filter(|n| !n.trim().is_empty()).collect(),
            duration_ms: track.duration.map(|s| s as u64 * 1000),
        }
    }

    fn first_artist(&self) -> String {
        self.artists.first().map(String::as_str).unwrap_or("").to_owned()
    }

    fn cache_key(&self) -> String {
        format!("{}|{}", self.title, self.artists.join(","))
    }
}

// ── Matching (a port of Mochy's TrackMatcher) ────────────────────────────────────

/// Finds the catalog song that is the same recording as the one playing, best first.
/// The same recording often sits in a catalog several times (the single, the album, a
/// deluxe); the caller may try the near-equal ones in turn.
pub fn ranked(query: &Query, candidates: Vec<Catalog>) -> Vec<Catalog> {
    let mut scored: Vec<(Catalog, f32)> = candidates.into_iter().map(|c| (c.clone(), score(query, &c))).collect();
    scored.retain(|(_, s)| *s >= 0.7);
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.into_iter().map(|(c, _)| c).collect()
}

/// How much a catalog row is the same recording: 0..1, or 0 when it can't be.
fn score(query: &Query, song: &Catalog) -> f32 {
    let title = similarity(&core(query.title), &core(&song.title));
    if title < 0.55 {
        return 0.0;
    }
    let song_artists = words(&song.artist);
    let artist = query
        .artists
        .iter()
        .map(|a| {
            let w = words(a);
            if w.is_empty() { 0.0 } else { w.iter().filter(|x| song_artists.contains(x)).count() as f32 / w.len() as f32 }
        })
        .fold(0.0_f32, f32::max);
    if artist < 0.5 {
        return 0.0;
    }
    let duration = match (query.duration_ms, song.duration_ms) {
        (Some(want), Some(have)) => {
            let diff = want.abs_diff(have) as f32 / 1000.0;
            if diff <= 2.0 {
                1.0
            } else if diff >= 15.0 {
                0.0
            } else {
                1.0 - (diff - 2.0) / 13.0
            }
        }
        _ => 0.6,
    };
    // A remix for an original (or the other way round) is a different recording: whole
    // words only, so "Alive" isn't "live" and a remix isn't also a "mix".
    let q_raw = query.title.to_lowercase();
    let s_raw = song.title.to_lowercase();
    let mismatch = VERSION_WORDS.iter().filter(|w| has_word(&q_raw, w) != has_word(&s_raw, w)).count();
    let penalty = 0.25 * mismatch as f32;
    (0.5 * title + 0.3 * artist + 0.2 * duration - penalty).clamp(0.0, 1.0)
}

/// The title without what sources hang on it ("(From "Aashiqui 2")", "feat. …", a
/// "- Official Video" tail), with the words that make it a different recording kept.
pub fn core(raw: &str) -> String {
    let mut t = raw.to_lowercase();
    for _ in 0..3 {
        let Some((start, end)) = feat_bracket(&t) else { break };
        t.replace_range(start..=end, " ");
    }
    if let Some(at) = dash_tail(&t) {
        t.truncate(at);
    }
    for _ in 0..3 {
        let Some((start, end)) = decoration_bracket(&t) else { break };
        t.replace_range(start..=end, " ");
    }
    // JioSaavn names the film a song comes from ("(From "Aashiqui 2")"); YouTube
    // usually doesn't, so the credit comes off the catalog side too.
    for _ in 0..3 {
        let Some((start, end)) = bracket_of(&t, &["from"], true) else { break };
        t.replace_range(start..=end, " ");
    }
    if let Some(at) = feat_tail(&t) {
        t.truncate(at);
    }
    words(&t).join(" ")
}

/// The words a `(...)`/`[...]` group may start with to count as a feature credit.
const FEAT_WORDS: [&str; 4] = ["feat", "ft", "with", "prod"];
/// Words a `" - Remastered 2011"` style tail must name to come off.
const DASH_WORDS: [&str; 10] = ["remaster", "remastered", "official", "video", "audio", "lyric", "lyrics", "visualizer", "visualiser", "mv"];
/// Words inside a bracket that make the whole bracket packaging ("(Clean Version)").
const BRACKET_WORDS: [&str; 12] = ["remaster", "remastered", "official", "video", "audio", "lyric", "lyrics", "visualizer", "visualiser", "mv", "explicit", "clean"];
/// Words that mark a different recording, whole words only.
const VERSION_WORDS: [&str; 16] = ["remix", "live", "acoustic", "instrumental", "karaoke", "sped up", "slowed", "nightcore", "demo", "cover", "edit", "mix", "version", "unplugged", "orchestral", "piano"];

/// The first `(...)`/`[...]` group holding one of `words`.
fn bracket_of(text: &str, words: &[&str], starts_only: bool) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(open) = text[from..].find(['(', '[']) {
        let open = from + open;
        let Some(close) = text[open..].find([')', ']']).map(|c| open + c) else { break };
        let inner = &text[open + 1..close];
        let hits = words.iter().any(|w| (starts_only && starts_with_word(inner, w)) || (!starts_only && has_word(inner, w)));
        if hits {
            return Some((open, close));
        }
        from = close + 1;
    }
    None
}

fn feat_bracket(text: &str) -> Option<(usize, usize)> {
    bracket_of(text, &FEAT_WORDS, true)
}

fn decoration_bracket(text: &str) -> Option<(usize, usize)> {
    bracket_of(text, &BRACKET_WORDS, false)
}

/// Where a `" - Remastered 2011"` style tail starts, if it names packaging.
fn dash_tail(text: &str) -> Option<usize> {
    let mut from = 0;
    while let Some((at, len)) = [" - ", " – "]
        .iter()
        .filter_map(|d| text[from..].find(d).map(|pos| (from + pos, d.len())))
        .min_by_key(|&(pos, _)| pos)
    {
        let tail = &text[at..];
        if DASH_WORDS.iter().any(|w| has_word(tail, w)) {
            return Some(at);
        }
        from = at + len;
    }
    None
}

/// Where a `feat. whoever` tail starts.
fn feat_tail(text: &str) -> Option<usize> {
    for marker in ["feat.", "feat ", "ft.", "ft "] {
        if let Some(at) = text.find(marker) {
            // A whole word, not the middle of another ("featuring" holds "feat").
            let before_ok = at == 0 || !text[..at].ends_with(|c: char| c.is_alphanumeric());
            if before_ok {
                return Some(at);
            }
        }
    }
    None
}

fn starts_with_word(text: &str, word: &str) -> bool {
    let t = text.trim_start();
    let Some(rest) = t.strip_prefix(word) else { return false };
    rest.starts_with(|c: char| !c.is_alphanumeric()) || rest.is_empty()
}

/// `word` as a whole word in `text` (multi-word phrases too: "sped up").
fn has_word(text: &str, word: &str) -> bool {
    let norm: String = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    format!(" {} ", norm).contains(&format!(" {} ", word))
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && *w != "the" && *w != "and")
        .map(str::to_owned)
        .collect()
}

fn similarity(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    let wa: std::collections::HashSet<&str> = a.split(' ').filter(|w| !w.is_empty()).collect();
    let wb: std::collections::HashSet<&str> = b.split(' ').filter(|w| !w.is_empty()).collect();
    if wa.is_empty() || wb.is_empty() {
        return 0.0;
    }
    let shared = wa.intersection(&wb).count();
    let union = wa.union(&wb).count();
    shared as f32 / union.max(1) as f32
}

/// Titles come html-escaped ("Tum Hi Ho (From &quot;Aashiqui 2&quot;)").
fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .trim()
        .to_owned()
}

fn enc(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>().replace('+', "%20")
}

fn host_of(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default()
}

/// What a JSON object's string field says, when it says anything non-blank.
fn string_at(v: &Value, path: &[&str]) -> Option<String> {
    let mut at = v;
    for key in path {
        at = at.get(key)?;
    }
    at.as_str().map(|s| s.to_owned()).filter(|s| !s.trim().is_empty())
}

fn array_at<'a>(v: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    v.get(key).and_then(Value::as_array)
}

// ── Shared bookkeeping ───────────────────────────────────────────────────────────

/// Servers (or one API) that didn't answer, left alone for a while so one dead server
/// costs one song a timeout, not every song.
#[derive(Default)]
struct Outage {
    down: HashMap<String, (String, Instant)>,
}

impl Outage {
    /// Why `url` is being left alone right now, `None` once its time is up.
    fn reason(&self, url: &str) -> Option<&str> {
        self.down.get(url).filter(|(_, at)| at.elapsed() < UNREACHABLE_RETRY).map(|(r, _)| r.as_str())
    }

    fn mark(&mut self, url: &str, reason: String) {
        self.down.insert(url.to_owned(), (reason, Instant::now()));
    }

    fn clear(&mut self, url: &str) {
        self.down.remove(url);
    }
}

async fn get_text(http: &reqwest::Client, url: &str, headers: &[(&str, &str)]) -> anyhow::Result<String> {
    let response = http.get(url).timeout(REQUEST_TIMEOUT).headers(headers_of(headers)).send().await?;
    let status = response.status();
    anyhow::ensure!(status.is_success(), "HTTP {}", status.as_u16());
    Ok(response.text().await?)
}

fn headers_of(list: &[(&str, &str)]) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (k, v) in list {
        if let (Ok(k), Ok(v)) = (reqwest::header::HeaderName::from_bytes(k.as_bytes()), reqwest::header::HeaderValue::from_str(v)) {
            map.insert(k, v);
        }
    }
    map
}

/// A tiny ranged ask, which doubles as an existence check, a size lookup and a read of
/// the file's first bytes: `(total size, first bytes, headers)`. Fails when the server
/// says anything but yes.
async fn head_bytes(http: &reqwest::Client, url: &str, headers: &[(&str, &str)]) -> anyhow::Result<(Option<u64>, Vec<u8>, reqwest::header::HeaderMap)> {
    let response = http
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .header("Range", "bytes=0-41")
        .header("Accept-Encoding", "identity")
        .headers(headers_of(headers))
        .send()
        .await?;
    let status = response.status();
    anyhow::ensure!(status.is_success(), "HTTP {}", status.as_u16());
    let head = response.headers().clone();
    let total = head
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|r| r.rsplit('/').next().and_then(|s| s.trim().parse::<u64>().ok()))
        .or_else(|| head.get(reqwest::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<u64>().ok()));
    let body = response.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
    Ok((total.filter(|n| *n > 0), body, head))
}

// ── JioSaavn ─────────────────────────────────────────────────────────────────────

/// JioSaavn's catalog as plain AAC files up to 320 kbps, no account and no DRM; it has
/// no lossless and misses many big international labels, and is strongest on Indian
/// music. (Ported from Mochy's `JioSaavnModule`.)
pub struct JioSaavn {
    inner: Mutex<SaavnInner>,
    quality: Mutex<SaavnQuality>,
}

#[derive(Default)]
struct SaavnInner {
    /// Songs found for a query, so the next play of the same song skips the search.
    matches: HashMap<String, Song>,
    /// Queries the catalog had nothing for, so the next play doesn't pay for it again.
    misses: HashMap<String, Instant>,
    outage: Outage,
}

impl SaavnInner {
    fn missed(&self, key: &str) -> bool {
        self.misses.get(key).is_some_and(|at| at.elapsed() < MISS_MEMORY)
    }

    fn mark_miss(&mut self, key: &str) {
        if self.misses.len() > 512 {
            self.misses.clear();
        }
        self.misses.insert(key.to_owned(), Instant::now());
    }
}

/// The stream quality picked in Settings (Mochy's module choices).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SaavnQuality {
    /// JioSaavn's best, 160 for the songs that don't have it.
    #[default]
    K320,
    /// Half the data, still clear.
    K160,
    /// For slow or metered networks.
    K96,
}

impl SaavnQuality {
    pub fn label(self) -> &'static str {
        match self {
            Self::K320 => "AAC 320",
            Self::K160 => "AAC 160",
            Self::K96 => "AAC 96",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::K320 => "320",
            Self::K160 => "160",
            Self::K96 => "96",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "96" => Self::K96,
            "160" => Self::K160,
            _ => Self::K320,
        }
    }

    pub const ALL: [SaavnQuality; 3] = [Self::K320, Self::K160, Self::K96];
}

/// One row of the search: the song and what's needed to stream it.
#[derive(Clone)]
struct Song {
    catalog: Catalog,
    encrypted_url: String,
    has320: bool,
}

impl JioSaavn {
    pub fn new() -> Self {
        Self { inner: Mutex::new(SaavnInner::default()), quality: Mutex::new(SaavnQuality::default()) }
    }

    pub fn set_quality(&self, quality: SaavnQuality) {
        *self.quality.lock().unwrap() = quality;
    }

    pub fn quality(&self) -> SaavnQuality {
        *self.quality.lock().unwrap()
    }

    /// JioSaavn's copy of the song, `None` when it has none (a miss, not a fault).
    pub async fn find(&self, http: &reqwest::Client, query: &Query<'_>) -> anyhow::Result<Option<Found>> {
        if let Some(reason) = self.inner.lock().unwrap().outage.reason("jiosaavn") {
            return Err(anyhow::anyhow!("{reason}"));
        }
        let key = query.cache_key();
        if self.inner.lock().unwrap().missed(&key) {
            return Ok(None);
        }
        // The cache is read and written between the asks (its lock mustn't cross one).
        let cached = self.inner.lock().unwrap().matches.get(&key).cloned();
        let song = match cached {
            Some(song) => song,
            None => {
                let search = format!("{} {}", core(query.title), query.first_artist()).trim().to_owned();
                let url = format!(
                    "https://www.jiosaavn.com/api.php?__call=search.getResults&_format=json&_marker=0&api_version=4&ctx=android&p=1&n={SEARCH_LIMIT}&q={}",
                    enc(&search)
                );
                let text = match get_text(http, &url, &JIOSAAVN_HEADERS).await {
                    Ok(text) => {
                        self.inner.lock().unwrap().outage.clear("jiosaavn");
                        text
                    }
                    Err(e) => {
                        let reason = format!("JioSaavn didn't answer ({e:#})");
                        self.inner.lock().unwrap().outage.mark("jiosaavn", reason.clone());
                        return Err(anyhow::anyhow!(reason));
                    }
                };
                let songs = songs_in(&text);
                let Some(best) = ranked(query, songs.iter().map(|s| s.catalog.clone()).collect()).into_iter().next() else {
                    self.inner.lock().unwrap().mark_miss(&key);
                    log::info!("jiosaavn: no matching recording of \u{201c}{}\u{201d}", query.title);
                    return Ok(None);
                };
                let Some(best) = songs.into_iter().find(|s| s.catalog.id == best.id) else {
                    self.inner.lock().unwrap().mark_miss(&key);
                    return Ok(None);
                };
                self.inner.lock().unwrap().matches.insert(key, best.clone());
                best
            }
        };
        log::info!("jiosaavn: \u{201c}{}\u{201d} by {}{}", song.catalog.title, song.catalog.artist, song.catalog.album.as_ref().map(|a| format!(" ({a})")).unwrap_or_default());

        // The link JioSaavn hides behind DES, the same fixed key its apps use.
        let Some(given) = decrypt_media_url(&song.encrypted_url) else {
            return Err(anyhow::anyhow!("JioSaavn's link couldn't be read"));
        };
        let wanted = match self.quality() {
            SaavnQuality::K96 => 96,
            SaavnQuality::K160 => 160,
            SaavnQuality::K320 => if song.has320 { 320 } else { 160 },
        };
        let (url, kbps, size) = stream_at(http, &given, wanted).await;
        let duration_ms = song.catalog.duration_ms.unwrap_or(0);
        let info = Info {
            source: "JioSaavn".to_owned(),
            host: host_of(&url),
            codec: "AAC".to_owned(),
            quality: format!("AAC {}", kbps.map(|k| k.to_string()).unwrap_or_else(|| "?".to_owned())),
            bitrate_kbps: kbps,
            sample_rate: Some(44_100),
            bit_depth: None,
            channels: None,
            atmos: false,
            size,
            duration_ms,
        };
        let selection = Selection::Saavn { url: url.clone() };
        Ok(Some(Found { url, size, duration_ms, format: saavn_format(), info, user_agent: JIOSAAVN_UA, selection }))
    }
}

/// The explicit cookie lets the uncensored versions show up next to the clean ones.
const JIOSAAVN_HEADERS: [(&str, &str); 3] = [("Accept", "application/json"), ("User-Agent", JIOSAAVN_UA), ("Cookie", "explicit_content=1")];

/// The settings' Test: one search, and the API's answer speaks for the server.
pub async fn probe_saavn(http: &reqwest::Client) -> (bool, String) {
    let url = format!("https://www.jiosaavn.com/api.php?__call=search.getResults&_format=json&_marker=0&api_version=4&ctx=android&p=1&n=1&q={}", enc("test"));
    match get_text(http, &url, &JIOSAAVN_HEADERS).await {
        Ok(text) if serde_json::from_str::<Value>(&text).is_ok_and(|j| array_at(&j, "results").is_some()) => {
            (true, "JioSaavn is reachable · search works".to_owned())
        }
        Ok(_) => (false, "JioSaavn answered, but not with a search".to_owned()),
        Err(e) => (false, format!("JioSaavn didn't answer ({e:#})")),
    }
}

/// The search's rows, with the encrypted link each one streams from.
fn songs_in(text: &str) -> Vec<Song> {
    let Ok(root) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let Some(results) = array_at(&root, "results") else { return Vec::new() };
    results
        .iter()
        .filter_map(|song| {
            let more = song.get("more_info")?;
            let encrypted = string_at(more, &["encrypted_media_url"])?;
            let id = string_at(song, &["id"])?;
            let title = string_at(song, &["title"]).map(|t| unescape(&t))?;
            let artists = more.get("artistMap").and_then(|m| m.get("primary_artists")).and_then(Value::as_array).map(|list| {
                list.iter().filter_map(|a| a.get("name").and_then(Value::as_str).map(|n| unescape(n))).collect::<Vec<_>>().join(", ")
            });
            let album = string_at(more, &["album"]).map(|a| unescape(&a));
            let duration_ms = string_at(more, &["duration"]).and_then(|d| d.parse::<u64>().ok()).map(|s| s * 1000);
            Some(Song {
                catalog: Catalog { id, title, artist: artists.unwrap_or_default(), album, duration_ms },
                encrypted_url: encrypted,
                has320: string_at(more, &["320kbps"]).is_some_and(|v| v.eq_ignore_ascii_case("true")),
            })
        })
        .collect()
}

/// The media key JioSaavn's apps decrypt their links with (DES-ECB, base64 input).
const MEDIA_KEY: &[u8; 8] = b"38346591";

fn decrypt_media_url(encrypted: &str) -> Option<String> {
    use base64::Engine;
    use ecb::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyInit};
    type DesEcb = ecb::Decryptor<des::Des>;
    let mut text: String = encrypted.trim().chars().filter(|c| !c.is_whitespace()).collect();
    while text.len() % 4 != 0 {
        text.push('=');
    }
    let data = base64::engine::general_purpose::STANDARD.decode(text.as_bytes()).ok()?;
    let plain = DesEcb::new_from_slice(MEDIA_KEY).ok()?.decrypt_padded_vec_mut::<Pkcs7>(&data).ok()?;
    let url = String::from_utf8(plain).ok()?;
    let url = url.trim();
    url.starts_with("http").then(|| url.to_owned())
}

/// The link names one bitrate's file, the others sit beside it under the same name; a
/// file the CDN doesn't have would fail mid-queue, so it's checked with one tiny ask.
async fn stream_at(http: &reqwest::Client, given: &str, kbps: u32) -> (String, Option<u32>, u64) {
    static RENDITION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)_(12|48|96|160|320)\.(mp4|m4a|aac|mp3)([?#]|$)").unwrap());
    let Some(caps) = RENDITION.captures(given) else {
        return sized(http, given, JIOSAAVN_UA, None).await;
    };
    let offered: u32 = caps[1].parse().unwrap_or(0);
    let whole = caps.get(0).unwrap();
    if offered == kbps {
        let (_, size) = there(http, given, JIOSAAVN_UA).await;
        return (given.to_owned(), Some(offered), if size > 0 { size } else { SIZE_PLACEHOLDER });
    }
    let url = format!("{}_{kbps}.{}{}", &given[..whole.start()], &caps[2], &given[whole.end()..]);
    match head_bytes(http, &url, &[("User-Agent", JIOSAAVN_UA)]).await {
        Ok((Some(total), _, _)) => (url, Some(kbps), total),
        // A file the CDN doesn't have falls back to the bitrate the link came with.
        _ => {
            let (_, size) = there(http, given, JIOSAAVN_UA).await;
            (given.to_owned(), Some(offered), if size > 0 { size } else { SIZE_PLACEHOLDER })
        }
    }
}

/// Is `url` there, and how big is it — a ranged ask, then a HEAD.
async fn there(http: &reqwest::Client, url: &str, ua: &str) -> (bool, u64) {
    if let Ok((Some(total), _, _)) = head_bytes(http, url, &[("User-Agent", ua)]).await {
        return (true, total);
    }
    if let Ok(response) = http.head(url).timeout(REQUEST_TIMEOUT).header("User-Agent", ua).send().await
        && response.status().is_success()
        && let Some(size) = response.content_length().filter(|n| *n > 0)
    {
        return (true, size);
    }
    (false, 0)
}

/// The size as the server tells it, else the placeholder ranged reads work with.
async fn sized(http: &reqwest::Client, url: &str, ua: &str, known: Option<u64>) -> (String, Option<u32>, u64) {
    let (_, size) = there(http, url, ua).await;
    let size = known.or(Some(size)).filter(|n| *n > 0).unwrap_or(SIZE_PLACEHOLDER);
    (url.to_owned(), None, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(title: &str, artist: &str, duration_ms: Option<u64>) -> Catalog {
        Catalog { id: "1".into(), title: title.into(), artist: artist.into(), album: None, duration_ms }
    }

    #[test]
    fn the_same_recording_matches() {
        let query = Query { title: "Tum Hi Ho", artists: vec!["Arijit Singh".into()], duration_ms: Some(262_000) };
        assert_eq!(ranked(&query, vec![catalog("Tum Hi Ho", "Arijit Singh", Some(262_000))]).len(), 1);
        assert_eq!(ranked(&query, vec![catalog("Tum Hi Ho (From \u{201c}Aashiqui 2\u{201d})", "Arijit Singh", Some(264_000))]).len(), 1);
        // A different recording doesn't.
        assert_eq!(ranked(&query, vec![catalog("Tum Hi Ho (Live)", "Arijit Singh", Some(300_000))]).len(), 0);
        assert_eq!(ranked(&query, vec![catalog("Tum Hi Ho (Remix)", "Arijit Singh", Some(262_000))]).len(), 0);
        // Nor a cover by someone else.
        assert_eq!(ranked(&query, vec![catalog("Tum Hi Ho", "Someone Else", Some(262_000))]).len(), 0);
    }

    #[test]
    fn titles_lose_their_packaging() {
        assert_eq!(core("Tum Hi Ho (From \"Aashiqui 2\")"), "tum hi ho");
        assert_eq!(core("Tum Hi Ho [From \"Aashiqui 2\"]"), "tum hi ho");
        assert_eq!(core("Call Me Maybe (feat. someone)"), "call me maybe");
        assert_eq!(core("Call Me Maybe feat. someone"), "call me maybe");
        assert_eq!(core("Song Name - Remastered 2011"), "song name");
        assert_eq!(core("Song Name - Official Video"), "song name");
        assert_eq!(core("Song Name (Clean Version)"), "song name");
        assert_eq!(core("Alive and Well"), "alive well");
    }

    #[test]
    fn a_remix_is_not_also_a_mix_and_alive_is_not_live() {
        // Whole words only, so neither penalty misfires on the other's title.
        let query = Query { title: "Alive", artists: vec!["Sia".into()], duration_ms: Some(200_000) };
        assert_eq!(ranked(&query, vec![catalog("Alive", "Sia", Some(200_000))]).len(), 1);
        let query = Query { title: "Sunset Mix", artists: vec!["DJ".into()], duration_ms: Some(200_000) };
        // "mix" alone doesn't read as a remix mismatch against itself.
        assert_eq!(ranked(&query, vec![catalog("Sunset Mix", "DJ", Some(200_000))]).len(), 1);
    }

    #[test]
    fn jiosaavn_links_come_out_of_des() {
        use base64::Engine;
        use ecb::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyInit};
        type DesEcb = ecb::Encryptor<des::Des>;
        let plain = b"https://aac.saavncdn.com/744/abc_96.mp4";
        let data = DesEcb::new_from_slice(MEDIA_KEY).unwrap().encrypt_padded_vec_mut::<Pkcs7>(plain);
        let text = base64::engine::general_purpose::STANDARD.encode(data);
        assert_eq!(decrypt_media_url(&text).as_deref(), Some("https://aac.saavncdn.com/744/abc_96.mp4"));
        assert_eq!(decrypt_media_url("not base64 at all"), None);
    }

    #[test]
    fn jiosaavn_rows_are_read() {
        let text = r#"{"results":[{"id":"123","title":"Tum Hi Ho (From &quot;Aashiqui 2&quot;)","more_info":{"encrypted_media_url":"AAAA","duration":"262","320kbps":"true","album":"Aashiqui 2","artistMap":{"primary_artists":[{"name":"Arijit Singh"}]}}}]}"#;
        let songs = songs_in(text);
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].catalog.title, "Tum Hi Ho (From \"Aashiqui 2\")");
        assert_eq!(songs[0].catalog.artist, "Arijit Singh");
        assert_eq!(songs[0].catalog.duration_ms, Some(262_000));
        assert!(songs[0].has320);
    }

    #[test]
    fn dash_tail_handles_en_dash_without_panicking() {
        // En-dash (" – ") is 5 UTF-8 bytes; non-packaging tails must not slice mid-char.
        assert_eq!(core("Afreen Afreen \u{2013} Coke Studio"), "afreen afreen coke studio");
        assert_eq!(core("Afreen Afreen \u{2013} Unplugged \u{2013} Live"), "afreen afreen unplugged live");
        assert_eq!(core("Afreen Afreen \u{2013} Unplugged \u{2013} Remastered 2020"), "afreen afreen");
        assert_eq!(core("Song \u{2013} Intro - Official Video"), "song");
        assert_eq!(core("Track \u{2013} Official Audio"), "track");
    }
}
