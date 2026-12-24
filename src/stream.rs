//! Parallel, seek-aware HTTP audio buffer.
//!
//! The file is split into fixed blocks fetched by a few concurrent range requests.
//! Workers always claim the first missing block at or after the one a reader is
//! waiting on, so playback start and seeks are served first and the rest fills in
//! around them. Reads of a missing block block until it arrives (or the download fails).
//!
//! Several readers may share one buffer (the audio engine opens a second, seekable
//! decoder when the user seeks); the download stops once the last reader is dropped.

use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use bytes::Bytes;

const BLOCK: u64 = 256 * 1024;
/// The first block is smaller: a decoder opens after a few hundred bytes, so playback
/// waits on this one alone, and it still holds seconds of audio while the next arrive.
const FIRST: u64 = 64 * 1024;
const WORKERS: usize = 4;
const DASH_WORKERS: usize = 2;
/// Tries per block before the download gives up, waiting a little longer each time
/// (about half a minute in all): long enough to ride out a dropped connection.
const RETRIES: u32 = 6;
/// A response that delivers nothing for this long is dead; a slow one that keeps
/// delivering is fine, however long the block takes.
const STALL: Duration = Duration::from_secs(20);
/// googlevideo occasionally starts rejecting a URL partway through (HTTP 403);
/// a freshly resolved URL for the same video resumes the download.
const MAX_REFRESHES: u32 = 6;
/// A prefetch only fetches this much (~10 s of audio at 256 kbps, two HLS segments)
/// until playback actually opens it: enough to start at once, without holding a whole
/// extra song in memory.
const HEAD_BLOCKS: usize = 2;
/// Files larger than this (about 20 minutes at 256 kbps: long mixes, whole albums in
/// one video) aren't kept whole. Each reader keeps a window around where it reads,
/// `AHEAD` blocks forward (about 5 minutes at 256 kbps) and `BEHIND` back; the rest is dropped and
/// fetched again if a seek goes back to it.
pub(crate) const WINDOWED_FROM: u64 = 40 * 1024 * 1024;
const AHEAD: usize = 40;
const BEHIND: usize = 8;
const DASH_AHEAD: usize = 6;
const MAX_DASH_SEGMENT_BYTES: usize = 8 * 1024 * 1024;

/// Block `idx`'s first byte in a file.
fn block_start(idx: usize) -> u64 {
    if idx == 0 { 0 } else { FIRST + (idx as u64 - 1) * BLOCK }
}

/// The block holding byte `pos` of a file.
fn block_of(pos: u64) -> usize {
    if pos < FIRST { 0 } else { 1 + ((pos - FIRST) / BLOCK) as usize }
}

/// How many blocks a file of `total` bytes takes.
fn block_count(total: u64) -> usize {
    if total == 0 { 0 } else { block_of(total - 1) + 1 }
}

/// What a download fetches.
#[derive(Clone)]
pub enum Media {
    /// One file, in ranges: `FIRST` bytes, then `BLOCK`s.
    File(String),
    /// A podcast feed's file on its own server: the same ranges, asked for in a
    /// `Range` header (googlevideo's `&range=` means nothing there).
    Feed(String),
    /// An HLS playlist's segments, one block each.
    Segments(Vec<String>),
    /// HLS segments carrying audio and video in MPEG-TS. Only the AAC is buffered.
    TransportStream(Vec<String>),
}

/// Why a download stopped, and whether the backup stream should be offered for it.
pub struct DownloadFailure {
    pub reason: String,
    pub offer_backup: bool,
}

/// Resolves fresh URLs for the same video and format.
type RefreshCallback = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = anyhow::Result<Media>> + Send>> + Send + Sync>;

pub struct Refresh {
    pub(crate) callback: RefreshCallback,
    /// Addon minting creates a session; one attempt is enough to replace a rejected URL.
    pub(crate) once: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeMode {
    Better,
    Lossless,
    /// A saved preference missed on a later play. Only replace lossy audio.
    DolbyFallback,
    /// Windows route-aware selection. With Atmos preferred the ladder is the
    /// ordinary one; without it, lossless outranks an Atmos downmix, which
    /// stays a fallback above lossy copies only when `allow_atmos_fallback`
    /// is set (Auto without an immersive route, not Stereo). `automatic`
    /// distinguishes route-following Auto from a forced Atmos/Stereo choice.
    Windows { prefer_atmos: bool, allow_atmos_fallback: bool, automatic: bool },
}

impl UpgradeMode {
    /// Whether a Windows upgrade prepared for `prefer_atmos` still matches the
    /// endpoint's settled immersion. Only route-following Auto goes stale when
    /// the route changes; forced Atmos/Stereo and other platforms stay valid.
    #[cfg(any(windows, test))]
    pub(crate) fn windows_route_matches(self, immersive: bool) -> bool {
        match self {
            Self::Windows { prefer_atmos, automatic: true, .. } => immersive == prefer_atmos,
            _ => true,
        }
    }
}

/// The container and codec a stream carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Format {
    /// AAC in MP4: YouTube's streams, and saved songs.
    Aac,
    /// Opus in WebM: YouTube without Premium, and addons that serve it.
    Opus,
    /// A file rodio opens with a hint and MIME type: FLAC, ALAC, WAV, MP3, Vorbis.
    File { hint: &'static str, mime: Option<String> },
    /// Interleaved signed 16-bit little-endian PCM (decoded in-process, e.g. Atmos).
    Pcm { rate: u32, channels: u16 },
    /// Interleaved 32-bit float PCM. FLAC decodes here without first quantizing
    /// 24-bit source samples to 16 bits.
    PcmF32 { rate: u32, channels: u16 },
    DashFlac { init: Bytes, rate: u32 },
}

impl Format {
    pub fn from_opus(opus: bool) -> Self {
        if opus { Self::Opus } else { Self::Aac }
    }
}

/// How a source takes byte ranges: YouTube's URLs carry them in the query string,
/// addon servers expect the standard `Range` header.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ranging {
    Query,
    Header,
}

struct Inner {
    blocks: Vec<Option<Bytes>>,
    in_flight: Vec<bool>,
    /// Block a reader most recently needed; workers prioritize from here.
    want: usize,
    error: Option<String>,
    /// The download stopped on HTTP 403s that fresh URLs didn't get past.
    refused: bool,
    /// The stream started after a bot check (the yt-dlp file stream behind it can be refused).
    after_bot_check: bool,
    readers: usize,
    /// Set once a reader existed and all were dropped.
    cancelled: bool,
    /// Bumped to unstick readers already waiting for a block (see `Shared::interrupt`);
    /// readers that arrive afterwards wait on the new version as normal.
    bumped: u64,
    /// Blocks the workers may fetch; lifted to all of them when a reader opens.
    limit: usize,
    /// Each open reader's id and the block it last read (windowed files keep only
    /// what's near these).
    wants: Vec<(u64, usize)>,
    windowed: bool,
    dash: bool,
    /// Blocks fetched at least once, and how many: the download counts as finished
    /// once each was, even if a windowed file has dropped some since.
    ever: Vec<bool>,
    fetched: usize,
}

impl Inner {
    /// Whether block `i` belongs in memory now.
    fn in_window(&self, i: usize) -> bool {
        if self.dash {
            let near = |w| i + 1 >= w && i < w + DASH_AHEAD;
            return if self.wants.is_empty() { near(0) } else { self.wants.iter().any(|&(_, w)| near(w)) };
        }
        !self.windowed || self.wants.is_empty() || self.wants.iter().any(|&(_, w)| i + BEHIND >= w && i < w + AHEAD)
    }
}

enum Claim {
    Block(usize),
    /// Everything allowed so far is fetched or in flight; wait for the limit to lift.
    Wait,
    Done,
}

/// Stream buffers alive, for the `YTM_MEM` dev log.
pub static LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Drop for Shared {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Shared {
    #[cfg(any(windows, target_os = "macos"))]
    pub native: Option<Arc<crate::native_atmos::Source>>,
    inner: Mutex<Inner>,
    ready: Condvar,
    pub total: u64,
    /// Track length reported by the stream metadata (0 if unknown).
    pub duration_ms: u64,
    /// YouTube's loudness for this stream, in dB above its -14 LUFS target.
    pub loudness_db: Option<f32>,
    pub tempo: Arc<std::sync::OnceLock<Option<f32>>>,
    /// The container and codec this buffer holds.
    pub format: Format,
    /// What the player can say about this stream, when its source reported it (addons).
    pub info: Option<crate::hires::Info>,
    /// A podcast feed's file (`Media::Feed`): MP3 mostly, which seeks by estimate,
    /// since an exact seek in MP3 reads every frame before the spot.
    pub feed: bool,
    /// HLS: each segment's start (s). Its blocks are the segments.
    pub segments: Option<Arc<[f64]>>,
    /// Flips to true once the download task has stopped (complete, failed or cancelled).
    done: tokio::sync::watch::Sender<bool>,
    /// Wakes waiting workers: `limit` lifted, a reader moved or left, or cancelled.
    changed: tokio::sync::Notify,
    /// Set when the download fails, for lock-free checks on the audio callback thread.
    failed: Arc<std::sync::atomic::AtomicBool>,
}

/// Ranking ladder for background quality upgrades:
/// YouTube fallback / low-bitrate (0) < 256+ kbps lossy e.g. JioSaavn 320 AAC (1)
/// < CD Lossless (2) < Hi-Res Lossless (3) < Dolby Atmos (4).
pub(crate) fn upgrade_tier(info: Option<&crate::hires::Info>) -> u8 {
    let Some(info) = info else { return 0 };
    let base = info.rung();
    if base > 0 {
        base + 1
    } else if info.bitrate_kbps.is_some_and(|k| k >= 256) {
        1
    } else {
        0
    }
}

/// The Windows route-aware ladder. When Atmos is not preferred, its stereo
/// downmix is a fallback above lossy copies but below every lossless copy;
/// CD lossless and hi-res keep their usual order above it.
pub(crate) fn windows_rank(info: Option<&crate::hires::Info>, prefer_atmos: bool) -> u8 {
    let tier = upgrade_tier(info);
    if prefer_atmos {
        return tier;
    }
    match (info, tier) {
        (Some(info), 4) if info.atmos => 2,
        (_, 2) => 3,
        (_, 3) => 4,
        _ => tier,
    }
}

impl Shared {
    /// A buffer for `total` bytes. `head_only` (a prefetch) fetches just the start until
    /// a reader opens it.
    pub fn new(total: u64, duration_ms: u64, loudness_db: Option<f32>, format: Format, info: Option<crate::hires::Info>, head_only: bool) -> Arc<Self> {
        Self::build(block_count(total), total, total > WINDOWED_FROM, duration_ms, loudness_db, format, info, false, None, head_only)
    }

    /// A buffer for a podcast feed's file of `total` bytes.
    pub fn feed(total: u64, duration_ms: u64, head_only: bool) -> Arc<Self> {
        Self::build(block_count(total), total, total > WINDOWED_FROM, duration_ms, None, Format::File { hint: "mp3", mime: None }, None, true, None, head_only)
    }

    /// A buffer for an HLS stream's segments, starting at `starts` (s).
    pub fn segmented(starts: Vec<f64>, duration_ms: u64, loudness_db: Option<f32>, head_only: bool) -> Arc<Self> {
        // About as many segments (~7 s) as a windowed file has blocks (~8 s at 256 kbps).
        let windowed = starts.len() as u64 > WINDOWED_FROM / BLOCK;
        Self::build(starts.len(), 0, windowed, duration_ms, loudness_db, Format::Aac, None, false, Some(starts.into()), head_only)
    }

    pub fn dash(starts: Vec<f64>, duration_ms: u64, format: Format, info: Option<crate::hires::Info>, head_only: bool) -> Arc<Self> {
        Self::build(starts.len(), 0, true, duration_ms, None, format, info, false, Some(starts.into()), head_only)
    }

    pub(crate) fn dash_decode_failed(&self) {
        if !self.is_stopped() {
            self.fail("could not decode a DASH audio fragment".into(), false);
            self.changed.notify_waiters();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build(n: usize, total: u64, windowed: bool, duration_ms: u64, loudness_db: Option<f32>, format: Format, info: Option<crate::hires::Info>, feed: bool, segments: Option<Arc<[f64]>>, head_only: bool) -> Arc<Self> {
        let limit = if head_only { HEAD_BLOCKS.min(n) } else { n };
        LIVE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Arc::new(Self {
            inner: Mutex::new(Inner {
                blocks: vec![None; n],
                in_flight: vec![false; n],
                want: 0,
                error: None,
                refused: false,
                after_bot_check: false,
                readers: 0,
                cancelled: false,
                bumped: 0,
                limit,
                wants: Vec::new(),
                windowed,
                dash: matches!(format, Format::DashFlac { .. }),
                ever: vec![false; n],
                fetched: 0,
            }),
            ready: Condvar::new(),
            total,
            duration_ms,
            loudness_db,
            tempo: Arc::new(std::sync::OnceLock::new()),
            #[cfg(any(windows, target_os = "macos"))]
            native: None,
            format,
            info,
            feed,
            segments,
            done: tokio::sync::watch::Sender::new(false),
            changed: tokio::sync::Notify::new(),
            failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    /// A buffer that already holds the whole file (a downloaded song).
    pub fn from_bytes(data: Vec<u8>, duration_ms: u64, loudness_db: Option<f32>) -> Arc<Self> {
        // Saved songs are AAC (downloads take that stream), or the MP3 a converted one
        // is: the decoder tells MP3 from AAC by the file's start.
        let format = if crate::mp3::is_mp3(&data) {
            Format::File { hint: "mp3", mime: Some("audio/mpeg".to_owned()) }
        } else {
            Format::Aac
        };
        Self::from_bytes_with_format(data, duration_ms, loudness_db, format, None)
    }

    pub fn from_rendition(audio: crate::dash::Audio, loudness: Option<f32>, format: Format, info: Option<crate::hires::Info>) -> Arc<Self> {
        let shared = Self::from_bytes_with_format(audio.pcm, audio.duration_ms, loudness, format, info);
        #[cfg(any(windows, target_os = "macos"))]
        let shared = {
            let mut shared = shared;
            Arc::get_mut(&mut shared).unwrap().native = audio.native;
            shared
        };
        shared
    }

    /// A buffer that's already whole, in whatever container it was decoded to.
    pub fn from_bytes_with_format(data: impl Into<Bytes>, duration_ms: u64, loudness_db: Option<f32>, format: Format, info: Option<crate::hires::Info>) -> Arc<Self> {
        let data = data.into();
        let total = data.len() as u64;
        let shared = Self::new(total, duration_ms, loudness_db, format, info, false);
        let n = shared.inner.lock().unwrap().blocks.len();
        let blocks: Vec<Option<Bytes>> = (0..n).map(|i| Some(data.slice(block_start(i) as usize..block_start(i + 1).min(total) as usize))).collect();
        {
            let mut inner = shared.inner.lock().unwrap();
            inner.blocks = blocks;
            inner.windowed = false;
            inner.ever = vec![true; n];
            inner.fetched = n;
        }
        shared.done.send_replace(true);
        shared
    }

    /// The whole file, once every block has arrived (a download nobody's reading).
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let inner = self.inner.lock().unwrap();
        let mut out = Vec::with_capacity(self.total as usize);
        for b in &inner.blocks {
            out.extend_from_slice(b.as_ref()?);
        }
        Some(out)
    }

    /// Every block is in memory: readers never wait and the buffer can be replayed.
    pub fn is_complete(&self) -> bool {
        self.inner.lock().unwrap().blocks.iter().all(Option::is_some)
    }

    /// Wait up to `max_wait` for the first `HEAD_BLOCKS` (~320 KB / ~10 s at 256 kbps, or
    /// two HLS segments) to land in memory, so a staged gapless track doesn't stall the
    /// audio callback on the network right after handoff.
    pub fn warm_head(&self, max_wait: Duration) -> bool {
        let deadline = std::time::Instant::now() + max_wait;
        let mut inner = self.inner.lock().unwrap();
        let need = HEAD_BLOCKS.min(inner.blocks.len());
        while !inner.cancelled && inner.error.is_none() && (0..need).any(|i| inner.blocks[i].is_none()) {
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            let (guard, res) = self.ready.wait_timeout(inner, left).unwrap();
            inner = guard;
            if res.timed_out() {
                break;
            }
        }
        need > 0 && !inner.cancelled && inner.error.is_none() && inner.blocks[..need].iter().all(Option::is_some)
    }

    /// Too big to keep whole: blocks behind the reader get dropped as it goes, so a
    /// seek to a spot whose block is gone would wait for a re-download.
    pub fn windowed(&self) -> bool {
        self.inner.lock().unwrap().windowed
    }

    /// The first buffered block, if already loaded in memory (used for non-blocking header inspection).
    pub fn head_block(&self) -> Option<Bytes> {
        self.inner.lock().unwrap().blocks.first().cloned().flatten()
    }

    // The resolver, engine and published badge must agree about this exception
    // to the quality ladder. A stereo downmix of Atmos isn't a lossless copy.
    pub fn preferred_over(&self, other: &Self, mode: UpgradeMode) -> bool {
        other.accepts(self.info.as_ref(), mode)
    }

    pub fn accepts(&self, candidate: Option<&crate::hires::Info>, mode: UpgradeMode) -> bool {
        let Some(new) = candidate else { return false };
        let current = upgrade_tier(self.info.as_ref());
        let new_tier = upgrade_tier(Some(new));
        match mode {
            UpgradeMode::Better => new_tier > current,
            UpgradeMode::Lossless => new.lossless() && !new.atmos && (current == 4 || new_tier > current),
            UpgradeMode::DolbyFallback => new.atmos && current <= 1,
            UpgradeMode::Windows { prefer_atmos, allow_atmos_fallback, .. } => {
                if !prefer_atmos && !allow_atmos_fallback && new.atmos {
                    false
                } else {
                    windows_rank(Some(new), prefer_atmos) > windows_rank(self.info.as_ref(), prefer_atmos)
                }
            }
        }
    }

    /// Wait until the download stops, however it ends.
    pub async fn finished(&self) {
        let _ = self.done.subscribe().wait_for(|d| *d).await;
    }

    /// Why the download stopped early, if it failed.
    pub fn error(&self) -> Option<String> {
        self.inner.lock().unwrap().error.clone()
    }

    /// The download failed on HTTP 403s that fresh URLs didn't get past.
    pub fn refused(&self) -> bool {
        self.inner.lock().unwrap().refused
    }

    /// The stream was opened after a bot check refused the main player (see
    /// `mark_after_bot_check`), so its being refused is the case the backup stream is for.
    pub fn mark_after_bot_check(&self) {
        self.inner.lock().unwrap().after_bot_check = true;
    }

    /// Why the download stopped, if it failed: the error, and whether the backup stream
    /// should be offered (both a bot check before it and 403s on it).
    pub fn failure(&self) -> Option<DownloadFailure> {
        let inner = self.inner.lock().unwrap();
        Some(DownloadFailure {
            reason: inner.error.as_ref()?.clone(),
            offer_backup: inner.after_bot_check && inner.refused,
        })
    }

    /// A block a reader may need now is still to come (a windowed file counts only its
    /// window): downloads in the background make way for it.
    pub fn filling(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        !inner.cancelled && inner.error.is_none() && (0..inner.limit).any(|i| inner.blocks[i].is_none() && inner.in_window(i))
    }

    /// Stop downloading (e.g. a prefetch that was superseded).
    pub fn cancel(&self) {
        self.inner.lock().unwrap().cancelled = true;
        self.ready.notify_all();
        self.changed.notify_waiters();
    }

    /// Unstick readers already waiting for a block, without stopping the download: an
    /// exclusive teardown needs the mix source back, and whatever output replaces it
    /// still wants this stream's download and its readers (which wait on the new
    /// version as if nothing happened). Readers cut off mid-read see an interrupt error.
    pub fn interrupt(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.bumped = inner.bumped.wrapping_add(1);
        drop(inner);
        self.ready.notify_all();
    }

    /// Whether the download has been cancelled or encountered an error.
    pub fn is_stopped(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.cancelled || inner.error.is_some()
    }

    /// Stopped with `cancel`: skipped, or a prefetch that was superseded.
    pub fn cancelled(&self) -> bool {
        self.inner.lock().unwrap().cancelled
    }

    fn claim(&self) -> Claim {
        let mut inner = self.inner.lock().unwrap();
        if inner.cancelled || inner.error.is_some() {
            return Claim::Done;
        }
        let n = inner.blocks.len();
        let start = inner.want.min(n.saturating_sub(1));
        let mut missing = false;
        for i in (start..n).chain(0..start) {
            if inner.blocks[i].is_some() || inner.in_flight[i] {
                continue;
            }
            missing = true;
            if i < inner.limit && inner.in_window(i) {
                inner.in_flight[i] = true;
                return Claim::Block(i);
            }
        }
        // A windowed file may need dropped blocks again while it's being read.
        if missing || (inner.windowed && inner.readers > 0) { Claim::Wait } else { Claim::Done }
    }

    fn put(&self, idx: usize, data: Bytes) {
        let mut inner = self.inner.lock().unwrap();
        inner.blocks[idx] = Some(data);
        inner.in_flight[idx] = false;
        if !std::mem::replace(&mut inner.ever[idx], true) {
            inner.fetched += 1;
            if inner.fetched == inner.blocks.len() {
                self.done.send_replace(true);
            }
        }
        if inner.windowed && !inner.wants.is_empty() {
            for i in 0..inner.blocks.len() {
                if inner.blocks[i].is_some() && !inner.in_window(i) {
                    inner.blocks[i] = None;
                }
            }
        }
        drop(inner);
        // Woken readers re-lock at once; holding the guard through the wake would hand
        // them the lock to take all over again — and one of them is the audio callback.
        self.ready.notify_all();
    }

    /// Lock-free flag that flips to true if this download fails partway through.
    pub fn failed_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.failed.clone()
    }

    fn fail(&self, err: String, refused: bool) {
        log::error!("download failed: {err}");
        FAIL_FROM.store(usize::MAX, std::sync::atomic::Ordering::Relaxed);
        self.failed.store(true, std::sync::atomic::Ordering::Release);
        let mut inner = self.inner.lock().unwrap();
        inner.error = Some(err);
        inner.refused = refused;
        drop(inner);
        self.ready.notify_all();
    }

    /// A failure handed in by a test, which never ran a download to fail.
    #[cfg(test)]
    pub(crate) fn fail_for_test(&self, err: &str, refused: bool) {
        self.fail(err.into(), refused);
    }

    fn range(&self, idx: usize) -> (u64, u64) {
        (block_start(idx), block_start(idx + 1).min(self.total) - 1)
    }
}

/// The streams the live mix may pull, so an exclusive teardown can interrupt a
/// stalled feeder read (see `Shared::interrupt`) without cancelling the download
/// that whatever output replaces it still needs.
pub type PullShareds = std::sync::Arc<std::sync::Mutex<Vec<std::sync::Weak<Shared>>>>;

/// Bumps every listed stream's read epoch: readers that were already waiting let go
/// of the mix source, and ones that arrive afterwards wait as if nothing happened.
pub fn interrupt_pull_shareds(list: &PullShareds) {
    let mut shareds = list.lock().unwrap();
    shareds.retain(|w| {
        let Some(s) = w.upgrade() else { return false };
        s.interrupt();
        true
    });
}

/// The current URLs plus how many times they have been replaced.
struct UrlSlot {
    url: tokio::sync::Mutex<(Media, u32)>,
    refresh: Option<Refresh>,
    attempted: std::sync::atomic::AtomicBool,
    /// Segments the buffer has: fresh ones must be the same.
    segments: Option<usize>,
}

impl UrlSlot {
    /// Replace the URL if `seen` is still current; returns false when out of refreshes.
    async fn renew(&self, seen: u32) -> bool {
        let mut slot = self.url.lock().await;
        if slot.1 != seen {
            return true; // another worker already refreshed it
        }
        let Some(refresh) = self.refresh.as_ref() else { return false };
        if refresh.once && self.attempted.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        if slot.1 >= MAX_REFRESHES {
            log::warn!("stream URL still refused after {MAX_REFRESHES} refreshes");
            return false;
        }
        match (refresh.callback)().await {
            // The buffer is laid out for the stream it started with.
            // A TransportStream is one more kind of segment list: same count, or no.
            Ok(Media::Segments(urls) | Media::TransportStream(urls)) if Some(urls.len()) != self.segments => {
                log::warn!("stream URL refresh: {} segments for a buffer of {:?}", urls.len(), self.segments);
                false
            }
            Ok(media) if std::mem::discriminant(&media) != std::mem::discriminant(&slot.0) => {
                log::warn!("stream URL refresh: the media type changed");
                false
            }
            Ok(media) => {
                log::info!("stream URL refreshed after 403");
                *slot = (media, slot.1 + 1);
                true
            }
            Err(e) => {
                log::warn!("stream URL refresh failed: {e:#}");
                false
            }
        }
    }

    /// Moves a stream that `tried_host` couldn't be reached on, or that sent nothing from
    /// there, to the other host its URLs name (`second_host`): a file's URL, or all of an
    /// HLS stream's segments. True when it's on another host now, by this or another
    /// worker's doing; false when there's none left to try.
    async fn fall_back(&self, tried_host: &str) -> bool {
        let mut slot = self.url.lock().await;
        let urls: &mut [String] = match &mut slot.0 {
            Media::File(url) => std::slice::from_mut(url),
            Media::Segments(urls) | Media::TransportStream(urls) => urls,
            Media::Feed(_) => return false,
        };
        if !urls.iter().any(|u| host_of(u) == Some(tried_host)) {
            return true;
        }
        // All of them or none: segments on two hosts would be two streams to keep track of.
        let Some(next) = urls.iter().map(|u| second_host(u)).collect::<Option<Vec<String>>>() else { return false };
        log::warn!("stream host unreachable or not answering, trying the other one YouTube named");
        urls.clone_from_slice(&next);
        true
    }
}

/// Download into `shared` with parallel range requests; returns when complete,
/// failed, or every reader was dropped.
pub async fn download(http: reqwest::Client, media: Media, ua: String, shared: Arc<Shared>, refresh: Option<Refresh>, ranging: Ranging) {
    download_behind(http, media, ua, shared, refresh, ranging, None).await;
}

/// The buffer a background download makes way for (the playing song's), if any.
pub type Ahead = Arc<dyn Fn() -> Option<Arc<Shared>> + Send + Sync>;

/// Notify completion even if the download returns early or its task is dropped.
struct DownloadDone<'a>(&'a tokio::sync::watch::Sender<bool>);

impl Drop for DownloadDone<'_> {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// `download`, but before each block it waits while `ahead`'s buffer still has blocks
/// to come that a reader may need: the playing song gets the bandwidth first.
pub async fn download_behind(http: reqwest::Client, media: Media, ua: String, shared: Arc<Shared>, refresh: Option<Refresh>, ranging: Ranging, ahead: Option<Ahead>) {
    let _done = DownloadDone(&shared.done);
    let addon = refresh.as_ref().is_some_and(|r| r.once);
    let segments = shared.segments.as_ref().map(|s| s.len());
    let dash = matches!(shared.format, Format::DashFlac { .. });
    let transport_stream = matches!(&media, Media::TransportStream(_));
    // YouTube sometimes ends a Safari playlist with an empty segment shorter
    // than one AAC frame (e.g. 2 ms).
    let short_tail = transport_stream && shared.segments.as_ref().and_then(|starts| starts.last())
        .is_some_and(|&start| (shared.duration_ms as f64 - start * 1000.0) < 10.0);
    let slot = Arc::new(UrlSlot { url: tokio::sync::Mutex::new((media, 0)), refresh, attempted: Default::default(), segments });
    // Some media servers ignore ranges. Probe each URL before choosing between
    // parallel workers and a single download; either path can see an expired URL.
    if ranging == Ranging::Header {
        loop {
            let (url, version) = {
                let current = slot.url.lock().await;
                let Media::File(url) = &current.0 else { break };
                (url.clone(), current.1)
            };
            let client = if version > 0 { crate::proxy::http() } else { http.clone() };
            let status = range_probe(&client, &url, &ua).await;
            match status {
                None | Some(reqwest::StatusCode::PARTIAL_CONTENT) => break,
                Some(status) if addon && rejected_media(status) => {
                    if !shared.is_stopped() && slot.renew(version).await {
                        continue;
                    }
                    if !shared.is_stopped() {
                        shared.fail(format!("stream: HTTP {status}"), true);
                    }
                    return;
                }
                Some(_) => {}
            }
            match download_whole(&client, &url, &ua, &shared).await {
                Ok(()) => {}
                Err(e) if !shared.is_stopped() => {
                    let rejected = addon && is_media_rejected(&e);
                    if rejected && slot.renew(version).await {
                        continue;
                    }
                    if !shared.is_stopped() {
                        shared.fail(format!("stream: {e:#}"), rejected);
                    }
                }
                Err(_) => {}
            }
            return;
        }
    }
    let mut set = tokio::task::JoinSet::new();
    let workers = if dash { DASH_WORKERS } else { WORKERS };
    for _ in 0..workers {
        let (http, ua, shared, slot, ahead) = (http.clone(), ua.clone(), shared.clone(), slot.clone(), ahead.clone());
        set.spawn(async move {
            loop {
                if let Some(ahead) = &ahead {
                    while ahead().is_some_and(|s| !Arc::ptr_eq(&s, &shared) && s.filling()) {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
                // Registered before claiming, so a change in between isn't missed.
                let changed = shared.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let idx = match shared.claim() {
                    Claim::Block(idx) => idx,
                    Claim::Wait => {
                        changed.await;
                        continue;
                    }
                    Claim::Done => break,
                };
                let (a, b) = if segments.is_none() { shared.range(idx) } else { (0, 0) };
                let what = if segments.is_some() { format!("segment {idx}") } else { format!("range {a}-{b}") };
                let mut attempt = 0;
                loop {
                    let (url, expect, version) = {
                        let slot = slot.url.lock().await;
                        match &slot.0 {
                            // The range rides the URL for YouTube's players (Query); addon
                            // servers take it as a header (Header) and keep a clean URL.
                            Media::File(url) => (if ranging == Ranging::Query { format!("{url}&range={a}-{b}") } else { url.clone() }, Some(b - a + 1), slot.1),
                            // A podcast feed's file: its own server, ranges as a header.
                            Media::Feed(url) => (url.clone(), Some(b - a + 1), slot.1),
                            Media::Segments(urls) | Media::TransportStream(urls) => (urls[idx].clone(), None, slot.1),
                        }
                    };
                    // A refreshed URL is tied to the address that resolved it, which is the
                    // current shared client's (a proxy may have switched exits since).
                    let client = if version > 0 { crate::proxy::http() } else { http.clone() };
                    let request = async {
                        if idx >= FAIL_FROM.load(std::sync::atomic::Ordering::Relaxed) {
                            Err(anyhow::anyhow!("simulated network failure"))
                        } else if segments.is_none() && idx >= REFUSE_FROM.load(std::sync::atomic::Ordering::Relaxed) {
                            Err(anyhow::Error::new(SimulatedRefusal))
                        } else {
                            match ranging {
                                Ranging::Query if segments.is_none() => fetch(&client, &url, &ua, expect).await,
                                Ranging::Header if segments.is_none() => fetch_range(&client, &url, &ua, a, b, shared.total).await,
                                _ => fetch_limited(&client, &url, &ua, None, if dash { MAX_DASH_SEGMENT_BYTES } else { usize::MAX }).await,
                            }
                        }
                    };
                    tokio::pin!(request);
                    let res = loop {
                        let changed = shared.changed.notified();
                        tokio::pin!(changed);
                        changed.as_mut().enable();
                        {
                            // A cancel or an error drops every stream's in-flight
                            // request at once: a cut download must not keep its
                            // current block competing for bandwidth with whatever
                            // installs over it. The window is DASH's own — a plain
                            // file has no reader-driven reshuffle to honor.
                            let mut inner = shared.inner.lock().unwrap();
                            if inner.cancelled || inner.error.is_some() || (dash && !inner.in_window(idx)) {
                                inner.in_flight[idx] = false;
                                drop(inner);
                                shared.changed.notify_waiters();
                                break None;
                            }
                        }
                        tokio::select! {
                            result = &mut request => break Some(result),
                            _ = &mut changed => {}
                        }
                    };
                    let Some(res) = res else { break };
                    // A Safari segment carries AAC and video in MPEG-TS: only the AAC is
                    // buffered, in place of the segment itself. An empty final segment is
                    // the playlist's own oddity, kept empty as it is.
                    let res = res.and_then(|data| {
                        let empty_tail = short_tail && Some(idx + 1) == segments && data.is_empty();
                        if transport_stream && !empty_tail {
                            crate::hls::unpack_audio(&data)
                        } else {
                            Ok(data)
                        }
                    });
                    match res {
                        Ok(data) => {
                            shared.put(idx, data);
                            break;
                        }
                        Err(e) if addon && is_media_rejected(&e) => {
                            if shared.is_stopped() {
                                return;
                            }
                            if !slot.renew(version).await {
                                shared.fail(format!("{what}: {e:#}"), true);
                                return;
                            }
                        }
                        Err(e) if !addon && is_forbidden(&e) && slot.renew(version).await => {}
                        // A host that can't be reached (one blocked by name) or that sends
                        // nothing (a broken ISP cache) won't do better on a retry: its URL's
                        // second host, at once.
                        Err(e) if unresponsive(&e) && slot.fall_back(host_of(&url).unwrap_or_default()).await => {
                            log::warn!("{what}: {e:#}");
                        }
                        Err(e) if attempt < if dash { 2 } else { RETRIES } => {
                            if shared.is_stopped() {
                                break;
                            }
                            attempt += 1;
                            let (delay_ms, is_403) = if is_forbidden(&e) {
                                let ms = (400 * (attempt * attempt) as u64).max(800);
                                log::warn!("{what}: HTTP 403 Forbidden; retrying with backoff ({ms} ms, attempt {attempt}/{RETRIES})");
                                (ms, true)
                            } else {
                                let ms = 400 * (attempt * attempt) as u64;
                                log::warn!("{what}: {e:#} (retry {attempt}/{RETRIES})");
                                (ms, false)
                            };
                            let sleep = tokio::time::sleep(Duration::from_millis(delay_ms));
                            tokio::pin!(sleep);
                            loop {
                                if shared.is_stopped() {
                                    break;
                                }
                                tokio::select! {
                                    () = &mut sleep => break,
                                    _ = shared.changed.notified() => {}
                                }
                            }
                            if shared.is_stopped() {
                                break;
                            }
                            if is_403 {
                                let _ = slot.renew(version).await;
                            }
                        }
                        Err(e) => {
                            if shared.is_stopped() {
                                return;
                            }
                            // How many fresh URLs were tried tells a URL that keeps being
                            // refused (the player's URLs, the address) from a one-off.
                            let refreshed = slot.url.lock().await.1;
                            let refused = is_forbidden(&e);
                            let tail = if refused { format!(" after {refreshed} URL refresh(es)") } else { String::new() };
                            shared.fail(format!("{what}: {e:#}{tail}"), refused);
                            return;
                        }
                    }
                }
            }
        });
    }
    while set.join_next().await.is_some() {}
}

fn rejected_media(status: reqwest::StatusCode) -> bool {
    matches!(status, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE)
}

pub(crate) fn is_media_rejected(error: &anyhow::Error) -> bool {
    error.is::<SimulatedRefusal>() || error.downcast_ref::<reqwest::Error>()
        .and_then(reqwest::Error::status).is_some_and(rejected_media)
}

fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    rest.split(['/', ':', '?']).next()
}

/// The same googlevideo URL on the second host YouTube names for it (#342), as its web
/// player falls back to: `mn` lists the server cluster of the host the URL is on and a
/// second one, `fvip` which server of that second one ("rr{fvip}---{mn[1]}"). `None` for
/// any other URL, and for one already there.
pub(crate) fn second_host(url: &str) -> Option<String> {
    let host = host_of(url)?;
    if !host.ends_with(".googlevideo.com") {
        return None;
    }
    // In the query ("&mn=…"), or in the path as HLS segments have them ("/mn/…/").
    let param = |name: &str| {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('=')).or_else(|| {
            let mut parts = path.split('/');
            parts.find(|p| *p == name)?;
            parts.next()
        })
    };
    // Commas come percent-encoded too ("sn-a%2Csn-b").
    let mn = param("mn")?.replace("%2C", ",").replace("%2c", ",");
    let cluster = mn.split(',').nth(1)?;
    let server = param("fvip")?;
    let fits = |s: &str, ok: fn(char) -> bool| !s.is_empty() && s.chars().all(ok);
    if !cluster.starts_with("sn-") || !fits(cluster, |c| c.is_ascii_alphanumeric() || c == '-') || !fits(server, |c| c.is_ascii_digit()) {
        return None;
    }
    let next = format!("rr{server}---{cluster}.googlevideo.com");
    (next != host).then(|| url.replacen(&format!("//{host}"), &format!("//{next}"), 1))
}

/// A host that can't be reached, or that took the request and sent nothing for `STALL`
/// (a broken cache, a blackholed address): the second host is worth a try at once.
fn unresponsive(e: &anyhow::Error) -> bool {
    e.is::<Stalled>() || e.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_connect)
}

/// Nothing came for `STALL`.
#[derive(Debug)]
struct Stalled;

impl std::fmt::Display for Stalled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "no data for {} s", STALL.as_secs())
    }
}

impl std::error::Error for Stalled {}

/// A 403 from the stream server (or `YTM_STREAM_REFUSE`'s simulated one): the URL has
/// aged out, and a fresh one plays on.
fn is_forbidden(e: &anyhow::Error) -> bool {
    e.is::<SimulatedRefusal>()
        || e.downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            .is_some_and(|s| s == reqwest::StatusCode::FORBIDDEN)
}

/// `YTM_STREAM_REFUSE`'s answer: what googlevideo says to a range it won't serve.
#[derive(Debug)]
struct SimulatedRefusal;

impl std::fmt::Display for SimulatedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HTTP status client error (403 Forbidden) (simulated)")
    }
}

impl std::error::Error for SimulatedRefusal {}

/// Dev hook: YTM_STREAM_FAIL=<block> makes the first download fail from that block on,
/// as if the connection died mid-song; later downloads work.
static FAIL_FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

/// Dev hook: YTM_STREAM_REFUSE=<block> answers every file stream's ranges from that
/// block on with HTTP 403, fresh URLs too, as YouTube does past 1 MiB (in block 4) where
/// it wants a PO token for the visionOS player's URLs. HLS segments get through.
static REFUSE_FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

pub fn init_dev_hooks() {
    if let Some(b) = std::env::var("YTM_STREAM_FAIL").ok().and_then(|v| v.parse().ok()) {
        FAIL_FROM.store(b, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(b) = std::env::var("YTM_STREAM_REFUSE").ok().and_then(|v| v.parse().ok()) {
        REFUSE_FROM.store(b, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Where a podcast feed's file ends up after its redirects (trackers, mostly), and its
/// size: asked with a one-byte range, which also shows the server serves ranges.
pub async fn probe_feed(http: &reqwest::Client, url: &str, ua: &str) -> anyhow::Result<(String, u64)> {
    let resp = tokio::time::timeout(STALL, http.get(url).header("User-Agent", ua).header("Range", "bytes=0-0").header("Accept-Encoding", "identity").send())
        .await
        .map_err(|_| anyhow::anyhow!("the podcast's server didn't answer"))?
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)?;
    anyhow::ensure!(resp.status() == reqwest::StatusCode::PARTIAL_CONTENT, "the podcast's server doesn't serve ranges ({})", resp.status());
    let total = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit_once('/'))
        .and_then(|(_, t)| t.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("the podcast's server didn't give the file's size"))?;
    Ok((resp.url().to_string(), total))
}

/// `expect`: the exact length a range must come back with (a segment's isn't known).
async fn fetch(http: &reqwest::Client, url: &str, ua: &str, expect: Option<u64>) -> anyhow::Result<Bytes> {
    fetch_limited(http, url, ua, expect, usize::MAX).await
}

async fn fetch_limited(http: &reqwest::Client, url: &str, ua: &str, expect: Option<u64>, limit: usize) -> anyhow::Result<Bytes> {
    let stalled = || anyhow::Error::new(Stalled);
    // Errors leave the URL out: it carries the client's IP address and signatures (logs).
    let mut resp = tokio::time::timeout(STALL, http.get(url).header("User-Agent", ua).send())
        .await
        .map_err(|_| stalled())?
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)?;
    let capacity = expect.or(resp.content_length()).unwrap_or(0);
    anyhow::ensure!(capacity <= limit as u64, "audio segment too large");
    let mut buf = bytes::BytesMut::with_capacity(capacity as usize);
    while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk()).await.map_err(|_| stalled())?.map_err(reqwest::Error::without_url)? {
        anyhow::ensure!(chunk.len() <= limit - buf.len(), "audio segment too large");
        buf.extend_from_slice(&chunk);
    }
    if let Some(expect) = expect {
        anyhow::ensure!(buf.len() as u64 == expect, "short read: {} of {expect} bytes", buf.len());
    }
    Ok(buf.freeze())
}

/// A block from a server that takes standard `Range` headers. A 200 (the server ignored
/// the range) still yields this block out of the whole body.
async fn fetch_range(http: &reqwest::Client, url: &str, ua: &str, a: u64, b: u64, total: u64) -> anyhow::Result<Bytes> {
    let stalled = || anyhow::Error::new(Stalled);
    let mut resp = tokio::time::timeout(
        STALL,
        http.get(url)
            .header("User-Agent", ua)
            .header("Range", format!("bytes={a}-{b}"))
            .header("Accept-Encoding", "identity")
            .send(),
    )
    .await
    .map_err(|_| stalled())?
    .and_then(reqwest::Response::error_for_status)
    .map_err(reqwest::Error::without_url)?;
    let partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let expect = if partial { b - a + 1 } else { total };
    let mut buf = bytes::BytesMut::with_capacity(expect as usize);
    while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk()).await.map_err(|_| stalled())?.map_err(reqwest::Error::without_url)? {
        buf.extend_from_slice(&chunk);
    }
    anyhow::ensure!(buf.len() as u64 == expect, "short read: {} of {expect} bytes", buf.len());
    if partial {
        return Ok(buf.freeze());
    }
    Ok(buf.freeze().slice(a as usize..=b as usize))
}

/// Probe with a one-byte range. A connection failure leaves the range workers to retry.
async fn range_probe(http: &reqwest::Client, url: &str, ua: &str) -> Option<reqwest::StatusCode> {
    let response = tokio::time::timeout(STALL, http.get(url).header("User-Agent", ua).header("Range", "bytes=0-0").header("Accept-Encoding", "identity").send()).await.ok()?.ok()?;
    Some(response.status())
}

/// One sequential download for a server that won't serve ranges, filling `shared` block
/// by block as bytes arrive so playback can start before the file is complete.
async fn download_whole(http: &reqwest::Client, url: &str, ua: &str, shared: &Arc<Shared>) -> anyhow::Result<()> {
    let stalled = || anyhow::anyhow!("no data for {} s", STALL.as_secs());
    let mut resp = tokio::time::timeout(
        STALL,
        http.get(url).header("User-Agent", ua).header("Accept-Encoding", "identity").send(),
    )
    .await
    .map_err(|_| stalled())?
    .and_then(reqwest::Response::error_for_status)
    .map_err(reqwest::Error::without_url)?;
    let blocks = shared.inner.lock().unwrap().blocks.len();
    // The first block is smaller than the rest (see `FIRST`).
    let lens: Vec<usize> = (0..blocks).map(|i| {
        let (a, b) = shared.range(i);
        (b - a + 1) as usize
    }).collect();
    let mut buf = bytes::BytesMut::with_capacity(BLOCK as usize);
    let (mut idx, mut received) = (0usize, 0u64);
    while let Some(chunk) = tokio::time::timeout(STALL, resp.chunk()).await.map_err(|_| stalled())?.map_err(reqwest::Error::without_url)? {
        received += chunk.len() as u64;
        buf.extend_from_slice(&chunk);
        while idx < blocks && buf.len() >= lens[idx] {
            shared.put(idx, buf.split_to(lens[idx]).freeze());
            idx += 1;
        }
        if shared.inner.lock().unwrap().cancelled {
            return anyhow::Ok(());
        }
    }
    anyhow::ensure!(received == shared.total, "short read: {received} of {} bytes", shared.total);
    while idx < blocks {
        shared.put(idx, buf.split_to(lens[idx]).freeze());
        idx += 1;
    }
    anyhow::Ok(())
}

pub struct StreamReader {
    shared: Arc<Shared>,
    pos: u64,
    id: u64,
    /// The block this reader last read.
    block: usize,
}

impl StreamReader {
    pub fn new(shared: Arc<Shared>) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut inner = shared.inner.lock().unwrap();
            inner.readers += 1;
            inner.limit = inner.blocks.len();
            inner.wants.push((id, 0));
        }
        shared.changed.notify_waiters();
        Self { shared, pos: 0, id, block: 0 }
    }
}

impl Drop for StreamReader {
    fn drop(&mut self) {
        let mut inner = self.shared.inner.lock().unwrap();
        inner.readers -= 1;
        inner.wants.retain(|&(id, _)| id != self.id);
        if inner.readers == 0 {
            // Stops the workers once their current request finishes.
            inner.cancelled = true;
        }
        self.shared.changed.notify_waiters();
    }
}

impl StreamReader {
    /// Block `idx`, once it's here; an error if the download failed or stopped first.
    pub fn block_at(&mut self, idx: usize) -> io::Result<Bytes> {
        let mut inner = self.shared.inner.lock().unwrap();
        if idx >= inner.blocks.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "block beyond end of stream"));
        }
        inner.want = idx;
        if idx != self.block {
            self.block = idx;
            if let Some(w) = inner.wants.iter_mut().find(|(id, _)| *id == self.id) {
                w.1 = idx;
            }
            if inner.windowed {
                self.shared.changed.notify_waiters();
            }
        }
        loop {
            if let Some(b) = &inner.blocks[idx] {
                return Ok(b.clone());
            }
            if let Some(e) = &inner.error {
                return Err(io::Error::other(e.clone()));
            }
            if inner.cancelled {
                return Err(io::Error::other("download cancelled"));
            }
            let bumped = inner.bumped;
            inner = self.shared.ready.wait(inner).unwrap();
            // A teardown interrupted the wait this reader entered with; one that
            // re-enters afterwards waits on the new version and proceeds normally.
            if inner.bumped != bumped {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "output switched under the reader"));
            }
        }
    }
}

impl Read for StreamReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.pos >= self.shared.total {
            return Ok(0);
        }
        let idx = block_of(self.pos);
        let block = self.block_at(idx)?;
        let off = (self.pos - block_start(idx)) as usize;
        let n = out.len().min(block.len() - off);
        out[..n].copy_from_slice(&block[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for StreamReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let total = self.shared.total as i64;
        let new = match to {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::End(off) => total + off,
            SeekFrom::Current(off) => self.pos as i64 + off,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Open a decoder over `shared`. Non-seekable AAC decoders start after the first
/// fragment; seekable ones index every fragment first (i.e. effectively wait for the
/// download). Opus ones are always seekable: WebM's index is at the start. Raw PCM
/// (decoded in-process, e.g. Dolby Atmos) plays straight from the buffer.
pub fn decoder(shared: Arc<Shared>, seekable: bool) -> anyhow::Result<TrackDecoder> {
    if let Some(starts) = shared.segments.clone() {
        let duration_ms = shared.duration_ms;
        if let Format::DashFlac { init, rate } = &shared.format {
            let source = crate::dash::Source::new(shared.clone(), init.clone(), starts, *rate, seekable)?;
            return Ok(TrackDecoder::DashFlac(Box::new(source)));
        }
        return Ok(TrackDecoder::Hls(Box::new(crate::hls::HlsSource::new(StreamReader::new(shared), starts, duration_ms)?)));
    }
    let size = shared.total;
    // A feed's file is probed for what it is: MP3, or AAC in an MP4 whose index may
    // follow the audio (only a seekable reader gets to it). Without a VBR header, an
    // MP3's length is guessed from its first frames, and gapless trimming would cut
    // whatever runs past the guess.
    if shared.feed {
        let builder = rodio::Decoder::builder().with_data(StreamReader::new(shared)).with_byte_len(size).with_seekable(true).with_coarse_seek(true).with_gapless(false);
        return Ok(TrackDecoder::Rodio(builder.build()?));
    }
    match shared.format {
        Format::DashFlac { .. } => anyhow::bail!("DASH stream has no timeline"),
        Format::Opus => {
            let duration_ms = shared.duration_ms;
            Ok(TrackDecoder::Opus(Box::new(crate::opus::OpusSource::new(StreamReader::new(shared), size, duration_ms)?)))
        }
        Format::Pcm { rate, channels } => Ok(TrackDecoder::Pcm(PcmSource::new(shared, rate, channels))),
        Format::PcmF32 { rate, channels } => Ok(TrackDecoder::PcmF32(PcmF32Source::new(shared, rate, channels))),
        Format::Aac => {
            let mut reader = StreamReader::new(shared.clone());
            // Symphonia's ISO-MP4 demuxer ignores the `elst` edit list, leaving ~36 ms of leading
            // AAC priming silence and ~5-20 ms of trailing padding on YouTube's fragmented MP4s
            // (itag 140/141, including uploads and downloads). Read `elst` from `moov` so `Mp4Trim`
            // trims both ends to exact sample boundaries.
            let elst = reader.block_at(0).ok().and_then(|b| parse_mp4_elst(&b));
            let builder = rodio::Decoder::builder().with_data(reader).with_byte_len(size).with_seekable(seekable).with_mime_type("audio/mp4").with_hint("m4a");
            Ok(TrackDecoder::Aac(Mp4Trim::new(builder.build()?, elst)))
        }
        Format::File { ref hint, ref mime } => {
            let hint = *hint;
            let mime = mime.clone();
            let mut reader = StreamReader::new(shared);
            // An m4a is AAC in an MP4, like YouTube's own: trim its edit list's priming
            // and padding too. Anything else (FLAC, MP3, a feed) plays as it lies.
            let m4a = hint == "m4a";
            let elst = m4a.then(|| reader.block_at(0).ok().and_then(|b| parse_mp4_elst(&b))).flatten();
            let builder = rodio::Decoder::builder()
                .with_data(reader)
                .with_byte_len(size)
                .with_seekable(seekable)
                .with_hint(hint);
            let builder = match mime.as_deref() {
                Some(mime) => builder.with_mime_type(mime),
                None => builder,
            };
            let dec = builder.build()?;
            Ok(if m4a { TrackDecoder::Aac(Mp4Trim::new(dec, elst)) } else { TrackDecoder::Rodio(dec) })
        }
    }
}

/// Gapless trim points from an MP4 `moov` atom's `elst` edit list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mp4Elst {
    movie_timescale: u32,
    media_timescale: u32,
    segment_duration: u64,
    media_time: u64,
}

/// Trims leading AAC priming samples and trailing padding from an MP4 decoder using its
/// `elst` edit list, keeping `try_seek` and `current_span_len` aligned to the trimmed timeline.
pub struct Mp4Trim<S> {
    inner: S,
    channels: usize,
    rate: u32,
    lead_samples: usize,
    total_samples: Option<usize>,
    skip: usize,
    remaining: Option<usize>,
}

impl<S: rodio::Source> Mp4Trim<S> {
    fn new(inner: S, elst: Option<Mp4Elst>) -> Self {
        let (channels, rate) = (inner.channels().get() as usize, inner.sample_rate().get());
        let scale = |v: u64, ts: u32| usize::try_from((v as u128 * rate as u128 + ts as u128 / 2) / ts as u128).ok();
        let (lead_samples, total_samples) = match elst {
            Some(e) if e.media_timescale > 0 && e.movie_timescale > 0 => {
                let lead = scale(e.media_time, e.media_timescale);
                // Ignore non-gapless edit lists that skip deep into a track.
                if let Some(lead) = lead.filter(|v| *v <= rate as usize) {
                    let total = (e.segment_duration > 0).then(|| scale(e.segment_duration, e.movie_timescale)?.checked_mul(channels)).flatten();
                    (lead * channels, total)
                } else {
                    (0, None)
                }
            }
            _ => (0, None),
        };
        Self { inner, channels, rate, lead_samples, total_samples, skip: lead_samples, remaining: total_samples }
    }

    fn samples_to_dur(&self, samples: usize) -> Duration {
        Duration::from_secs_f64(samples as f64 / (self.channels.max(1) as f64 * self.rate.max(1) as f64))
    }
}

impl<S: rodio::Source> Iterator for Mp4Trim<S> {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        while self.skip > 0 {
            self.inner.next()?;
            self.skip -= 1;
        }
        if let Some(rem) = &mut self.remaining {
            if *rem == 0 {
                return None;
            }
            *rem -= 1;
        }
        self.inner.next()
    }
}

impl<S: rodio::Source> rodio::Source for Mp4Trim<S> {
    fn current_span_len(&self) -> Option<usize> {
        match (self.inner.current_span_len(), self.remaining) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.total_samples.map(|s| self.samples_to_dur(s)).or_else(|| self.inner.total_duration())
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        if pos.is_zero() {
            self.inner.try_seek(Duration::ZERO)?;
            self.skip = self.lead_samples;
            self.remaining = self.total_samples;
            return Ok(());
        }
        self.inner.try_seek(pos + self.samples_to_dur(self.lead_samples))?;
        self.skip = 0;
        let at_samples = (pos.as_secs_f64() * self.rate as f64).round() as usize * self.channels;
        self.remaining = self.total_samples.map(|t| t.saturating_sub(at_samples));
        Ok(())
    }
}

/// Reads the timescale from an `mvhd` or `mdhd` fullbox body (version 0 or 1).
fn mp4_timescale(body: &[u8]) -> Option<u32> {
    match *body.first()? {
        0 => crate::video::be32(body, 12),
        1 => crate::video::be32(body, 20),
        _ => None,
    }
}

/// Parses a single-entry normal-rate `elst` fullbox body: `(segment_duration, media_time)`.
fn mp4_elst_entry(body: &[u8]) -> Option<(u64, u64)> {
    if crate::video::be32(body, 4)? != 1 {
        return None;
    }
    let (dur, mt, rate_off) = match *body.first()? {
        0 => (crate::video::be32(body, 8)? as u64, crate::video::be32(body, 12)? as i32 as i64, 16),
        1 => (crate::video::be64(body, 8)?, crate::video::be64(body, 16)? as i64, 24),
        _ => return None,
    };
    (crate::video::be32(body, rate_off)? == 0x0001_0000 && mt >= 0).then_some((dur, mt as u64))
}

/// Walks top-level boxes of a file's buffered head to the `moov` body, which files put
/// first or last (and cover art can push past one block, so `None` is a real answer).
fn mp4_moov(mut head: &[u8]) -> Option<&[u8]> {
    loop {
        let raw = crate::video::be32(head, 0)? as u64;
        let kind = head.get(4..8)?;
        let (hdr, size) = match raw {
            0 => (8, head.len() as u64),
            1 => (16, crate::video::be64(head, 8)?),
            n => (8, n),
        };
        if size < hdr as u64 {
            return None;
        }
        if kind == b"moov" {
            let end = usize::try_from(size).unwrap_or(head.len()).min(head.len());
            return Some(&head[hdr..end]);
        }
        head = head.get(usize::try_from(size).ok()?..)?;
    }
}

#[cfg(any(windows, test))]
pub(crate) mod dolby_mp4;
#[cfg(windows)]
pub(crate) use dolby_mp4::single_dolby_track;

/// The selected sound track's sample-entry fourcc ("alac", "mp4a", ...): the file's own
/// boxes, so eligibility never has to infer the codec from addon metadata.
fn mp4_audio_codec(head: &[u8]) -> Option<&[u8]> {
    let moov = mp4_moov(head)?;
    let mut tracks = crate::video::boxes(moov).filter(|(k, trak)| {
        *k == b"trak" && crate::video::find(trak, &["mdia", "hdlr"]).and_then(|h| h.get(8..12)) == Some(b"soun")
    });
    let (_, trak) = tracks.next()?;
    if tracks.next().is_some() {
        return None;
    }
    let stsd = crate::video::find(trak, &["mdia", "minf", "stbl", "stsd"])?;
    // version/flags and the entry count precede the first entry, whose fourcc follows its size.
    stsd.get(12..16)
}

/// Extracts `elst` from block 0's MP4 header, tolerating `moov` cut off after `trak`
/// (e.g. when embedded cover art in `udta` runs past the first 64 KB).
fn parse_mp4_elst(head: &[u8]) -> Option<Mp4Elst> {
    let moov = mp4_moov(head)?;
    let movie_timescale = mp4_timescale(crate::video::find(moov, &["mvhd"])?)?;
    let mut tracks = crate::video::boxes(moov).filter(|(k, trak)| {
        *k == b"trak" && crate::video::find(trak, &["mdia", "hdlr"]).and_then(|h| h.get(8..12)) == Some(b"soun")
    });
    let (_, trak) = tracks.next()?;
    if tracks.next().is_some() { return None; }
    let (segment_duration, media_time) = mp4_elst_entry(crate::video::find(trak, &["edts", "elst"])?)?;
    let media_timescale = mp4_timescale(crate::video::find(trak, &["mdia", "mdhd"])?)?;
    Some(Mp4Elst { movie_timescale, media_timescale, segment_duration, media_time })
}

/// What the decoder is being fed, for stats for nerds: the codec, the rate and channels
/// it decodes to, and the bitrate. The bit depth is the one a hi-res source states, as
/// rodio's decoders don't report theirs.
#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    #[cfg(windows)]
    pub native_id: Option<u64>,
    #[cfg(windows)]
    pub encoded_channels: Option<u16>,
    pub codec: String,
    pub bit_depth: Option<u32>,
    pub sample_rate: u32,
    pub channels: u16,
    pub bitrate_kbps: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceSpec {
    pub lossless: bool,
    pub atmos: bool,
    pub downmixed: bool,
    pub bit_depth: Option<u32>,
}

/// Parses native FLAC `STREAMINFO` or uncompressed RIFF/WAVE PCM headers from buffered head bytes.
fn probe_head_lossless(head: &[u8]) -> Option<(u32, u16, u32)> {
    // Native FLAC: "fLaC" + STREAMINFO (type & 0x7f == 0, length 34) at byte 4..42.
    if head.starts_with(b"fLaC") && head.len() >= 42 && (head[4] & 0x7f) == 0 {
        let len = u32::from_be_bytes([0, head[5], head[6], head[7]]);
        if len >= 34 {
            let si = &head[8..42];
            let rate = ((si[10] as u32) << 12) | ((si[11] as u32) << 4) | ((si[12] as u32) >> 4);
            let channels = ((si[12] >> 1) & 0x07) as u16 + 1;
            // The 5-bit field is bits-per-sample minus one, so the +1 belongs to the
            // whole OR, not its high nibble: 32-bit FLAC stores 31, which must read back 32.
            let bps = ((((si[12] & 0x01) as u32) << 4) | ((si[13] >> 4) as u32)) + 1;
            return (rate > 0 && channels > 0 && bps > 0).then_some((rate, channels, bps));
        }
    }
    // RIFF/WAVE PCM: walk chunks inside head to locate "fmt ".
    if head.len() >= 36 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        let mut pos = 12usize;
        while pos + 8 <= head.len() {
            let id = &head[pos..pos + 4];
            let sz = u32::from_le_bytes(head[pos + 4..pos + 8].try_into().ok()?) as usize;
            let body_start = pos + 8;
            let body_end = body_start.checked_add(sz)?;
            if id == b"fmt " && body_end <= head.len() && sz >= 16 {
                let b = &head[body_start..body_end];
                let tag = u16::from_le_bytes([b[0], b[1]]);
                let channels = u16::from_le_bytes([b[2], b[3]]);
                let rate = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                let bits = u16::from_le_bytes([b[14], b[15]]) as u32;
                let pcm_ok = if tag == 1 {
                    Some(bits)
                } else if tag == 0xFFFE && sz >= 40 {
                    // WAVE_FORMAT_EXTENSIBLE with KSDATAFORMAT_SUBTYPE_PCM.
                    let sub_pcm = b"\x01\x00\x00\x00\x00\x00\x10\x00\x80\x00\x00\xAA\x00\x38\x9B\x71";
                    let valid = u16::from_le_bytes([b[18], b[19]]) as u32;
                    (&b[24..40] == sub_pcm).then_some(if valid > 0 { valid } else { bits })
                } else {
                    None
                };
                if let Some(bps) = pcm_ok.filter(|&b| b > 0 && rate > 0 && channels > 0) {
                    return Some((rate, channels, bps));
                }
                return None;
            }
            pos = body_end + (sz & 1);
        }
    }
    None
}

impl Stats {
    /// `shared` as `decoder` reads it.
    pub fn of(shared: &Shared, decoder: &TrackDecoder) -> Self {
        let rate = rodio::Source::sample_rate(decoder).get();
        let channels = rodio::Source::channels(decoder).get();
        let mut s = Self::from_parts(&shared.format, shared.info.as_ref(), shared.total, shared.duration_ms, rate, channels);
        #[cfg(windows)]
        if let Some(source) = &shared.native {
            s.native_id = Some(source.id);
            // The decoder sees the stereo transport even on a multichannel rendition.
            s.encoded_channels = shared.info.as_ref().and_then(|i| i.channels).map(u16::from);
        }
        if s.bit_depth.is_none() {
            let spec = decoder.source_spec(shared);
            if spec.lossless {
                s.bit_depth = spec.bit_depth;
            }
        }
        s
    }

    fn from_parts(format: &Format, info: Option<&crate::hires::Info>, size: u64, duration_ms: u64, sample_rate: u32, channels: u16) -> Self {
        let codec = match info.map(|i| i.codec.trim()).filter(|c| !c.is_empty()) {
            Some(c) => codec_label(c),
            None => match format {
                Format::Aac => "AAC".to_owned(),
                Format::Opus => "Opus".to_owned(),
                Format::File { hint, .. } => codec_label(hint),
                Format::Pcm { .. } => "PCM".to_owned(),
                Format::PcmF32 { .. } => "PCM".to_owned(),
                Format::DashFlac { .. } => "FLAC".to_owned(),
            },
        };
        let bit_depth = info.and_then(|i| i.bit_depth);
        let measured_size = info.map_or(size, |i| i.size);
        let measured = (duration_ms > 0 && measured_size != crate::hires::UNKNOWN_SIZE)
            .then(|| (measured_size * 8 / duration_ms) as u32);
        let bitrate_kbps = info.and_then(|i| i.bitrate_kbps).or(measured);
        Self {
            #[cfg(windows)]
            native_id: None,
            #[cfg(windows)]
            encoded_channels: None,
            codec, bit_depth, sample_rate, channels, bitrate_kbps: bitrate_kbps.filter(|k| *k > 0),
        }
    }
}

fn codec_label(codec: &str) -> String {
    match codec.to_ascii_lowercase().as_str() {
        "opus" => "Opus".to_owned(),
        "vorbis" => "Vorbis".to_owned(),
        _ => codec.to_ascii_uppercase(),
    }
}

/// A song's decoder: Opus (our own), in-process PCM (decoded Atmos), or a file
/// rodio decodes (AAC/MP4 included).
pub enum TrackDecoder {
    Rodio(rodio::Decoder<StreamReader>),
    /// Boxed: its decoder state is about 11 KB.
    Opus(Box<crate::opus::OpusSource>),
    Pcm(PcmSource),
    PcmF32(PcmF32Source),
    DashFlac(Box<crate::dash::Source>),
    /// AAC from HLS segments.
    Hls(Box<crate::hls::HlsSource>),
    /// AAC in an MP4 (YouTube's, uploads, downloads, JioSaavn's), trimmed to its edit list.
    Aac(Mp4Trim<rodio::Decoder<StreamReader>>),
}

impl TrackDecoder {
    /// Verifies whether `self` + `shared` represent an authentic, non-downmixed lossless source
    /// and resolves its authoritative bit depth without blocking on network reads.
    pub fn source_spec(&self, shared: &Shared) -> SourceSpec {
        let decoded_rate = rodio::Source::sample_rate(self).get();
        let decoded_channels = rodio::Source::channels(self).get();
        if shared.feed || matches!(self, Self::Opus(_) | Self::Hls(_)) {
            return SourceSpec::default();
        }
        let info = shared.info.as_ref();
        let info_atmos = info.is_some_and(|i| i.atmos);
        let info_mismatch = info.is_some_and(|i| {
            i.channels.is_some_and(|ch| ch as u16 != decoded_channels)
                || i.sample_rate.is_some_and(|r| r != decoded_rate)
        });
        match &shared.format {
            Format::Aac | Format::Opus => SourceSpec::default(),
            Format::Pcm { .. } | Format::PcmF32 { .. } => {
                let lossless = info.is_some_and(|i| !i.atmos && i.lossless());
                SourceSpec {
                    lossless,
                    atmos: info_atmos,
                    downmixed: info_atmos || info_mismatch,
                    bit_depth: info.and_then(|i| i.bit_depth),
                }
            }
            Format::DashFlac { .. } => {
                // The manifest's sample rate is often a guessed fallback, and the decoded
                // frames carry the true rate anyway, so only a channel conversion says
                // anything real here. The init's STREAMINFO, not the manifest's stated
                // depth, is the encoded depth eligibility trusts.
                let (dash_downmix, encoded_bits, channel_mismatch) = match self {
                    Self::DashFlac(s) => (
                        s.downmixed(),
                        s.encoded_bit_depth(),
                        info.is_some_and(|i| i.channels.is_some_and(|ch| ch as u16 != decoded_channels)),
                    ),
                    _ => (false, None, false),
                };
                let lossless = info.is_none_or(|i| !i.atmos && i.lossless());
                SourceSpec {
                    lossless,
                    atmos: info_atmos,
                    downmixed: info_atmos || channel_mismatch || dash_downmix,
                    bit_depth: encoded_bits,
                }
            }
            Format::File { hint, .. } => {
                let head = shared.head_block().as_deref().and_then(probe_head_lossless);
                let lossless_hint = matches!(*hint, "flac" | "wav" | "aif" | "aiff" | "alac")
                    || (*hint == "m4a" && {
                        // The container's own boxes decide: a verified ALAC track stays
                        // eligible, a verified AAC one is rejected whatever the addon's
                        // lossless label claims; an unreadable header keeps the old
                        // metadata-based guess.
                        match shared.head_block().as_deref().and_then(mp4_audio_codec) {
                            Some(b"alac") => info.is_some_and(|i| !i.atmos && i.lossless()),
                            Some(_) => false,
                            None => info.is_some_and(|i| !i.atmos && i.lossless() && !i.codec.eq_ignore_ascii_case("aac")),
                        }
                    });
                if !lossless_hint {
                    return SourceSpec { atmos: info_atmos, ..SourceSpec::default() };
                }
                let head_mismatch = head.is_some_and(|(r, ch, _)| r != decoded_rate || ch != decoded_channels);
                let bit_depth = head.map(|(_, _, b)| b).or_else(|| info.and_then(|i| i.bit_depth));
                let lossless = if let Some(i) = info {
                    !i.atmos && i.lossless()
                } else {
                    // Without addon metadata (e.g. local files), require verified lossless PCM/FLAC headers.
                    head.is_some()
                };
                SourceSpec {
                    lossless,
                    atmos: info_atmos,
                    downmixed: info_atmos || info_mismatch || head_mismatch,
                    bit_depth,
                }
            }
        }
    }
}

impl Iterator for TrackDecoder {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<rodio::Sample> {
        match self {
            Self::Rodio(d) => d.next(),
            Self::Opus(d) => d.next(),
            Self::Pcm(d) => d.next(),
            Self::PcmF32(d) => d.next(),
            Self::DashFlac(d) => d.next(),
            Self::Hls(d) => d.next(),
            Self::Aac(d) => d.next(),
        }
    }
}

impl rodio::Source for TrackDecoder {
    fn current_span_len(&self) -> Option<usize> {
        match self {
            Self::Rodio(d) => d.current_span_len(),
            Self::Opus(d) => d.current_span_len(),
            Self::Pcm(d) => d.current_span_len(),
            Self::PcmF32(d) => d.current_span_len(),
            Self::DashFlac(d) => d.current_span_len(),
            Self::Hls(d) => d.current_span_len(),
            Self::Aac(d) => d.current_span_len(),
        }
    }
    fn channels(&self) -> rodio::ChannelCount {
        match self {
            Self::Rodio(d) => d.channels(),
            Self::Opus(d) => d.channels(),
            Self::Pcm(d) => d.channels(),
            Self::PcmF32(d) => d.channels(),
            Self::DashFlac(d) => d.channels(),
            Self::Hls(d) => d.channels(),
            Self::Aac(d) => d.channels(),
        }
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        match self {
            Self::Rodio(d) => d.sample_rate(),
            Self::Opus(d) => d.sample_rate(),
            Self::Pcm(d) => d.sample_rate(),
            Self::PcmF32(d) => d.sample_rate(),
            Self::DashFlac(d) => d.sample_rate(),
            Self::Hls(d) => d.sample_rate(),
            Self::Aac(d) => d.sample_rate(),
        }
    }
    fn total_duration(&self) -> Option<Duration> {
        match self {
            Self::Rodio(d) => d.total_duration(),
            Self::Opus(d) => d.total_duration(),
            Self::Pcm(d) => d.total_duration(),
            Self::PcmF32(d) => d.total_duration(),
            Self::DashFlac(d) => d.total_duration(),
            Self::Hls(d) => d.total_duration(),
            Self::Aac(d) => d.total_duration(),
        }
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        match self {
            Self::Rodio(d) => d.try_seek(pos),
            Self::Opus(d) => d.try_seek(pos),
            Self::Pcm(d) => d.try_seek(pos),
            Self::PcmF32(d) => d.try_seek(pos),
            Self::DashFlac(d) => d.try_seek(pos),
            Self::Hls(d) => d.try_seek(pos),
            Self::Aac(d) => d.try_seek(pos),
        }
    }
}

/// Interleaved signed 16-bit little-endian PCM read from the stream buffer.
pub struct PcmSource {
    reader: StreamReader,
    rate: u32,
    channels: u16,
    duration: Option<Duration>,
    /// PCM pulled from the reader at once: a sample at a time would take the buffer's
    /// lock per sample, on the device's thread.
    chunk: Box<[u8; CHUNK]>,
    /// How much of `chunk` holds unread PCM.
    len: usize,
    at: usize,
}

/// Interleaved float PCM held by a decoded DASH FLAC rendition.
pub struct PcmF32Source {
    reader: StreamReader,
    rate: u32,
    channels: u16,
    duration: Option<Duration>,
    chunk: Box<[u8; CHUNK]>,
    len: usize,
    at: usize,
}

// Floating seconds can put an exact burst boundary one frame early.
// Clamp before converting to a file offset; StreamReader seeks with i64.
fn pcm_seek_byte(pos: Duration, rate: u32, channels: u16, sample_bytes: u64, total: u64) -> u64 {
    let frame = pos.as_nanos() * u128::from(rate) / 1_000_000_000;
    let stride = u64::from(channels) * sample_bytes;
    frame.saturating_mul(u128::from(stride)).min(u128::from(total)) as u64
}

impl PcmF32Source {
    fn new(shared: Arc<Shared>, rate: u32, channels: u16) -> Self {
        let duration_ms = shared.duration_ms;
        Self {
            reader: StreamReader::new(shared), rate, channels,
            duration: (duration_ms > 0).then(|| Duration::from_millis(duration_ms)),
            chunk: Box::new([0; CHUNK]), len: 0, at: 0,
        }
    }
}

impl Iterator for PcmF32Source {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        if self.at + 4 > self.len {
            self.at = 0;
            self.len = self.reader.read(&mut self.chunk[..]).ok()?;
            if self.len == 0 { return None; }
        }
        let sample = f32::from_le_bytes(self.chunk[self.at..self.at + 4].try_into().ok()?);
        self.at += 4;
        Some(sample)
    }
}

impl rodio::Source for PcmF32Source {
    fn current_span_len(&self) -> Option<usize> {
        let ch = self.channels.max(1) as usize;
        Some((4096 / ch) * ch)
    }
    fn channels(&self) -> rodio::ChannelCount { std::num::NonZeroU16::new(self.channels).unwrap_or(std::num::NonZeroU16::MIN) }
    fn sample_rate(&self) -> rodio::SampleRate { std::num::NonZeroU32::new(self.rate).unwrap_or(std::num::NonZeroU32::MIN) }
    fn total_duration(&self) -> Option<Duration> { self.duration }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let byte = pcm_seek_byte(pos, self.rate, self.channels, 4, self.reader.shared.total);
        self.reader.seek(SeekFrom::Start(byte)).map_err(|e| rodio::source::SeekError::Other(std::sync::Arc::new(e)))?;
        self.at = 0;
        self.len = 0;
        Ok(())
    }
}

/// Two spans of the resampler's view at stereo, and past that just a slice of a block.
const CHUNK: usize = 8192;

impl PcmSource {
    fn new(shared: Arc<Shared>, rate: u32, channels: u16) -> Self {
        let duration_ms = shared.duration_ms;
        Self {
            reader: StreamReader::new(shared),
            rate,
            channels,
            duration: (duration_ms > 0).then(|| Duration::from_millis(duration_ms)),
            chunk: Box::new([0; CHUNK]),
            len: 0,
            at: 0,
        }
    }
}

impl Iterator for PcmSource {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<rodio::Sample> {
        if self.at + 2 > self.len {
            self.at = 0;
            // A short read stops at a block boundary: a shorter chunk serves the next
            // refill sooner. A trailing odd byte can't make a sample, and reading again
            // past the end returns 0.
            self.len = self.reader.read(&mut self.chunk[..]).ok()?;
            if self.len == 0 {
                return None;
            }
        }
        let s = i16::from_le_bytes([self.chunk[self.at], self.chunk[self.at + 1]]);
        self.at += 2;
        Some(s as f32 / 32768.0)
    }
}

impl rodio::Source for PcmSource {
    /// A finite span, as rodio's own decoders give per decoded packet. The resampler
    /// around the player's queue reads the song's rate when a span ends, and a `None`
    /// here freezes it: every song after a decoded-DASH one would then be converted
    /// at this song's rate — a 44.1 kHz song after 48 kHz PCM plays 9 % fast, a
    /// 96 kHz one an octave low.
    fn current_span_len(&self) -> Option<usize> {
        let ch = self.channels.max(1) as usize;
        Some((4096 / ch) * ch)
    }
    fn channels(&self) -> rodio::ChannelCount { std::num::NonZeroU16::new(self.channels).unwrap_or(std::num::NonZeroU16::MIN) }
    fn sample_rate(&self) -> rodio::SampleRate { std::num::NonZeroU32::new(self.rate).unwrap_or(std::num::NonZeroU32::MIN) }
    fn total_duration(&self) -> Option<Duration> { self.duration }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let byte = pcm_seek_byte(pos, self.rate, self.channels, 2, self.reader.shared.total);
        self.reader.seek(SeekFrom::Start(byte)).map_err(|e| rodio::source::SeekError::Other(std::sync::Arc::new(e)))?;
        self.at = 0;
        self.len = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use rodio::Source;

    #[test]
    fn float_pcm_keeps_hi_res_samples_without_sixteen_bit_quantization() {
        let expected = [0.000_000_2f32, -0.375_000_03, 0.875_000_06, -1.0];
        let bytes: Vec<u8> = expected.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let shared = super::Shared::from_bytes_with_format(
            bytes, 0, None, super::Format::PcmF32 { rate: 96_000, channels: 2 }, None,
        );
        let actual: Vec<_> = super::PcmF32Source::new(shared, 96_000, 2).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn pcm_seeks_land_on_exact_frame_boundaries() {
        let markers = [(0, 0), (32, 1_536), (288, 13_824), (320, 15_360), (576, 27_648), (4_992, 239_616)];
        let mut ints = vec![0; 239_617 * 4];
        let mut floats = vec![0; 239_617 * 8];
        for (i, (_, frame)) in markers.iter().enumerate() {
            let sample = i as i16 + 1;
            ints[frame*4..frame*4+2].copy_from_slice(&sample.to_le_bytes());
            floats[frame*8..frame*8+4].copy_from_slice(&(sample as f32).to_le_bytes());
        }
        for (bytes, format, scale) in [
            (ints, super::Format::Pcm { rate: 48_000, channels: 2 }, 32768.0),
            (floats, super::Format::PcmF32 { rate: 48_000, channels: 2 }, 1.0),
        ] {
            let data = super::Shared::from_bytes_with_format(bytes, 0, None, format, None);
            let mut decoder = super::decoder(data, true).unwrap();
            for (i, (ms, _)) in markers.iter().enumerate() {
                decoder.try_seek(Duration::from_millis(*ms)).unwrap();
                assert_eq!(decoder.next(), Some((i + 1) as f32 / scale), "seek to {ms} ms");
            }
            decoder.try_seek(Duration::MAX).unwrap();
            assert_eq!(decoder.next(), None);
        }
        assert_eq!(super::pcm_seek_byte(Duration::from_nanos(31_250), 48_000, 2, 2, 100), 4);
        assert_eq!(super::pcm_seek_byte(Duration::from_nanos(41_667), 48_000, 2, 2, 100), 8);
    }

    #[test]
    fn addon_bitrate_uses_encoded_source_metadata() {
        let info = crate::hires::Info {
            source: "fixture".into(), host: "media.example".into(), codec: "FLAC".into(),
            quality: "Hi-Res Lossless".into(), bitrate_kbps: None, sample_rate: Some(96_000),
            bit_depth: Some(24), channels: Some(2), atmos: false, size: 1_000, duration_ms: 1_000,
        };
        let stats = super::Stats::from_parts(
            &super::Format::PcmF32 { rate: 96_000, channels: 2 }, Some(&info), 768_000, 1_000, 96_000, 2,
        );
        assert_eq!(stats.bitrate_kbps, Some(8));
    }

    #[test]
    fn backup_offer_requires_both_a_bot_check_and_a_refused_stream() {
        let shared = || super::Shared::new(1, 0, None, super::Format::Aac, None, false);
        let ordinary = shared();
        ordinary.fail("403".into(), true);
        assert!(!ordinary.failure().unwrap().offer_backup);

        let interrupted = shared();
        interrupted.mark_after_bot_check();
        assert!(interrupted.failure().is_none());
        interrupted.fail("connection lost".into(), false);
        assert!(!interrupted.failure().unwrap().offer_backup);

        let refused = shared();
        refused.mark_after_bot_check();
        refused.fail("403".into(), true);
        assert!(refused.failure().unwrap().offer_backup);
    }

    #[test]
    fn source_spec_enforces_lossless_bit_depth_and_channel_integrity() {
        // 16-bit local FLAC header yields verified 16-bit lossless spec without addon Info.
        let mut flac = Vec::new();
        flac.extend_from_slice(b"fLaC");
        flac.extend_from_slice(&[0x80, 0x00, 0x00, 34]); // STREAMINFO block len 34
        let mut si = [0u8; 34];
        // 44100 Hz (0xAC44), 2 ch (bits 1 -> ch=2), 16-bit (bits 15 -> 16)
        si[10] = 0x0A;
        si[11] = 0xC4;
        si[12] = 0x40 | (1 << 1) | 0; // rate low 4 = 4, ch-1 = 1, bps top = 0
        si[13] = 15 << 4; // bps low = 15 => 16-bit
        flac.extend_from_slice(&si);
        let parsed = super::probe_head_lossless(&flac);
        assert_eq!(parsed, Some((44_100, 2, 16)));

        // Minimal 24-bit WAV PCM header also parses cleanly.
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&40u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&(96_000u32 * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        let pcm_len = 256u32 * 6;
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&pcm_len.to_le_bytes());
        wav.resize(wav.len() + pcm_len as usize, 0);
        let len_bytes = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&len_bytes.to_le_bytes());
        assert_eq!(super::probe_head_lossless(&wav), Some((96_000, 2, 24)));

        // Hi-res 24-bit FLAC (PcmF32) resolves full 24-bit lossless spec; 16-bit and mono mismatch caught too.
        let flac_24 = crate::hires::Info {
            source: "fixture".into(), host: String::new(), codec: "FLAC".into(),
            quality: "Hi-Res Lossless".into(), bitrate_kbps: None, sample_rate: Some(96_000),
            bit_depth: Some(24), channels: Some(2), atmos: false, size: 16, duration_ms: 1000,
        };
        let sh_24 = super::Shared::from_bytes_with_format(
            vec![0; 16], 1000, None, super::Format::PcmF32 { rate: 96_000, channels: 2 }, Some(flac_24),
        );
        let dec_24 = super::decoder(sh_24.clone(), false).unwrap();
        assert_eq!(dec_24.source_spec(&sh_24), super::SourceSpec {
            lossless: true,
            atmos: false,
            downmixed: false,
            bit_depth: Some(24),
        });

        // Dolby Atmos PCM is never treated as bit-perfect lossless.
        let atmos_info = crate::hires::Info {
            source: "fixture".into(), host: String::new(), codec: "E-AC-3".into(),
            quality: "Dolby Atmos".into(), bitrate_kbps: Some(768), sample_rate: Some(48_000),
            bit_depth: Some(16), channels: Some(2), atmos: true, size: 8, duration_ms: 1000,
        };
        let atmos_sh = super::Shared::from_bytes_with_format(
            vec![0; 16], 1000, None, super::Format::Pcm { rate: 48_000, channels: 2 }, Some(atmos_info),
        );
        let dec_atmos = super::decoder(atmos_sh.clone(), false).unwrap();
        let spec_atmos = dec_atmos.source_spec(&atmos_sh);
        assert!(!spec_atmos.lossless && spec_atmos.atmos && spec_atmos.downmixed);
    }

    #[test]
    fn a_googlevideo_url_has_a_second_host() {
        // As YouTube hands them out: on the first host `mn` names, `mvi` its server.
        let url = "https://rr1---sn-u15hn5-5n.googlevideo.com/videoplayback?expire=1&mvi=1&mn=sn-u15hn5-5n%2Csn-oj5hn5-5g&fvip=3&sig=AB";
        let next = "https://rr3---sn-oj5hn5-5g.googlevideo.com/videoplayback?expire=1&mvi=1&mn=sn-u15hn5-5n%2Csn-oj5hn5-5g&fvip=3&sig=AB";
        assert_eq!(super::second_host(url).as_deref(), Some(next));
        // Once there, there's no other.
        assert_eq!(super::second_host(next), None);
        assert_eq!(super::second_host("http://rr4---sn-a.googlevideo.com:8080/videoplayback?mn=sn-a,sn-b&fvip=2").as_deref(), Some("http://rr2---sn-b.googlevideo.com:8080/videoplayback?mn=sn-a,sn-b&fvip=2"));
        for none in [
            "https://rr1---sn-a.googlevideo.com/videoplayback?mn=sn-a&fvip=3",
            "https://rr1---sn-a.googlevideo.com/videoplayback?mn=sn-a,sn-b",
            "https://example.com/videoplayback?mn=sn-a,sn-b&fvip=3",
            "https://rr1---sn-a.googlevideo.com/videoplayback?mn=sn-a,sn-b.evil.com/x&fvip=3",
            "https://rr1---sn-a.googlevideo.com/videoplayback?mn=sn-a,evil&fvip=3",
            "https://rr1---sn-a.googlevideo.com/videoplayback?mn=sn-a,sn-b&fvip=3@evil",
        ] {
            assert_eq!(super::second_host(none), None, "{none}");
        }
    }

    #[test]
    fn an_hls_segment_has_a_second_host_in_its_path() {
        // As YouTube lists them: the parameters in the path, and hls_chunk_host signed
        // with the rest, so only the URL's own host may change.
        let url = "https://rr1---sn-u15hn5-5h.googlevideo.com/videoplayback/id/x/itag/234/hls_chunk_host/rr1---sn-u15hn5-5h.googlevideo.com/mn/sn-u15hn5-5h%2Csn-aj4g55-52/fvip/2/sig/AB/file/seg.ts";
        let next = "https://rr2---sn-aj4g55-52.googlevideo.com/videoplayback/id/x/itag/234/hls_chunk_host/rr1---sn-u15hn5-5h.googlevideo.com/mn/sn-u15hn5-5h%2Csn-aj4g55-52/fvip/2/sig/AB/file/seg.ts";
        assert_eq!(super::second_host(url).as_deref(), Some(next));
        assert_eq!(super::second_host(next), None);
    }

    /// A host that refuses the connection: the download goes on from the URL's second
    /// host (#342). Retried on the first, it never would.
    #[tokio::test]
    async fn an_unreachable_host_falls_back_to_the_second_one() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let _ = socket.read(&mut [0; 4096]).await;
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx").await;
            }
        });
        let shared = super::Shared::new(1, 0, None, super::Format::Aac, None, false);
        // The first host's address listens on nothing; the second's is the server.
        let http = reqwest::Client::builder()
            .no_proxy()
            .resolve("rr4---sn-first.googlevideo.com", "[::1]:0".parse().unwrap())
            .resolve("rr2---sn-second.googlevideo.com", "127.0.0.1:0".parse().unwrap())
            .build()
            .unwrap();
        let url = format!("http://rr4---sn-first.googlevideo.com:{port}/videoplayback?mn=sn-first,sn-second&fvip=2");
        let download = super::download(http, super::Media::File(url), String::new(), shared.clone(), None, super::Ranging::Query);
        // Windows takes about 2 s to give up on a refused connection.
        tokio::time::timeout(Duration::from_secs(10), download).await.expect("the download hung");
        server.abort();
        assert_eq!(shared.error(), None);
        assert_eq!(shared.bytes().as_deref(), Some(&b"x"[..]));
    }

    /// An HLS stream's segments all move to the second host together.
    #[tokio::test]
    async fn an_hls_streams_segments_fall_back_together() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let _ = socket.read(&mut [0; 4096]).await;
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx").await;
            }
        });
        let http = reqwest::Client::builder()
            .no_proxy()
            .resolve("rr4---sn-first.googlevideo.com", "[::1]:0".parse().unwrap())
            .resolve("rr2---sn-second.googlevideo.com", "127.0.0.1:0".parse().unwrap())
            .build()
            .unwrap();
        let segment = |i: usize| format!("http://rr4---sn-first.googlevideo.com:{port}/videoplayback/mn/sn-first%2Csn-second/fvip/2/seg/{i}");
        let shared = super::Shared::segmented(vec![0.0, 1.0], 2000, None, false);
        let download = super::download(http, super::Media::Segments(vec![segment(0), segment(1)]), String::new(), shared.clone(), None, super::Ranging::Query);
        tokio::time::timeout(Duration::from_secs(10), download).await.expect("the download hung");
        server.abort();
        assert_eq!(shared.error(), None);
        assert!(shared.is_complete());
    }

    /// A host that takes the request and sends nothing (a broken cache): after `STALL`,
    /// the download goes on from the second host, rather than waiting it out again there.
    /// shortcut: skipped on macOS, whose loopback has no 127.0.0.2 (ytm-rs d3d8a05).
    #[cfg_attr(target_os = "macos", ignore)]
    #[tokio::test(start_paused = true)]
    async fn a_host_that_sends_nothing_falls_back_to_the_second_one() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        let answers = tokio::net::TcpListener::bind(("127.0.0.2", port)).await.unwrap();
        // How many times the first host was asked.
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let held = tokio::spawn({
            let asked = asked.clone();
            async move {
                let mut kept = Vec::new();
                while let Ok((socket, _)) = silent.accept().await {
                    asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    kept.push(socket);
                }
            }
        });
        let served = tokio::spawn(async move {
            loop {
                let (mut socket, _) = answers.accept().await.unwrap();
                let _ = socket.read(&mut [0; 4096]).await;
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx").await;
            }
        });
        let http = reqwest::Client::builder()
            .no_proxy()
            .resolve("rr4---sn-first.googlevideo.com", "127.0.0.1:0".parse().unwrap())
            .resolve("rr2---sn-second.googlevideo.com", "127.0.0.2:0".parse().unwrap())
            .build()
            .unwrap();
        let url = format!("http://rr4---sn-first.googlevideo.com:{port}/videoplayback?mn=sn-first,sn-second&fvip=2");
        let shared = super::Shared::new(1, 0, None, super::Format::Aac, None, false);
        super::download(http, super::Media::File(url), String::new(), shared.clone(), None, super::Ranging::Query).await;
        held.abort();
        served.abort();
        assert_eq!(shared.error(), None);
        assert_eq!(shared.bytes().as_deref(), Some(&b"x"[..]));
        // Asked once, and left: retried there, it would be asked once per try. (Not timed:
        // paused time can count a wait for the second host as a stall too.)
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn mp4_elst_parses_and_trims_leading_and_trailing_padding() {
        use std::num::NonZero;
        fn box_bytes(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out
        }
        // Minimal ftyp + moov (mvhd + trak{edts/elst + mdia/mdhd}) matching YouTube AAC.
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        let mut mdhd = vec![0u8; 20];
        mdhd[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        let mut elst = vec![0u8; 20];
        elst[4..8].copy_from_slice(&1u32.to_be_bytes()); // entry_count = 1
        elst[8..12].copy_from_slice(&100u32.to_be_bytes()); // segment_duration = 100 frames
        elst[12..16].copy_from_slice(&16u32.to_be_bytes()); // media_time = 16 frames
        elst[16..18].copy_from_slice(&1i16.to_be_bytes()); // media_rate = 1.0
        let edts = box_bytes(b"edts", &box_bytes(b"elst", &elst));
        let mut media = box_bytes(b"mdhd", &mdhd);
        media.extend(box_bytes(b"hdlr", b"\0\0\0\0\0\0\0\0soun"));
        let mdia = box_bytes(b"mdia", &media);
        let mut trak_body = edts;
        trak_body.extend_from_slice(&mdia);
        let mut moov_body = box_bytes(b"mvhd", &mvhd);
        let mut video = trak_body.clone();
        let handler = video.windows(4).position(|kind| kind == b"soun").unwrap();
        video[handler..handler + 4].copy_from_slice(b"vide");
        let edit = video.windows(4).position(|kind| kind == b"elst").unwrap();
        video[edit + 16..edit + 20].copy_from_slice(&42u32.to_be_bytes());
        moov_body.extend(box_bytes(b"trak", &video));
        moov_body.extend_from_slice(&box_bytes(b"trak", &trak_body));
        let mut mp4 = box_bytes(b"ftyp", b"dash\0\0\0\0");
        mp4.extend_from_slice(&box_bytes(b"moov", &moov_body));

        let parsed = super::parse_mp4_elst(&mp4).unwrap();
        assert_eq!(parsed, super::Mp4Elst { movie_timescale: 44_100, media_timescale: 44_100, segment_duration: 100, media_time: 16 });

        // Large embedded cover art in `udta` pushing `moov` past the 64 KB first block still parses.
        let mut ambiguous = moov_body.clone();
        ambiguous.extend(box_bytes(b"trak", &trak_body));
        assert_eq!(super::parse_mp4_elst(&box_bytes(b"moov", &ambiguous)), None);
        let mut big_moov_body = moov_body;
        big_moov_body.extend_from_slice(&box_bytes(b"udta", &vec![0u8; 80_000]));
        let mut big_mp4 = box_bytes(b"ftyp", b"dash\0\0\0\0");
        big_mp4.extend_from_slice(&box_bytes(b"moov", &big_moov_body));
        assert_eq!(super::parse_mp4_elst(&big_mp4[..65_536]), Some(parsed));

        // Stereo stream of 140 frames: 16 leading zeros, 100 ones, 24 trailing zeros.
        let mut samples = vec![0.0f32; 16 * 2];
        samples.extend(std::iter::repeat_n(1.0f32, 100 * 2));
        samples.extend(std::iter::repeat_n(0.0f32, 24 * 2));
        let src = rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(44_100).unwrap(), samples);
        let trimmed: Vec<f32> = super::Mp4Trim::new(src, Some(parsed)).collect();
        assert_eq!(trimmed.len(), 100 * 2);
        assert!(trimmed.iter().all(|&s| s == 1.0));
    }

    /// A real podcast's newest episode played the way an RSS episode is: found past its
    /// tracking redirects, downloaded in `Range` requests, decoded as MP3, seeked.
    /// `cargo test --release -- --ignored feed_file_live --nocapture`
    #[tokio::test]
    #[ignore]
    async fn feed_file_live() {
        let (http, ua) = (reqwest::Client::new(), crate::webmusic::UA);
        let rss = http.get("https://feeds.npr.org/510289/podcast.xml").header("User-Agent", ua).send().await.unwrap().text().await.unwrap();
        let tag = &rss[rss.find("<enclosure").unwrap()..];
        let url = tag[tag.find(" url=\"").unwrap() + 6..].split('"').next().unwrap().replace("&amp;", "&");
        let (file, size) = super::probe_feed(&http, &url, ua).await.unwrap();
        println!("{url}\n  -> {file}: {size} bytes");
        let shared = super::Shared::feed(size, 0, false);
        let t = Instant::now();
        super::download(http, super::Media::Feed(file), ua.to_owned(), shared.clone(), None, super::Ranging::Header).await;
        assert!(shared.error().is_none(), "{:?}", shared.error());
        println!("  downloaded in {:?}", t.elapsed());
        let mut d = super::decoder(shared.clone(), true).unwrap();
        let (ch, rate) = (d.channels().get() as usize, d.sample_rate().get() as usize);
        let secs = d.by_ref().count() as f64 / (ch * rate) as f64;
        println!("  {ch} ch {rate} Hz, {secs:.1} s");
        assert!(secs > 60.0, "too short: {secs} s");
        let mut d = super::decoder(shared, true).unwrap();
        let half = Duration::from_secs_f64(secs / 2.0);
        let t = Instant::now();
        d.try_seek(half).unwrap();
        println!("  seek to {:.1} s took {:?}", half.as_secs_f64(), t.elapsed());
        let left = d.count() as f64 / (ch * rate) as f64;
        println!("  {left:.1} s left");
        // Coarse: an estimate from the bitrate.
        assert!((left - (secs - half.as_secs_f64())).abs() < 5.0, "seek off");
    }
}
