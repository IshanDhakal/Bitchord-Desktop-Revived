//! Audio engine: one thread owns the output device and a rodio `Player`.
//!
//! The UI talks to it through `AudioHandle`; status flows back through `AudioStatus`
//! (lock-free reads for the progress bar) plus a `Finished` event for auto-advance.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::mixer::{Mixer, MixerSource};
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};

use crate::destination::{self, Destination, Kind};
use crate::stream::{self, Shared};

pub use crate::stream::TrackDecoder;

pub mod eq;
pub mod limiter;
#[cfg(any(windows, test))]
pub mod pcm;
pub mod reverb;
pub mod spectrum;
pub mod tempo;
#[cfg(windows)]
mod asio;
#[cfg(windows)]
mod dolby;
#[cfg(any(windows, test))]
mod spatial;
#[cfg(windows)]
pub use spatial::WindowsEndpoint;
#[cfg(windows)]
pub(crate) use spatial::winrt_device_id;
#[cfg(windows)]
mod wasapi;

/// How local audio reaches the sound card on Windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputMode {
    /// System mixer (WASAPI Shared on Windows, CoreAudio on macOS, ALSA/PipeWire on Linux).
    #[default]
    Shared,
    /// Windows WASAPI Exclusive: bypasses the OS mixer and matches the song's sample rate.
    WasapiExclusive,
    /// Direct Steinberg ASIO driver output on Windows (COM, no SDK required).
    Asio,
}

impl OutputMode {
    pub const ALL: [Self; 3] = [Self::Shared, Self::WasapiExclusive, Self::Asio];

    pub fn label(self) -> &'static str {
        match self {
            Self::Shared => "Shared (Windows mixer)",
            Self::WasapiExclusive => "WASAPI Exclusive",
            Self::Asio => "ASIO",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Shared => "Shared",
            Self::WasapiExclusive => "Exclusive",
            Self::Asio => "ASIO",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::WasapiExclusive => "exclusive",
            Self::Asio => "asio",
        }
    }

    pub fn from_key(key: &str) -> Self {
        if cfg!(windows) {
            Self::ALL.into_iter().find(|m| m.key() == key).unwrap_or_default()
        } else {
            Self::Shared
        }
    }

    pub fn is_exclusive(self) -> bool {
        !matches!(self, Self::Shared)
    }
}

/// Initial output preferences handed to the audio thread at startup.
#[derive(Clone, Debug, Default)]
pub struct OutputConfig {
    pub destination: Destination,
    pub mode: OutputMode,
    pub asio_device: Option<String>,
    pub bit_perfect: bool,
    pub lock_volume: bool,
}

/// Live hardware output state reported back to Settings and Now playing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveOutput {
    pub mode: OutputMode,
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// The encoded program carried by the link, if this isn't PCM.
    pub program_channels: Option<u16>,
    pub format_label: String,
    pub buffer_ms: u32,
    pub bit_perfect: bool,
    pub bit_perfect_block: Option<String>,
    pub remote: bool,
    pub fallback_reason: Option<String>,
}

/// Records the main window handle for Windows ASIO driver initialization and control panels.
pub fn set_hwnd(hwnd: isize) {
    #[cfg(windows)]
    asio::set_hwnd(hwnd);
    #[cfg(not(windows))]
    let _ = hwnd;
}

pub struct GaplessMetadata {
    pub song: Option<crate::model::Track>,
    pub stats: stream::Stats,
    pub info: Option<crate::hires::Info>,
}

pub enum AudioCmd {
    /// A decoder is ready for playback generation `generation`; stale generations are dropped.
    /// A decoder started mid-song (`at` > 0) is the seekable kind.
    Start { generation: u64, decoder: TrackDecoder, shared: Arc<Shared>, at: Duration },
    /// Queue the next song's pre-warmed `Tempo` source directly behind `after` for gapless playback.
    QueueNext { after: u64, generation: u64, tempo: Box<tempo::Tempo<TrackDecoder>>, song_ms: Arc<AtomicU64>, shared: Arc<Shared>, fallback_duration_ms: u64, metadata: Box<GaplessMetadata> },
    /// Drop any queued gapless next track that hasn't started yet (queue/settings changed).
    ClearNext,
    /// Internal: the queued gapless track `generation` just started pulling samples.
    GaplessStarted(u64),
    /// A decoder positioned at `at`, replacing the current one; only the latest seek's
    /// lands. `shared` is the source it was built over, so an upgrade that replaced the
    /// stream in between retires the decoder instead of installing it.
    Replace { generation: u64, seek: u64, decoder: TrackDecoder, shared: Arc<Shared>, at: Duration, seekable: bool },
    /// A seek failed before replacing the decoder; release the held output.
    SeekFailed { generation: u64, seek: u64, event: AudioEvent },
    /// Seamlessly upgrade the current stream to hi-res in place: same generation, same
    /// song, a better copy of it. Sent by the backend once an addon answers after
    /// playback already started from YouTube. `seek` is the seek revision the decoder
    /// was positioned against: a seek that landed since rejects the handoff instead of
    /// overriding it. `accepted` hears the engine's answer: `Some(order)` once the new
    /// decoder is committed with a working output — `order` is the commit's identity in
    /// the order the engine took it, so the backend publishes in that order — and
    /// `None` when the output the new format needs wouldn't open, which leaves the
    /// previous stream in place.
    Upgrade { generation: u64, decoder: TrackDecoder, shared: Arc<Shared>, at: Duration, seekable: bool, seek: u64, accepted: Option<tokio::sync::oneshot::Sender<Option<u64>>>, revision: u64, mode: stream::UpgradeMode },
    Pause,
    Resume,
    Stop,
    /// Stop playback and hold the displayed position at `at` (rather than resetting to 0:00).
    HoldAt(Duration),
    /// Another song is on its way: with crossfade on, fade this one out instead of
    /// stopping it, and fade the next one in when it starts.
    Handoff { natural: Option<Blend> },
    Seek(Duration),
    /// A song was asked for: open the device now, while its stream is still on the way.
    Warm,
    /// Seek to where `pos` will have moved on to by the time the seek lands (`pos` was
    /// current at `at`): following someone else's playback (listen together).
    SeekLive { pos: Duration, at: std::time::Instant },
    Volume { value: f32, speaker: Option<u64>, logarithmic: bool },
    LogVolume(bool),
    /// The output device failed (unplugged, headphones disconnected): sent by the
    /// device's error callback so the audio thread reopens one.
    DeviceLost(u64),
    /// Play there: a sound card whenever it's connected (Windows' default otherwise), or
    /// network speakers whenever they're found.
    SetDestination(Destination),
    /// Switch local output mode (Shared, WASAPI Exclusive, ASIO), with optional ASIO driver
    /// and atomic destination change (used when leaving a network speaker straight into ASIO/Exclusive).
    SetOutputMode { mode: OutputMode, asio_device: Option<String>, destination: Option<Destination> },
    /// Bypass EQ, normalization, limiter, crossfade, and speed while in Exclusive/ASIO mode.
    SetBitPerfect(bool),
    /// Lock digital volume at 100% unity gain while in Exclusive/ASIO mode.
    SetLockVolume(bool),
    /// Open the active or selected ASIO driver's native control panel.
    OpenAsioPanel,
    /// Pause at this moment (the sleep timer); None calls it off. Kept here rather than
    /// in the UI, which may not draw a frame while the window is in the tray.
    SleepAt(Option<Instant>),
    SleepExpired(u64),
    /// A setting the players' gain depends on changed (normalization, the slider's curve),
    /// or something's just to be looked at again (the pause fade): sets it afresh, leaving
    /// a speaker's own volume alone.
    Refresh,
    /// Connecting to network speakers (`key`, called `name`) is done, on a thread of its
    /// own so the engine stays responsive meanwhile.
    /// `attempt` is `Output::connecting`'s, so an older one for the same speakers (picked,
    /// then another, then them again) isn't taken for it.
    Connected { attempt: u64, name: String, kind: Kind, session: anyhow::Result<Box<destination::Session>> },
}

/// How the network speakers picked are doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RemoteState {
    /// None picked, or none asked for yet.
    #[default]
    Idle,
    Connecting,
    Playing,
    /// Couldn't connect, or they went: why, for people. The sound card plays meanwhile.
    Failed(String),
}

pub enum AudioEvent {
    Finished { generation: u64 },
    /// A seek landed here, even if the change is small enough to look like clock drift.
    Seeked { generation: u64, at: Duration },
    /// Close enough to the end that the next song should start, to crossfade into it.
    Ending { generation: u64, blend: Blend },
    /// Close enough to the end that the next song's decoder should be staged for gapless handoff.
    PrepareNext { generation: u64 },
    /// The staged gapless track `generation` is now playing seamlessly after the previous one.
    GaplessAdvanced { generation: u64, metadata: Box<GaplessMetadata> },
    /// The song's download failed, so playback stopped at `at` (or a seek to `at`
    /// couldn't be served). Reopening the song there resolves a fresh stream.
    Interrupted { generation: u64, at: Duration, failure: stream::DownloadFailure },
    Error(String),
}

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_ms() -> u64 {
    EPOCH.elapsed().as_millis() as u64
}

#[derive(Default)]
pub struct AudioStatus {
    pub native_dolby: Arc<AtomicBool>,
    /// A cancelled native graph has not confirmed teardown yet; keep every
    /// mixer silent and block replacement output until it does.
    #[cfg(any(windows, test))]
    windows_native_pending: AtomicBool,
    #[cfg(windows)]
    windows_dolby: std::sync::Mutex<Option<dolby::Playing>>,
    #[cfg(windows)]
    windows_endpoint: std::sync::Mutex<spatial::EndpointState>,
    #[cfg(windows)]
    receiver_endpoints: std::sync::Mutex<Vec<String>>,
    #[cfg(windows)]
    receiver_override: AtomicBool,
    /// The listener's speed preference, kept apart from the bit-perfect bypass
    /// so effect checks do not mistake a bypassed tempo for a clear setting.
    #[cfg(windows)]
    speed_pref: AtomicU32,
    #[cfg(all(windows, test))]
    output_epoch: AtomicU64,
    /// Invalidate prepared upgrades when the listener changes format mid-song.
    pub quality_revision: AtomicU64,
    pub position_ms: AtomicU64,
    /// When `position_ms` was sampled (ms since EPOCH), for smooth extrapolation.
    sampled_at: AtomicU64,
    pub duration_ms: AtomicU64,
    /// Updates after a seek lands, including jumps too small to distinguish from clock drift.
    pub seek_revision: AtomicU64,
    pub playing: AtomicBool,
    /// Generation the UI most recently asked for; the engine ignores older decoders.
    pub wanted_gen: AtomicU64,
    /// Generation of the gapless next track currently staged by the UI (0 = none).
    pub staged_gen: AtomicU64,
    /// Generation the engine last started, set once its length is in.
    started_gen: AtomicU64,
    /// The length its stream gave, 0 when it gave none (`duration_ms` then keeps the UI's).
    stream_ms: AtomicU64,
    /// The level and owner must change together when the slider switches outputs.
    volume: std::sync::Mutex<VolumeSlider>,
    /// The `Normalize` level songs are brought to.
    normalize: AtomicU8,
    /// The limiter's on, for songs normalization turns up.
    limit: Arc<AtomicBool>,
    /// The reverb, between the equalizer and the limiter.
    reverb: Arc<reverb::ReverbParams>,
    /// What normalization does to the playing song, in dB (f32 bits); NaN when it does
    /// nothing (off, or YouTube gave no loudness for it).
    norm_db: AtomicU32,
    /// Current normalization gain being applied by the active `Meter` (f32 bits; 0 = unset),
    /// so a gapless next track glides smoothly from the previous song's gain instead of stepping.
    active_norm: AtomicU32,
    /// Smoothed output loudness 0..1 (f32 bits), for audio-reactive visuals.
    level: AtomicU32,
    /// What's playing, analysed into bands for the visualizer to draw (see `spectrum`).
    pub spectrum: spectrum::Spectrum,
    /// How far the output device runs behind the position (its buffer), in ms.
    latency_ms: AtomicU32,
    /// How the network speakers picked are doing, for "Play on" to show.
    remote: std::sync::Mutex<RemoteState>,
    /// Crossfade length in ms; 0 = off.
    crossfade_ms: AtomicU32,
    /// The sleep timer waits for the song's end: nothing runs into the next song (no
    /// crossfade's `Ending`), so it plays out and ends with `Finished`. Anything that would
    /// start the next song early has to check this.
    pub stop_at_end: AtomicBool,
    /// Chain consecutive songs sample-accurately without a gap (Settings › Playback).
    gapless: AtomicBool,
    /// The UI's say that the next song chains gaplessly into this one (the transition
    /// stands aside for the same album's songs): no `Ending` blend preempts the chain,
    /// and `PrepareNext` stages in spite of a mix window.
    chain_next: AtomicBool,
    /// Paused, or on the way there: songs fade to silence, and back up when it's cleared
    /// (see `Meter`).
    hushed: AtomicBool,
    /// How far that fade has turned the playing song down, 0..1 (f32 bits), for a decoder
    /// put in meanwhile (a seek's) to carry on from.
    faded: AtomicU32,
    /// Counts the players pausing outright: a song coming back from that fades in from
    /// silence, whatever its fade had got to (a pause cut short by a stalled download, or
    /// by headphones unplugged).
    silenced: AtomicU32,
    /// Pausing and playing again are instant, with no fade (Settings › Sound).
    instant_pause: AtomicBool,
    /// The pause, play and skip fade's length in ms (the Transition section); 0 (as in a
    /// bare status) stands in for the fifth of a second the fade always was.
    fade_ms: AtomicU32,
    /// Blend skips' fade length in ms; 0 = a skip cuts over.
    skip_fade_ms: AtomicU32,
    /// A song ends where it goes silent for good (Settings › Playback).
    skip_silence: AtomicBool,
    /// The equalizer's settings, applied to everything on its way to the device.
    eq: Arc<eq::EqParams>,
    /// Playback speed, applied to each song as it plays.
    speed: Arc<tempo::Speed>,
    /// DJ-style handoff rather than a straight-line crossfade (see `Ramp`).
    automix: AtomicBool,
    /// Tempo estimate of the playing song in BPM (f32 bits); 0 until one is heard.
    bpm: AtomicU32,
    mix_generation: AtomicU64,
    mix_duration_ms: AtomicU32,
    mix_active: AtomicBool,
    outgoing_position_ms: AtomicU64,
    outgoing_sampled_at: AtomicU64,
    outgoing_playing: AtomicBool,
    /// User preference for bit-perfect mode (effective only in Exclusive/ASIO on local output).
    bit_perfect_pref: AtomicBool,
    /// Lock-free effective bit-perfect state read by `Bridge`, `Meter`, and `norm_db`.
    active_bit_perfect: Arc<AtomicBool>,
    /// True while the primary `Meter` is actively applying a fade-in/out or automix ramp.
    meter_ramping: AtomicBool,
    /// User preference to lock digital volume at 100% in Exclusive/ASIO mode.
    lock_volume_pref: AtomicBool,
    /// Effective volume lock state.
    active_volume_locked: AtomicBool,
    /// True while the output gain is zero, so reverb tails are silenced too.
    master_muted: Arc<AtomicBool>,
    /// Live hardware output details for the UI.
    active_output: std::sync::Mutex<ActiveOutput>,
    /// Streams the live mix may pull, so an exclusive teardown can interrupt a stalled
    /// feeder read without cancelling the download the next output still needs.
    pull_shareds: stream::PullShareds,
}

impl AudioStatus {
    #[cfg(any(windows, target_os = "macos"))]
    fn native_effects_bypassed(&self) -> bool {
        // Windows checks the saved speed preference: bit-perfect (including the
        // receiver's temporary loan) must not hide a changed speed setting.
        #[cfg(windows)]
        let speed_clear = self.speed_pref() == 1.0;
        #[cfg(target_os = "macos")]
        let speed_clear = self.speed() == 1.0;
        let clean = speed_clear && !self.eq.enabled() && !self.reverb.enabled();
        // The blend itself is gated by the active ramp, fade-out and queued track.
        // CrossMix is the default mode, so enablement alone must not disable native playback.
        #[cfg(target_os = "macos")]
        let clean = clean && !self.automix.load(Ordering::Relaxed);
        clean
    }

    #[cfg(windows)]
    pub(super) fn speed_pref(&self) -> f32 {
        let bits = self.speed_pref.load(Ordering::Relaxed);
        if bits == 0 { 1.0 } else { f32::from_bits(bits) }
    }

    #[cfg(any(windows, test))]
    pub(super) fn windows_native_pending(&self) -> bool {
        self.windows_native_pending.load(Ordering::Acquire)
    }

    #[cfg(any(windows, test))]
    pub(super) fn set_windows_native_pending(&self, pending: bool) {
        self.windows_native_pending.store(pending, Ordering::Release);
    }

    /// Notes a stream the mix started pulling, for teardown to interrupt through when a
    /// feeder read stalls on a download block.
    pub fn note_pull_shared(&self, shared: &Arc<stream::Shared>) {
        let mut list = self.pull_shareds.lock().unwrap();
        list.retain(|w| w.upgrade().is_some_and(|s| !Arc::ptr_eq(&s, shared)));
        list.push(Arc::downgrade(shared));
    }

    /// Not connecting to the speakers, nor playing on them, any more: the menu says neither.
    /// Why they failed, if they did, still holds.
    fn remote_gone(&self) {
        let mut remote = self.remote.lock().unwrap();
        if matches!(*remote, RemoteState::Connecting | RemoteState::Playing) {
            *remote = RemoteState::Idle;
        }
    }

    pub fn speed(&self) -> f32 {
        self.speed.get()
    }

    pub fn speed_arc(&self) -> Arc<tempo::Speed> {
        self.speed.clone()
    }

    pub fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms.load(Ordering::Relaxed))
    }

    /// Read the playback position and seek revision as one coherent snapshot: a seek
    /// publishes the position before bumping the revision, so reading the revision
    /// first (with acquire) and re-checking it avoids pairing an old position with
    /// a new revision.
    pub fn position_and_seek_revision(&self) -> (Duration, u64) {
        loop {
            let rev1 = self.seek_revision.load(Ordering::Acquire);
            let pos = Duration::from_millis(self.position_ms.load(Ordering::Acquire));
            let rev2 = self.seek_revision.load(Ordering::Acquire);
            if rev1 == rev2 {
                return (pos, rev1);
            }
        }
    }

    /// Position extrapolated to now while playing, so progress moves smoothly between
    /// the engine's 100 ms updates.
    pub fn position_smooth(&self) -> Duration {
        let pos = self.position_ms.load(Ordering::Relaxed);
        if !self.playing.load(Ordering::Relaxed) {
            return Duration::from_millis(pos);
        }
        let age = now_ms().saturating_sub(self.sampled_at.load(Ordering::Relaxed)).min(250);
        Duration::from_millis(pos + (age as f32 * self.speed()) as u64)
    }

    pub fn outgoing_position(&self) -> Duration {
        let pos = self.outgoing_position_ms.load(Ordering::Relaxed);
        let age = if self.outgoing_playing() { now_ms().saturating_sub(self.outgoing_sampled_at.load(Ordering::Relaxed)).min(250) } else { 0 };
        Duration::from_millis(pos + age)
    }

    pub fn outgoing_playing(&self) -> bool {
        self.outgoing_playing.load(Ordering::Relaxed)
    }

    fn sample_outgoing(&self, pos: Duration, playing: bool) {
        self.outgoing_position_ms.store(pos.as_millis() as u64, Ordering::Relaxed);
        self.outgoing_sampled_at.store(now_ms(), Ordering::Relaxed);
        self.outgoing_playing.store(playing, Ordering::Relaxed);
    }

    pub fn duration(&self) -> Option<Duration> {
        let d = self.duration_ms.load(Ordering::Relaxed);
        (d > 0).then(|| Duration::from_millis(d))
    }

    /// Whether the song asked for as `generation` is playing, not the one before it still
    /// going until the engine gets to the new one.
    pub fn started(&self, generation: u64) -> bool {
        self.started_gen.load(Ordering::Acquire) == generation && self.playing.load(Ordering::Relaxed)
    }

    /// The length the song asked for as `generation` has by its stream, once started.
    pub fn stream_duration(&self, generation: u64) -> Option<Duration> {
        // Read after `started`, so the length is that song's, not the one before.
        if !self.started(generation) {
            return None;
        }
        let d = self.stream_ms.load(Ordering::Relaxed);
        (d > 0).then(|| Duration::from_millis(d))
    }

    /// Automix's handoff window for a song of this length, in seconds: how much of the
    /// end is given to the next song coming in. 0 when Automix is off.
    pub fn mix_secs(&self, length: Option<Duration>) -> f32 {
        if !self.automix.load(Ordering::Relaxed) {
            return 0.0;
        }
        mix_ms(self, length, true) as f32 / 1000.0
    }

    /// The UI's say that the next song chains into this one gaplessly: the boundary
    /// blends nothing, whatever the mode's length would be.
    pub fn chains_next(&self) -> bool {
        self.chain_next.load(Ordering::Relaxed)
    }

    pub fn mix_duration(&self, generation: u64) -> Option<f32> {
        (self.mix_generation.load(Ordering::Acquire) == generation)
            .then(|| self.mix_duration_ms.load(Ordering::Relaxed) as f32 / 1000.0)
    }

    pub fn mixing(&self) -> bool {
        self.mix_active.load(Ordering::Relaxed)
    }

    pub fn bit_perfect(&self) -> bool {
        self.active_bit_perfect.load(Ordering::Relaxed)
    }

    pub fn volume_locked(&self) -> bool {
        self.active_volume_locked.load(Ordering::Relaxed)
    }

    pub fn latency(&self) -> Duration {
        // On the song's clock: more of the song at a faster speed.
        Duration::from_millis(self.latency_ms.load(Ordering::Relaxed) as u64).mul_f32(self.speed())
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    pub fn set_position(&self, ms: u64) {
        self.position_ms.store(ms, Ordering::Relaxed);
        self.sampled_at.store(now_ms(), Ordering::Relaxed);
    }

    /// The position back to what the device has played of `pos` (its buffer not yet heard).
    fn set_heard(&self, pos: Duration) -> Duration {
        let heard = pos.saturating_sub(self.latency());
        self.set_position(heard.as_millis() as u64);
        heard
    }

    /// The players are pausing outright: they come back up from silence.
    fn silence(&self) {
        self.faded.store(1f32.to_bits(), Ordering::Relaxed);
        self.silenced.fetch_add(1, Ordering::Relaxed);
    }
}

/// Sample-counted envelopes; Automix exchanges the lead at 65% of the blend.
#[derive(Clone, Copy)]
enum Ramp {
    In { at: u32, len: u32 },
    /// Down from `from` (a fade-in may have been cut short) to silence, then the source ends.
    Out { from: f32, at: u32, len: u32 },
    MixIn { at: u32, len: u32 },
    /// Same `from` as `Out`: the song may still be easing in when it's mixed out.
    MixOut { from: f32, at: u32, len: u32 },
}

/// A smoothstep from 0 to 1, slow at both ends.
fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

impl Ramp {
    fn gain(self) -> f32 {
        match self {
            Ramp::In { at, len } => at as f32 / len as f32,
            Ramp::Out { from, at, len } => from * (1.0 - at as f32 / len as f32),
            // The two Automix gains are the square roots of a mirrored pair, so their
            // powers sum to one: the level holds through the handoff instead of dipping.
            Ramp::MixIn { at, len } => mix_handoff(at as f32 / len as f32).sqrt(),
            Ramp::MixOut { from, at, len } => from * (1.0 - mix_handoff(at as f32 / len as f32)).sqrt(),
        }
    }
}

/// How far through an Automix handoff the songs are: nothing for its first 30% (the
/// outgoing song keeps the floor), then a smooth swap over the rest.
fn mix_handoff(x: f32) -> f32 {
    smoothstep((x - 0.3) / 0.7)
}

const AUTOMIX_FADE: u32 = 1 << 31;
const FX_MAX_FRAMES: usize = 48_000;

struct MixFx {
    ring: Vec<f32>,
    channels: usize,
    frame: usize,
    channel: usize,
    rate: f32,
    low: [f32; 8],
    body: [f32; 8],
    low_k: f32,
    body_k: f32,
    beat: f32,
    rhythmic: bool,
    bass: f32,
    treble: f32,
    wet: f32,
    flange: f32,
    tail: Option<(f32, bool)>,
    ticks: u64,
}

impl MixFx {
    fn new(rate: u32, channels: u16) -> Option<Self> {
        if channels > 8 {
            return None;
        }
        let frames = ((rate as usize * 3) / 4).clamp(2, FX_MAX_FRAMES);
        Some(Self {
            ring: vec![0.0; frames * channels as usize],
            channels: channels as usize,
            frame: 0,
            channel: 0,
            rate: rate as f32,
            low: [0.0; 8],
            body: [0.0; 8],
            low_k: 1.0 - (-std::f32::consts::TAU * 180.0 / rate as f32).exp(),
            body_k: 1.0 - (-std::f32::consts::TAU * 4000.0 / rate as f32).exp(),
            beat: 0.5 * rate as f32,
            rhythmic: false,
            bass: 1.0,
            treble: 1.0,
            wet: 0.0,
            flange: 0.0,
            tail: None,
            ticks: 0,
        })
    }

    fn begin(&mut self, bpm: f32) {
        self.rhythmic = (70.0..=180.0).contains(&bpm);
        self.beat = self.rate * if self.rhythmic { 60.0 / bpm } else { 0.5 };
        while self.beat > (self.ring.len() / self.channels - 1) as f32 {
            self.beat *= 0.5;
        }
        self.beat = self.beat.max(1.0);
        self.ticks = 0;
    }

    fn tap(&self, delay: f32) -> f32 {
        let frames = self.ring.len() / self.channels;
        let delay = delay.clamp(1.0, (frames - 1) as f32);
        let whole = delay as usize;
        let frac = delay - whole as f32;
        let a = (self.frame + frames - whole) % frames;
        let b = (a + frames - 1) % frames;
        self.ring[a * self.channels + self.channel] * (1.0 - frac) + self.ring[b * self.channels + self.channel] * frac
    }

    fn process(&mut self, input: f32, ramp: Option<Ramp>) -> f32 {
        let c = self.channel;
        self.low[c] += self.low_k * (input - self.low[c]);
        self.body[c] += self.body_k * (input - self.body[c]);
        let blend = match ramp {
            Some(Ramp::MixIn { at, len }) => Some((at as f32 / len as f32, false)),
            Some(Ramp::MixOut { at, len, .. }) => Some((at as f32 / len as f32, true)),
            Some(Ramp::Out { .. }) => self.tail,
            _ => None,
        };
        self.tail = blend;
        let mut result = input;
        let mut history = input;
        if let Some((x, outgoing)) = blend {
            if c == 0 && self.ticks % 32 == 0 {
                let handoff = mix_handoff(x);
                self.bass = if outgoing { 1.0 - 0.85 * smoothstep((x - 0.35) / 0.3) } else { 0.15 + 0.85 * smoothstep((x - 0.58) / 0.25) };
                self.treble = if outgoing { 1.0 - 0.5 * handoff } else { 0.7 + 0.3 * handoff };
                self.wet = if outgoing { 0.4 * smoothstep((x - 0.3) / 0.35) } else { 0.0 };
                // The comb sweeps over two beats, fast enough to hear as a flanger.
                let phase = self.ticks as f32 / (self.beat * 2.0) * std::f32::consts::TAU;
                self.flange = self.rate * (0.0008 + 0.0037 * (0.5 + 0.5 * phase.sin()));
            }
            result = input + (self.bass - 1.0) * self.low[c] + (self.treble - 1.0) * (input - self.body[c]);
            if outgoing {
                // Dry plus two swept combs at an uneven ratio, so the notch family is
                // denser and no frequency sits dead. The right channel's combs sit a
                // quarter of the sweep farther back, which moves the image as they pass.
                let spread = (c as f32) * 0.25 * self.flange;
                let flanged = (input + self.tap(self.flange + spread) + self.tap(self.flange * 0.618 + spread * 0.5)) / 3.0;
                let tail = if self.rhythmic {
                    // A half-beat repeat stutters the last bar under the flanged comb.
                    0.45 * self.tap(self.beat * 0.5) + 0.55 * flanged
                } else {
                    let reverb = (self.tap(self.rate * 0.071) + self.tap(self.rate * 0.113) + self.tap(self.rate * 0.173)) / 3.0;
                    0.4 * reverb + 0.6 * flanged
                };
                history = input * 0.7 + tail * 0.3;
                result = result * (1.0 - self.wet) + tail * self.wet;
            }
        }
        self.ring[self.frame * self.channels + c] = history;
        self.channel += 1;
        if self.channel == self.channels {
            self.channel = 0;
            self.frame = (self.frame + 1) % (self.ring.len() / self.channels);
            self.ticks += 1;
        }
        result
    }

    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.low.fill(0.0);
        self.body.fill(0.0);
        self.frame = 0;
        self.channel = 0;
        self.tail = None;
        self.ticks = 0;
    }
}

/// Pass-through source that tracks loudness (RMS over ~23 ms windows, smoothed) and
/// applies per-song normalization gain and crossfade ramps. `fade_out` is set by the audio
/// thread to the fade-out length in ms (0 = keep playing); a new value restarts it from
/// the current gain. On top of that, it fades to silence while `hushed`, and back up from
/// wherever it got to when that's cleared, so pausing and playing again quickly never jumps.
struct Meter<S> {
    #[cfg(any(windows, target_os = "macos"))]
    native: Option<(Arc<crate::native_atmos::Source>, spectrum::Tap)>,
    inner: S,
    status: Arc<AudioStatus>,
    /// Target normalization gain (f32 bits), applied per-source with a short glide so
    /// gapless loudness changes never step.
    norm: Arc<AtomicU32>,
    cur_norm: f32,
    norm_alpha: f32,
    fade_out: Arc<AtomicU32>,
    seen_out: u32,
    ramp: Option<Ramp>,
    gate: Option<GaplessGate>,
    aborted: bool,
    /// The pause fade's gain and `silenced` as last seen. The fade's length is read from
    /// the status as the glide goes, so the setting can retarget it mid-fade.
    pause: f32,
    instant_step: f32,
    seen_silenced: u32,
    /// Automix's handoff curves rather than the straight-line fade.
    mix: bool,
    acc: f32,
    n: u32,
    smooth: f32,
    tempo: Tempo,
    analysis: Arc<OnceLock<Option<f32>>>,
    analysis_acc: f32,
    fx: Option<MixFx>,
    tail: Option<SeekTail>,
    /// Which channel of its frame the next sample out is.
    phase: usize,
    /// Bit-perfect as last seen by `next`: its edges restart or drop the effect state.
    seen_bp: bool,
}

/// How many windows Automix reads for a beat before it settles for the plain length.
const TEMPO_PASSES: u8 = 4;

/// Rough tempo tracking for Automix's phrase length: the spacing that repeats most in
/// the music's loudness impulses over the last few seconds.
struct Tempo {
    prev: f32,
    hist: [f32; 300],
    count: usize,
    /// The song's tempo is settled; nothing more to analyse in it.
    done: bool,
    /// How many windows have been read without a beat in them.
    passes: u8,
    /// How many ms one loudness reading covers.
    hop_ms: f32,
}

impl Tempo {
    fn new(hop_ms: f32) -> Self {
        Self { prev: 0.0, hist: [0.0; 300], count: 0, done: false, passes: 0, hop_ms }
    }

    // Bounded: a few windows of roughly six seconds each, and it stops the moment one of
    // them answers, whether or not a reliable beat was found in it.
    fn push(&mut self, e: f32) -> Option<f32> {
        if self.done {
            return None;
        }
        let flux = (e - self.prev).max(0.0);
        self.prev = e;
        self.hist[self.count] = flux;
        self.count += 1;
        if self.count < self.hist.len() {
            return None;
        }
        if let Some(bpm) = self.estimate() {
            self.done = true;
            return Some(bpm);
        }
        // An intro that says nothing yet is not a song without a beat: try the next
        // window, and stop while the mix still has time to use the answer.
        self.passes += 1;
        if self.passes >= TEMPO_PASSES {
            self.done = true;
        } else {
            self.hist.fill(0.0);
            self.count = 0;
        }
        None
    }

    fn estimate(&self) -> Option<f32> {
        let n = self.hist.len();
        let mean = self.hist.iter().sum::<f32>() / n as f32;
        let power = self.hist.iter().map(|e| (e - mean).powi(2)).sum::<f32>() / n as f32;
        if power <= 1e-12 {
            return None;
        }
        // Beats of 0.30–1.20 s, with the middle of that range preferred so half- and
        // double-time patterns land on the tempo people would tap.
        let lo = ((0.30 * 1000.0 / self.hop_ms) as usize).max(4);
        let hi = ((1.20 * 1000.0 / self.hop_ms) as usize).min(n / 2);
        let mut best = (0.0f32, 0usize);
        for lag in lo..=hi {
            let c: f32 = (lag..n).map(|i| (self.hist[i] - mean) * (self.hist[i - lag] - mean)).sum::<f32>() / (n - lag) as f32;
            let secs = lag as f32 * self.hop_ms / 1000.0;
            let prior = (-(secs / 0.5).ln().powi(2) / (2.0 * 0.4 * 0.4)).exp();
            let score = c / power * prior;
            if score > best.0 {
                best = (score, lag);
            }
        }
        if best.0 < 0.08 {
            return None;
        }
        let mut bpm = 60_000.0 / (best.1 as f32 * self.hop_ms);
        while bpm < 70.0 {
            bpm *= 2.0;
        }
        while bpm > 180.0 {
            bpm /= 2.0;
        }
        Some(bpm)
    }
}

impl<S: rodio::Source> Meter<S> {
    fn new(inner: S, status: Arc<AudioStatus>, fade_in_ms: u32, fade_out: Arc<AtomicU32>, mix: bool, analysis: Arc<OnceLock<Option<f32>>>) -> Self {
        let hop_ms = 2048.0 / (inner.sample_rate().get() as f32 * inner.channels().get() as f32) * 1000.0;
        let mut tempo = Tempo::new(hop_ms);
        tempo.done = analysis.get().is_some();
        // Effects exist even in Bit-perfect: bypass only skips their processing, so a track
        // that starts bypassed still has them to crossfade with once bypass ends.
        let mut fx = if status.automix.load(Ordering::Relaxed) { MixFx::new(inner.sample_rate().get(), inner.channels().get()) } else { None };
        if let Some(fx) = &mut fx {
            fx.begin(analysis.get().copied().flatten().unwrap_or(0.0));
        }
        // A decoder put in mid-fade (a seek's) carries on from there; while paused, from silence.
        let pause = 1.0 - f32::from_bits(status.faded.load(Ordering::Relaxed));
        let seen_silenced = status.silenced.load(Ordering::Relaxed);
        let seen_bp = status.bit_perfect();
        let mut m = Self {
            #[cfg(any(windows, target_os = "macos"))]
            native: None,
            inner, status, norm: Arc::new(AtomicU32::new(1f32.to_bits())), cur_norm: 1.0, norm_alpha: 1.0,
            fade_out, seen_out: 0, ramp: None, gate: None, aborted: false,
            pause, instant_step: 0.0, seen_silenced, mix, acc: 0.0, n: 0, smooth: 0.0, tempo, analysis, analysis_acc: 0.0, fx, tail: None, phase: 0,
            seen_bp,
        };
        m.instant_step = 1.0 / m.samples(INSTANT_FADE_MS) as f32;
        m.norm_alpha = 1.0 - (-1.0 / m.samples(NORM_GLIDE_TAU_MS) as f32).exp();
        if fade_in_ms > 0 {
            m.ramp = Some(if mix { Ramp::MixIn { at: 0, len: m.samples(fade_in_ms) } } else { Ramp::In { at: 0, len: m.samples(fade_in_ms) } });
        }
        m
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn with_stream(mut self, stream: &Shared) -> Self {
        self.native = stream.native.as_ref().map(|source| {
            let mut tap = self.status.spectrum.attach();
            tap.format(self.inner.sample_rate().get(), self.inner.channels().get());
            (source.clone(), tap)
        });
        self
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn with_stream(self, _: &Shared) -> Self { self }

    fn with_norm(mut self, norm: Arc<AtomicU32>) -> Self {
        self.cur_norm = f32::from_bits(norm.load(Ordering::Relaxed));
        self.norm = norm;
        self
    }

    fn with_gate(mut self, gate: GaplessGate) -> Self {
        self.gate = Some(gate);
        self
    }

    fn samples(&self, ms: u32) -> u32 {
        let per_sec = self.inner.sample_rate().get() as u64 * self.inner.channels().get() as u64;
        (per_sec * ms as u64 / 1000).max(1) as u32
    }

    /// The next sample from `inner`, or from a seek's `SeekTail`.
    fn raw(&mut self) -> Option<f32> {
        let Some(t) = &mut self.tail else { return self.inner.next() };
        let old = t.old[t.at];
        t.at += 1;
        let s = if t.at > t.from {
            let g = (t.at - t.from) as f32 / (t.old.len() - t.from + 1) as f32;
            // The new spot may be the song's last few ms: the old one still fades out.
            self.inner.next().unwrap_or(0.0) * g + old * (1.0 - g)
        } else {
            old
        };
        if t.at == t.old.len() {
            self.tail = None;
        }
        Some(s)
    }
}

impl<S: rodio::Source> Iterator for Meter<S> {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(gate) = self.gate.take() {
            if gate.prev_failed.load(Ordering::Acquire) || self.status.hushed.load(Ordering::Acquire) || self.status.stop_at_end.load(Ordering::Relaxed)
                || self.status.wanted_gen.load(Ordering::Acquire) != gate.after
                || self.status.staged_gen.load(Ordering::Acquire) != gate.generation
                || gate.phase.compare_exchange(STAGED, STARTED, Ordering::AcqRel, Ordering::Acquire).is_err()
            {
                self.aborted = true;
                return None;
            }
            let _ = gate.tx.send(AudioCmd::GaplessStarted(gate.generation));
            // Resync pause and normalization gain with the outgoing song so sample #0 is seamless.
            self.pause = 1.0 - f32::from_bits(self.status.faded.load(Ordering::Relaxed));
            self.seen_silenced = self.status.silenced.load(Ordering::Relaxed);
            self.status.meter_ramping.store(false, Ordering::Relaxed);
            let prev = self.status.active_norm.load(Ordering::Relaxed);
            if prev != 0 {
                self.cur_norm = f32::from_bits(prev);
            }
            self.status.active_norm.store(self.cur_norm.to_bits(), Ordering::Relaxed);
        }
        if self.aborted {
            return None;
        }
        let out = self.fade_out.load(Ordering::Relaxed);
        if out != self.seen_out {
            self.seen_out = out;
            let from = self.ramp.map_or(1.0, Ramp::gain);
            let len = self.samples(out & !AUTOMIX_FADE);
            self.mix = out & AUTOMIX_FADE != 0;
            if self.mix && let Some(fx) = &mut self.fx {
                fx.begin(self.analysis.get().copied().flatten().unwrap_or(0.0));
            }
            self.status.meter_ramping.store(true, Ordering::Relaxed);
            self.ramp = Some(if self.mix { Ramp::MixOut { from, at: 0, len } } else { Ramp::Out { from, at: 0, len } });
        }
        if let Some(Ramp::Out { at, len, .. } | Ramp::MixOut { at, len, .. }) = self.ramp
            && at >= len
        {
            return None;
        }
        let target_norm = f32::from_bits(self.norm.load(Ordering::Relaxed));
        if self.cur_norm != target_norm {
            let diff = target_norm - self.cur_norm;
            self.cur_norm = if diff.abs() < 1e-5 { target_norm } else { self.cur_norm + diff * self.norm_alpha };
        }
        if self.seen_out == 0 {
            self.status.active_norm.store(self.cur_norm.to_bits(), Ordering::Relaxed);
        }
        let mut s = self.raw()? * self.cur_norm;
        if !self.tempo.done {
            self.analysis_acc += s * s;
        }
        let bp = self.status.bit_perfect();
        if bp != self.seen_bp {
            // Entering bypass stops the processing mid-tail; leaving it restarts the
            // effects clean rather than resuming a wet/flange state from before it.
            self.seen_bp = bp;
            if let Some(fx) = &mut self.fx && !bp {
                fx.reset();
                fx.begin(self.analysis.get().copied().flatten().unwrap_or(0.0));
            }
        }
        if let Some(fx) = &mut self.fx && !bp {
            s = fx.process(s, self.ramp);
        }
        if let Some(ramp) = &mut self.ramp {
            s *= ramp.gain();
            match ramp {
                Ramp::In { at, len } | Ramp::MixIn { at, len } => {
                    *at += 1;
                    if *at >= *len {
                        self.ramp = None;
                        if self.seen_out == 0 {
                            self.status.meter_ramping.store(false, Ordering::Relaxed);
                        }
                    }
                }
                Ramp::Out { at, .. } | Ramp::MixOut { at, .. } => *at += 1,
            }
        }
        let silenced = self.status.silenced.load(Ordering::Relaxed);
        if silenced != self.seen_silenced {
            self.seen_silenced = silenced;
            self.pause = 0.0;
        }
        let target = if self.status.hushed.load(Ordering::Relaxed) { 0.0 } else { 1.0 };
        if self.pause != target {
            let step = if self.status.instant_pause.load(Ordering::Relaxed) {
                self.instant_step
            } else {
                1.0 / self.samples(self.status.fade_ms.load(Ordering::Relaxed).max(PAUSE_FADE_MS)) as f32
            };
            self.pause = if target > self.pause { (self.pause + step).min(1.0) } else { (self.pause - step).max(0.0) };
            // Not a song fading out: the playing one is what a new decoder follows.
            if self.seen_out == 0 {
                self.status.faded.store((1.0 - self.pause).to_bits(), Ordering::Relaxed);
            }
        }
        s *= self.pause;
        self.acc += s * s;
        self.n += 1;
        if self.n == 2048 {
            let rms = (self.acc / 2048.0).sqrt();
            // Fast attack, slow release, like a VU meter.
            let k = if rms > self.smooth { 0.6 } else { 0.08 };
            self.smooth += (rms - self.smooth) * k;
            // A song fading out is no longer the one the visuals follow.
            if self.seen_out == 0 {
                self.status.level.store(self.smooth.min(1.0).to_bits(), Ordering::Relaxed);
                if self.status.automix.load(Ordering::Relaxed) && !self.tempo.done {
                    let bpm = self.tempo.push((self.analysis_acc / 2048.0).sqrt());
                    if self.tempo.done {
                        let _ = self.analysis.set(bpm);
                        self.status.bpm.store(bpm.unwrap_or(0.0).to_bits(), Ordering::Relaxed);
                        log::debug!("audio: tempo analysis complete: {bpm:?}");
                    }
                }
            }
            self.acc = 0.0;
            self.analysis_acc = 0.0;
            self.n = 0;
        }
        let channel = self.phase;
        self.phase = (channel + 1) % self.inner.channels().get() as usize;
        // Keep the decoder clock and meter live for immediate stereo fallback.
        // Mute this source only, never a queued track or another mixed sound.
        #[cfg(any(windows, target_os = "macos"))]
        if let Some((source, tap)) = &mut self.native && source.active.load(Ordering::Acquire) {
            // The synchronized downmix is for analysis only.
            if channel == 0 {
                tap.begin();
            }
            tap.push(channel as u16, s * f32::from_bits(source.visual_gain.load(Ordering::Relaxed)));
            return Some(0.0);
        }
        Some(s)
    }
}

impl<S: rodio::Source> rodio::Source for Meter<S> {
    fn current_span_len(&self) -> Option<usize> {
        match &self.tail {
            Some(t) if t.at < t.from => Some(t.from - t.at),
            _ => self.inner.current_span_len(),
        }
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    /// It reads on to the end of the stereo frame it's in first: rodio can seek between left
    /// and right, and the new spot starts on the left. Heard, a few ms more, to crossfade into it.
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let ch = self.inner.channels().get() as usize;
        let pad = (ch - self.phase) % ch;
        // Bit-perfect alters no samples, crossfades included; the alignment prefix stays.
        let n = pad + if self.pause > 0.0 && !self.status.bit_perfect() { self.samples(SEEK_FADE_MS) as usize / ch * ch } else { 0 };
        let old: Vec<f32> = std::iter::from_fn(|| self.raw()).take(n).collect();
        let done = self.inner.try_seek(pos);
        let from = if done.is_ok() { pad.min(old.len()) } else { old.len() };
        self.tail = (!old.is_empty()).then_some(SeekTail { old, at: 0, from });
        // A seek that didn't land leaves the ramps and the RMS windows as they were.
        if done.is_ok() {
            self.ramp = None;
            self.acc = 0.0;
            self.analysis_acc = 0.0;
            self.n = 0;
            if let Some(fx) = &mut self.fx {
                fx.reset();
            }
        }
        done
    }
}

#[derive(Default)]
struct VolumeSlider {
    app: f32,
    speaker: Option<(u64, f32)>,
    logarithmic: bool,
}

impl VolumeSlider {
    fn level(&self) -> f32 {
        self.speaker.map_or(self.app, |(_, level)| level)
    }

    fn edit(&mut self, value: f32, speaker: Option<u64>, logarithmic: bool, active_speaker: Option<u64>) -> bool {
        if let Some(target) = speaker {
            if let Some((generation, level)) = &mut self.speaker
                && *generation == target && active_speaker == Some(target)
            {
                *level = value;
                return true;
            }
        } else {
            self.app = Self::convert(value, logarithmic, self.logarithmic);
        }
        false
    }

    fn set_curve(&mut self, on: bool) {
        self.app = Self::convert(self.app, self.logarithmic, on);
        self.logarithmic = on;
    }

    fn convert(value: f32, from: bool, to: bool) -> f32 {
        match (from, to) {
            (true, false) => value.powi(3),
            (false, true) => value.cbrt(),
            _ => value,
        }
    }
}

#[derive(Clone)]
pub struct AudioHandle {
    tx: Sender<AudioCmd>,
    pub status: Arc<AudioStatus>,
}

impl AudioHandle {
    pub fn send(&self, cmd: AudioCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn volume(&self) -> f32 {
        if self.status.volume_locked() {
            1.0
        } else {
            self.status.volume.lock().unwrap().level()
        }
    }

    pub fn active_output(&self) -> ActiveOutput {
        self.status.active_output.lock().unwrap().clone()
    }

    /// How the network speakers picked are doing.
    pub fn remote_state(&self) -> RemoteState {
        self.status.remote.lock().unwrap().clone()
    }

    /// The app's own volume, to save: not a speaker's, while one's is on the slider.
    pub fn own_volume(&self) -> f32 {
        self.status.volume.lock().unwrap().app
    }

    pub fn set_normalize(&self, level: Normalize) {
        self.status.normalize.store(level as u8, Ordering::Relaxed);
        self.status.limit.store(level != Normalize::Off, Ordering::Relaxed);
        self.send(AudioCmd::Refresh);
    }

    /// How far normalization turns the playing song up (positive) or down, in dB; None
    /// when it leaves it as it is (off, or there's no loudness figure for it).
    pub fn normalization(&self) -> Option<f32> {
        Some(f32::from_bits(self.status.norm_db.load(Ordering::Relaxed))).filter(|d| !d.is_nan())
    }

    /// Switches the slider's curve, moving it so the music stays as loud as it was.
    pub fn set_log_volume(&self, on: bool) {
        self.send(AudioCmd::LogVolume(on));
    }

    pub fn set_crossfade(&self, secs: u32) {
        // A blend turning on overtakes a staged gapless next track; the same length again
        // leaves whatever is under way alone, so a frame's re-sync sends nothing.
        let was = self.status.crossfade_ms.swap(secs * 1000, Ordering::Relaxed);
        if secs > 0 && was == 0 {
            self.send(AudioCmd::ClearNext);
        }
    }

    /// Whether consecutive songs chain sample-accurately without a pause between them.
    pub fn set_gapless(&self, on: bool) {
        self.status.gapless.store(on, Ordering::Relaxed);
        if !on {
            self.send(AudioCmd::ClearNext);
        }
    }

    /// Whether the next song chains gaplessly into the playing one, the transition
    /// standing aside for it (see `AudioStatus::chain_next`).
    pub fn set_chain_next(&self, on: bool) {
        self.status.chain_next.store(on, Ordering::Relaxed);
    }

    /// Whether pausing fades out and playing again fades back in; off, both are instant.
    pub fn set_pause_fade(&self, on: bool) {
        self.status.instant_pause.store(!on, Ordering::Relaxed);
        // Wakes the audio thread: a pause fading out now finishes quickly.
        self.send(AudioCmd::Refresh);
    }

    /// The pause, play and skip fade's length, in seconds (Settings › Playback's Transition
    /// section). Read as the glide goes, so a change retargets a fade under way.
    pub fn set_fade_secs(&self, secs: f32) {
        let ms = (secs * 1000.0) as u32;
        if self.status.fade_ms.swap(ms, Ordering::Relaxed) != ms {
            self.send(AudioCmd::Refresh);
        }
    }

    /// Blend skips' fade length in seconds; 0 = a skip cuts over (the Transition section).
    pub fn set_skip_fade_secs(&self, secs: f32) {
        self.status.skip_fade_ms.store((secs * 1000.0) as u32, Ordering::Relaxed);
    }

    pub fn set_skip_silence(&self, on: bool) {
        self.status.skip_silence.store(on, Ordering::Relaxed);
    }

    /// Takes effect at once, gliding there. `no_clip` turns everything down by the
    /// curve's highest boost, leaving room for it in loud songs.
    pub fn set_eq(&self, on: bool, gains: &eq::Gains, no_clip: bool) {
        self.status.eq.set(on, gains, no_clip);
        #[cfg(windows)]
        if self.status.receiver_override.load(Ordering::Acquire) {
            self.send(AudioCmd::Refresh);
        }
    }

    /// Takes effect at once.
    pub fn set_speed(&self, speed: f32) {
        self.status.speed.set(speed);
        #[cfg(windows)]
        {
            let rounded = (speed.clamp(tempo::MIN_SPEED, tempo::MAX_SPEED) * 1000.0).round() / 1000.0;
            self.status.speed_pref.store(rounded.to_bits(), Ordering::Relaxed);
            if self.status.receiver_override.load(Ordering::Acquire) {
                self.send(AudioCmd::Refresh);
            }
        }
    }

    /// Whether the speed leaves the pitch alone, or takes it along like a record.
    pub fn set_keep_pitch(&self, on: bool) {
        self.status.speed.set_keep_pitch(on);
    }

    /// The reverb's amount, 0 (off) to 100, and its room. Takes effect at once, gliding
    /// there.
    pub fn set_reverb(&self, amount: u8, room: reverb::RoomSize) {
        self.status.reverb.set(amount, room);
        #[cfg(windows)]
        if self.status.receiver_override.load(Ordering::Acquire) {
            self.send(AudioCmd::Refresh);
        }
    }

    /// Automix's handoff shape for the crossfade (see `Ramp::MixIn`).
    pub fn set_automix(&self, on: bool) {
        self.status.automix.store(on, Ordering::Relaxed);
    }

    pub fn set_volume(&self, v: f32) {
        if self.status.volume_locked() {
            return;
        }
        let slider = self.status.volume.lock().unwrap();
        self.send(AudioCmd::Volume { value: v, speaker: slider.speaker.map(|(generation, _)| generation), logarithmic: slider.logarithmic });
    }

    pub fn set_output_mode(&self, mode: OutputMode, asio_device: Option<String>) {
        self.send(AudioCmd::SetOutputMode { mode, asio_device, destination: None });
    }

    pub fn set_output(&self, destination: Destination, mode: OutputMode, asio_device: Option<String>) {
        self.send(AudioCmd::SetOutputMode { mode, asio_device, destination: Some(destination) });
    }

    pub fn set_bit_perfect(&self, on: bool) {
        self.send(AudioCmd::SetBitPerfect(on));
    }

    pub fn set_lock_volume(&self, on: bool) {
        self.send(AudioCmd::SetLockVolume(on));
    }

    /// Remembers which display endpoints the listener explicitly allowed to
    /// take direct DD+ passthrough. Ordinary playback stays on shared PCM.
    #[cfg(windows)]
    pub fn set_receiver_endpoints(&self, ids: Vec<String>) {
        if self.status.set_receiver_endpoints(ids) {
            self.send(AudioCmd::Refresh);
        }
    }

    pub fn open_asio_panel(&self) {
        self.send(AudioCmd::OpenAsioPanel);
    }
}

/// A seek that needs a new decoder built over the stream buffer (off the audio thread).
struct SeekJob {
    shared: Arc<Shared>,
    pos: Duration,
    /// For a live seek (a jam): the host position and when it was, to catch up after the build.
    live: Option<(Duration, std::time::Instant)>,
    generation: u64,
    seek: u64,
}

/// Build a decoder for `j` (it may wait for the download) and hand it to the audio thread.
/// `pending`: the seek asked for since, if any.
fn build_seek(mut j: SeekJob, pending: &std::sync::Mutex<Option<SeekJob>>, tx: &Sender<AudioCmd>) {
    let seekable = !j.pos.is_zero();
    let decoder = stream::decoder(j.shared.clone(), seekable);
    // That may have waited a long time (the download, the index). A seek in the same song
    // asked for meanwhile takes this decoder, which can go anywhere, rather than have it
    // dropped as stale and another built.
    if seekable && decoder.is_ok() {
        let mut next = pending.lock().unwrap();
        if next.as_ref().is_some_and(|n| n.generation == j.generation && !n.pos.is_zero()) {
            j = next.take().unwrap();
        }
    }
    let SeekJob { shared, pos, live, generation, seek } = j;
    let res = decoder.map_err(|e| e.to_string()).and_then(|mut d| {
        // Building it may have waited for the download: catch up.
        let pos = live.map_or(pos, |(p, at)| p + at.elapsed());
        if seekable {
            rodio::Source::try_seek(&mut d, pos).map_err(|e| e.to_string())?;
        }
        Ok((d, pos))
    });
    match res {
        Ok((decoder, pos)) => {
            let _ = tx.send(AudioCmd::Replace { generation, seek, decoder, shared: shared.clone(), at: pos, seekable });
        }
        Err(e) => {
            let event = match shared.failure() {
                Some(failure) => AudioEvent::Interrupted { generation, at: pos, failure },
                None => AudioEvent::Error(format!("Seek failed: {e}")),
            };
            let _ = tx.send(AudioCmd::SeekFailed { generation, seek, event });
        }
    }
}

/// A song fading out under the next one, kept until it's silent.
struct Fading {
    player: Player,
    /// Where the fading song is up to, on its own clock (see `Tempo`).
    song_ms: Arc<AtomicU64>,
    shared: Option<Arc<Shared>>,
    norm: Arc<AtomicU32>,
    out: Arc<AtomicU32>,
    handoff: Option<HandoffFade>,
    /// The song ended on its own rather than being skipped: this handoff gets the whole
    /// musical phrase.
    natural: bool,
}

enum HandoffFade {
    /// The outgoing song stays at full volume until the next decoder is ready.
    Waiting { since: Instant, left: Option<Duration>, blend: Blend },
    /// Already cutting the outgoing song; ease the incoming song in if it overlaps.
    TimedOut,
}

#[derive(Clone, Copy)]
pub struct Blend {
    pub ms: u32,
    pub automix: bool,
}

type SourceSlot<S> = Arc<std::sync::Mutex<Option<S>>>;

/// Rodio owns this entry until the preceding song ends. The command thread can
/// take its decoder back until the mixer first pulls it.
struct PendingSource<S> {
    slot: SourceSlot<S>,
    inner: Option<S>,
    rate: rodio::SampleRate,
    channels: rodio::ChannelCount,
    span: Option<usize>,
    duration: Option<Duration>,
}

impl<S: rodio::Source> PendingSource<S> {
    fn new(source: S) -> Self {
        Self { rate: source.sample_rate(), channels: source.channels(), span: source.current_span_len(),
            duration: source.total_duration(), slot: Arc::new(std::sync::Mutex::new(Some(source))), inner: None }
    }
}

impl<S: rodio::Source> Iterator for PendingSource<S> {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        if self.inner.is_none() { self.inner = self.slot.lock().unwrap().take(); }
        self.inner.as_mut()?.next()
    }
}

impl<S: rodio::Source> rodio::Source for PendingSource<S> {
    fn channels(&self) -> rodio::ChannelCount { self.inner.as_ref().map_or(self.channels, rodio::Source::channels) }
    fn sample_rate(&self) -> rodio::SampleRate { self.inner.as_ref().map_or(self.rate, rodio::Source::sample_rate) }
    fn total_duration(&self) -> Option<Duration> { self.duration }
    fn current_span_len(&self) -> Option<usize> { self.inner.as_ref().map_or(self.span, rodio::Source::current_span_len) }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        if let Some(source) = self.inner.as_mut() { source.try_seek(pos) }
        else if let Some(source) = self.slot.lock().unwrap().as_mut() { source.try_seek(pos) }
        else { Ok(()) }
    }
}

#[derive(Clone, Copy)]
struct TrackSpec {
    rate: u32,
    channels: u16,
    bits: Option<u32>,
    lossless: bool,
    atmos: bool,
    downmixed: bool,
}

impl TrackSpec {
    fn from_decoder(shared: &Shared, decoder: &TrackDecoder) -> Self {
        let rate = rodio::Source::sample_rate(decoder).get();
        let channels = rodio::Source::channels(decoder).get();
        let src = decoder.source_spec(shared);
        Self {
            rate,
            channels,
            bits: src.bit_depth,
            lossless: src.lossless,
            atmos: src.atmos,
            downmixed: src.downmixed,
        }
    }
}

/// A song queued right behind the playing one in `player` for gapless handoff.
struct Queued {
    source: SourceSlot<Meter<tempo::Tempo<TrackDecoder>>>,
    metadata: Box<GaplessMetadata>,
    generation: u64,
    spec: TrackSpec,
    shared: Arc<Shared>,
    fallback_duration_ms: u64,
    fade_out: Arc<AtomicU32>,
    song_ms: Arc<AtomicU64>,
    norm: Arc<AtomicU32>,
    phase: Arc<AtomicU8>,
}

/// How far before a song ends to open and queue the next song's decoder for gapless playback.
const GAPLESS_STAGE_BEFORE: Duration = Duration::from_secs(10);

impl Fading {
    /// Once the wait expires, a long fade would overlap a late decoder at full gain.
    fn expire_wait(&mut self, now: Instant) {
        // A manual skip can't lean on the automix wait: a failed playback request never
        // brings the next decoder, and nothing but the wait's expiry ends the old song.
        // A natural Automix handoff is at the song's end, so waiting on is its own bound.
        if matches!(self.handoff, Some(HandoffFade::Waiting { since, blend, .. })
            if (!blend.automix || !self.natural) && now.duration_since(since) >= HANDOFF_WAIT)
        {
            self.out.store(QUICK_FADE_MS, Ordering::Relaxed);
            self.handoff = Some(HandoffFade::TimedOut);
            log::debug!("audio: next song not ready, fading out over {QUICK_FADE_MS} ms");
        }
    }

    /// Match the incoming fade to the outgoing one while the old song is still playing.
    fn start(&mut self, now: Instant) -> Option<Blend> {
        self.expire_wait(now);
        let HandoffFade::Waiting { since, left, mut blend } = self.handoff.take()? else {
            return Some(Blend { ms: QUICK_FADE_MS, automix: false });
        };
        let left = left.map(|left| left.saturating_sub(now.duration_since(since)));
        blend.ms = blend.ms.min(left.map_or(u32::MAX, |l| l.as_millis() as u32)).max(QUICK_FADE_MS);
        self.out.store(blend.ms | if blend.automix { AUTOMIX_FADE } else { 0 }, Ordering::Relaxed);
        Some(blend)
    }
}

impl Drop for Fading {
    fn drop(&mut self) {
        if let Some(s) = &self.shared {
            s.cancel();
        }
    }
}

/// Fade-outs shorter than this would click: a crossfade cut short by another skip, or
/// one too close to the end of the song.
const QUICK_FADE_MS: u32 = 40;

/// How long pausing fades out, and resuming fades back in, like foobar2000 and Spotify:
/// short enough not to hold anything up, long enough not to sound cut off.
const PAUSE_FADE_MS: u32 = 200;

/// With the fade off (Settings › Sound), pausing and playing again still ramp, this
/// briefly: too short to hear, but cutting off at full volume would click.
const INSTANT_FADE_MS: u32 = 5;

/// Time constant for smoothing normalization gain changes across gapless transitions
/// (or when toggling normalization mid-song), preventing an audible step click.
const NORM_GLIDE_TAU_MS: u32 = 5;

/// How long a seek crossfades from where it was to where it's going. Cutting from one
/// spot straight to another clicks; this is too short to hear as a fade, and nothing waits for it.
const SEEK_FADE_MS: u32 = 10;

/// What a seek in place read from the old spot before it went (`at` of them played): the
/// first `from` as they are (the rest of a stereo frame, so the new spot starts on its left
/// channel), the rest crossfaded into the new spot. All as they are if the seek failed.
struct SeekTail {
    old: Vec<f32>,
    at: usize,
    from: usize,
}

/// One-shot gate checked on sample #0 of a queued gapless track: aborts cleanly if
/// cancelled, pausing, or the previous download failed; otherwise signals handoff.
const STAGED: u8 = 0;
const STARTED: u8 = 1;
const CANCELLED: u8 = 2;

struct GaplessGate {
    after: u64,
    generation: u64,
    phase: Arc<AtomicU8>,
    prev_failed: Arc<AtomicBool>,
    tx: Sender<AudioCmd>,
}

/// How long after a pause the players really pause: once the fade has gone through the
/// device's buffer. The fade's length is the Transition section's, or the fifth of a
/// second it always was when nothing has set one.
fn pause_after(fade_ms: u32) -> Duration {
    Duration::from_millis(fade_ms as u64 + 60)
}

/// When a pause due at `pause_at` really pauses the players: with the fade turned off
/// on the way (`instant`), once the rest of it has gone the quick way.
fn pause_due(pause_at: Option<Instant>, instant: bool, now: Instant) -> Option<Instant> {
    match instant {
        true => pause_at.map(|at| at.min(now + pause_after(INSTANT_FADE_MS))),
        false => pause_at,
    }
}

/// The current gain is the fraction of a full fade still to play at the new rate.
fn retarget_pause(now: Instant, fade_ms: u32, faded: f32) -> Instant {
    now + pause_after((fade_ms as f32 * (1.0 - faded).clamp(0.0, 1.0)).ceil() as u32)
}

/// How long before the sleep timer pauses the music starts turning down, so it fades
/// away instead of stopping in the middle of a bar.
const SLEEP_FADE: Duration = Duration::from_secs(60);

/// The sleep timer's minutes, running in the audio thread.
#[derive(Clone, Copy, Debug)]
struct SleepTimer {
    at: Instant,
    /// `SLEEP_FADE`, or what's left when set if that's less, so a short timer starts loud.
    fade: Duration,
}

impl SleepTimer {
    fn new(at: Instant, now: Instant) -> Self {
        Self { at, fade: SLEEP_FADE.min(at.saturating_duration_since(now)) }
    }

    /// The players' share of the volume at `now`: full until the fade, then down to nothing
    /// when it pauses. Cubic, like the logarithmic slider, so it sounds like an even fade and
    /// doesn't stay loud for most of it.
    fn gain(&self, now: Instant) -> f32 {
        let left = self.at.saturating_duration_since(now);
        if left >= self.fade {
            return 1.0;
        }
        (left.as_secs_f32() / self.fade.as_secs_f32()).powi(3)
    }
}

/// What the sleep timer leaves of the volume. `hush` is set once the timer has gone off,
/// until the players have paused, so the music doesn't come back up during the pause's own
/// fade; after that, playing again is at full volume.
fn sleep_gain(sleep: Option<SleepTimer>, hush: bool, paused: bool, now: Instant) -> f32 {
    match sleep {
        Some(t) => t.gain(now),
        None if hush && !paused => 0.0,
        None => 1.0,
    }
}

/// How long the volume takes to come all the way back up when the timer is called off.
const SLEEP_RISE: Duration = Duration::from_millis(300);

/// How long a song keeps playing at full volume for the next one to load before it
/// fades out anyway.
const HANDOFF_WAIT: Duration = Duration::from_secs(3);

#[allow(clippy::too_many_arguments)]
fn check_bit_perfect(
    bp_bypass: bool,
    stream_open: bool,
    want_lossless: bool,
    want_atmos: bool,
    want_downmixed: bool,
    want_rate: u32,
    want_channels: u16,
    want_bits: Option<u32>,
    mixer_rate: u32,
    mixer_channels: u16,
    hw_rate: u32,
    hw_channels: u16,
    hw_precision_bits: u32,
    player_gain: f32,
    sleep_vol: f32,
    has_fading: bool,
    mixing: bool,
    meter_ramping: bool,
    settling: bool,
    active_norm_bits: u32,
    hushed: bool,
    faded_bits: u32,
) -> Result<(), &'static str> {
    if !bp_bypass {
        return Err("DSP active");
    }
    if !stream_open || hw_rate == 0 || hw_channels == 0 || want_rate == 0 || want_channels == 0 {
        return Err("idle");
    }
    if want_atmos {
        return Err("Dolby Atmos downmix");
    }
    if want_downmixed {
        return Err("channel/format conversion");
    }
    if !want_lossless {
        return Err("lossy source");
    }
    let Some(src_bits) = want_bits.filter(|&b| b > 0) else {
        return Err("unknown source bit depth");
    };
    if src_bits > 24 {
        return Err("32-bit > 24-bit engine");
    }
    if mixer_rate != want_rate || hw_rate != want_rate {
        return Err("rate mismatch");
    }
    if mixer_channels != want_channels || hw_channels != want_channels {
        return Err("channel mismatch");
    }
    if hw_precision_bits < src_bits {
        return Err("bit-depth truncated");
    }
    if sleep_vol != 1.0 {
        return Err("sleep fade active");
    }
    if player_gain != 1.0 {
        return Err("volume < 100%");
    }
    if hushed || f32::from_bits(faded_bits) != 0.0 {
        return Err("paused / fading");
    }
    if has_fading || mixing || meter_ramping || settling || f32::from_bits(active_norm_bits) != 1.0 {
        return Err("fading / settling");
    }
    Ok(())
}

fn slider_unity(slider: &VolumeSlider) -> bool {
    slider.app >= 0.999_999
}

/// A retiring native graph may still be audible on its old endpoint; keep
/// every mixer silent until its owning worker confirms teardown.
fn native_pending(status: &AudioStatus) -> bool {
    #[cfg(any(windows, test))]
    { status.windows_native_pending() }
    #[cfg(not(any(windows, test)))]
    { let _ = status; false }
}

/// The command loop's base wait: the sleep timer's rise, playing position
/// updates, a retiring native graph's teardown check, or idle.
fn command_timeout(sleep_rise: bool, playing: bool, native_pending: bool) -> Duration {
    if sleep_rise {
        Duration::from_millis(10)
    } else if playing {
        Duration::from_millis(100)
    } else if native_pending {
        Duration::from_millis(50)
    } else {
        Duration::from_secs(3600)
    }
}

/// The players' share of the volume: the slider's, or nothing (full) while network
/// speakers play or volume is locked at 100% for bit-perfect output.
fn bar_gain(status: &AudioStatus, output: &Output) -> f32 {
    if output.remote.is_some() || status.volume_locked() {
        return 1.0;
    }
    let slider = status.volume.lock().unwrap();
    if slider_unity(&slider) {
        1.0
    } else if slider.logarithmic {
        slider.app.powi(3)
    } else {
        slider.app
    }
}

/// A resume can open another output before the loop's usual slider handoff runs.
fn resume_players(output: &mut Output, status: &AudioStatus, player: &Player, fading: &[Fading], sleep_vol: f32) {
    output.sync_slider(status);
    let gain = bar_gain(status, output) * sleep_vol;
    status.master_muted.store(gain <= 0.0 || native_pending(status), Ordering::Relaxed);
    for p in std::iter::once(player).chain(fading.iter().map(|f| &f.player)) {
        p.set_volume(gain);
        p.play();
    }
}

/// Automix counts its mix in bars of four beats: eight bars normally, sixteen on a song
/// long enough to hold them, and never more than 32 — nor longer than this, or than a
/// third of the song.
const AUTOMIX_BARS: f32 = 8.0;
const AUTOMIX_BARS_LONG: f32 = 16.0;
const AUTOMIX_MAX_BARS: f32 = 32.0;
const AUTOMIX_MAX_MS: u32 = 45_000;
const AUTOMIX_MIN_MS: u32 = 4_000;

/// How long the mix runs, in ms. Automix works it out from the bars and the tempo it
/// hears in the outgoing song; a plain crossfade uses its setting.
fn mix_ms(status: &AudioStatus, length: Option<Duration>, automix: bool) -> u32 {
    if status.active_bit_perfect.load(Ordering::Relaxed) {
        return 0;
    }
    let crossfade = status.crossfade_ms.load(Ordering::Relaxed);
    if !automix {
        return crossfade;
    }
    let bpm = f32::from_bits(status.bpm.load(Ordering::Relaxed));
    if !(40.0..=240.0).contains(&bpm) {
        // Nothing to count bars with yet: the crossfade length stands in.
        return crossfade;
    }
    let bars = if length.is_some_and(|d| d >= Duration::from_secs(240)) { AUTOMIX_BARS_LONG } else { AUTOMIX_BARS };
    let ms = (bars.min(AUTOMIX_MAX_BARS) * 4.0 * 60_000.0 / bpm) as u32;
    let ms = ms.clamp(AUTOMIX_MIN_MS, AUTOMIX_MAX_MS);
    // A short song saves room for its own mix: a third of it at most.
    length.map_or(ms, |d| ms.min((d.as_millis() as u32 / 3).max(QUICK_FADE_MS)))
}

/// The level volume normalization brings songs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Normalize {
    Off,
    /// -11 LUFS, like Spotify's Loud: 3 dB above Normal, for noisy places.
    Loud,
    /// YouTube's (and Spotify's) -14 LUFS.
    #[default]
    Normal,
    /// -19 LUFS, like Spotify's Quiet: more songs line up without being turned up.
    Quiet,
}

impl Normalize {
    pub const ALL: [Self; 4] = [Self::Off, Self::Loud, Self::Normal, Self::Quiet];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => tr!("ui-off"),
            Self::Loud => tr!("ui-loud"),
            Self::Normal => tr!("ui-normal"),
            Self::Quiet => tr!("ui-quiet"),
        }
    }

    /// As saved: "1" and "0" are what the on/off switch saved before.
    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "0",
            Self::Loud => "loud",
            Self::Normal => "1",
            Self::Quiet => "quiet",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL.into_iter().find(|l| l.key() == key).unwrap_or_default()
    }

    fn from_u8(v: u8) -> Self {
        Self::ALL.get(v as usize).copied().unwrap_or(Self::Off)
    }

    /// The level, in dB from YouTube's -14 LUFS target.
    fn offset_db(self) -> f32 {
        match self {
            Self::Loud => 3.0,
            Self::Off | Self::Normal => 0.0,
            Self::Quiet => -5.0,
        }
    }
}

/// The most normalization turns a quiet song up. Past this the limiter would be holding
/// it down all the time, which flattens it.
const MAX_BOOST_DB: f32 = 6.0;

/// What volume normalization does to a song, in dB, from the listener's
/// preference alone (ignoring the bit-perfect bypass): None when normalization
/// is off or the song has no loudness figure.
fn user_norm_db(status: &AudioStatus, shared: Option<&Shared>) -> Option<f32> {
    let level = Normalize::from_u8(status.normalize.load(Ordering::Relaxed));
    if level == Normalize::Off {
        return None;
    }
    Some((level.offset_db() - shared?.loudness_db?).min(MAX_BOOST_DB))
}

#[cfg(windows)]
fn user_norm_gain(status: &AudioStatus, shared: Option<&Shared>) -> f32 {
    user_norm_db(status, shared).map_or(1.0, |db| 10f32.powf(db / 20.0))
}

/// What volume normalization does to a song, in dB: brings it from the loudness YouTube
/// measured to the level picked, turning loud songs down and quiet ones up (up to
/// `MAX_BOOST_DB`; the limiter keeps their peaks from clipping). None when it leaves it
/// as it is: off, no loudness figure, or bit-perfect bypassing DSP.
fn norm_db(status: &AudioStatus, shared: Option<&Shared>) -> Option<f32> {
    if status.active_bit_perfect.load(Ordering::Relaxed) {
        return None;
    }
    user_norm_db(status, shared)
}

fn norm_gain(status: &AudioStatus, shared: Option<&Shared>) -> f32 {
    norm_db(status, shared).map_or(1.0, |db| 10f32.powf(db / 20.0))
}

/// Keeps what normalization does to the playing song, for the UI to show.
fn show_norm(status: &AudioStatus, shared: Option<&Shared>) {
    status.norm_db.store(norm_db(status, shared).unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
}

/// The output device. Players play into a mixer of our own that the device pulls
/// from, so when the device goes away (Bluetooth headphones disconnecting) or the
/// default changes (them reconnecting), a new one carries on from the same samples
/// without touching the players or the songs in them.
fn shared_format_label(fmt: rodio::cpal::SampleFormat) -> String {
    match fmt {
        rodio::cpal::SampleFormat::I16 => "16-bit".into(),
        rodio::cpal::SampleFormat::I24 => "24-bit".into(),
        rodio::cpal::SampleFormat::I32 => "32-bit".into(),
        rodio::cpal::SampleFormat::F32 => "32-bit float".into(),
        rodio::cpal::SampleFormat::F64 => "64-bit float".into(),
        other => format!("{other:?}"),
    }
}

fn cpal_device_name(device: &rodio::cpal::Device) -> String {
    device
        .description()
        .ok()
        .map(|desc| desc.extended().next().unwrap_or(desc.name()).to_owned())
        .unwrap_or_else(|| tr!("settings-system-default").to_owned())
}

/// CoreAudio can stop requesting samples without reporting a device loss,
/// even when the default device has the same ID after wake.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct PullWatch {
    progress: Arc<AtomicU64>,
    observed: Option<(u64, Instant)>,
}

#[cfg(target_os = "macos")]
impl PullWatch {
    fn stalled(&mut self, now: Instant) -> bool {
        let progress = self.progress.load(Ordering::Relaxed);
        // An odd count means the callback is still inside the mixer, e.g.
        // waiting on a network read. Closing that stream could block on it.
        if progress % 2 == 1 {
            self.observed = None;
        } else if let Some((last, since)) = self.observed && last == progress {
            return now.saturating_duration_since(since) >= 2 * DEVICE_CHECK;
        } else {
            self.observed = Some((progress, now));
        }
        false
    }
}

struct Output {
    mixer: Mixer,
    /// Sample rate and channels `mixer` currently runs at.
    mixer_rate: u32,
    mixer_channels: u16,
    /// Current track's native format (used by WASAPI Exclusive and ASIO).
    want_rate: u32,
    want_channels: u16,
    want_bits: Option<u32>,
    want_lossless: bool,
    want_atmos: bool,
    want_downmixed: bool,
    /// Our mixer's output while no device has it; the device's `Bridge` holds it.
    slot: Arc<std::sync::Mutex<Option<MixerSource>>>,
    sink: Option<MixerDeviceSink>,
    #[cfg(target_os = "macos")]
    pulls: PullWatch,
    #[cfg(windows)]
    exclusive: Option<wasapi::Stream>,
    #[cfg(windows)]
    asio: Option<asio::Stream>,
    /// The network speakers playing, in place of `sink`.
    remote: Option<destination::Stream>,
    /// The network speakers being connected to (`Destination::key`): a sound card playing
    /// meanwhile goes on till they're ready.
    /// Each attempt has its own number (`AudioCmd::Connected`'s).
    connecting: Option<(String, u64)>,
    /// The last handshake started, till it's back. Still theirs if the speakers are picked
    /// again meanwhile (another picked, then them): a second one would find them busy with it.
    handshake: Option<(String, u64)>,
    attempt: u64,
    /// A decoder is being built; no speaker should take samples until it lands.
    seeking: bool,
    /// Whether to try the network speakers picked. Off once they failed or hung up, so the
    /// check for a new device doesn't keep taking them back (from another device playing
    /// on them); on again when the music's asked for.
    remote_retry: bool,
    /// What went wrong with the network speakers or exclusive fallback, for the UI to show.
    notice: Option<String>,
    /// The level the speaker playing said it was at, for the slider to take on.
    speaker_level: Option<f32>,
    /// The device in use (cpal's id, `"asio:{clsid}"`, or the speakers' `Destination::key`),
    /// to notice the default changing.
    device: Option<String>,
    /// Where the user picked; Windows' default stands in while it's not there.
    destination: Destination,
    mode: OutputMode,
    asio_device: Option<String>,
    active_device_name: String,
    active_rate: u32,
    active_channels: u16,
    active_format: String,
    fallback_reason: Option<String>,
    /// Set by the device's error callback.
    lost: Arc<AtomicBool>,
    generation: u64,
    checked: Instant,
    #[cfg(windows)]
    config_dirty: bool,
}

/// How many channels to open an output device with, given what it defaults to: stereo at
/// most, since the system mixer spreads that across a surround device's speakers.
fn output_channels(default: u16) -> u16 {
    default.min(2)
}

impl Output {
    /// Doesn't open the device: the first song does. Also whether there's one to open.
    fn with_config(config: OutputConfig) -> (Self, bool) {
        let mode = if cfg!(windows) { config.mode } else { OutputMode::Shared };
        // Mix at the device's own format, so the usual case needs no conversion.
        let device = target(card(&config.destination));
        #[cfg(windows)]
        let has_asio = !asio::drivers().is_empty();
        #[cfg(not(windows))]
        let has_asio = false;
        let found = match mode {
            OutputMode::Asio => has_asio || device.is_some(),
            OutputMode::Shared | OutputMode::WasapiExclusive => device.is_some(),
        };
        let dev_config = device.and_then(|d| d.default_output_config().ok());
        let channels = dev_config.as_ref().and_then(|c| std::num::NonZero::new(output_channels(c.channels()))).unwrap_or(std::num::NonZero::new(2).unwrap());
        let rate = dev_config.as_ref().and_then(|c| std::num::NonZero::new(c.sample_rate())).unwrap_or(std::num::NonZero::new(48_000).unwrap());
        let (mixer, source) = rodio::mixer::mixer(channels, rate);
        let lost = Arc::new(AtomicBool::new(false));
        if config.destination.is_remote() {
            destination::discover();
        }
        let output = Self {
            mixer,
            mixer_rate: rate.get(),
            mixer_channels: channels.get(),
            want_rate: rate.get(),
            want_channels: channels.get(),
            want_bits: None,
            want_lossless: false,
            want_atmos: false,
            want_downmixed: false,
            slot: Arc::new(std::sync::Mutex::new(Some(source))),
            sink: None,
            #[cfg(target_os = "macos")]
            pulls: PullWatch::default(),
            #[cfg(windows)]
            exclusive: None,
            #[cfg(windows)]
            asio: None,
            remote: None,
            connecting: None,
            handshake: None,
            attempt: 0,
            seeking: false,
            remote_retry: true,
            notice: None,
            speaker_level: None,
            device: None,
            destination: config.destination,
            mode,
            asio_device: config.asio_device,
            active_device_name: String::new(),
            active_rate: 0,
            active_channels: 0,
            active_format: String::new(),
            fallback_reason: None,
            lost,
            generation: 0,
            checked: Instant::now(),
            #[cfg(windows)]
            config_dirty: false,
        };
        (output, found)
    }

    #[allow(dead_code)]
    fn new(destination: Destination) -> (Self, bool) {
        Self::with_config(OutputConfig { destination, ..Default::default() })
    }

    #[cfg(test)]
    fn for_test(mixer: Mixer, slot: Arc<std::sync::Mutex<Option<MixerSource>>>) -> Self {
        Self {
            mixer,
            mixer_rate: 48_000,
            mixer_channels: 2,
            want_rate: 48_000,
            want_channels: 2,
            want_bits: None,
            want_lossless: false,
            want_atmos: false,
            want_downmixed: false,
            slot,
            sink: None,
            #[cfg(target_os = "macos")]
            pulls: PullWatch::default(),
            #[cfg(windows)]
            exclusive: None,
            #[cfg(windows)]
            asio: None,
            remote: None,
            connecting: None,
            handshake: None,
            attempt: 0,
            seeking: false,
            remote_retry: true,
            notice: None,
            speaker_level: None,
            device: None,
            destination: Destination::default(),
            mode: OutputMode::Shared,
            asio_device: None,
            active_device_name: String::new(),
            active_rate: 0,
            active_channels: 0,
            active_format: String::new(),
            fallback_reason: None,
            lost: Default::default(),
            generation: 0,
            checked: Instant::now(),
            #[cfg(windows)]
            config_dirty: false,
        }
    }

    /// Whether a device (or speaker) has the mixer, or a speaker's about to.
    fn is_open(&self) -> bool {
        self.pulled() || self.connecting.is_some()
    }

    fn has_local_stream(&self) -> bool {
        #[cfg(windows)]
        {
            self.sink.is_some() || self.exclusive.is_some() || self.asio.is_some()
        }
        #[cfg(not(windows))]
        {
            self.sink.is_some()
        }
    }

    /// Whether something's taking the mixer's samples, so what's done to a player happens.
    fn pulled(&self) -> bool {
        self.has_local_stream() || self.remote.is_some()
    }

    fn has_exclusive_stream(&self) -> bool {
        #[cfg(windows)]
        {
            self.exclusive.is_some() || self.asio.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn exclusive_armed_or_active(&self) -> bool {
        if self.remote.is_some() || self.sink.is_some() {
            return false;
        }
        #[cfg(windows)]
        if self.exclusive.is_some() || self.asio.is_some() {
            return true;
        }
        self.mode.is_exclusive()
    }

    fn idle_device_label(&self) -> String {
        if self.mode == OutputMode::Asio {
            #[cfg(windows)]
            {
                let list = asio::drivers();
                if let Some(picked) = self.asio_device.as_deref()
                    && let Some(found) = list.iter().find(|d| d.id == picked)
                {
                    return found.name.clone();
                }
                return list.into_iter().next().map_or_else(|| "No ASIO driver".to_owned(), |d| d.name);
            }
        }
        match target(card(&self.destination)) {
            Some(d) => cpal_device_name(&d),
            None => "No output device".to_owned(),
        }
    }

    fn sync_mode_flags(&self, status: &AudioStatus) -> bool {
        self.sync_mode_flags_live(status, false, 1.0, false)
    }

    fn sync_mode_flags_live(&self, status: &AudioStatus, has_fading: bool, sleep_vol: f32, settling: bool) -> bool {
        #[cfg(windows)]
        let receiver = status.receiver_override.load(Ordering::Acquire)
            && self.remote.is_none()
            && self.asio.is_none()
            && !self.destination.is_remote()
            && matches!(self.mode, OutputMode::Shared | OutputMode::WasapiExclusive)
            && (self.sink.is_some() || self.exclusive.is_some())
            && status.receiver_route(self.device.as_deref());
        #[cfg(not(windows))]
        let receiver = false;
        let allow = self.exclusive_armed_or_active() || receiver;
        let bp = allow && (status.bit_perfect_pref.load(Ordering::Relaxed) || receiver);
        let locked = allow && (status.lock_volume_pref.load(Ordering::Relaxed) || receiver);
        status.active_bit_perfect.store(bp, Ordering::Relaxed);
        status.active_volume_locked.store(locked, Ordering::Relaxed);
        status.speed.set_bypass(bp);

        #[allow(unused_variables)]
        let check_hw = |hw_rate: u32, hw_channels: u16, hw_precision_bits: u32| -> Result<(), &'static str> {
            check_bit_perfect(
                bp,
                true,
                self.want_lossless,
                self.want_atmos,
                self.want_downmixed,
                self.want_rate,
                self.want_channels,
                self.want_bits,
                self.mixer_rate,
                self.mixer_channels,
                hw_rate,
                hw_channels,
                hw_precision_bits,
                bar_gain(status, self),
                sleep_vol,
                has_fading,
                status.mixing(),
                status.meter_ramping.load(Ordering::Relaxed),
                settling,
                status.active_norm.load(Ordering::Relaxed),
                status.hushed.load(Ordering::Relaxed),
                status.faded.load(Ordering::Relaxed),
            )
        };

        let buf_ms = status.latency_ms.load(Ordering::Relaxed);
        let info = if self.remote.is_some() {
            ActiveOutput {
                mode: OutputMode::Shared,
                device_name: self.active_device_name.clone(),
                sample_rate: self.active_rate,
                channels: self.active_channels,
                program_channels: None,
                format_label: self.active_format.clone(),
                buffer_ms: 0,
                bit_perfect: false,
                bit_perfect_block: None,
                remote: true,
                fallback_reason: None,
            }
        } else if self.sink.is_some() {
            ActiveOutput {
                mode: OutputMode::Shared,
                device_name: self.active_device_name.clone(),
                sample_rate: self.active_rate,
                channels: self.active_channels,
                program_channels: None,
                format_label: self.active_format.clone(),
                buffer_ms: buf_ms,
                bit_perfect: false,
                bit_perfect_block: None,
                remote: false,
                fallback_reason: self.fallback_reason.clone(),
            }
        } else {
            // An installed exclusive or ASIO stream reports itself; only a truly idle
            // output resolves the label, whose ASIO registry walk and default-endpoint
            // probe have no business running on every status refresh while playing.
            #[allow(unused_mut)]
            let mut active = None;
            #[cfg(windows)]
            if let Some(s) = &self.exclusive && s.encoded_end().is_none() {
                let res = check_hw(s.info.rate, s.info.channels, s.info.format.precision_bits());
                let encoded = s.encoded.is_some();
                active = Some(ActiveOutput {
                    mode: OutputMode::WasapiExclusive,
                    device_name: self.active_device_name.clone(),
                    sample_rate: s.info.rate,
                    channels: s.info.channels,
                    program_channels: encoded.then_some(crate::native_atmos::DDPLUS_CHANNELS),
                    format_label: if encoded { "IEC 61937 DD+".to_owned() } else { s.info.format.label().to_owned() },
                    buffer_ms: buf_ms,
                    bit_perfect: if encoded { s.rendered_periods() > 0 } else { res.is_ok() },
                    bit_perfect_block: if encoded { None } else { res.err().map(str::to_owned) },
                    remote: false,
                    fallback_reason: None,
                });
            } else if let Some(s) = &self.asio {
                let res = check_hw(s.info.rate, s.info.channels, s.info.min_precision_bits);
                active = Some(ActiveOutput {
                    mode: OutputMode::Asio,
                    device_name: s.info.device_name.clone(),
                    sample_rate: s.info.rate,
                    channels: s.info.channels,
                    program_channels: None,
                    format_label: s.info.format.label().to_owned(),
                    buffer_ms: buf_ms,
                    bit_perfect: res.is_ok(),
                    bit_perfect_block: res.err().map(str::to_owned),
                    remote: false,
                    fallback_reason: None,
                });
            }
            active.unwrap_or_else(|| ActiveOutput {
                mode: self.mode,
                device_name: self.idle_device_label(),
                sample_rate: 0,
                channels: 0,
                program_channels: None,
                format_label: String::new(),
                buffer_ms: 0,
                bit_perfect: false,
                bit_perfect_block: None,
                remote: false,
                fallback_reason: self.fallback_reason.clone(),
            })
        };
        let mut active = status.active_output.lock().unwrap();
        let changed = *active != info;
        if changed {
            *active = info;
        }
        changed
    }

    fn close_local(&mut self) {
        self.sink = None;
        #[cfg(windows)]
        {
            self.exclusive = None;
            self.asio = None;
        }
    }

    /// Lets go of the device or speaker. A handshake still going is forgotten: its session
    /// is dropped when it comes.
    fn close(&mut self) {
        self.close_local();
        self.remote = None;
        self.connecting = None;
        self.retire_reporter();
    }

    /// Whether the speakers in use pause themselves: see `destination::Stream::pauses`.
    fn pauses(&self) -> bool {
        self.remote.as_ref().is_some_and(destination::Stream::pauses)
    }

    /// Drops buffered hardware/speaker audio on pause, seek, or track skip so changes
    /// are heard without waiting out the queued ring buffer.
    fn flush(&self) {
        if let Some(a) = &self.remote {
            a.flush();
        }
        #[cfg(windows)]
        {
            if let Some(e) = &self.exclusive {
                e.flush();
            }
            if let Some(a) = &self.asio {
                a.flush();
            }
        }
    }

    fn seek_hold(&mut self, hold: bool) {
        if self.seeking != hold {
            self.seeking = hold;
            if let Some(a) = &self.remote {
                a.seek_hold(hold);
            }
        }
    }

    /// The network speakers picked, if they're all on the network and worth trying: what
    /// to call them, and the way to play them together.
    fn remote_target(&self) -> Option<(String, Kind, Vec<destination::Receiver>)> {
        let Destination::Remote { kind, members } = &self.destination else { return None };
        let found = destination::find_all(members).filter(|_| self.remote_retry)?;
        // The way picked, while they all still have it; otherwise the best they share.
        let kind = Some(*kind).filter(|&k| destination::all_have(&found, k)).or_else(|| destination::shared_kind(&found))?;
        Some((self.destination.key(), kind, found))
    }

    /// Our mixer's output, back from the device that had it. A stream that failed on its
    /// own hands it back as its thread exits, which can be just after it reported the error.
    fn take_source(&self) -> Option<MixerSource> {
        let waited = Instant::now();
        loop {
            if let Some(source) = self.slot.lock().unwrap().take() {
                return Some(source);
            }
            if waited.elapsed() > Duration::from_secs(1) {
                log::warn!("audio: mixer still held by the old device");
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn retire_reporter(&mut self) {
        self.generation += 1;
        self.lost = Arc::new(AtomicBool::new(false));
    }

    /// Sends `DeviceLost` once, when the device (or speaker) in use goes.
    fn reporter(&self, tx: Sender<AudioCmd>) -> impl Fn() + Clone + Send + 'static {
        let lost = self.lost.clone();
        let generation = self.generation;
        move || {
            if !lost.swap(true, Ordering::Relaxed) {
                let _ = tx.send(AudioCmd::DeviceLost(generation));
            }
        }
    }

    /// Connecting to the speakers came back (`AudioCmd::Connected`): plays through them, or
    /// says why not (in `notice`) and returns false, for the sound card to stand in.
    fn connected(&mut self, name: &str, kind: Kind, session: anyhow::Result<Box<destination::Session>>, tx: Sender<AudioCmd>, status: &AudioStatus) -> bool {
        let installed = session.and_then(|session| {
            // The sound card that played meanwhile gives the mixer back.
            self.close_local();
            self.retire_reporter();
            // Failing from here, the sound card stands in, and isn't left to try them again
            // (and fail again) at once: `open` would otherwise connect anew.
            let source = self.take_source().ok_or_else(|| anyhow::anyhow!("the audio wasn't handed over")).inspect_err(|_| self.remote_retry = false)?;
            status.active_bit_perfect.store(false, Ordering::Relaxed);
            status.active_volume_locked.store(false, Ordering::Relaxed);
            status.speed.set_bypass(false);
            let bridge = Bridge::new(source, self.slot.clone(), status);
            if native_pending(status) {
                status.master_muted.store(true, Ordering::Release);
            }
            let volume = session.volume();
            let stream = (*session).play(bridge, self.seeking, self.reporter(tx))?;
            Ok((stream, volume))
        });
        match installed {
            Ok((stream, volume)) => {
                self.speaker_level = volume;
                status.latency_ms.store(kind.latency().as_millis() as u32 + limiter::LOOKAHEAD_MS, Ordering::Relaxed);
                log::info!("audio: playing on {} speaker {name:?}", kind.label());
                *status.remote.lock().unwrap() = RemoteState::Playing;
                self.active_device_name = name.to_owned();
                self.active_rate = self.mixer_rate;
                self.active_channels = self.mixer_channels;
                self.active_format.clear();
                self.fallback_reason = None;
                self.remote = Some(stream);
                self.sync_mode_flags(status);
                true
            }
            Err(e) => {
                log::warn!("audio: {} speaker {name:?}: {e:#}", kind.label());
                self.remote_retry = false;
                let reason = destination::describe(kind, &e);
                self.notice = Some(format!("Couldn't play on {name}: {reason}"));
                *status.remote.lock().unwrap() = RemoteState::Failed(reason);
                false
            }
        }
    }

    /// The slider follows the installed speaker; the app's own level stays separate.
    fn sync_slider(&mut self, status: &AudioStatus) -> bool {
        let active = self.remote.as_ref().map(|_| self.generation);
        let mut slider = status.volume.lock().unwrap();
        if active == slider.speaker.map(|(generation, _)| generation) {
            return false;
        }
        slider.speaker = active.map(|generation| (generation, self.speaker_level.take().unwrap_or(slider.app)));
        true
    }

    fn open_shared(&mut self, tx: Sender<AudioCmd>, status: &AudioStatus) -> bool {
        if native_pending(status) {
            status.master_muted.store(true, Ordering::Release);
        }
        #[cfg(windows)]
        {
            status.receiver_override.store(false, Ordering::Release);
            self.config_dirty = false;
        }
        self.close();
        self.device = None;
        status.remote_gone();
        let report = self.reporter(tx);
        // One that plays on is only logged, and not each time: a buffer can come late many
        // times a second.
        let mut glitch: Option<(Instant, u32)> = None;
        let Some(device) = target(card(&self.destination)) else {
            self.sync_mode_flags(status);
            return false;
        };
        let id = device_id(&device);
        let name = cpal_device_name(&device);
        let on_error = move |e: rodio::cpal::Error| {
            if stream_ended(e.kind()) {
                log::warn!("audio: output device error: {e}");
                report();
                return;
            }
            match &mut glitch {
                Some((logged, more)) if logged.elapsed() < GLITCH_LOG_EVERY => *more += 1,
                _ => {
                    let more = glitch.map_or(0, |(_, more)| more);
                    log::warn!("audio: output device glitch, playing on: {e} ({more} more since the last one logged)");
                    glitch = Some((Instant::now(), 0));
                }
            }
        };
        // A device that defaults to more than two channels (a headset's virtual surround
        // output, say) is opened as stereo: the system mixer spreads it across the speakers
        // (#498). If that doesn't open, the device's own format does.
        let default_channels = device.default_output_config().map(|c| c.channels()).unwrap_or(2);
        let wanted = output_channels(default_channels);
        let capped = wanted != default_channels;
        let stereo_sink = if capped {
            std::num::NonZero::new(wanted)
                .and_then(|n| DeviceSinkBuilder::from_device(device.clone()).ok().map(|b| b.with_channels(n)))
                .and_then(|b| b.with_error_callback(on_error.clone()).open_sink_or_fallback().ok())
                .filter(|s| s.config().channel_count().get() == wanted)
        } else {
            None
        };
        if stereo_sink.is_some() {
            log::info!("audio: {default_channels}-channel output device opened as stereo");
        }
        let opened = match stereo_sink {
            Some(s) => Ok(s),
            None => DeviceSinkBuilder::from_device(device).and_then(|b| b.with_error_callback(on_error).open_sink_or_fallback()),
        };
        let sink = match opened {
            Ok(s) => s,
            Err(e) => {
                log::warn!("audio: couldn't open the output device: {e}");
                // A picked device failing isn't the default's (but the default standing in
                // for a picked device that's gone is).
                forget_stand_in(id.as_deref().filter(|&i| card(&self.destination) != Some(i)));
                self.sync_mode_flags(status);
                return false;
            }
        };
        // A stream that failed on its own hands the mixer back as its thread exits,
        // which can be just after it reported the error.
        let Some(source) = self.take_source() else {
            self.sync_mode_flags(status);
            return false;
        };
        // The shared callback can run as soon as the bridge is attached,
        // before device recovery has restored the saved player volume.
        #[cfg(windows)]
        if status.volume_locked() || native_pending(status) {
            status.master_muted.store(true, Ordering::Release);
        }
        status.active_bit_perfect.store(false, Ordering::Relaxed);
        status.active_volume_locked.store(false, Ordering::Relaxed);
        status.speed.set_bypass(false);
        let mut sink = sink;
        sink.log_on_drop(false);
        let bridge = Bridge::new(source, self.slot.clone(), status);
        #[cfg(target_os = "macos")]
        {
            self.pulls = PullWatch { progress: bridge.progress.clone(), observed: None };
        }
        sink.mixer().add(bridge);
        // The position counts samples handed to the device; it plays them a buffer later
        // (rodio asks for ~50 ms), plus the shared-mode device period (~10 ms) and the
        // limiter's lookahead.
        let rate = sink.config().sample_rate().get().max(1);
        let channels = sink.config().channel_count().get();
        let format_label = shared_format_label(sink.config().sample_format());
        let buffer_ms = match sink.config().buffer_size() {
            rodio::cpal::BufferSize::Fixed(n) => *n as u64 * 1000 / rate as u64,
            rodio::cpal::BufferSize::Default => 0,
        };
        status.latency_ms.store((buffer_ms + 10) as u32 + limiter::LOOKAHEAD_MS, Ordering::Relaxed);
        log::info!("audio: output device {:?} at {} Hz", id, rate);
        self.active_device_name = name;
        self.active_rate = rate;
        self.active_channels = channels;
        self.active_format = format_label;
        self.sink = Some(sink);
        self.device = id;
        self.sync_mode_flags(status);
        true
    }

    #[cfg(windows)]
    fn open_exclusive_or_asio(
        &mut self,
        tx: Sender<AudioCmd>,
        status: &AudioStatus,
        exact_mixer_only: bool,
    ) -> Result<(), String> {
        if native_pending(status) {
            status.master_muted.store(true, Ordering::Release);
        }
        let ask_rate = if exact_mixer_only { self.mixer_rate } else { self.want_rate.max(8_000) };
        let ask_channels = if exact_mixer_only { self.mixer_channels } else { self.want_channels.max(1) };
        let ask_bits = self.want_bits;

        #[cfg(windows)]
        {
            status.receiver_override.store(false, Ordering::Release);
            self.config_dirty = false;
        }
        self.close();
        self.device = None;
        status.remote_gone();
        let report = self.reporter(tx);

        match self.mode {
            OutputMode::WasapiExclusive => {
                let pending = wasapi::prepare(card(&self.destination), ask_rate, ask_channels, ask_bits, report, Some(status.pull_shareds.clone()))
                    .map_err(|e| format!("{e:#}"))?;
                if exact_mixer_only && (pending.info.rate != self.mixer_rate || pending.info.channels != self.mixer_channels) {
                    let rate = pending.info.rate;
                    pending.abort();
                    return Err(format!("device requires {rate} Hz while current stream runs at {} Hz", self.mixer_rate));
                }
                let needs_rebuild = self.mixer_rate != pending.info.rate || self.mixer_channels != pending.info.channels;
                let mut staged_mixer = None;
                let (source, slot) = if needs_rebuild {
                    let ch = std::num::NonZero::new(pending.info.channels.max(1)).unwrap();
                    let r = std::num::NonZero::new(pending.info.rate.max(1)).unwrap();
                    let (mixer, source) = rodio::mixer::mixer(ch, r);
                    let slot = Arc::new(std::sync::Mutex::new(None));
                    staged_mixer = Some((mixer, r.get(), ch.get(), slot.clone()));
                    (source, slot)
                } else {
                    let Some(source) = self.take_source() else {
                        pending.abort();
                        return Err("mixer still held by the previous device".into());
                    };
                    (source, self.slot.clone())
                };
                let bp = status.bit_perfect_pref.load(Ordering::Relaxed);
                status.active_bit_perfect.store(bp, Ordering::Relaxed);
                let dev_id = (!pending.info.device_id.is_empty()).then(|| pending.info.device_id.clone());
                let dev_name = dev_id
                    .as_deref()
                    .and_then(|id| target(Some(id)).map(|d| cpal_device_name(&d)))
                    .or_else(|| target(card(&self.destination)).map(|d| cpal_device_name(&d)))
                    .unwrap_or_else(|| "Default audio device".to_owned());
                let buf_ms = pending.info.buffer_ms;
                let ring_ms = pending.info.ring_ms;
                let stream = pending
                    .start(Bridge::new(source, slot, status))
                    .map_err(|e| format!("{e:#}"))?;
                // The new router is installed only after the hardware starts, so a
                // refused start leaves the playing Player and meter reachable for
                // the Shared fallback.
                if let Some((mixer, rate, channels, slot)) = staged_mixer {
                    self.mixer = mixer;
                    self.mixer_rate = rate;
                    self.mixer_channels = channels;
                    self.slot = slot;
                }
                log::info!(
                    "audio: WASAPI exclusive {:?} at {} Hz, {} ch, {} ({} ms buf, {} ms ring)",
                    dev_id,
                    stream.info.rate,
                    stream.info.channels,
                    stream.info.format.label(),
                    buf_ms,
                    ring_ms,
                );
                self.active_device_name = dev_name;
                self.active_rate = stream.info.rate;
                self.active_channels = stream.info.channels;
                self.active_format = stream.info.format.label().to_owned();
                self.fallback_reason = None;
                self.device = dev_id;
                self.exclusive = Some(stream);
                status.latency_ms.store(buf_ms + ring_ms + if bp { 0 } else { limiter::LOOKAHEAD_MS }, Ordering::Relaxed);
                self.sync_mode_flags(status);
                Ok(())
            }
            OutputMode::Asio => {
                let pending = asio::prepare(self.asio_device.as_deref(), ask_rate, ask_channels, report, Some(status.pull_shareds.clone()))
                    .map_err(|e| format!("{e:#}"))?;
                if exact_mixer_only && (pending.info.rate != self.mixer_rate || pending.info.channels != self.mixer_channels) {
                    let rate = pending.info.rate;
                    pending.abort();
                    return Err(format!("ASIO driver runs at {rate} Hz while current stream runs at {} Hz", self.mixer_rate));
                }
                let needs_rebuild = self.mixer_rate != pending.info.rate || self.mixer_channels != pending.info.channels;
                let mut staged_mixer = None;
                let (source, slot) = if needs_rebuild {
                    let ch = std::num::NonZero::new(pending.info.channels.max(1)).unwrap();
                    let r = std::num::NonZero::new(pending.info.rate.max(1)).unwrap();
                    let (mixer, source) = rodio::mixer::mixer(ch, r);
                    let slot = Arc::new(std::sync::Mutex::new(None));
                    staged_mixer = Some((mixer, r.get(), ch.get(), slot.clone()));
                    (source, slot)
                } else {
                    let Some(source) = self.take_source() else {
                        pending.abort();
                        return Err("mixer still held by the previous device".into());
                    };
                    (source, self.slot.clone())
                };
                let bp = status.bit_perfect_pref.load(Ordering::Relaxed);
                status.active_bit_perfect.store(bp, Ordering::Relaxed);
                let lat_ms = pending.info.latency_ms + pending.info.ring_ms;
                let dev_id = pending.info.device_id.clone();
                let stream = pending
                    .start(Bridge::new(source, slot, status))
                    .map_err(|e| format!("{e:#}"))?;
                if let Some((mixer, rate, channels, slot)) = staged_mixer {
                    self.mixer = mixer;
                    self.mixer_rate = rate;
                    self.mixer_channels = channels;
                    self.slot = slot;
                }
                log::info!(
                    "audio: ASIO {:?} ({}) at {} Hz, {} ch, {} ({} frames)",
                    stream.info.device_name,
                    dev_id,
                    stream.info.rate,
                    stream.info.channels,
                    stream.info.format.label(),
                    stream.info.buffer_frames,
                );
                self.active_device_name = stream.info.device_name.clone();
                self.active_rate = stream.info.rate;
                self.active_channels = stream.info.channels;
                self.active_format = stream.info.format.label().to_owned();
                self.fallback_reason = None;
                self.device = Some(dev_id);
                self.asio = Some(stream);
                status.latency_ms.store(lat_ms + if bp { 0 } else { limiter::LOOKAHEAD_MS }, Ordering::Relaxed);
                self.sync_mode_flags(status);
                Ok(())
            }
            OutputMode::Shared => unreachable!(),
        }
    }

    fn set_track_format(&mut self, spec: TrackSpec) {
        // The raw rate, not the 8 kHz floor the negotiate path applies for itself, so a
        // sub-floor source can't read as "negotiated at its own rate" and pass
        // bit-perfect's rate check on hardware that never ran at it.
        self.want_rate = spec.rate;
        self.want_channels = spec.channels.max(1);
        self.want_bits = spec.bits;
        self.want_lossless = spec.lossless;
        self.want_atmos = spec.atmos;
        self.want_downmixed = spec.downmixed;
    }

    fn matches_exclusive_track(&self, spec: TrackSpec) -> bool {
        let rate = spec.rate;
        let channels = spec.channels.max(1);
        if self.want_rate != rate || self.want_channels != channels || self.want_bits != spec.bits {
            return false;
        }
        #[cfg(windows)]
        {
            match self.mode {
                OutputMode::WasapiExclusive => self.exclusive.is_some() && !self.encoded(),
                OutputMode::Asio => self.asio.is_some(),
                OutputMode::Shared => false,
            }
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Opens or switches hardware output to match `spec` on local Exclusive/ASIO,
    /// rebuilding the internal mixer when the hardware clock changes.
    fn open_for_track(
        &mut self,
        tx: Sender<AudioCmd>,
        status: &AudioStatus,
        rebind: Option<(&mut Player, &mut Vec<Fading>)>,
        spec: TrackSpec,
    ) -> bool {
        #[cfg(windows)]
        let same_track = self.matches_exclusive_track(spec);
        #[cfg(windows)]
        status.receiver_override.store(false, Ordering::Release);
        self.set_track_format(spec);

        if self.remote_target().is_some() || !self.mode.is_exclusive() {
            if !self.is_open() || self.default_changed() {
                return self.open(tx, status);
            }
            return true;
        }

        #[cfg(windows)]
        {
            if same_track && !self.default_changed() {
                self.checked = Instant::now();
                return true;
            }
            self.checked = Instant::now();
            let previous = (self.mixer_rate, self.mixer_channels);
            match self.open_exclusive_or_asio(tx.clone(), status, false) {
                Ok(()) => {
                    // Start and Replace can switch immediately. An Upgrade must
                    // keep the previous player until the backend accepts it.
                    if previous != (self.mixer_rate, self.mixer_channels)
                        && let Some((player, fading)) = rebind
                    {
                        fading.clear();
                        let fresh = Player::connect_new(&self.mixer);
                        fresh.set_volume(player.volume());
                        if player.is_paused() {
                            fresh.pause();
                        }
                        *player = fresh;
                    }
                    return true;
                }
                Err(reason) => {
                    let first_fallback = self.fallback_reason.as_deref() != Some(reason.as_str());
                    log::warn!("audio: {} unavailable ({reason}); falling back to Shared", self.mode.label());
                    self.fallback_reason = Some(reason.clone());
                    if first_fallback {
                        self.notice = Some(format!("{} unavailable ({reason}); playing in Shared mode", self.mode.label()));
                    }
                    return self.open_shared(tx, status);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = rebind;
            if !self.is_open() || self.default_changed() {
                return self.open(tx, status);
            }
            true
        }
    }

    /// Opens the picked device, or the default one. False if there's none to open.
    fn open(&mut self, tx: Sender<AudioCmd>, status: &AudioStatus) -> bool {
        self.checked = Instant::now();
        if native_pending(status) {
            status.master_muted.store(true, Ordering::Release);
        }
        #[cfg(windows)]
        {
            status.receiver_override.store(false, Ordering::Release);
            self.config_dirty = false;
        }
        // Connecting to speakers takes a while (seconds, for an AirPlay 2 one's clock), so
        // it goes on elsewhere and comes back as `AudioCmd::Connected`. Failing, the sound
        // card stands in, as for one unplugged.
        if let Some((key, kind, members)) = self.remote_target() {
            if self.connecting.as_ref().is_some_and(|(k, _)| *k == key) {
                return true;
            }
            // A sound card playing goes on till the speakers are ready (`connected`).
            if self.remote.take().is_some() {
                self.retire_reporter();
            }
            self.device = Some(key.clone());
            *status.remote.lock().unwrap() = RemoteState::Connecting;
            if let Some(going) = self.handshake.clone().filter(|(k, _)| *k == key) {
                self.connecting = Some(going);
                return true;
            }
            self.attempt += 1;
            let attempt = self.attempt;
            self.connecting = Some((key.clone(), attempt));
            self.handshake = Some((key, attempt));
            let back = tx.clone();
            let spawned = std::thread::Builder::new().name("speaker-connect".into()).spawn(move || {
                let name = members.iter().map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ");
                let session = destination::Session::connect(kind, &members).map(Box::new);
                let _ = back.send(AudioCmd::Connected { attempt, name, kind, session });
            });
            if let Err(e) = spawned {
                log::warn!("audio: couldn't start connecting to {}: {e}", kind.label());
                self.connecting = None;
                self.handshake = None;
                self.remote_retry = false;
                *status.remote.lock().unwrap() = RemoteState::Failed(destination::describe(kind, &e.into()));
            } else {
                return true;
            }
        }
        #[cfg(windows)]
        if self.mode.is_exclusive() {
            match self.open_exclusive_or_asio(tx.clone(), status, true) {
                Ok(()) => return true,
                Err(reason) => {
                    let first_fallback = self.fallback_reason.as_deref() != Some(reason.as_str());
                    log::warn!("audio: {} unavailable ({reason}); falling back to Shared", self.mode.label());
                    self.fallback_reason = Some(reason.clone());
                    if first_fallback {
                        self.notice = Some(format!("{} unavailable ({reason}); playing in Shared mode", self.mode.label()));
                    }
                    return self.open_shared(tx, status);
                }
            }
        }
        self.fallback_reason = None;
        self.open_shared(tx, status)
    }

    fn needs_refresh(&mut self, playing: bool, now: Instant) -> bool {
        #[cfg(target_os = "macos")]
        let watch = playing && !self.seeking && self.sink.is_some() && self.connecting.is_none() && self.remote.is_none();
        #[cfg(target_os = "macos")]
        if !watch {
            self.pulls.observed = None;
        }
        if !playing || now.saturating_duration_since(self.checked) < DEVICE_CHECK || self.lost.load(Ordering::Relaxed) {
            return false;
        }
        if !self.is_open() || self.default_changed() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if watch && self.pulls.stalled(now) {
            log::warn!("audio: CoreAudio stopped pulling samples; reopening output");
            return true;
        }
        false
    }

    /// Whether the device to play through (the picked one if it's connected, else the
    /// default) differs from the one in use.
    fn default_changed(&mut self) -> bool {
        self.checked = Instant::now();
        #[cfg(windows)]
        if self.config_dirty && self.remote.is_none() && !self.destination.is_remote() {
            return true;
        }
        // Speakers playing stay till they hang up (`DeviceLost`, which pauses): mDNS
        // forgetting them for a while isn't them going.
        if self.remote.is_some() && self.device.as_ref() == Some(&self.destination.key()) {
            return false;
        }
        if let Some((key, ..)) = self.remote_target() {
            return key != *self.device.as_deref().unwrap_or("");
        }
        #[cfg(windows)]
        if let Some(s) = &self.asio {
            let _ = s;
            let want = self.asio_device.clone().or_else(|| asio::drivers().into_iter().next().map(|d| d.id));
            return want.as_deref().is_some_and(|w| !device_id_matches(Some(w), self.device.as_deref()));
        }
        // Only follow default device changes for Shared or WASAPI Exclusive (not while in
        // ASIO-failed fallback unless a physical endpoint switch happens in Shared).
        let want = target(card(&self.destination)).and_then(|d| device_id(&d));
        want.as_deref().is_some_and(|w| !device_id_matches(Some(w), self.device.as_deref()))
    }
}

fn device_id_matches(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => if cfg!(windows) { x.eq_ignore_ascii_case(y) } else { x == y },
        _ => false,
    }
}

/// Quieter than this (about -60 dBFS) is silence, for `silent_tail`.
const SILENT_LEVEL: f32 = 0.001;
/// How long silence lasts before the rest of the song is skipped.
const SILENT_FOR: Duration = Duration::from_secs(3);

/// Whether the song has been silent for `SILENT_FOR` of its own time (so a stalled
/// download doesn't count), in its second half: a quiet intro or a pause mid-song isn't
/// an ending. `quiet_from` keeps where the silence began.
fn silent_tail(quiet_from: &mut Option<Duration>, level: f32, pos: Duration, length: Option<Duration>) -> bool {
    if level >= SILENT_LEVEL || length.is_none_or(|d| pos * 2 < d) {
        *quiet_from = None;
        return false;
    }
    pos.saturating_sub(*quiet_from.get_or_insert(pos)) >= SILENT_FOR
}

/// Empties the player without waiting on the device. rodio's `clear` waits for the device
/// to skip what's in it, which never happens while the device is let go (a song paused that
/// long), nor while a device that's gone still looks open (until `DeviceLost` arrives): a new
/// player instead, at the same volume and paused, as `clear` leaves it. The old one's song
/// ends the next time the mixer is pulled.
fn clear(player: &mut Player, output: &Output) {
    let fresh = Player::connect_new(&output.mixer);
    fresh.set_volume(player.volume());
    fresh.pause();
    *player = fresh;
}

/// Puts `song`, the playing song at another spot (a seek's new decoder), in place of what
/// `player` has. `heard`: the old spot is still going out, so it crossfades into the new one.
#[allow(clippy::too_many_arguments)]
fn put_in<S: rodio::Source + Send + 'static>(player: &mut Player, mixer: &Mixer, fading: &mut Vec<Fading>, fade_out: &mut Arc<AtomicU32>, norm: &Arc<AtomicU32>, status: &Arc<AudioStatus>, song_ms: &Arc<AtomicU64>, stream: &Shared, song: S, heard: bool) {
    let paused = player.is_paused();
    // Bit-perfect alters no samples, crossfades included.
    let fade = heard && !paused && !status.bit_perfect();
    let fresh = Player::connect_new(mixer);
    fresh.set_volume(player.volume());
    if paused {
        fresh.pause();
    }
    let old_out = std::mem::replace(fade_out, Arc::new(AtomicU32::new(0)));
    if fade {
        // Signal the outgoing fade before the incoming one can start (let alone
        // finish): the incoming completion clears `meter_ramping`, and an outgoing
        // fade signaled after it would set the flag with no ramp left to clear it.
        old_out.store(SEEK_FADE_MS, Ordering::Relaxed);
    }
    fresh.append(Meter::new(song, status.clone(), if fade { SEEK_FADE_MS } else { 0 }, fade_out.clone(), false, stream.tempo.clone()).with_stream(stream).with_norm(norm.clone()));
    let old = std::mem::replace(player, fresh);
    if fade {
        // Its own `norm`: a volume change sets a fading song's from its `shared`, none here,
        // which would turn the playing one's normalization off.
        let norm = Arc::new(AtomicU32::new(norm.load(Ordering::Relaxed)));
        fading.push(Fading { player: old, song_ms: song_ms.clone(), shared: None, norm, out: old_out, handoff: None, natural: false });
    }
}

fn sync_norm_gains(status: &AudioStatus, shared: Option<&Shared>, norm: &AtomicU32, queued: Option<&Queued>, fading: &[Fading]) {
    norm.store(norm_gain(status, shared).to_bits(), Ordering::Relaxed);
    if shared.is_some() {
        show_norm(status, shared);
    }
    if let Some(q) = queued {
        q.norm.store(norm_gain(status, Some(&q.shared)).to_bits(), Ordering::Relaxed);
    }
    for f in fading {
        f.norm.store(norm_gain(status, f.shared.as_deref()).to_bits(), Ordering::Relaxed);
    }
}

fn sync_players_volume(player: &Player, fading: &[Fading], status: &AudioStatus, output: &Output, sleep_vol: f32) {
    let v = bar_gain(status, output) * sleep_vol;
    player.set_volume(v);
    for f in fading {
        f.player.set_volume(v);
    }
    status.master_muted.store(v <= 0.0 || native_pending(status), Ordering::Release);
}

/// The sound card picked, if one is.
fn card(destination: &Destination) -> Option<&str> {
    match destination {
        Destination::Local(id) => id.as_deref(),
        Destination::Remote { .. } => None,
    }
}

/// How often at most an error the stream plays through is logged.
const GLITCH_LOG_EVERY: Duration = Duration::from_secs(10);

/// Whether a stream that reports an error of this kind is over, so that its device is to
/// be opened again (`DeviceLost`), as against one it plays through. Opening the device
/// again for those can bring the same error straight back, over and over, with nothing
/// heard (#1066).
fn stream_ended(kind: rodio::cpal::ErrorKind) -> bool {
    use rodio::cpal::ErrorKind as K;
    match kind {
        // A buffer came late: the stream is set going again where that's needed (ALSA) and
        // plays on.
        K::Xrun => false,
        // The audio thread got no real-time priority: it plays all the same.
        K::RealtimeDenied => false,
        // The default output changed and the stream moved to the new one by itself (macOS):
        // `default_changed` sees the new default and opens it.
        K::DeviceChanged => false,
        // The device is gone, or the stream has to be built again (the default output or
        // the sample rate changed): nothing more plays on this one.
        K::DeviceNotAvailable | K::StreamInvalidated => true,
        // What the system's audio answered with while playing. Windows ends the stream on
        // any of these, and where it's left going (ALSA) nothing says it still plays.
        K::BackendError | K::DeviceBusy | K::HostUnavailable | K::PermissionDenied | K::ResourceExhausted => true,
        K::InvalidInput | K::UnsupportedConfig | K::UnsupportedOperation | K::Other => true,
        // A kind added since: opened again, as every error was.
        _ => true,
    }
}

/// The picked device if it's connected, else the system default.
fn target(preferred: Option<&str>) -> Option<rodio::cpal::Device> {
    let host = rodio::cpal::default_host();
    let find = |want: &str| host.output_devices().ok().and_then(|mut all| all.find(|d| device_id(d).is_some_and(|i| device_id_matches(Some(&i), Some(want)))));
    if let Some(d) = preferred.and_then(find) {
        return Some(d);
    }
    // Only ALSA's default can point at an output that can't open (`hw:0` where the sound
    // server's ALSA plugin isn't set as the default). Other systems' default is what they
    // play on, so it's kept even while it fails, as before. (By the host's name, as the
    // id for ALSA is only there on Linux.)
    if !host.id().name().eq_ignore_ascii_case("alsa") {
        let default = host.default_output_device()?;
        // On Windows cpal's default isn't an output but stands for whichever is the default
        // now, and a stream on it is over (as when its device goes, which pauses) as soon as
        // another becomes the default: headphones connecting would pause the music. The
        // output itself is opened, and `default_changed` follows the default.
        #[cfg(windows)]
        if let Some(d) = device_id(&default).and_then(|id| find(&id)) {
            return Some(d);
        }
        return Some(default);
    }
    let default = Pcm::new(host.default_output_device()?)?;
    let stand_ins = || {
        let mut all: Vec<Pcm> = host.output_devices().map(|list| list.filter_map(Pcm::new).collect()).unwrap_or_default();
        let ids = all.iter().map(|p| p.id.clone()).collect();
        fallbacks(ids)
            .into_iter()
            .filter_map(|id| {
                let at = all.iter().position(|p| p.id == id)?;
                Some(all.swap_remove(at))
            })
            .collect()
    };
    let mut state = STAND_IN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let plays = |p: &Pcm| p.device.default_output_config().is_ok();
    resolve(&mut state, Instant::now(), default, plays, stand_ins).map(|p| p.device)
}

/// An ALSA output, told apart by its id.
#[derive(Clone)]
struct Pcm {
    id: String,
    device: rodio::cpal::Device,
}

impl Pcm {
    fn new(device: rodio::cpal::Device) -> Option<Self> {
        Some(Self { id: device.id().ok()?.to_string(), device })
    }
}

impl PartialEq for Pcm {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl AsRef<str> for Pcm {
    fn as_ref(&self) -> &str {
        &self.id
    }
}

static STAND_IN: std::sync::Mutex<StandIn<Pcm>> = std::sync::Mutex::new(StandIn { resolved: None, failed: Vec::new() });

/// How long a stand-in plays before what's better is tried again: the default, or the
/// sound server, may only have failed for a while (not up yet at login, or restarting).
/// Each try of a default that can't open prints an ALSA error.
const STAND_IN_FOR: Duration = Duration::from_secs(30);

/// How long an output that opened for `resolve`'s try but then couldn't play is passed
/// over: else it'd be picked again every time, and what plays never would.
const FAILED_FOR: Duration = Duration::from_secs(300);

/// What ALSA's default resolved to (`resolve`), and the outputs that lately couldn't play.
struct StandIn<D> {
    resolved: Option<Resolved<D>>,
    failed: Vec<(String, Instant)>,
}

/// `None` in `stand_in`: the default plays itself. Since when, for `STAND_IN_FOR`.
struct Resolved<D> {
    stand_in: Option<D>,
    since: Instant,
}

/// The device "System default" gave, `id`, couldn't play: the next `target` tries again,
/// passing it over for `FAILED_FOR`.
fn forget_stand_in(id: Option<&str>) {
    forget(&mut STAND_IN.lock().unwrap_or_else(std::sync::PoisonError::into_inner), id, Instant::now());
}

fn forget<D>(state: &mut StandIn<D>, id: Option<&str>, now: Instant) {
    state.resolved = None;
    state.failed.retain(|(_, at)| now.duration_since(*at) < FAILED_FOR);
    if let Some(id) = id {
        state.failed.push((id.to_owned(), now));
    }
}

/// The default if it `plays`, else the first of `stand_ins` (best first) that does, with
/// `state` sparing the tries `default_changed` would make every second. Nothing's kept
/// while nothing plays.
///
/// A default that played is kept till `forget`, so the device in use isn't opened again
/// (a card's `hw` would be busy). Each `STAND_IN_FOR`, a stand-in gives way to the default
/// or a better stand-in that plays now (the sound server come up after a card took over);
/// the stand-in itself isn't tried again then, being in use.
fn resolve<D: Clone + PartialEq + AsRef<str>>(state: &mut StandIn<D>, now: Instant, default: D, plays: impl Fn(&D) -> bool, stand_ins: impl FnOnce() -> Vec<D>) -> Option<D> {
    let kept = match &state.resolved {
        Some(Resolved { stand_in: None, .. }) => return Some(default),
        Some(Resolved { stand_in: Some(d), since }) if now.duration_since(*since) < STAND_IN_FOR => return Some(d.clone()),
        Some(Resolved { stand_in, .. }) => stand_in.clone(),
        None => None,
    };
    state.failed.retain(|(_, at)| now.duration_since(*at) < FAILED_FOR);
    let failed = |d: &D| state.failed.iter().any(|(id, _)| id == d.as_ref());
    if !failed(&default) && plays(&default) {
        state.resolved = Some(Resolved { stand_in: None, since: now });
        return Some(default);
    }
    let found = stand_ins().into_iter().find(|d| match &kept {
        Some(k) if k == d => true,
        // Only for a better one: another card as good would switch cards mid-song.
        Some(k) if stand_in_rank(d.as_ref()) >= stand_in_rank(k.as_ref()) => false,
        _ => !failed(d) && plays(d),
    });
    state.resolved = found.clone().map(|d| Resolved { stand_in: Some(d), since: now });
    found
}

/// What can stand in for ALSA's default, best first: the sound server (PipeWire, else
/// PulseAudio), then the cards' outputs as settings ranks them (`alsa_rank`).
fn fallbacks(ids: Vec<String>) -> Vec<String> {
    let mut ranked: Vec<(u8, String)> = ids.into_iter().filter_map(|id| Some((stand_in_rank(&id)?, id))).collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, id)| id).collect()
}

/// Where an output comes in `fallbacks`, lower better; `None`: it can't stand in.
fn stand_in_rank(id: &str) -> Option<u8> {
    match id {
        "alsa:pipewire" => Some(0),
        "alsa:pulse" => Some(1),
        _ => Some(alsa_rank(id)? + 2),
    }
}

/// cpal's id of `d`, as settings keep the device picked. On Windows cpal leaks the string
/// the system gives it for each one it's asked (cpal#1389, still so in 0.18.2), and
/// `default_changed` asks every second while music plays: there the system is asked
/// itself, and its string freed. (Keeping each device's id instead no longer does: cpal's
/// default there is one device whichever output it stands for.)
fn device_id(d: &rodio::cpal::Device) -> Option<String> {
    // ASIO or JACK, where cpal has them turned on, are asked as they are.
    #[cfg(windows)]
    #[allow(irrefutable_let_patterns)]
    if let rodio::cpal::platform::DeviceInner::Wasapi(wasapi) = d.as_inner() {
        let endpoint = wasapi.immdevice()?;
        // SAFETY: the returned string is copied, then freed with CoTaskMemFree.
        let id = unsafe {
            let raw = endpoint.GetId().ok()?;
            let id = raw.to_string();
            windows::Win32::System::Com::CoTaskMemFree(Some(raw.0 as *const _));
            id.ok()?
        };
        return Some(rodio::cpal::DeviceId::new(rodio::cpal::HostId::Wasapi, id).to_string());
    }
    d.id().ok().map(|i| i.to_string())
}

/// An output device to offer in settings.
#[derive(Clone, PartialEq)]
pub struct OutputDevice {
    /// cpal's id: stable across reconnects.
    pub id: String,
    pub name: String,
}

/// The connected output devices, by the names Windows' sound settings show. `picked`, the
/// one picked in settings, is listed even where it'd be left out (see `offered`).
pub fn output_devices(picked: Option<&str>) -> Vec<OutputDevice> {
    let Ok(all) = rodio::cpal::default_host().output_devices() else { return Vec::new() };
    let all = all
        .filter_map(|d| {
            let id = device_id(&d)?;
            let desc = d.description().ok()?;
            // "Speakers (Realtek(R) Audio)" rather than just "Speakers".
            let name = desc.extended().next().unwrap_or(desc.name()).to_owned();
            Some(OutputDevice { id, name })
        })
        .collect();
    offered(all, picked)
}

/// Registered Windows ASIO drivers (`HKLM\SOFTWARE\ASIO`); empty on Linux and macOS.
pub fn asio_devices() -> Vec<OutputDevice> {
    #[cfg(windows)]
    {
        asio::drivers()
            .into_iter()
            .map(|d| OutputDevice { id: d.id, name: d.name })
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// What of `all` to offer, by name. Linux's ALSA lists each output many ways (#337): its
/// card's default, front, the surround layouts, S/PDIF, plughw and hw, all under the
/// output's one name; and plugins that aren't outputs at all. Each output is offered
/// once, the way that plays best, and plugins not at all. A sound server (PipeWire, else
/// PulseAudio) is offered only where ALSA's default isn't it already: there the default
/// plays on a card directly, and the server is the only way to its other outputs, such
/// as Bluetooth headphones (#397).
fn offered(all: Vec<OutputDevice>, picked: Option<&str>) -> Vec<OutputDevice> {
    let server = sound_server(&all);
    // Ranked, the picked one first of all: what's picked is shown as listed.
    let mut out: Vec<(u8, OutputDevice)> = Vec::new();
    for d in all {
        let rank = match alsa_rank(&d.id) {
            _ if picked == Some(d.id.as_str()) => 0,
            _ if server == Some(d.id.as_str()) => 1,
            Some(rank) => rank + 1,
            None => continue,
        };
        let endpoint = alsa_endpoint(&d.id);
        match out.iter_mut().find(|(_, o)| endpoint.is_some() && alsa_endpoint(&o.id) == endpoint) {
            Some(best) if rank < best.0 => *best = (rank, d),
            Some(_) => {}
            None => out.push((rank, d)),
        }
    }
    let mut out: Vec<OutputDevice> = out.into_iter().map(|(_, d)| d).collect();
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// The sound server ALSA lists (`alsa:pipewire`, else `alsa:pulse`), when its default
/// output isn't that server: ALSA says what its default is in the default's name ("Default
/// ALSA Output (currently PipeWire Media Server)").
fn sound_server(all: &[OutputDevice]) -> Option<&'static str> {
    let default = all.iter().find(|d| d.id == "alsa:default").map(|d| d.name.to_lowercase()).unwrap_or_default();
    [("alsa:pipewire", "pipewire"), ("alsa:pulse", "pulse")]
        .into_iter()
        .find(|(id, _)| all.iter().any(|d| d.id == *id))
        .filter(|(_, named)| !default.contains(named))
        .map(|(id, _)| id)
}

fn alsa_endpoint(id: &str) -> Option<(&str, u32, &str)> {
    let (kind, args) = id.strip_prefix("alsa:")?.split_once(':')?;
    let field = |prefix| args.split(',').find_map(|arg| arg.strip_prefix(prefix));
    let card = field("CARD=").filter(|card| !card.is_empty())?;
    let dev = match field("DEV=") {
        Some(dev) => dev.parse().ok()?,
        None if kind == "sysdefault" => 0,
        None => return None,
    };
    // HDMI and S/PDIF use profile-local device numbers. DEV=0 can be a
    // different jack from hw's DEV=0, even on the same card.
    let family = match kind {
        "sysdefault" | "front" | "plughw" | "hw" => "pcm",
        kind if kind.starts_with("surround") => "pcm",
        kind => kind,
    };
    Some((card, dev, family))
}

/// How well an output listed by ALSA (`alsa:<pcm>`) plays, lower better; `None`: not offered.
/// Other systems' outputs are each offered as they are.
fn alsa_rank(id: &str) -> Option<u8> {
    let Some(pcm) = id.strip_prefix("alsa:") else { return Some(0) };
    // A card's outputs name it ("front:CARD=PCH,DEV=0"); the rest are plugins, or sound
    // servers on the default output (default, pipewire, pulse).
    if !pcm.contains("CARD=") {
        return None;
    }
    match pcm.split_once(':').map_or(pcm, |(kind, _)| kind) {
        // Mixed with what else plays and converted to what the card takes.
        "sysdefault" => Some(0),
        "front" | "hdmi" => Some(1),
        "iec958" => Some(2),
        "plughw" => Some(3),
        // hw takes only the card's own format; the surround layouts are the front output
        // with more channels; usbstream is for a few USB devices' own drivers.
        "hw" | "usbstream" => None,
        kind if kind.starts_with("surround") => None,
        _ => Some(4),
    }
}

/// Our mixer's output, as a source in the device's mixer. Never ends, so the device
/// keeps it; gives the mixer back when the device's stream drops it.
struct Bridge {
    inner: Option<MixerSource>,
    slot: Arc<std::sync::Mutex<Option<MixerSource>>>,
    channels: u16,
    /// A frame is taken from the mixer whole, so the reverb can mix its sides, and the
    /// mixer's always given back on a frame boundary (else the next device would get the
    /// channels swapped). `at` is the next sample of it to hand out.
    frame: Vec<f32>,
    at: usize,
    /// The equalizer, shaping every sample on its way to the device.
    eq: eq::Eq,
    /// The reverb, after the equalizer: the last song's tail rings on into the next, or
    /// past a seek.
    reverb: reverb::Reverb,
    /// Last, after the volume, so it only acts on what would really clip.
    limiter: limiter::Limiter,
    /// Bypasses EQ and limiter when Exclusive/ASIO bit-perfect mode is active; read once
    /// a frame so a whole frame is treated the same way.
    bit_perfect: Arc<AtomicBool>,
    /// This frame's `bit_perfect`, set when the frame is pulled.
    raw: bool,
    /// Master gain is zero: the room is silenced rather than only its input.
    muted: Arc<AtomicBool>,
    /// This frame's `muted`, set when the frame is pulled.
    muted_frame: bool,
    /// This frame's native Dolby state, set when the frame is pulled.
    #[cfg(any(windows, target_os = "macos"))]
    native_dolby_frame: bool,
    /// The visualizer's tap: everything this bridge hands the device, analysed for drawing.
    tap: spectrum::Tap,
    #[cfg(target_os = "macos")]
    progress: Arc<AtomicU64>,
    #[cfg(any(windows, target_os = "macos"))]
    native_dolby: Arc<AtomicBool>,
}

impl Bridge {
    fn new(source: MixerSource, slot: Arc<std::sync::Mutex<Option<MixerSource>>>, status: &AudioStatus) -> Self {
        // Here, after the mixer, so one equalizer covers both songs in a crossfade and
        // a new song or a seek doesn't restart it.
        let channels = rodio::Source::channels(&source).get();
        let rate = rodio::Source::sample_rate(&source).get();
        let eq = eq::Eq::new(status.eq.clone(), rate, channels);
        let reverb = reverb::Reverb::new(status.reverb.clone(), rate);
        let limiter = limiter::Limiter::new(status.limit.clone(), rate, channels);
        let mut tap = status.spectrum.attach();
        tap.format(rate, channels);
        Self {
            inner: Some(source), slot, channels, frame: vec![0.0; channels.max(1) as usize], at: 0, eq, reverb, limiter,
            bit_perfect: status.active_bit_perfect.clone(), raw: status.active_bit_perfect.load(Ordering::Relaxed),
            muted: status.master_muted.clone(), muted_frame: status.master_muted.load(Ordering::Relaxed), tap,
            #[cfg(target_os = "macos")]
            progress: Arc::default(),
            #[cfg(any(windows, target_os = "macos"))]
            native_dolby: status.native_dolby.clone(),
            #[cfg(any(windows, target_os = "macos"))]
            native_dolby_frame: status.native_dolby.load(Ordering::Acquire),
        }
    }
}

impl Iterator for Bridge {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<Self::Item> {
        let channel = self.at;
        self.at = (self.at + 1) % self.frame.len().max(1);
        if channel == 0 {
            // One writer. Mark the entire mixer read busy so a blocked right
            // channel can't be mistaken for a stopped device.
            #[cfg(target_os = "macos")]
            let tick = self.progress.load(Ordering::Relaxed);
            #[cfg(target_os = "macos")]
            self.progress.store(tick.wrapping_add(1), Ordering::Relaxed);
            for s in self.frame.iter_mut() {
                *s = self.inner.as_mut().and_then(Iterator::next).unwrap_or(0.0);
            }
            #[cfg(target_os = "macos")]
            self.progress.store(tick.wrapping_add(2), Ordering::Relaxed);
            // Read once a frame, so the whole frame is treated the same way even if the
            // flag flips between its samples (a flip drops the device, but the last frame
            // it takes shouldn't be half of each).
            let was_raw = self.raw;
            self.raw = self.bit_perfect.load(Ordering::Relaxed);
            if self.raw != was_raw {
                self.reverb.reset();
            }
            let muted = self.muted.load(Ordering::Acquire);
            self.muted_frame = muted;
            #[cfg(any(windows, target_os = "macos"))]
            {
                self.native_dolby_frame = self.native_dolby.load(Ordering::Acquire);
            }
            if !self.raw {
                if muted {
                    self.reverb.reset();
                    self.frame.fill(0.0);
                } else {
                    for (c, s) in self.frame.iter_mut().enumerate() {
                        *s = self.eq.process(*s, c);
                    }
                    // The room adds to the music's peaks.
                    if self.reverb.process(&mut self.frame) {
                        self.limiter.boost();
                    }
                }
            }
        }
        let out = if self.raw {
            if self.muted_frame { 0.0 } else { self.frame.get(channel).copied().unwrap_or(0.0) }
        } else {
            // The limiter keeps its interleaved delay state moving even while muted, so
            // unmuting doesn't replay pre-mute audio or swap the channels.
            let out = self.limiter.process(self.frame.get(channel).copied().unwrap_or(0.0), channel);
            if self.muted_frame { 0.0 } else { out }
        };
        // While a native renderer owns this song, Meter already sent the pre-mute frame.
        #[cfg(any(windows, target_os = "macos"))]
        if self.native_dolby_frame {
            return Some(out);
        }
        if channel == 0 {
            self.tap.begin();
        }
        self.tap.push(channel as u16, out);
        Some(out)
    }
}

impl rodio::Source for Bridge {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.as_ref().map_or(std::num::NonZero::new(self.channels.max(1)).unwrap(), |s| s.channels())
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.as_ref().map_or(std::num::NonZero::new(48_000).unwrap(), |s| s.sample_rate())
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Frames are pulled whole, so the mixer is already on a frame boundary.
        if let Some(source) = self.inner.take() {
            *self.slot.lock().unwrap() = Some(source);
        }
    }
}

/// How often to look for a new default device while playing.
const DEVICE_CHECK: Duration = Duration::from_secs(1);

#[allow(dead_code)]
pub fn spawn(volume: f32, log_volume: bool, device: Destination, events: Sender<AudioEvent>, wake: impl Fn() + Send + 'static) -> AudioHandle {
    spawn_with_config(volume, log_volume, OutputConfig { destination: device, ..Default::default() }, events, wake)
}

pub fn spawn_with_config(volume: f32, log_volume: bool, config: OutputConfig, events: Sender<AudioEvent>, wake: impl Fn() + Send + 'static) -> AudioHandle {
    #[cfg(windows)]
    let _ = crate::native_atmos::dolby_decoders_available();
    let (tx, rx) = unbounded();
    let status = Arc::new(AudioStatus::default());
    *status.volume.lock().unwrap() = VolumeSlider { app: volume, speaker: None, logarithmic: log_volume };
    let mode = if cfg!(windows) { config.mode } else { OutputMode::Shared };
    let bp = mode.is_exclusive() && config.bit_perfect;
    let locked = mode.is_exclusive() && config.lock_volume;
    status.bit_perfect_pref.store(config.bit_perfect, Ordering::Relaxed);
    status.lock_volume_pref.store(config.lock_volume, Ordering::Relaxed);
    #[cfg(windows)]
    status.speed_pref.store(1f32.to_bits(), Ordering::Relaxed);
    status.active_bit_perfect.store(bp, Ordering::Relaxed);
    status.active_volume_locked.store(locked, Ordering::Relaxed);
    status.speed.set_bypass(bp);
    *status.active_output.lock().unwrap() = ActiveOutput { mode, ..Default::default() };
    let st = status.clone();
    std::thread::Builder::new()
        .name("audio".into())
        .spawn({
            let tx = tx.clone();
            move || run(rx, tx, st, config, events, wake)
        })
        .expect("spawn audio thread");
    AudioHandle { tx, status }
}

fn schedule_seek(
    seek_job: &Arc<std::sync::Mutex<Option<SeekJob>>>,
    seek_busy: &Arc<AtomicBool>,
    tx: &Sender<AudioCmd>,
    job_item: SeekJob,
) {
    // One builder at a time, always for the latest seek: a burst of seeks
    // (a jam catching up) mustn't pile up threads waiting on the download.
    *seek_job.lock().unwrap() = Some(job_item);
    if !seek_busy.swap(true, Ordering::AcqRel) {
        let (job, busy, tx) = (seek_job.clone(), seek_busy.clone(), tx.clone());
        std::thread::spawn(move || {
            loop {
                let next = job.lock().unwrap().take();
                match next {
                    Some(j) => build_seek(j, &job, &tx),
                    None => {
                        busy.store(false, Ordering::Release);
                        // A seek that came in just now finds `busy` already false, or is taken here.
                        if job.lock().unwrap().is_none() || busy.swap(true, Ordering::AcqRel) {
                            break;
                        }
                    }
                }
            }
        });
    }
}

fn run(
    rx: Receiver<AudioCmd>,
    tx: Sender<AudioCmd>,
    status: Arc<AudioStatus>,
    config: OutputConfig,
    events: Sender<AudioEvent>,
    wake: impl Fn(),
) {
    // An open device costs CPU even while silent, and keeps Windows awake: it waits for
    // the first song.
    let (mut output, found) = Output::with_config(config);
    output.sync_mode_flags(&status);
    if !found {
        let _ = events.send(AudioEvent::Error(tr!("audio-no-device").into()));
        wake();
    }
    let mut player = Player::connect_new(&output.mixer);
    let gain = bar_gain(&status, &output);
    status.master_muted.store(gain <= 0.0 || native_pending(&status), Ordering::Relaxed);
    player.set_volume(gain);
    // The playing source's fade-out and normalization controls (see `Meter`).
    let mut fade_out = Arc::new(AtomicU32::new(0));
    let mut norm = Arc::new(AtomicU32::new(1f32.to_bits()));
    // Songs fading out under the current one (more than one only for a moment).
    let mut fading: Vec<Fading> = Vec::new();
    // Next song queued right behind the current one in `player` for gapless playback.
    let mut queued: Option<Queued> = None;
    // Whether `Ending` (crossfade) or `PrepareNext` (gapless) went out for this generation.
    let mut ending_sent = false;
    let mut prepare_sent = false;
    // The playing song's length. Not `status.duration()` at a handoff: the UI has
    // already put the next song's there.
    let mut length: Option<Duration> = None;

    // Generation of the source currently in the player (0 = nothing loaded).
    let mut current: u64 = 0;
    let mut shared: Option<Arc<Shared>> = None;
    // Where the playing song is up to, on its own clock (see `Tempo`).
    let mut song_ms = Arc::new(AtomicU64::new(0));
    #[cfg(target_os = "macos")]
    let mut native = crate::native_atmos::Session::default();
    #[cfg(windows)]
    let mut dolby = dolby::Playback::default();
    #[cfg(windows)]
    let mut last_windows_probe = Instant::now();
    #[cfg(windows)]
    let mut windows_probed_id: Option<String> = None;
    #[cfg(windows)]
    {
        if let Some(id) = output.windows_selected_id() {
            let probed = spatial::probe(&id, None, false);
            let info = probed.clone().unwrap_or_else(|| spatial::unavailable(&id));
            status.publish_windows_endpoint(&id, info, probed.is_some());
            windows_probed_id = Some(id);
            status.update_windows_route(&output);
        } else {
            status.set_windows_route(spatial::RouteKind::None);
        }
    }
    let song_pos = |ms: &AtomicU64| Duration::from_millis(ms.load(Ordering::Relaxed));
    let tempo = |decoder, from, ms: &Arc<AtomicU64>| tempo::Tempo::new(decoder, status.speed.clone(), from, ms.clone());
    // Drops any staged or queued gapless track and resets staging state. With `discard`
    // true (the player itself is being cleared, replaced, or ran out), drops a queued entry
    // even if it just started; with `discard` false (ClearNext, Pause, Seek, DeviceLost),
    // keeps an already-started entry so its pending `GaplessStarted` message still promotes it.
    // The backend keeps a reader for the staged buffer, so dropping the decoder
    // still leaves the stream available for a skip or another stage.
    let clear_queued = |queued: &mut Option<Queued>, prepare_sent: &mut bool, discard: bool| -> bool {
        status.staged_gen.store(0, Ordering::Release);
        *prepare_sent = false;
        let Some(q) = queued.as_ref() else { return false };
        if q.phase.compare_exchange(STAGED, CANCELLED, Ordering::AcqRel, Ordering::Acquire) == Err(STARTED) && !discard {
            return false;
        }
        let q = queued.take().unwrap();
        q.source.lock().unwrap().take();
        true
    };
    // Whether the playing decoder can seek in place (it indexed the whole file).
    let mut seekable = false;
    // Latest seek; a slower, older seek's decoder must not land after a newer one.
    let mut seek_seq: u64 = 0;
    // Upgrades commit in the order they are taken; the identity goes back with the
    // acknowledgement, so the backend publishes in commit order, not in the order
    // the acknowledgements happen to arrive.
    let mut upgrade_seq: u64 = 0;
    let seek_job: Arc<std::sync::Mutex<Option<SeekJob>>> = Default::default();
    let seek_busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Dev hook: YTM_DEVICE_LOST=<secs> acts as if the output device disconnected that
    // long into the first song (the error callback firing for a device that's gone).
    let mut dev_lost = std::env::var("YTM_DEVICE_LOST").ok().and_then(|v| v.parse::<f32>().ok()).map(Duration::from_secs_f32);
    // When a pause fading out really pauses the players.
    let mut pause_at: Option<Instant> = None;
    let mut pause_fade_ms = 0;
    // The sleep timer, whether it has just gone off (see `sleep_gain`), and what it leaves
    // of the volume now.
    let mut sleep: Option<SleepTimer> = None;
    let mut sleep_hush = false;
    let mut sleep_vol = 1.0f32;
    let mut sleep_rise: Option<Instant> = None;
    let mut sleep_revision = 0u64;
    // Where the playing song went silent, for `silent_tail`.
    let mut quiet_from: Option<Duration> = None;
    // Where to carry on from after a pause dropped an AirPlay speaker's buffer.
    let mut rewind: Option<Duration> = None;
    let mut recovering_rewind = false;
    // Resume may wait for a decoder while the old one stays paused.
    let mut resume_after_seek = false;
    // Let a naturally-finished song drain its hardware ring buffer before closing or switching clocks.
    let mut natural_drain_until: Option<Instant> = None;
    let mut idle_release: Option<Instant> = None;
    // Paused by an AirPlay 2 speaker pausing itself, which holds what it was sent.
    let mut held = false;
    // Last heard on the old timeline. A successful paused seek supersedes it.
    let mut held_position = None;
    // Until when pre-bypass DSP / volume / Tempo samples still sit in the hardware ring buffer.
    let mut pure_from: Option<Instant> = None;
    let tempo_block_pad = |rate: u32| Duration::from_millis(30).max(Duration::from_secs_f64(1024.0 / rate.max(8_000) as f64));
    'commands: loop {
        // Poll while playing so the position stays fresh and the end is noticed,
        // and while a native graph retires so its teardown is confirmed; idle otherwise.
        let timeout = command_timeout(
            sleep_rise.is_some(),
            (current != 0 || !fading.is_empty()) && !player.is_paused(),
            native_pending(&status),
        );
        #[cfg(any(windows, target_os = "macos"))]
        let timeout = if !player.is_paused() && shared.as_ref().is_some_and(|s| s.native.is_some()) {
            timeout.min(Duration::from_millis(25))
        } else { timeout };
        let timeout = [pause_at, sleep.map(|t| t.at), idle_release, pure_from].into_iter().flatten().fold(timeout, |t, at| t.min(at.saturating_duration_since(Instant::now())));
        #[cfg(windows)]
        let timeout = if output.windows_probe_local() {
            let next = DEVICE_CHECK.saturating_sub(last_windows_probe.elapsed());
            timeout.min(next.max(Duration::from_millis(10)))
        } else {
            timeout
        };
        let output_generation = output.generation;
        let command = rx.recv_timeout(timeout);
        #[cfg(windows)]
        if output.encoded() && current != 0 {
            let seek = matches!(&command, Ok(AudioCmd::Seek(_) | AudioCmd::SeekLive { .. }));
            if seek || (matches!(&command, Ok(AudioCmd::Pause)) && !output.drained(current, shared.as_deref())) {
                // The last burst may drain during the reopen. An exhausted
                // transport can no longer service an in-place seek.
                if seek { seekable = false; }
                dolby::reopen_pcm(&mut output, tx.clone(), &status, &player, &fading, sleep_vol, shared.as_deref(), &norm, queued.as_ref());
            }
        }
        #[cfg(windows)]
        if matches!(&command, Ok(AudioCmd::Stop | AudioCmd::Pause | AudioCmd::HoldAt(_) | AudioCmd::Seek(_)
            | AudioCmd::SeekLive { .. } | AudioCmd::SetDestination(_) | AudioCmd::SetOutputMode { .. }
            | AudioCmd::Handoff { .. })) {
            dolby.reset_for(&status);
            status.receiver_override.store(false, Ordering::Release);
        }
        match command {
            Ok(AudioCmd::Start { generation, decoder, shared: s, at }) => {
                if generation != status.wanted_gen.load(Ordering::Relaxed) {
                    log::debug!("audio: dropping stale generation {generation}");
                    continue;
                }
                log::debug!("audio: start generation {generation}");
                pure_from = None;
                let track = TrackSpec::from_decoder(&s, &decoder);
                #[cfg(windows)]
                let direct = {
                    status.receiver_override.store(false, Ordering::Release);
                    output.sync_mode_flags_live(&status, !fading.is_empty(), sleep_vol, false);
                    dolby.start(&mut output, &status, track, &s, at)
                };
                #[cfg(not(windows))]
                let direct = false;
                let had_active_song = current != 0;
                let drain_until = natural_drain_until.take();
                idle_release = None;
                clear_queued(&mut queued, &mut prepare_sent, true);
                clear(&mut player, &output);
                // A song asked for while paused plays. What was fading out under the paused
                // one goes, rather than come back up.
                pause_at = None;
                if status.hushed.swap(false, Ordering::Relaxed) {
                    fading.clear();
                }
                // Starting up again after being let go is the listener's doing, not the next
                // song coming along: a speaker that failed gets another go.
                if !output.is_open() {
                    output.remote_retry = true;
                }
                if !had_active_song
                    && fading.is_empty()
                    && output.remote_target().is_none()
                    && output.mode.is_exclusive()
                    && output.has_exclusive_stream()
                    && !output.matches_exclusive_track(track)
                    && let Some(until) = drain_until
                {
                    let rem = until.saturating_duration_since(Instant::now());
                    if !rem.is_zero() {
                        std::thread::sleep(rem);
                        if generation != status.wanted_gen.load(Ordering::Relaxed) {
                            log::debug!("audio: dropping stale generation {generation} after drain wait");
                            natural_drain_until = drain_until;
                            idle_release = drain_until;
                            continue 'commands;
                        }
                    }
                }
                let prev_stream = output.has_local_stream();
                if !direct && !output.open_for_track(tx.clone(), &status, Some((&mut player, &mut fading)), track) {
                    let _ = events.send(AudioEvent::Error(tr!("audio-no-device").into()));
                    wake();
                }
                // Drop an interrupted track's buffered tail immediately when reusing the same stream.
                if had_active_song && prev_stream && fading.iter().all(|f| f.player.empty()) {
                    output.flush();
                }
                if std::mem::take(&mut held) {
                    output.remote.as_ref().inspect(|a| a.resume());
                }
                rewind = None;
                resume_after_seek = false;
                held_position = None;
                let gain = norm_gain(&status, Some(&s));
                show_norm(&status, Some(&s));
                log::info!("audio: loudness {:?} dB, normalization gain {gain:.3}", s.loudness_db);
                // The timer's fade carries on across songs; one started after it went off
                // plays at full volume.
                if sleep_hush && sleep.is_none() {
                    sleep_vol = 1.0;
                } else if fading.iter().all(|f| f.player.empty())
                    && let Some(timer) = sleep
                {
                    sleep_vol = sleep_vol.min(timer.gain(Instant::now()));
                }
                sleep_hush = false;
                sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                // Fade in only over a song still playing, both over the same length.
                fading.retain(|f| {
                    if f.player.empty() {
                        if let Some(s) = &f.shared {
                            s.cancel();
                        }
                        false
                    } else {
                        true
                    }
                });
                let mut fade_in = 0;
                let mut mix = false;
                let now = Instant::now();
                for f in &mut fading {
                    if let Some(blend) = f.start(now) {
                        fade_in = blend.ms;
                        mix = blend.automix;
                        log::debug!("audio: crossfade into generation {generation} over {fade_in} ms");
                    }
                }
                fade_out = Arc::new(AtomicU32::new(0));
                norm = Arc::new(AtomicU32::new(gain.to_bits()));
                status.bpm.store(s.tempo.get().copied().flatten().unwrap_or(0.0).to_bits(), Ordering::Relaxed);
                status.mix_duration_ms.store(fade_in, Ordering::Relaxed);
                status.mix_active.store(mix, Ordering::Relaxed);
                status.mix_generation.store(generation, Ordering::Release);
                song_ms = Arc::new(AtomicU64::new(0));
                if fading.is_empty() {
                    status.active_norm.store(gain.to_bits(), Ordering::Relaxed);
                    status.meter_ramping.store(fade_in > 0, Ordering::Relaxed);
                }
                player.append(Meter::new(tempo(decoder, at, &song_ms), status.clone(), fade_in, fade_out.clone(), mix, s.tempo.clone()).with_stream(&s).with_norm(norm.clone()));
                status.note_pull_shared(&s);
                player.play();
                // 0 means the stream didn't say; keep the length the UI already knows.
                if s.duration_ms > 0 {
                    status.duration_ms.store(s.duration_ms, Ordering::Relaxed);
                }
                length = status.duration();
                quiet_from = None;
                if let Some(old) = shared.replace(s.clone())
                    && !Arc::ptr_eq(&old, &s)
                {
                    old.cancel();
                }
                current = generation;
                output.seek_hold(false);
                seekable = !at.is_zero();
                ending_sent = false;
                status.stream_ms.store(s.duration_ms, Ordering::Relaxed);
                status.started_gen.store(generation, Ordering::Release);
                // The new song's needle, claimed before `playing`: the first sample from a
                // fresh decoder is a moment away, and until then the reader — the progress
                // bar, the party's announce — would take the song that just ended for this one.
                status.set_position(at.as_millis() as u64);
                status.playing.store(true, Ordering::Relaxed);
            }
            Ok(AudioCmd::QueueNext { after, generation, tempo: next_tempo, song_ms: next_song_ms, shared: s, fallback_duration_ms, metadata }) => {
                let prev_failed = (after == current
                    && current != 0
                    && status.staged_gen.load(Ordering::Acquire) == generation
                    && !player.empty()
                    && status.gapless.load(Ordering::Relaxed)
                    && !status.hushed.load(Ordering::Relaxed)
                    && queued.is_none())
                    .then(|| shared.as_ref().map(|c| c.failed_flag()))
                    .flatten();
                let Some(prev_failed) = prev_failed else {
                    // Like clear_queued, leave the backend's staged stream reusable.
                    continue;
                };
                #[cfg(windows)]
                if output.defer_to_renderer(&status, shared.as_deref(), &s) {
                    continue;
                }
                let next_spec = TrackSpec::from_decoder(&s, next_tempo.inner());
                if output.remote.is_none()
                    && output.mode.is_exclusive()
                    && (next_spec.rate != output.mixer_rate || next_spec.channels != output.mixer_channels || next_spec.bits != output.want_bits)
                {
                    // Differing hardware format: let `Finished` -> `Start` switch the DAC clock.
                    continue;
                }
                let gain = norm_gain(&status, Some(&s));
                let (next_fade_out, next_norm) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(gain.to_bits())));
                let phase = Arc::new(AtomicU8::new(STAGED));
                let gate = GaplessGate { after, generation, phase: phase.clone(), prev_failed, tx: tx.clone() };
                let pending = PendingSource::new(Meter::new(*next_tempo, status.clone(), 0, next_fade_out.clone(), false, s.tempo.clone()).with_stream(&s).with_norm(next_norm.clone()).with_gate(gate));
                let source = pending.slot.clone();
                player.append(pending);
                log::debug!("audio: queued gapless generation {generation} behind {after} (norm {gain:.3})");
                queued = Some(Queued { source, generation, spec: next_spec, shared: s, fallback_duration_ms, fade_out: next_fade_out, song_ms: next_song_ms, norm: next_norm, phase, metadata });
            }
            Ok(AudioCmd::ClearNext) => {
                if clear_queued(&mut queued, &mut prepare_sent, false) {
                    log::debug!("audio: cleared queued gapless track");
                }
            }
            Ok(AudioCmd::GaplessStarted(generation)) => {
                if !queued.as_ref().is_some_and(|q| q.generation == generation) {
                    continue;
                }
                let q = queued.take().unwrap();
                // If the UI concurrently asked for a different song, don't override it.
                if status.wanted_gen.compare_exchange(current, q.generation, Ordering::AcqRel, Ordering::Relaxed).is_err() {
                    log::debug!("audio: dropping gapless generation {generation}, wanted_gen moved on");
                    // The new playback request may be taking this same staged stream.
                    clear(&mut player, &output);
                    current = 0;
                    output.seek_hold(false);
                    continue;
                }
                let _ = status.staged_gen.compare_exchange(q.generation, 0, Ordering::AcqRel, Ordering::Relaxed);
                log::debug!("audio: gapless switched {current} -> {generation}");
                if let Some(old) = shared.replace(q.shared.clone())
                    && !Arc::ptr_eq(&old, &q.shared)
                {
                    old.cancel();
                }
                current = q.generation;
                output.set_track_format(q.spec);
                output.seek_hold(false);
                let settling = pure_from.is_some_and(|at| at > Instant::now());
                output.sync_mode_flags_live(&status, !fading.is_empty(), sleep_vol, settling);
                fade_out = q.fade_out;
                song_ms = q.song_ms;
                #[cfg(windows)]
                { dolby.pcm_from = Duration::ZERO; }
                norm = q.norm;
                // The queued decoder opened non-seekable; a seek builds a new one off-thread
                // (see `SeekJob`), as a non-seekable start always does here.
                seekable = false;
                ending_sent = false;
                prepare_sent = false;
                quiet_from = None;
                let dur_ms = if q.shared.duration_ms > 0 { q.shared.duration_ms } else { q.fallback_duration_ms };
                status.duration_ms.store(dur_ms, Ordering::Relaxed);
                length = status.duration();
                show_norm(&status, Some(&q.shared));
                status.stream_ms.store(q.shared.duration_ms, Ordering::Relaxed);
                status.started_gen.store(q.generation, Ordering::Release);
                status.set_position(song_pos(&song_ms).as_millis() as u64);
                let _ = events.send(AudioEvent::GaplessAdvanced { generation: q.generation, metadata: q.metadata });
                wake();
            }
            Ok(AudioCmd::Replace { generation, seek, decoder, shared: decoder_shared, at, seekable: s }) => {
                // A stale seek (skipped past, or an Upgrade replaced the stream it was
                // built over) releases its hold on the output rather than installing a
                // decoder over the wrong source.
                if generation != current
                    || seek != seek_seq
                    || !shared.as_ref().is_some_and(|s| Arc::ptr_eq(s, &decoder_shared))
                {
                    output.seek_hold(false);
                    continue;
                }
                log::debug!("audio: seek to {at:?} via new decoder (seekable: {s})");
                #[cfg(windows)]
                { dolby.pcm_from = at; }
                seekable = s;
                let resume = std::mem::take(&mut resume_after_seek) && !status.hushed.load(Ordering::Relaxed);
                let paused = player.is_paused() && !resume;
                // The next song may have started behind this one meanwhile: it goes with it.
                if let Some(q) = &queued {
                    q.fade_out.store(SEEK_FADE_MS, Ordering::Relaxed);
                }
                // The worker stays held through the decoder switch, then drops its old buffer.
                fading.clear();
                // Silence before the seek isn't silence after it (a hidden track's start).
                quiet_from = None;
                clear_queued(&mut queued, &mut prepare_sent, true);
                let old_song_ms = std::mem::replace(&mut song_ms, Arc::new(AtomicU64::new(0)));
                // What went out from the old spot while the decoder was being built.
                // A seek the decoder didn't seek for (to the start, built over the
                // cached first block) doesn't crossfade from it: the old reader could
                // still be waiting on an undownloaded block at the abandoned spot, and
                // a fading player in the same mixer pull would stall the new spot on it.
                let heard = output.pulled() && s;
                let track = shared.as_ref().map_or_else(
                    || TrackSpec {
                        rate: rodio::Source::sample_rate(&decoder).get(),
                        channels: rodio::Source::channels(&decoder).get(),
                        bits: None,
                        lossless: false,
                        atmos: false,
                        downmixed: false,
                    },
                    |sh| TrackSpec::from_decoder(sh, &decoder),
                );
                let gain = norm_gain(&status, shared.as_deref());
                show_norm(&status, shared.as_deref());
                status.active_norm.store(gain.to_bits(), Ordering::Relaxed);
                status.meter_ramping.store(false, Ordering::Relaxed);
                norm = Arc::new(AtomicU32::new(gain.to_bits()));
                let reopen = output.remote_target().is_none()
                    && output.mode.is_exclusive()
                    && (!output.matches_exclusive_track(track) || output.default_changed());
                if reopen {
                    // Reopening the hardware rebuilds the mixer and player for the new
                    // format: there is no old spot on the new output to crossfade from,
                    // so it keeps the plain clear-and-append.
                    clear(&mut player, &output);
                    #[cfg(windows)]
                    dolby.reset_for(&status);
                    if !output.open_for_track(tx.clone(), &status, Some((&mut player, &mut fading)), track) {
                        let _ = events.send(AudioEvent::Error(tr!("audio-no-device").into()));
                        wake();
                    } else {
                        output.set_track_format(track);
                    }
                    fade_out = Arc::new(AtomicU32::new(0));
                    player.append(Meter::new(tempo(decoder, at, &song_ms), status.clone(), 0, fade_out.clone(), false, decoder_shared.tempo.clone()).with_stream(&decoder_shared).with_norm(norm.clone()));
                } else {
                    output.set_track_format(track);
                    put_in(&mut player, &output.mixer, &mut fading, &mut fade_out, &norm, &status, &old_song_ms, &decoder_shared, tempo(decoder, at, &song_ms), heard);
                }
                if let Some(s) = shared.as_ref() {
                    status.note_pull_shared(s);
                }
                if paused {
                    sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                } else {
                    resume_players(&mut output, &status, &player, &fading, sleep_vol);
                }
                held_position = None;
                rewind = None;
                pure_from = None;
                output.flush();
                output.seek_hold(false);
                // Paused, nothing else tells the UI (and the system media controls) where it is now.
                status.set_position(at.as_millis() as u64);
                status.seek_revision.fetch_add(1, Ordering::Release);
                let _ = events.send(AudioEvent::Seeked { generation, at });
                wake();
            }
            Ok(AudioCmd::Upgrade { generation, decoder, shared: s, at, seekable: s_seekable, seek, accepted, revision, mode }) => {
                if generation != current || generation != status.wanted_gen.load(Ordering::Relaxed)
                    || revision != status.quality_revision.load(Ordering::Acquire) {
                    s.cancel();
                    continue;
                }
                // The backend positioned the decoder against this revision; a seek
                // that landed since is the listener's, and is not overridden.
                if seek != status.seek_revision.load(Ordering::Acquire) {
                    log::debug!("audio: dropping upgrade generation {generation}: the listener seeked");
                    s.cancel();
                    continue;
                }
                // A route-following Windows Auto upgrade can go stale while its
                // download or device reopen runs; drop it before opening anything.
                #[cfg(windows)]
                if !mode.windows_route_matches(status.windows_immersive()) {
                    log::debug!("audio: dropping upgrade generation {generation}: Windows route policy changed");
                    s.cancel();
                    continue;
                }
                // Concurrent upgrades are ordered here, not by command arrival: an
                // older copy queued after a better one never replaces it.
                if shared.as_ref().is_none_or(|playing| !s.preferred_over(playing, mode)) {
                    log::debug!("audio: dropping upgrade generation {generation}: the playing copy is no worse");
                    s.cancel();
                    continue;
                }
                // Don't discard a staged song for an abandoned upgrade.
                if s.is_stopped() || accepted.as_ref().is_some_and(|a| a.is_closed()) {
                    s.cancel();
                    continue;
                }
                clear_queued(&mut queued, &mut prepare_sent, false);
                if queued.is_some() {
                    s.cancel();
                    continue;
                }
                log::debug!("audio: upgrade generation {generation} to hi-res stream at {at:?}");
                let track = TrackSpec::from_decoder(&s, &decoder);
                if !output.is_open() {
                    output.remote_retry = true;
                }
                let paused = player.is_paused();
                natural_drain_until = None;
                idle_release = None;
                let need_reopen = !output.is_open()
                    || output.default_changed()
                    || (output.remote_target().is_none()
                        && output.mode.is_exclusive()
                        && !output.matches_exclusive_track(track));
                // The output the new format needs is opened before anything is let go
                // of. A refusal here leaves the previous stream untouched: the backend
                // hears it as `None` and keeps its copy, instead of being told the
                // upgrade landed and then playing into a device that isn't there.
                #[cfg(windows)]
                let previous = need_reopen.then(|| dolby::PreviousMixer::save(&output));
                #[cfg(windows)]
                if need_reopen {
                    // Retire any native graph before the speculative mixer opens
                    // on the new device, so the two outputs cannot overlap.
                    dolby.reset_for(&status);
                }
                let opened = !need_reopen || output.open_for_track(tx.clone(), &status, None, track);
                if !opened {
                    let _ = events.send(AudioEvent::Error(tr!("audio-no-device").into()));
                    wake();
                }
                // The reopen can take seconds; a newer quality choice or seek
                // during it makes this decoder stale before the commit.
                #[cfg(windows)]
                status.update_windows_route(&output);
                let route_matches = {
                    #[cfg(windows)]
                    { mode.windows_route_matches(status.windows_immersive()) }
                    #[cfg(not(windows))]
                    { true }
                };
                let valid = opened && route_matches && !s.is_stopped() && generation == status.wanted_gen.load(Ordering::Acquire)
                    && revision == status.quality_revision.load(Ordering::Acquire)
                    && seek == status.seek_revision.load(Ordering::Acquire);
                let delivered = accepted.is_none_or(|reply| reply.send(valid.then_some(upgrade_seq + 1)).is_ok());
                if !valid || !delivered {
                    #[cfg(windows)]
                    if let Some(previous) = previous {
                        previous.restore(&mut output);
                        dolby::reopen_pcm(&mut output, tx.clone(), &status, &player, &fading, sleep_vol, shared.as_deref(), &norm, queued.as_ref());
                        wake();
                    }
                    s.cancel();
                    continue;
                }
                upgrade_seq += 1;
                #[cfg(windows)]
                {
                    dolby.reset_for(&status);
                    status.receiver_override.store(false, Ordering::Release);
                    dolby.pcm_from = at;
                }
                let can_xfade = !paused && !player.empty() && !status.bit_perfect() && !need_reopen;
                if can_xfade {
                    // The YouTube copy fades out under the hi-res one, like a short crossfade.
                    fade_out.store(QUICK_FADE_MS, Ordering::Relaxed);
                    let old = std::mem::replace(&mut player, Player::connect_new(&output.mixer));
                    fading.push(Fading { player: old, song_ms: song_ms.clone(), shared: shared.take(), norm: norm.clone(), out: fade_out.clone(), handoff: None, natural: false });
                    // The fading copy pulls too while the crossfade runs.
                    if let Some(s) = fading.last().and_then(|f| f.shared.as_ref()) {
                        status.note_pull_shared(s);
                    }
                } else {
                    clear(&mut player, &output);
                    fading.clear();
                    if let Some(old) = shared.take() {
                        old.cancel();
                    }
                    if !need_reopen {
                        pure_from = None;
                        output.flush();
                    }
                }
                output.set_track_format(track);
                let gain = norm_gain(&status, Some(&s));
                show_norm(&status, Some(&s));
                log::info!("audio: hi-res loudness {:?} dB, normalization gain {gain:.3}", s.loudness_db);
                sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                norm = Arc::new(AtomicU32::new(gain.to_bits()));
                fade_out = Arc::new(AtomicU32::new(0));
                let fade_in = if can_xfade { QUICK_FADE_MS } else { 0 };
                if fading.is_empty() {
                    status.active_norm.store(gain.to_bits(), Ordering::Relaxed);
                }
                status.meter_ramping.store(fade_in > 0, Ordering::Relaxed);
                let analysis = s.tempo.clone();
                status.bpm.store(s.tempo.get().copied().flatten().unwrap_or(0.0).to_bits(), Ordering::Relaxed);
                song_ms = Arc::new(AtomicU64::new(0));
                player.append(Meter::new(tempo(decoder, at, &song_ms), status.clone(), fade_in, fade_out.clone(), false, analysis).with_stream(&s).with_norm(norm.clone()));
                status.note_pull_shared(&s);
                if !paused {
                    player.play();
                }
                if s.duration_ms > 0 {
                    status.duration_ms.store(s.duration_ms, Ordering::Relaxed);
                }
                length = status.duration();
                if let Some(old) = shared.replace(s.clone())
                    && !Arc::ptr_eq(&old, &s)
                {
                    old.cancel();
                }
                seekable = s_seekable;
                ending_sent = false;
                quiet_from = None;
                status.stream_ms.store(s.duration_ms, Ordering::Relaxed);
                // The upgraded stream picks up at the same needle, not at the old one's
                // last reading.
                status.set_position(at.as_millis() as u64);
            }
            Ok(AudioCmd::SleepExpired(revision)) if sleep_revision != revision => continue,
            Ok(AudioCmd::Pause) if output.pauses() && !player.is_paused() => {
                // It stops at once, at what it was playing, and keeps the rest; playing
                // again picks up there. No fade: what it holds was sent before this.
                log::debug!("audio: pause at {:?}, the speaker pausing itself", song_pos(&song_ms));
                // As any pause: the next song chained behind for gapless doesn't start, nor
                // is it staged again until playing resumes (`hushed`).
                clear_queued(&mut queued, &mut prepare_sent, false);
                resume_after_seek = false;
                status.hushed.store(true, Ordering::Relaxed);
                output.remote.as_ref().inspect(|a| a.pause());
                held = true;
                pause_at = None;
                player.pause();
                fading.iter().for_each(|f| f.player.pause());
                held_position = Some(status.set_heard(song_pos(&song_ms)));
                status.playing.store(false, Ordering::Relaxed);
                wake();
            }
            Ok(AudioCmd::Pause | AudioCmd::SleepExpired(_)) => {
                log::debug!("audio: pause at {:?}", song_pos(&song_ms));
                // Cancel any unstarted or in-flight gapless track so pausing near the end
                // can't start the next song; resuming re-stages it if still near the end.
                clear_queued(&mut queued, &mut prepare_sent, false);
                resume_after_seek = false;
                // Fade out first; the players pause once it's done (below). Another pause
                // meanwhile (the media controls' and the window's) doesn't put that off.
                // With the fade off, it's over in a few ms.
                status.hushed.store(true, Ordering::Relaxed);
                if !player.is_paused() && pause_at.is_none() {
                    pause_fade_ms = if status.instant_pause.load(Ordering::Relaxed) {
                        INSTANT_FADE_MS
                    } else {
                        status.fade_ms.load(Ordering::Relaxed).max(PAUSE_FADE_MS)
                    };
                    pause_at = Some(Instant::now() + pause_after(pause_fade_ms));
                }
                status.playing.store(false, Ordering::Relaxed);
                // So the UI (and the system media controls) see it even when idle.
                wake();
            }
            // One crossfade at a time: skipping again mid-fade cuts over (below) instead
            // of piling a third song on. The upcoming boundary's crossfade is unrelated.
            Ok(AudioCmd::Handoff { natural })
                if !status.bit_perfect()
                    && let Some(blend) = natural.or_else(|| {
                    let ms = status.skip_fade_ms.load(Ordering::Relaxed);
                    (ms > 0).then(|| Blend { ms, automix: status.automix.load(Ordering::Relaxed) })
                })
                    && current != 0
                    && !player.is_paused()
                    && !player.empty()
                    && fading.iter().all(|f| f.player.empty()) =>
            {
                // Cancel any staged gapless track before handing the old player over to fade out.
                clear_queued(&mut queued, &mut prepare_sent, true);
                // Keeps playing at full volume until the next song starts (see `Start`).
                // In real time, at the speed it's playing.
                let left = length.map(|d| d.saturating_sub(song_pos(&song_ms)).div_f32(status.speed()));
                log::debug!("audio: handing off from generation {current}, {left:?} left");
                let old = std::mem::replace(&mut player, Player::connect_new(&output.mixer));
                fading.push(Fading { player: old, song_ms: song_ms.clone(), shared: shared.take(), norm: norm.clone(), out: fade_out.clone(), handoff: Some(HandoffFade::Waiting { since: Instant::now(), left, blend }), natural: natural.is_some() });
                current = 0;
                output.seek_hold(false);
                status.playing.store(false, Ordering::Relaxed);
                status.set_position(0);
            }
            Ok(cmd @ (AudioCmd::Stop | AudioCmd::Handoff { .. } | AudioCmd::HoldAt(_))) => {
                clear_queued(&mut queued, &mut prepare_sent, true);
                // Cut short (a skip, or stop), not a song that ended: a speaker's buffer of
                // it goes too. One that ended keeps it, the end of the song still to be heard.
                if (current != 0 && !player.empty()) || fading.iter().any(|f| !f.player.empty()) {
                    output.flush();
                }
                let draining_natural_tail = matches!(cmd, AudioCmd::Stop)
                    && current == 0
                    && fading.is_empty()
                    && output.remote.is_none()
                    && output.mode.is_exclusive()
                    && output.has_exclusive_stream()
                    && natural_drain_until.is_some_and(|at| at > Instant::now());
                if !draining_natural_tail {
                    natural_drain_until = None;
                    idle_release = None;
                }
                rewind = None;
                resume_after_seek = false;
                held_position = None;
                output.seek_hold(false);
                if !status.bit_perfect() && matches!(cmd, AudioCmd::Handoff { .. }) {
                    // Skipping again mid-crossfade: everything playing goes, quickly enough
                    // to sound like a cut but without a click, and the next song comes in
                    // at full volume.
                    for f in fading.iter_mut() {
                        f.handoff = None;
                        f.out.store(QUICK_FADE_MS, Ordering::Relaxed);
                    }
                    log::debug!("audio: skipped mid-crossfade, cutting over");
                    if current != 0 && !player.is_paused() && !player.empty() {
                        fade_out.store(QUICK_FADE_MS, Ordering::Relaxed);
                        let old = std::mem::replace(&mut player, Player::connect_new(&output.mixer));
                        fading.push(Fading { player: old, song_ms: song_ms.clone(), shared: shared.take(), norm: norm.clone(), out: fade_out.clone(), handoff: None, natural: false });
                    } else {
                        clear(&mut player, &output);
                    }
                    if let Some(old) = shared.take() {
                        old.cancel();
                    }
                } else {
                    // Cancel active/fading downloads first so closing exclusive streams unblocks immediately.
                    if let Some(old) = shared.take() {
                        old.cancel();
                    }
                    for f in &fading {
                        if let Some(s) = &f.shared {
                            s.cancel();
                        }
                    }
                    clear(&mut player, &output);
                    fading.clear();
                    pure_from = None;
                    status.meter_ramping.store(false, Ordering::Relaxed);
                    if output.remote.is_none() && output.mode.is_exclusive() && !draining_natural_tail {
                        // Release exclusive DAC/ASIO lock on explicit Stop so other apps regain audio.
                        output.close_local();
                        output.device = None;
                        output.retire_reporter();
                        output.sync_mode_flags(&status);
                    }
                }
                current = 0;
                status.mix_active.store(false, Ordering::Relaxed);
                status.mix_generation.store(0, Ordering::Release);
                status.playing.store(false, Ordering::Relaxed);
                let hold_ms = match cmd {
                    AudioCmd::HoldAt(at) => at.as_millis() as u64,
                    _ => 0,
                };
                status.set_position(hold_ms);
            }
            Ok(cmd @ (AudioCmd::Resume | AudioCmd::Seek(_) | AudioCmd::SeekLive { .. } | AudioCmd::SeekFailed { .. })) => 'seek: {
                let (pos, live) = match cmd {
                    AudioCmd::Resume => {
                        log::debug!("audio: resume (generation {current})");
                        if current == 0 {
                            continue 'commands;
                        }
                        output.remote_retry = true;
                        // Headphones may have come back (or gone) while paused.
                        if !output.is_open() || output.default_changed() {
                            let was_bp = status.bit_perfect();
                            #[cfg(windows)]
                            dolby.reset_for(&status);
                            output.open(tx.clone(), &status);
                            sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                            if status.bit_perfect() != was_bp {
                                sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
                            }
                        }
                        if std::mem::take(&mut held) {
                            if output.generation == output_generation {
                                output.remote.as_ref().inspect(|a| a.resume());
                            } else if held_position.is_some() {
                                rewind = held_position;
                            }
                        }
                        held_position = None;
                        // The sleep pause can still be fading out: resuming after it went
                        // off is at full volume, a timer still running keeps fading.
                        if sleep_hush && sleep.is_none() {
                            sleep_vol = 1.0;
                        }
                        sleep_hush = false;
                        status.hushed.store(false, Ordering::Relaxed);
                        pause_at = None;
                        status.playing.store(true, Ordering::Relaxed);
                        let Some(pos) = rewind else {
                            resume_players(&mut output, &status, &player, &fading, sleep_vol);
                            wake();
                            break 'seek;
                        };
                        wake();
                        // Keep the last-heard point until a decoder actually lands.
                        player.pause();
                        fading.iter().for_each(|f| f.player.pause());
                        resume_after_seek = true;
                        if output.seeking {
                            break 'seek;
                        }
                        recovering_rewind = true;
                        (pos, None)
                    }
                    AudioCmd::SeekLive { pos, at } => {
                        recovering_rewind = false;
                        (pos + at.elapsed(), Some((pos, at)))
                    }
                    AudioCmd::Seek(pos) => {
                        recovering_rewind = false;
                        (pos, None)
                    }
                    AudioCmd::SeekFailed { generation, seek, event } => {
                        if generation != current || seek != seek_seq {
                            continue 'commands;
                        }
                        let interrupted = matches!(event, AudioEvent::Interrupted { .. });
                        let _ = events.send(event);
                        wake();
                        if !interrupted && !recovering_rewind && resume_after_seek
                            && !status.hushed.load(Ordering::Relaxed) && let Some(pos) = rewind
                        {
                            recovering_rewind = true;
                            (pos, None)
                        } else {
                            output.seek_hold(false);
                            if std::mem::take(&mut resume_after_seek) && !status.hushed.load(Ordering::Relaxed) {
                                resume_players(&mut output, &status, &player, &fading, sleep_vol);
                            }
                            break 'seek;
                        }
                    }
                    _ => unreachable!(),
                };
                seek_seq += 1;
                if current == 0 {
                    continue 'commands;
                }
                // Silence before the seek isn't silence after it (a hidden track's start).
                quiet_from = None;
                clear_queued(&mut queued, &mut prepare_sent, false);
                // Seeking ends a crossfade: the new song alone from here.
                for f in &fading {
                    f.out.store(QUICK_FADE_MS, Ordering::Relaxed);
                }
                // A seekable decoder already indexed the (fully downloaded) file. Without a
                // local device to take the seek, a new decoder (below) instead. Likewise for a
                // podcast feed's file not all in memory: its seek reads at the new spot,
                // which would wait on the download inside the device's callback. A windowed
                // file's seek reads may hit blocks already dropped behind the reader, which
                // waits the same way. A speaker can stop pulling while doing network I/O.
                // Those seeks rebuild off-thread too.
                let in_place = seekable && shared.as_ref().is_none_or(|s| (!s.feed && !s.windowed()) || s.is_complete());
                if in_place && output.has_local_stream() && !output.seeking && player.try_seek(pos).is_ok() {
                    output.flush();
                    #[cfg(windows)]
                    { dolby.pcm_from = pos; }
                    rewind = None;
                    if std::mem::take(&mut resume_after_seek) && !status.hushed.load(Ordering::Relaxed) {
                        resume_players(&mut output, &status, &player, &fading, sleep_vol);
                    }
                    log::debug!("audio: seek to {pos:?} in place");
                    pure_from = None;
                    status.set_position(pos.as_millis() as u64);
                    status.seek_revision.fetch_add(1, Ordering::Release);
                    let _ = events.send(AudioEvent::Seeked { generation: current, at: pos });
                    output.sync_mode_flags_live(&status, !fading.is_empty(), sleep_vol, false);
                    wake();
                    continue 'commands;
                }
                // The playing decoder was opened non-seekable for a fast start. Build a
                // seekable one over the same buffer off-thread (it needs every fragment
                // header, so it may wait for the download) and swap it in. Back to the
                // start, a fresh non-seekable decoder is enough and opens at once.
                if let Some(s) = shared.clone() {
                    output.seek_hold(true);
                    schedule_seek(&seek_job, &seek_busy, &tx, SeekJob { shared: s, pos, live, generation: current, seek: seek_seq });
                }
            }
            // Failing here is `Start`'s to report. Wait for `Start` in Exclusive/ASIO so we
            // open the hardware clock once at the song's exact sample rate.
            Ok(AudioCmd::Warm) => {
                if !output.is_open() && !(output.mode.is_exclusive() && output.remote_target().is_none()) {
                    output.remote_retry = true;
                    #[cfg(windows)]
                    dolby.reset_for(&status);
                    output.open(tx.clone(), &status);
                }
            }
            Ok(AudioCmd::DeviceLost(generation)) => {
                if generation != output.generation {
                    continue;
                }
                #[cfg(windows)]
                dolby.reset_for(&status);
                #[cfg(windows)]
                status.receiver_override.store(false, Ordering::Release);
                #[cfg(windows)]
                let failed_ddplus = output.exclusive.as_ref().and_then(|s| s.encoded.as_ref()).map(|song| song.id);
                let was = output.device.clone();
                // A speaker that hung up (on to another device, or turned off) isn't taken
                // straight back: playing again tries it.
                if output.remote.is_some() {
                    output.remote_retry = false;
                    output.notice = Some("Lost the speaker".to_owned());
                    *status.remote.lock().unwrap() = RemoteState::Failed("Lost the speaker".to_owned());
                }
                let was_bp = status.bit_perfect();
                #[cfg(windows)]
                if failed_ddplus.is_some() {
                    status.master_muted.store(true, Ordering::Release);
                }
                output.open(tx.clone(), &status);
                // A display can accept the format and then fail every write.
                // Keep the recovered PCM client rather than reopening in a loop.
                #[cfg(windows)]
                if output.device == was && let Some(id) = failed_ddplus {
                    dolby.failed_on(id, output.generation);
                }
                if status.bit_perfect() != was_bp {
                    sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
                }
                sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                wake();
                // The device itself went away, not a hiccup on the same one: pause, as
                // unplugging headphones does, rather than carry on out of the speakers.
                if output.device != was && !player.is_paused() && (current != 0 || !fading.is_empty()) {
                    log::info!("audio: output device gone, pausing");
                    clear_queued(&mut queued, &mut prepare_sent, false);
                    status.hushed.store(true, Ordering::Relaxed);
                    status.silence();
                    pause_at = None;
                    player.pause();
                    fading.iter().for_each(|f| f.player.pause());
                    status.playing.store(false, Ordering::Relaxed);
                    wake();
                }
            }
            Ok(AudioCmd::SetDestination(to)) => {
                log::info!("audio: playing on {to:?}");
                if to.is_remote() {
                    destination::discover();
                }
                // The same picked again (the menu stays open) leaves a connection going on
                // as it is. A retry after a failure still connects: `remote_retry` is on
                // again, and the card in use isn't the speakers.
                if to != output.destination {
                    *status.remote.lock().unwrap() = RemoteState::Idle;
                    output.fallback_reason = None;
                }
                output.destination = to;
                output.remote_retry = true;
                // Speakers no longer picked aren't to be played on once they're connected,
                // even with no sound card to open in their place.
                if output.connecting.as_ref().is_some_and(|(k, _)| *k != output.destination.key()) {
                    output.connecting = None;
                }
                // A device let go while idle opens again with the next song.
                if !output.is_open() || output.default_changed() {
                    idle_release = None;
                    natural_drain_until = None;
                    if current == 0 && fading.is_empty() && output.mode.is_exclusive() && output.remote_target().is_none() {
                        output.close();
                        output.device = None;
                        status.remote_gone();
                        output.sync_mode_flags(&status);
                    } else {
                        let was_bp = status.bit_perfect();
                        #[cfg(windows)]
                        if output.encoded() {
                            status.master_muted.store(true, Ordering::Release);
                        }
                        output.open(tx.clone(), &status);
                        sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                        if status.bit_perfect() != was_bp {
                            sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
                        }
                    }
                } else {
                    output.sync_mode_flags(&status);
                    sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                }
                wake();
            }
            Ok(AudioCmd::SetOutputMode { mode, asio_device, destination }) => {
                let mode = if cfg!(windows) { mode } else { OutputMode::Shared };
                log::info!("audio: output mode -> {:?} (asio: {:?})", mode, asio_device);
                let prev_pulled = output.pulled();
                let prev_latency = status.latency();
                if let Some(to) = destination {
                    log::info!("audio: playing on {to:?}");
                    if to.is_remote() {
                        destination::discover();
                    }
                    if to != output.destination {
                        *status.remote.lock().unwrap() = RemoteState::Idle;
                        output.fallback_reason = None;
                    }
                    output.destination = to;
                    output.remote_retry = true;
                    if output.connecting.as_ref().is_some_and(|(k, _)| *k != output.destination.key()) {
                        output.connecting = None;
                    }
                    if output.remote_target().is_none() && output.remote.take().is_some() {
                        output.retire_reporter();
                        status.remote_gone();
                    }
                }
                output.mode = mode;
                output.asio_device = asio_device;
                output.fallback_reason = None;
                idle_release = None;
                natural_drain_until = None;
                if output.remote.is_some() {
                    output.sync_mode_flags(&status);
                    wake();
                    continue 'commands;
                }
                if current == 0 && fading.is_empty() {
                    output.close();
                    output.device = None;
                    status.remote_gone();
                    output.sync_mode_flags(&status);
                    wake();
                    continue 'commands;
                }
                if mode.is_exclusive() {
                    // A staged gapless entry was staged over the mixer the switch reopens
                    // at; only one whose format fits that output can start through the
                    // gate. The rest are cancelled, and `Finished` starts them through
                    // open_for_track, which negotiates the hardware for their own format.
                    let staged_fits = queued.as_ref().is_some_and(|q| q.spec.rate == output.mixer_rate && q.spec.channels == output.mixer_channels);
                    if !staged_fits {
                        clear_queued(&mut queued, &mut prepare_sent, false);
                    }
                }
                if !mode.is_exclusive() || (output.want_rate == output.mixer_rate && output.want_channels == output.mixer_channels) {
                    #[cfg(windows)]
                    if output.encoded() {
                        status.master_muted.store(true, Ordering::Release);
                    }
                    output.open(tx.clone(), &status);
                } else {
                    let can_reseek = shared.as_ref().is_some_and(|s| (!s.feed && !s.windowed()) || s.is_complete());
                    if can_reseek && let Some(s) = shared.clone() {
                        seek_seq += 1;
                        let raw_pos = song_pos(&song_ms);
                        let pos = if !player.is_paused() && !output.seeking && prev_pulled {
                            raw_pos.saturating_sub(prev_latency)
                        } else {
                            held_position.or(rewind).unwrap_or(raw_pos)
                        };
                        resume_after_seek |= !player.is_paused();
                        player.pause();
                        fading.iter().for_each(|f| f.player.pause());
                        output.seek_hold(true);
                        schedule_seek(&seek_job, &seek_busy, &tx, SeekJob { shared: s, pos, live: None, generation: current, seek: seek_seq });
                    } else {
                        #[cfg(windows)]
                        if output.encoded() {
                            status.master_muted.store(true, Ordering::Release);
                        }
                        output.open(tx.clone(), &status);
                    }
                }
                sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
                sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                wake();
            }
            Ok(AudioCmd::SetBitPerfect(on)) => {
                let was_bp = status.bit_perfect();
                status.bit_perfect_pref.store(on, Ordering::Relaxed);
                output.sync_mode_flags_live(&status, !fading.is_empty(), sleep_vol, pure_from.is_some());
                sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
                if status.bit_perfect() {
                    clear_queued(&mut queued, &mut prepare_sent, false);
                    if !was_bp && current != 0 && !player.is_paused() {
                        pure_from = Some(Instant::now() + status.latency() + tempo_block_pad(output.mixer_rate));
                    }
                } else {
                    pure_from = None;
                }
                wake();
            }
            Ok(AudioCmd::SetLockVolume(on)) => {
                let was_gain = bar_gain(&status, &output);
                status.lock_volume_pref.store(on, Ordering::Relaxed);
                output.sync_mode_flags_live(&status, !fading.is_empty(), sleep_vol, pure_from.is_some());
                sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                if was_gain != 1.0 && bar_gain(&status, &output) == 1.0 && current != 0 && !player.is_paused() && status.bit_perfect() {
                    pure_from = Some(Instant::now() + status.latency() + tempo_block_pad(output.mixer_rate));
                }
                wake();
            }
            Ok(AudioCmd::OpenAsioPanel) => {
                #[cfg(windows)]
                {
                    if let Some(stream) = &output.asio {
                        stream.open_panel();
                    } else if let Err(e) = asio::open_control_panel_offline(output.asio_device.as_deref()) {
                        let _ = events.send(AudioEvent::Error(format!("ASIO control panel unavailable: {e}")));
                        wake();
                    }
                }
            }
            Ok(AudioCmd::SleepAt(at)) => {
                sleep_revision = sleep_revision.wrapping_add(1);
                // Cancellation can arrive after the timer hushed playback but before its queued pause.
                if at.is_none() {
                    sleep_hush = false;
                }
                sleep = at.map(|at| SleepTimer::new(at, Instant::now()));
            }
            Ok(AudioCmd::Connected { attempt, name, kind, session }) => {
                if output.handshake.as_ref().is_some_and(|(_, a)| *a == attempt) {
                    output.handshake = None;
                }
                // Let go of (or another picked) meanwhile: its session goes.
                if !output.connecting.as_ref().is_some_and(|(_, active)| *active == attempt) {
                    continue;
                }
                output.connecting = None;
                let was_bp = status.bit_perfect();
                #[cfg(windows)]
                dolby.reset_for(&status);
                if !output.connected(&name, kind, session, tx.clone(), &status) && !output.open(tx.clone(), &status) {
                    let _ = events.send(AudioEvent::Error(tr!("audio-no-device").into()));
                }
                sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                if status.bit_perfect() != was_bp {
                    sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
                }
                wake();
            }
            Ok(cmd @ (AudioCmd::Volume { .. } | AudioCmd::LogVolume(_) | AudioCmd::Refresh)) => {
                match cmd {
                    AudioCmd::LogVolume(on) => status.volume.lock().unwrap().set_curve(on),
                    AudioCmd::Volume { value, speaker, logarithmic } => {
                        let was_gain = bar_gain(&status, &output);
                        let active = output.remote.as_ref().map(|_| output.generation);
                        if !(speaker.is_none() && status.volume_locked())
                            && status.volume.lock().unwrap().edit(value, speaker, logarithmic, active)
                        {
                            output.remote.as_ref().inspect(|a| a.set_volume(value));
                        }
                        if speaker.is_none() && output.exclusive_armed_or_active() {
                            if was_gain != 1.0 && bar_gain(&status, &output) == 1.0 && current != 0 && !player.is_paused() && status.bit_perfect() {
                                pure_from = Some(Instant::now() + status.latency() + tempo_block_pad(output.mixer_rate));
                            }
                            output.sync_mode_flags_live(&status, !fading.is_empty(), sleep_vol, pure_from.is_some());
                        }
                    }
                    _ => {}
                }
                sync_players_volume(&player, &fading, &status, &output, sleep_vol);
                wake();
                // The level may be what changed.
                sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
        }

        if sleep.is_some_and(|t| t.at <= Instant::now()) {
            sleep = None;
            sleep_hush = true;
            log::info!("audio: sleep timer, pausing");
            let _ = tx.send(AudioCmd::SleepExpired(sleep_revision));
        }
        if current != 0 && dev_lost.is_some_and(|lost| song_pos(&song_ms) >= lost) {
            dev_lost = None;
            log::info!("audio: dev hook: output device lost");
            output.close();
            output.device = Some("dev-hook-gone".into());
            output.lost.store(true, Ordering::Relaxed);
            let _ = tx.send(AudioCmd::DeviceLost(output.generation));
        }
        // A pause has faded out (the quick way, if the fade was turned off on the way).
        let now = Instant::now();
        let instant = status.instant_pause.load(Ordering::Relaxed);
        let fade_ms = status.fade_ms.load(Ordering::Relaxed).max(PAUSE_FADE_MS);
        if instant {
            pause_at = pause_due(pause_at, true, now);
            pause_fade_ms = INSTANT_FADE_MS;
        } else if pause_at.is_some() && fade_ms != pause_fade_ms {
            let faded = f32::from_bits(status.faded.load(Ordering::Relaxed));
            pause_at = Some(retarget_pause(now, fade_ms, faded));
            pause_fade_ms = fade_ms;
        }
        if pause_at.is_some_and(|at| at <= now) {
            pause_at = None;
            status.silence();
            player.pause();
            fading.iter().for_each(|f| f.player.pause());
            // A speaker would otherwise play on for its buffer's length: it stops now, and
            // playing again goes back to what it last played.
            if output.remote.is_some() && !output.pauses() && current != 0 {
                output.flush();
                rewind = Some(status.set_heard(song_pos(&song_ms)));
            }
        }
        if let Some(notice) = output.notice.take() {
            let _ = events.send(AudioEvent::Error(notice));
            wake();
        }
        // Follow the default device while playing (headphones connecting take over).
        // A failed device is `DeviceLost`'s to handle (it decides whether to pause).
        if output.needs_refresh((current != 0 || !fading.is_empty()) && !player.is_paused(), now) {
            let was_bp = status.bit_perfect();
            #[cfg(windows)]
            dolby.reset_for(&status);
            output.open(tx.clone(), &status);
            sync_players_volume(&player, &fading, &status, &output, sleep_vol);
            if status.bit_perfect() != was_bp {
                sync_norm_gains(&status, shared.as_deref(), &norm, queued.as_ref(), &fading);
            }
            wake();
        }
        // Probe the selected Windows endpoint periodically, and immediately when
        // the selection changes. A same-id format change resets the native
        // renderer and reconnects the current stream without waiting for a new song.
        #[cfg(windows)]
        {
            let now = Instant::now();
            let selected = output.windows_selected_id();
            let changed_selection = selected.as_deref() != windows_probed_id.as_deref();
            if let Some(id) = selected {
                if changed_selection || now.saturating_duration_since(last_windows_probe) >= DEVICE_CHECK {
                    last_windows_probe = now;
                    let previous_info = status.windows_endpoint_info();
                    let previous = previous_info.endpoint.id.eq_ignore_ascii_case(&id).then_some(&previous_info);
                    let probed = spatial::probe(&id, previous, output.exclusive.is_some());
                    let ok = probed.is_some();
                    let info = probed.unwrap_or_else(|| spatial::unavailable(&id));
                    let change = status.publish_windows_endpoint(&id, info, ok);
                    windows_probed_id = Some(id.clone());
                    if change != spatial::EndpointChange::None {
                        if matches!(change, spatial::EndpointChange::Device | spatial::EndpointChange::Format) {
                            log::info!("audio: Windows endpoint {id:?} changed ({change:?})");
                            dolby.reset_for(&status);
                            status.receiver_override.store(false, Ordering::Release);
                        }
                        if change == spatial::EndpointChange::Format {
                            output.config_dirty = true;
                            if current != 0 && !player.is_paused() && output.remote.is_none() && output.is_open() {
                                dolby::reopen_pcm(&mut output, tx.clone(), &status, &player, &fading, sleep_vol,
                                    shared.as_deref(), &norm, queued.as_ref());
                            }
                        }
                        wake();
                    }
                }
                status.update_windows_route(&output);
            } else {
                last_windows_probe = now;
                let had_endpoint = windows_probed_id.is_some()
                    || status.windows_endpoint_info() != spatial::EndpointInfo::default();
                if had_endpoint {
                    dolby.reset_for(&status);
                    status.receiver_override.store(false, Ordering::Release);
                    wake();
                }
                status.clear_windows_endpoint();
                windows_probed_id = None;
            }
        }
        // A speaker that held a pause gone (another device picked): what it held is lost,
        // so playing again goes back to what it last played.
        if held && (!output.pauses() || output.generation != output_generation) {
            held = false;
            if current != 0 {
                rewind = held_position.take();
            }
        }
        if output.sync_slider(&status) {
            // Normalization is each song's `Meter`'s, not the players'.
            let v = bar_gain(&status, &output) * sleep_vol;
            status.master_muted.store(v <= 0.0 || native_pending(&status), Ordering::Relaxed);
            player.set_volume(v);
            for f in &fading {
                f.player.set_volume(v);
            }
            // The slider may have just become the speaker's own level.
            wake();
        }
        if !fading.is_empty() {
            if let Some(f) = fading.iter().find(|f| f.natural) {
                status.sample_outgoing(song_pos(&f.song_ms), !f.player.is_paused() && !f.player.empty());
            }
            // The next song is taking too long: don't hold this one up any longer.
            let now = Instant::now();
            for f in &mut fading {
                f.expire_wait(now);
            }
            fading.retain(|f| {
                if f.player.empty() {
                    if let Some(s) = &f.shared {
                        s.cancel();
                    }
                    false
                } else {
                    true
                }
            });
            if fading.is_empty() {
                status.mix_active.store(false, Ordering::Relaxed);
                if current == 0 && output.remote.is_none() && output.mode.is_exclusive() && output.has_exclusive_stream() {
                    // Schedule a full hardware drain from when the final fading player empties
                    // rather than closing the stream on an earlier rearmed deadline.
                    let drain = status.latency().max(Duration::from_millis(250)).min(Duration::from_secs(2));
                    idle_release = Some(Instant::now() + drain);
                }
                wake();
                log::debug!("audio: crossfade done");
            }
        }
        if current != 0 {
            let pos = song_pos(&song_ms);
            let reported = if player.is_paused() { held_position.or(rewind).unwrap_or(pos) } else { pos };
            status.set_position(reported.as_millis() as u64);
            // Start the next song early, to crossfade into it. Not for songs barely
            // longer than the fade, nor while a pause fades out (it'd start the next one
            // playing). (The fade's in real time: more of the song when faster.)
            let automix = status.automix.load(Ordering::Relaxed);
            let blend = Blend { ms: mix_ms(&status, length, automix), automix };
            let crossfade = Duration::from_millis(blend.ms as u64).mul_f32(status.speed());
            if !ending_sent
                && !crossfade.is_zero()
                && !status.chain_next.load(Ordering::Relaxed)
                && !status.hushed.load(Ordering::Relaxed)
                && !status.stop_at_end.load(Ordering::Relaxed)
                && let Some(d) = length
                && d > crossfade * 2
                && pos + crossfade >= d
                // Not a podcast feed's file: the ads its host puts in make it run longer
                // than YouTube Music's length, so it plays to its real end.
                && shared.as_ref().is_some_and(|s| s.error().is_none() && !s.feed)
            {
                // The UI can advance the queue and publish a new boundary before it
                // sends Start. Keep the length that triggered this Ending.
                ending_sent = true;
                status.sample_outgoing(pos, !player.is_paused());
                let _ = events.send(AudioEvent::Ending { generation: current, blend });
                wake();
            }
            // Stage the next song's decoder ahead of the end so it chains sample-accurately.
            // Not a podcast feed's file, for the same reason `Ending` isn't.
            let stage_before = GAPLESS_STAGE_BEFORE.mul_f32(status.speed());
            if !prepare_sent
                && queued.is_none()
                && (crossfade.is_zero() || status.chain_next.load(Ordering::Relaxed))
                && status.gapless.load(Ordering::Relaxed)
                && !status.stop_at_end.load(Ordering::Relaxed)
                && !status.hushed.load(Ordering::Relaxed)
                && let Some(d) = length
                && pos + stage_before >= d
                && shared.as_ref().is_some_and(|s| s.error().is_none() && !s.feed)
            {
                prepare_sent = true;
                let _ = events.send(AudioEvent::PrepareNext { generation: current });
                wake();
            }
            // Silence to the end (or before a hidden track): over now, as if it had ended.
            // Not once the next song chained behind it has started (the level and position
            // are still catching up to it), nor while a seek is on its way.
            let next_started = queued.as_ref().is_some_and(|q| q.phase.load(Ordering::Acquire) == STARTED);
            if !status.skip_silence.load(Ordering::Relaxed) {
                quiet_from = None;
            } else if !status.hushed.load(Ordering::Relaxed)
                && !next_started
                && !seek_busy.load(Ordering::Acquire)
                && silent_tail(&mut quiet_from, status.level(), pos, length)
            {
                if queued.is_some() {
                    // The next song is chained behind for gapless: end only this one, and the
                    // next goes on from it without a gap, as at its real end.
                    if fade_out.load(Ordering::Relaxed) != QUICK_FADE_MS {
                        log::info!("audio: silent from {:?} on, going on to the next song", quiet_from);
                        fade_out.store(QUICK_FADE_MS, Ordering::Relaxed);
                    }
                } else {
                    log::info!("audio: silent from {:?} on, ending the song there", quiet_from);
                    clear(&mut player, &output);
                }
            }
            // Paused just before the end, the song's over only once it's played again:
            // the next one mustn't start playing.
            #[cfg(windows)]
            let ended = !status.hushed.load(Ordering::Relaxed)
                && dolby.ended(&mut output, &status, current, shared.as_deref(), &mut player);
            #[cfg(not(windows))]
            let ended = player.empty() && !status.hushed.load(Ordering::Relaxed);
            if ended {
                clear_queued(&mut queued, &mut prepare_sent, true);
                // A failed download ends the decoder early: that's not the song ending.
                let event = match shared.as_ref().and_then(|s| s.failure()) {
                    Some(failure) => AudioEvent::Interrupted { generation: current, at: song_pos(&song_ms), failure },
                    None => AudioEvent::Finished { generation: current },
                };
                let natural_end = matches!(event, AudioEvent::Finished { .. });
                let _ = events.send(event);
                current = 0;
                output.seek_hold(false);
                shared = None;
                status.playing.store(false, Ordering::Relaxed);
                if output.remote.is_none() && output.mode.is_exclusive() && output.has_exclusive_stream() {
                    let drain = status.latency().max(Duration::from_millis(250)).min(Duration::from_secs(2));
                    let until = Instant::now() + drain;
                    idle_release = Some(until);
                    if natural_end {
                        natural_drain_until = Some(until);
                    }
                }
                wake();
            }
        }
        if idle_release.is_some_and(|at| at <= Instant::now()) {
            if current == 0 && !fading.is_empty() {
                let drain = status.latency().max(Duration::from_millis(250)).min(Duration::from_secs(2));
                idle_release = Some(Instant::now() + drain);
            } else {
                idle_release = None;
                natural_drain_until = None;
                if current == 0 && fading.is_empty() && output.remote.is_none() && output.mode.is_exclusive() {
                    log::debug!("audio: releasing exclusive device after idle drain");
                    output.close_local();
                    output.device = None;
                    output.retire_reporter();
                    output.sync_mode_flags(&status);
                    wake();
                }
            }
        }
        // The sleep timer's fade, and the volume back once it's over or called off.
        let paused = player.is_paused();
        sleep_hush &= !paused;
        let now = Instant::now();
        let target = sleep_gain(sleep, sleep_hush, paused, now);
        let next = if target > sleep_vol && !paused {
            let last = sleep_rise.replace(now).unwrap_or(now);
            (sleep_vol + (now - last).as_secs_f32() / SLEEP_RISE.as_secs_f32()).min(target)
        } else {
            target
        };
        if next == target {
            sleep_rise = None;
        }
        if pure_from.is_some_and(|at| at <= now) {
            pure_from = None;
        }
        if next != sleep_vol {
            sleep_vol = next;
            let v = bar_gain(&status, &output) * sleep_vol;
            status.master_muted.store(v <= 0.0 || native_pending(&status), Ordering::Relaxed);
            player.set_volume(v);
            for f in &fading {
                f.player.set_volume(v);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let source = shared.as_ref().and_then(|s| s.native.as_ref()).filter(|_| {
                current != 0 && !player.empty() && output.sink.is_some()
                    && matches!(output.destination, Destination::Local(None))
                    && output.remote.is_none() && fading.is_empty()
                    && status.native_effects_bypassed()
                    && fade_out.load(Ordering::Relaxed) == 0
                    && !status.meter_ramping.load(Ordering::Relaxed)
                    && !queued.as_ref().is_some_and(|q| q.phase.load(Ordering::Acquire) == STARTED)
            });
            let at = song_pos(&song_ms).saturating_sub(status.latency());
            let level = f32::from_bits(status.active_norm.load(Ordering::Relaxed))
                * (1.0 - f32::from_bits(status.faded.load(Ordering::Relaxed)));
            let seek_revision = status.seek_revision.load(Ordering::Acquire);
            let active = native.update(source, at.as_millis() as u64, player.is_paused(), player.volume(), level, seek_revision);
            if status.native_dolby.swap(active, Ordering::Release) != active {
                wake();
            }
        }
        #[cfg(windows)]
        if dolby.sync(&mut output, &status, &tx, current, shared.as_ref(), &mut player, &mut song_ms,
            &norm, &fade_out, &fading, queued.as_ref(), sleep_vol, sleep.is_some(), pure_from.is_some(), length)
        {
            wake();
        }
        if output.sync_mode_flags_live(&status, !fading.is_empty(), sleep_vol, pure_from.is_some()) {
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surround_outputs_open_as_stereo() {
        assert_eq!(output_channels(1), 1);
        assert_eq!(output_channels(2), 2);
        assert_eq!(output_channels(6), 2);
        assert_eq!(output_channels(8), 2);
    }

    /// ALSA as it lists a PC's outputs under PipeWire (this one's, cut down): the plugins
    /// and servers, then each card's ways to one output.
    fn alsa_listing() -> Vec<OutputDevice> {
        let generic = "HD-Audio Generic, ALC897 Analog";
        [
            ("null", "Discard all samples (playback) or generate zero samples (capture)"),
            ("samplerate", "Rate Converter Plugin Using Samplerate Library"),
            ("jack", "JACK Audio Connection Kit"),
            ("pipewire", "PipeWire Sound Server"),
            ("pulse", "PulseAudio Sound Server"),
            ("default", "Default ALSA Output (currently PipeWire Media Server)"),
            ("hdmi:CARD=HDMI,DEV=0", "HDA ATI HDMI, DELL S2421HGF"),
            ("hdmi:CARD=HDMI,DEV=1", "HDA ATI HDMI, BenQ GW2490E"),
            ("usbstream:CARD=HDMI", "HDA ATI HDMI"),
            ("sysdefault:CARD=Generic", generic),
            ("front:CARD=Generic,DEV=0", generic),
            ("surround51:CARD=Generic,DEV=0", generic),
            ("iec958:CARD=Generic,DEV=0", "HD-Audio Generic, ALC897 Digital"),
            ("hw:CARD=1,DEV=3", "HDA ATI HDMI, DELL S2421HGF"),
            ("plughw:CARD=1,DEV=3", "HDA ATI HDMI, DELL S2421HGF"),
            ("hw:CARD=2,DEV=0", generic),
            ("plughw:CARD=2,DEV=0", generic),
            ("hw:CARD=2,DEV=1", "HD-Audio Generic, ALC897 Digital"),
            ("plughw:CARD=2,DEV=1", "HD-Audio Generic, ALC897 Digital"),
        ]
        .into_iter()
        .map(|(pcm, name)| OutputDevice { id: format!("alsa:{pcm}"), name: name.into() })
        .collect()
    }

    fn ids(list: &[OutputDevice]) -> Vec<&str> {
        list.iter().map(|d| d.id.as_str()).collect()
    }

    #[test]
    fn a_sound_server_is_offered_where_alsas_default_isnt_it() {
        // ALSA's default plays on the card itself (PipeWire's plugin there, but not made the
        // default): ALSA then lists no `default`, only each card's. PipeWire is the only way
        // to its other outputs, Bluetooth headphones among them (#397).
        let on_card = |list: Vec<OutputDevice>| list.into_iter().filter(|d| d.id != "alsa:default").collect::<Vec<_>>();
        let offered_ids = |list| ids(&offered(list, None)).iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let listed = offered_ids(on_card(alsa_listing()));
        assert!(listed.contains(&"alsa:pipewire".to_owned()) && !listed.contains(&"alsa:pulse".to_owned()), "{listed:?}");
        // The fork's listing offers seven card outputs (see `alsa_offers_each_output_once`).
        assert_eq!(listed.len(), 8);
        // Only PulseAudio: that's offered.
        let no_pipewire = |list: Vec<OutputDevice>| list.into_iter().filter(|d| d.id != "alsa:pipewire").collect::<Vec<_>>();
        assert!(offered_ids(on_card(no_pipewire(alsa_listing()))).contains(&"alsa:pulse".to_owned()));
        // The default is the server already: not offered twice (`alsa_offers_each_output_once`).
        let pulse_default = no_pipewire(alsa_listing()).into_iter().map(|d| if d.id == "alsa:default" { OutputDevice { name: "Default ALSA Output (currently PulseAudio Sound Server)".into(), ..d } } else { d }).collect();
        assert!(!offered_ids(pulse_default).contains(&"alsa:pulse".to_owned()));
    }

    #[test]
    fn alsa_offers_each_output_once() {
        let offered = offered(alsa_listing(), None);
        // The named and numeric card IDs can't be matched from the strings alone.
        assert_eq!(ids(&offered), [
            "alsa:sysdefault:CARD=Generic", "alsa:plughw:CARD=2,DEV=0",
            "alsa:iec958:CARD=Generic,DEV=0", "alsa:plughw:CARD=2,DEV=1",
            "alsa:hdmi:CARD=HDMI,DEV=1", "alsa:hdmi:CARD=HDMI,DEV=0", "alsa:plughw:CARD=1,DEV=3",
        ]);
        assert_eq!(offered[0].name, "HD-Audio Generic, ALC897 Analog");
    }

    #[test]
    fn a_picked_output_stays_listed_as_it_was_picked() {
        // Picked before the list was cut down: shown, not "not connected", and in place of
        // the way the list would offer that output.
        for picked in ["alsa:hw:CARD=2,DEV=0", "alsa:pipewire"] {
            let offered = offered(alsa_listing(), Some(picked));
            assert!(ids(&offered).contains(&picked), "{picked}");
            assert_eq!(offered.len(), if picked.contains("pipewire") { 8 } else { 7 }, "{picked}");
            assert!(!picked.contains("hw:") || !ids(&offered).contains(&"alsa:plughw:CARD=2,DEV=0"));
        }
    }

    #[test]
    fn identical_alsa_names_do_not_hide_other_cards_or_devices() {
        let all = ["hw:CARD=Dac,DEV=0", "plughw:DEV=0,CARD=Dac", "sysdefault:CARD=Dac",
            "plughw:CARD=Dac_1,DEV=0", "plughw:CARD=Dac,DEV=1"]
            .into_iter()
            .map(|pcm| OutputDevice { id: format!("alsa:{pcm}"), name: "USB Audio".into() })
            .collect::<Vec<_>>();
        assert_eq!(ids(&offered(all.clone(), None)), [
            "alsa:sysdefault:CARD=Dac", "alsa:plughw:CARD=Dac_1,DEV=0", "alsa:plughw:CARD=Dac,DEV=1",
        ]);
        assert_eq!(ids(&offered(all, Some("alsa:hw:CARD=Dac,DEV=0"))), [
            "alsa:hw:CARD=Dac,DEV=0", "alsa:plughw:CARD=Dac_1,DEV=0", "alsa:plughw:CARD=Dac,DEV=1",
        ]);
    }

    /// `resolve` with `up` the outputs that play, returning what it picked and what it tried.
    fn resolve_with(state: &mut StandIn<&'static str>, now: Instant, up: &[&str]) -> (Option<&'static str>, Vec<&'static str>) {
        let tried = std::cell::RefCell::new(Vec::new());
        let plays = |d: &&'static str| {
            tried.borrow_mut().push(*d);
            up.contains(d)
        };
        let picked = resolve(state, now, "alsa:default", plays, || vec!["alsa:pipewire", "alsa:sysdefault:CARD=Generic"]);
        (picked, tried.into_inner())
    }

    fn stand_in() -> StandIn<&'static str> {
        StandIn { resolved: None, failed: Vec::new() }
    }

    #[test]
    fn a_default_that_cant_play_is_tried_again_while_nothing_plays() {
        let (mut state, now) = (stand_in(), Instant::now());
        // At login, before the sound server is up: nothing plays, and nothing's kept.
        assert_eq!(resolve_with(&mut state, now, &[]).0, None);
        assert!(state.resolved.is_none());
        assert_eq!(resolve_with(&mut state, now, &["alsa:pipewire"]), (Some("alsa:pipewire"), vec!["alsa:default", "alsa:pipewire"]));
    }

    #[test]
    fn a_stand_in_gives_way_to_the_default_once_it_plays_again() {
        let (mut state, now) = (stand_in(), Instant::now());
        assert_eq!(resolve_with(&mut state, now, &["alsa:pipewire"]).0, Some("alsa:pipewire"));
        // Kept without trying anything for a while, though the default plays again.
        assert_eq!(resolve_with(&mut state, now + STAND_IN_FOR / 2, &["alsa:default", "alsa:pipewire"]), (Some("alsa:pipewire"), vec![]));
        // Then the default's tried, not the stand-in in use (a card's `hw` would be busy).
        let later = now + STAND_IN_FOR;
        assert_eq!(resolve_with(&mut state, later, &["alsa:pipewire"]), (Some("alsa:pipewire"), vec!["alsa:default"]));
        assert_eq!(resolve_with(&mut state, later + STAND_IN_FOR / 2, &["alsa:default"]), (Some("alsa:pipewire"), vec![]));
        assert_eq!(resolve_with(&mut state, later + STAND_IN_FOR, &["alsa:default"]), (Some("alsa:default"), vec!["alsa:default"]));
    }

    #[test]
    fn a_card_gives_way_to_the_sound_server_come_up() {
        let (mut state, now) = (stand_in(), Instant::now());
        let card = "alsa:sysdefault:CARD=Generic";
        assert_eq!(resolve_with(&mut state, now, &[card]).0, Some(card));
        // The server's not up yet at the next check; the card in use isn't tried.
        assert_eq!(resolve_with(&mut state, now + STAND_IN_FOR, &[card]), (Some(card), vec!["alsa:default", "alsa:pipewire"]));
        assert_eq!(resolve_with(&mut state, now + STAND_IN_FOR * 2, &["alsa:pipewire"]), (Some("alsa:pipewire"), vec!["alsa:default", "alsa:pipewire"]));
    }

    #[test]
    fn a_card_isnt_swapped_for_another_as_good() {
        let mut state = stand_in();
        let (now, first, kept) = (Instant::now(), "alsa:sysdefault:CARD=USB", "alsa:sysdefault:CARD=Generic");
        state.resolved = Some(Resolved { stand_in: Some(kept), since: now });
        let tried = std::cell::RefCell::new(Vec::new());
        let plays = |d: &&'static str| {
            tried.borrow_mut().push(*d);
            true
        };
        let later = now + STAND_IN_FOR;
        assert_eq!(resolve(&mut state, later, "alsa:default", |d| *d != "alsa:default" && plays(d), || vec![first, kept]), Some(kept));
        assert!(tried.borrow().is_empty());
    }

    #[test]
    fn a_stream_that_plays_on_isnt_opened_again() {
        use rodio::cpal::ErrorKind as K;
        // A late buffer, no real-time priority, the default changed under a stream that
        // followed it: opening the device again for these looped without a sound (#1066).
        for kind in [K::Xrun, K::RealtimeDenied, K::DeviceChanged] {
            assert!(!stream_ended(kind), "{kind:?}");
        }
        // Headphones unplugged (which pauses), the stream to build again, the system's
        // audio failing: these still open it again.
        for kind in [K::DeviceNotAvailable, K::StreamInvalidated, K::BackendError, K::DeviceBusy, K::HostUnavailable, K::PermissionDenied, K::ResourceExhausted, K::InvalidInput, K::UnsupportedConfig, K::UnsupportedOperation, K::Other] {
            assert!(stream_ended(kind), "{kind:?}");
        }
    }

    /// The id asked of Windows itself is the one cpal gives, which settings keep. (Nothing
    /// to compare where there's no output, as on a build machine.)
    #[cfg(windows)]
    #[test]
    fn a_devices_id_is_cpals() {
        use rodio::cpal::traits::{DeviceTrait, HostTrait};
        let host = rodio::cpal::default_host();
        let all = host.output_devices().into_iter().flatten().chain(host.default_output_device());
        for d in all {
            let Ok(id) = d.id() else { continue };
            assert_eq!(device_id(&d), Some(id.to_string()));
            assert!(id.to_string().starts_with("wasapi:"));
        }
    }

    #[test]
    fn a_default_that_plays_is_kept_till_forgotten() {
        let (mut state, now) = (stand_in(), Instant::now());
        assert_eq!(resolve_with(&mut state, now, &["alsa:default"]).0, Some("alsa:default"));
        // In use, so not opened again, even long after.
        assert_eq!(resolve_with(&mut state, now + STAND_IN_FOR * 10, &[]), (Some("alsa:default"), vec![]));
        // It couldn't open: tried again, and the first that plays stands in.
        forget(&mut state, None, now);
        assert_eq!(resolve_with(&mut state, now, &["alsa:sysdefault:CARD=Generic"]).0, Some("alsa:sysdefault:CARD=Generic"));
    }

    #[test]
    fn an_output_that_passed_the_try_but_couldnt_play_is_passed_over_for_a_while() {
        let (mut state, now) = (stand_in(), Instant::now());
        let up = ["alsa:default", "alsa:pipewire"];
        assert_eq!(resolve_with(&mut state, now, &up).0, Some("alsa:default"));
        // It opened for the try, but no stream could be built on it.
        forget(&mut state, Some("alsa:default"), now);
        assert_eq!(resolve_with(&mut state, now, &up), (Some("alsa:pipewire"), vec!["alsa:pipewire"]));
        assert_eq!(resolve_with(&mut state, now + FAILED_FOR, &up), (Some("alsa:default"), vec!["alsa:default"]));
    }

    #[test]
    fn a_default_that_cant_play_gives_way_to_the_sound_server_then_a_card() {
        let ids = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let listed = ids(&["alsa:default", "alsa:hdmi:CARD=NVidia,DEV=1", "alsa:pulse", "alsa:pipewire", "alsa:hw:CARD=Generic,DEV=0", "alsa:sysdefault:CARD=Generic", "alsa:null"]);
        assert_eq!(fallbacks(listed), ["alsa:pipewire", "alsa:pulse", "alsa:sysdefault:CARD=Generic", "alsa:hdmi:CARD=NVidia,DEV=1"]);
        assert_eq!(fallbacks(ids(&["wasapi:{b}", "wasapi:{a}"])), ["wasapi:{b}", "wasapi:{a}"]);
    }

    #[test]
    fn other_systems_outputs_are_offered_as_they_are() {
        let wasapi = |id: &str, name: &str| OutputDevice { id: id.into(), name: name.into() };
        // Two of one name are two outputs, not one listed twice.
        let all = vec![wasapi("wasapi:{b}", "Speakers (Realtek(R) Audio)"), wasapi("wasapi:{a}", "Headphones (WH-1000XM4)"), wasapi("wasapi:{c}", "Speakers (Realtek(R) Audio)")];
        assert_eq!(ids(&offered(all, None)), ["wasapi:{a}", "wasapi:{b}", "wasapi:{c}"]);
    }

    #[test]
    fn removing_a_queued_decoder_releases_its_samples_while_the_player_is_paused() {
        use std::num::NonZero;
        let (mixer, mut output) = rodio::mixer::mixer(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap());
        let player = Player::connect_new(&mixer);
        player.pause();
        let samples = |v| rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap(), vec![v; 128]);
        player.append(samples(0.25));
        let next = PendingSource::new(samples(0.5));
        let slot = next.slot.clone();
        player.append(next);
        assert!(slot.lock().unwrap().take().is_some());
        player.append(samples(0.75));
        player.play();
        let heard: Vec<_> = output.by_ref().take(256).collect();
        assert_eq!(&heard[..128], &[0.25; 128]);
        assert_eq!(&heard[128..], &[0.75; 128]);
    }

    #[test]
    fn gapless_chains_without_a_silent_sample_and_glides_normalization_smoothly() {
        use std::num::NonZero;
        let (mixer, mut source) = rodio::mixer::mixer(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap());
        let player = Player::connect_new(&mixer);
        player.set_volume(1.0);
        let status = Arc::new(AudioStatus::default());
        status.wanted_gen.store(1, Ordering::Release);
        status.staged_gen.store(2, Ordering::Release);
        let (tx, rx) = unbounded();
        let phase = Arc::new(AtomicU8::new(STAGED));
        let first = rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap(), vec![1.0; 128]);
        let second = rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap(), vec![1.0; 2400]);
        player.append(Meter::new(first, status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default()).with_norm(Arc::new(AtomicU32::new(0.5f32.to_bits()))));
        player.append(
            Meter::new(second, status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default())
                .with_norm(Arc::new(AtomicU32::new(0.25f32.to_bits())))
                .with_gate(GaplessGate {
                    after: 1, generation: 2,
                    phase: phase.clone(),
                    prev_failed: Arc::new(AtomicBool::new(false)),
                    tx,
                }),
        );
        player.play();

        let out: Vec<f32> = source.by_ref().take(128 + 2400).collect();
        // First 128 samples at 0.5; zero silent samples at the boundary; normalization glides
        // smoothly from 0.5 down to 0.25 without a step click.
        assert!(out[..128].iter().all(|&s| (s - 0.5).abs() < 1e-5));
        assert!((out[128] - out[127]).abs() < 0.005, "step click at boundary: {} -> {}", out[127], out[128]);
        assert!(out[128..].iter().all(|s| (0.249..=0.501).contains(s)));
        assert!((out.last().copied().unwrap() - 0.25).abs() < 1e-4);
        assert_eq!(phase.load(Ordering::Acquire), STARTED);
        assert!(matches!(rx.try_recv(), Ok(AudioCmd::GaplessStarted(2))));
    }

    #[test]
    fn cancelled_or_failed_gapless_track_plays_nothing() {
        use std::num::NonZero;
        for (cancel, fail, slept) in [(true, false, false), (false, true, false), (false, false, true)] {
            let (mixer, mut source) = rodio::mixer::mixer(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap());
            let player = Player::connect_new(&mixer);
            player.set_volume(1.0);
            let status = Arc::new(AudioStatus::default());
            status.wanted_gen.store(1, Ordering::Release);
            status.staged_gen.store(2, Ordering::Release);
            let (tx, rx) = unbounded();
            let phase = Arc::new(AtomicU8::new(if cancel { CANCELLED } else { STAGED }));
            let first = rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap(), vec![0.8; 64]);
            let second = rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(48_000).unwrap(), vec![0.4; 64]);
            player.append(Meter::new(first, status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default()));
            player.append(Meter::new(second, status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default()).with_gate(GaplessGate {
                after: 1, generation: 2,
                phase: phase.clone(),
                prev_failed: Arc::new(AtomicBool::new(fail)),
                tx,
            }));
            if slept {
                // The UI consumed End of song during an outro, before the audio command queue drained.
                status.wanted_gen.store(3, Ordering::Release);
                status.staged_gen.store(0, Ordering::Release);
            }
            player.play();
            let out: Vec<f32> = source.by_ref().take(128).collect();
            assert!(out[..64].iter().all(|&s| (s - 0.8).abs() < 1e-5));
            assert!(out[64..].iter().all(|&s| s == 0.0));
            assert_ne!(phase.load(Ordering::Acquire), STARTED);
            assert!(rx.try_recv().is_err());
            assert!(player.empty());
        }
    }

    #[test]
    fn pausing_fades_out_and_playing_again_fades_back_from_there() {
        use std::num::NonZero;
        // 1 kHz mono of full-scale samples: 1 ms = 1 sample.
        let ones = || rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(1000).unwrap(), vec![1.0; 1000]);
        let fade = PAUSE_FADE_MS as usize;
        let status = Arc::new(AudioStatus::default());
        let mut m = Meter::new(ones(), status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        assert_eq!(m.next(), Some(1.0));
        status.hushed.store(true, Ordering::Relaxed);
        let down: Vec<f32> = m.by_ref().take(fade / 2).collect();
        assert!(down.windows(2).all(|w| w[1] < w[0]));
        assert!((down[fade / 2 - 1] - 0.5).abs() < 0.01);
        // A seek's new decoder put in now carries on from there.
        assert!((Meter::new(ones(), status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default()).pause - 0.5).abs() < 0.01);
        // Played again half way down: back up from there, not from silence or full.
        status.hushed.store(false, Ordering::Relaxed);
        let up: Vec<f32> = m.by_ref().take(fade / 2).collect();
        assert!((up[0] - 0.5).abs() < 0.01);
        assert!((up[fade / 2 - 1] - 1.0).abs() < 1e-4);
        status.hushed.store(true, Ordering::Relaxed);
        // Silent once the fade is through, and it stays there.
        assert!(m.by_ref().skip(fade).take(10).all(|s| s == 0.0));
        // A new decoder put in while paused (a seek) waits silent, then fades in.
        let mut seeked = Meter::new(ones(), status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        assert_eq!(seeked.next(), Some(0.0));
        status.hushed.store(false, Ordering::Relaxed);
    }

    #[test]
    fn with_the_fade_off_pausing_and_playing_again_take_a_few_ms() {
        use std::num::NonZero;
        let ones = || rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(1000).unwrap(), vec![1.0; 1000]);
        let quick = INSTANT_FADE_MS as usize;
        let status = Arc::new(AudioStatus::default());
        status.instant_pause.store(true, Ordering::Relaxed);
        let mut m = Meter::new(ones(), status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        assert_eq!(m.next(), Some(1.0));
        // Down to silence in a few samples, not cut off at full (that would click).
        status.hushed.store(true, Ordering::Relaxed);
        let down: Vec<f32> = m.by_ref().take(quick).collect();
        assert!(down[0] < 1.0 && down[0] > 0.5);
        assert!(down.windows(2).all(|w| w[1] < w[0]));
        assert!(down[quick - 1] < 1e-4);
        // The players pause once that's through.
        status.silence();
        assert_eq!(m.next(), Some(0.0));
        // Played again: back up as quickly, as is a seek's decoder put in while paused.
        let mut seeked = Meter::new(ones(), status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        status.hushed.store(false, Ordering::Relaxed);
        let up: Vec<f32> = m.by_ref().take(quick).collect();
        assert!(up[0] > 0.0 && up[0] < 0.5);
        assert!(up.windows(2).all(|w| w[1] > w[0]));
        assert!((up[quick - 1] - 1.0).abs() < 1e-4);
        assert!(seeked.next().unwrap() < 0.5);
        assert!((seeked.nth(quick - 2).unwrap() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn turning_the_fade_off_mid_pause_finishes_it_the_quick_way() {
        use std::num::NonZero;
        let ones = || rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(1000).unwrap(), vec![1.0; 1000]);
        let status = Arc::new(AudioStatus::default());
        let mut m = Meter::new(ones(), status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        status.hushed.store(true, Ordering::Relaxed);
        let half = m.by_ref().take(PAUSE_FADE_MS as usize / 2).last().unwrap();
        assert!((half - 0.5).abs() < 0.01);
        // Turned off half way down: the rest goes in a few samples, from where it got to.
        status.instant_pause.store(true, Ordering::Relaxed);
        let rest: Vec<f32> = m.by_ref().take(INSTANT_FADE_MS as usize).collect();
        assert!(rest[0] < half && rest[0] > 0.0);
        assert!(rest.last().unwrap() < &1e-4);

        // And the audio thread pauses the players once that's through, not the long fade.
        let now = Instant::now();
        let long = Some(now + pause_after(PAUSE_FADE_MS));
        assert_eq!(pause_due(long, false, now), long);
        assert_eq!(pause_due(long, true, now), Some(now + pause_after(INSTANT_FADE_MS)));
        // One due sooner stays as it is; none stays none.
        let soon = Some(now + Duration::from_millis(1));
        assert_eq!(pause_due(soon, true, now), soon);
        assert_eq!(pause_due(None, true, now), None);
    }

    #[test]
    fn changing_pause_fade_length_uses_the_remaining_gain() {
        let now = Instant::now();
        assert_eq!(retarget_pause(now, 10_000, 0.5), now + Duration::from_millis(5060));
        assert_eq!(retarget_pause(now, 1000, 0.75), now + Duration::from_millis(310));
    }

    #[test]
    fn waiting_handoff_uses_its_own_blend_after_the_next_boundary_changes() {
        let status = AudioStatus::default();
        status.crossfade_ms.store(5000, Ordering::Relaxed);
        let (output, _) = Output::new(Destination::default());
        let now = Instant::now();
        let mut fading = Fading {
            player: Player::connect_new(&output.mixer), song_ms: Default::default(), shared: None,
            norm: Default::default(), out: Default::default(), natural: true,
            handoff: Some(HandoffFade::Waiting { since: now, left: None, blend: Blend { ms: mix_ms(&status, None, false), automix: false } }),
        };

        status.crossfade_ms.store(0, Ordering::Relaxed);
        assert_eq!(mix_ms(&status, None, false), 0);
        let incoming = fading.start(now + HANDOFF_WAIT / 2).unwrap();
        assert_eq!(incoming.ms, 5000);
        assert_eq!(fading.out.load(Ordering::Relaxed), incoming.ms);
    }

    #[test]
    fn late_decoder_fades_in_over_the_short_timeout_fade() {
        let (output, _) = Output::new(Destination::default());
        let now = Instant::now();
        let mut fading = Fading {
            player: Player::connect_new(&output.mixer), song_ms: Default::default(), shared: None,
            norm: Default::default(), out: Default::default(), natural: false,
            handoff: Some(HandoffFade::Waiting { since: now, left: None, blend: Blend { ms: 10_000, automix: false } }),
        };
        let deadline = now + HANDOFF_WAIT;
        fading.expire_wait(deadline - Duration::from_millis(1));
        assert_eq!(fading.out.load(Ordering::Relaxed), 0);
        fading.expire_wait(deadline);
        assert_eq!(fading.out.load(Ordering::Relaxed), QUICK_FADE_MS);

        let incoming = fading.start(deadline + Duration::from_millis(1)).unwrap();
        assert_eq!(incoming.ms, QUICK_FADE_MS);
        assert!(!incoming.automix);
        assert!(fading.start(deadline + Duration::from_millis(2)).is_none());
    }

    #[test]
    fn a_blended_skip_under_automix_still_times_out() {
        let (output, _) = Output::new(Destination::default());
        let now = Instant::now();
        // A manual skip's blend carries automix under CrossMix, but it isn't a natural
        // Automix handoff: the old song would run on if the request never comes back.
        let mut fading = Fading {
            player: Player::connect_new(&output.mixer), song_ms: Default::default(), shared: None,
            norm: Default::default(), out: Default::default(), natural: false,
            handoff: Some(HandoffFade::Waiting { since: now, left: None, blend: Blend { ms: 10_000, automix: true } }),
        };
        fading.expire_wait(now + HANDOFF_WAIT - Duration::from_millis(1));
        assert_eq!(fading.out.load(Ordering::Relaxed), 0);
        fading.expire_wait(now + HANDOFF_WAIT);
        assert_eq!(fading.out.load(Ordering::Relaxed), QUICK_FADE_MS);
        assert!(matches!(fading.handoff, Some(HandoffFade::TimedOut)));

        // The natural Automix handoff is the one that waits on.
        let mut natural = Fading {
            player: Player::connect_new(&output.mixer), song_ms: Default::default(), shared: None,
            norm: Default::default(), out: Default::default(), natural: true,
            handoff: Some(HandoffFade::Waiting { since: now, left: None, blend: Blend { ms: 10_000, automix: true } }),
        };
        natural.expire_wait(now + HANDOFF_WAIT * 2);
        assert_eq!(natural.out.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_retired_loss_reporter_cannot_latch_the_new_output() {
        let (mut output, _) = Output::new(Destination::default());
        let (tx, rx) = unbounded();
        let old_generation = output.generation;
        let old = output.reporter(tx.clone());
        output.retire_reporter();
        let current = output.reporter(tx);
        old();
        old();
        assert!(!output.lost.load(Ordering::Relaxed));
        current();
        current();
        assert!(output.lost.load(Ordering::Relaxed));
        assert!(matches!(rx.try_recv(), Ok(AudioCmd::DeviceLost(generation)) if generation == old_generation));
        assert!(matches!(rx.try_recv(), Ok(AudioCmd::DeviceLost(generation)) if generation == output.generation));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn emptying_the_player_doesnt_wait_on_a_device_let_go() {
        use std::num::NonZero;
        let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
        // Let go of while paused: nothing pulls the mixer.
        let output = Output::for_test(mixer, Arc::new(std::sync::Mutex::new(Some(source))));
        let mut player = Player::connect_new(&output.mixer);
        player.set_volume(0.5);
        player.append(rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap(), vec![0.0; 96_000]));
        player.pause();
        let (done, finished) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            clear(&mut player, &output);
            let _ = done.send((player.empty(), player.is_paused(), player.volume()));
        });
        assert_eq!(finished.recv_timeout(Duration::from_secs(2)).ok(), Some((true, true, 0.5)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_blocked_read_or_advancing_mixer_is_not_a_stopped_output() {
        let mut watch = PullWatch::default();
        let start = Instant::now();
        assert!(!watch.stalled(start));
        watch.progress.store(1, Ordering::Relaxed);
        assert!(!watch.stalled(start + Duration::from_secs(3)));
        assert!(!watch.stalled(start + Duration::from_secs(30)));
        for tick in 1..5 {
            watch.progress.store(2 * tick, Ordering::Relaxed);
            assert!(!watch.stalled(start + Duration::from_secs(30 + tick * 3)));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a real CoreAudio default output; plays silence"]
    fn same_device_recovers_when_the_sink_stops_pulling() {
        use std::num::NonZero;
        let (mut output, found) = Output::new(Destination::default());
        assert!(found);
        let status = AudioStatus::default();
        let (tx, _rx) = unbounded();
        let player = Player::connect_new(&output.mixer);
        player.set_volume(0.0);
        player.append(rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap(), vec![0.0; 480_000]));
        // Advance partway, then leave the real device open but disconnected from
        // the song mixer. No unplug callback, and the device ID stays the same.
        let mut bridge = Bridge::new(output.take_source().unwrap(), output.slot.clone(), &status);
        bridge.by_ref().take(48_000).for_each(drop);
        drop(bridge);
        let before = player.get_pos();
        assert!(before > Duration::from_millis(100));
        let device = target(None).unwrap();
        output.device = device_id(&device);
        let mut sink = DeviceSinkBuilder::from_device(device).unwrap().open_sink_or_fallback().unwrap();
        sink.log_on_drop(false);
        output.sink = Some(sink);
        let t = Instant::now();
        assert!(!output.needs_refresh(false, t + Duration::from_secs(60)));
        assert!(!output.needs_refresh(true, t + Duration::from_secs(61)));
        assert!(!output.needs_refresh(true, t + Duration::from_secs(62)));
        assert!(output.needs_refresh(true, t + Duration::from_secs(64)), "same device stayed stuck");
        assert!(output.open(tx, &status));
        assert!(!output.needs_refresh(true, t + Duration::from_secs(65)));
        let until = Instant::now() + Duration::from_secs(3);
        while player.get_pos() <= before + Duration::from_millis(100) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("recovered at {:?} from {before:?}", player.get_pos());
        assert!(player.get_pos() > before + Duration::from_millis(100));
        assert!(!output.needs_refresh(true, t + Duration::from_secs(68)));
        assert!(!player.is_paused() && !player.empty());
    }

    #[test]
    fn emptying_the_player_doesnt_wait_on_a_stalled_device() {
        use std::num::NonZero;
        let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
        // Playing, through a device that stopped pulling before it reported itself gone.
        let output = Output::for_test(mixer, Arc::new(std::sync::Mutex::new(None)));
        let mut player = Player::connect_new(&output.mixer);
        player.set_volume(0.25);
        player.append(rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap(), vec![0.5; 96_000]));
        player.play();
        let (done, finished) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            clear(&mut player, &output);
            let _ = done.send((player.empty(), player.is_paused(), player.volume()));
        });
        assert_eq!(finished.recv_timeout(Duration::from_secs(2)).ok(), Some((true, true, 0.25)));
        // Once the device pulls again, the old song is gone within rodio's 5 ms check.
        let mut source = source;
        let tail: Vec<f32> = source.by_ref().take(9_600).skip(4_800).collect();
        assert!(tail.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_song_counts_as_started_only_once_the_engine_starts_it() {
        let status = AudioStatus::default();
        status.started_gen.store(1, Ordering::Release);
        status.playing.store(true, Ordering::Relaxed);
        // The UI asked for 2, but the engine hasn't stopped 1 yet.
        assert!(!status.started(2));
        status.started_gen.store(2, Ordering::Release);
        assert!(status.started(2));
        status.playing.store(false, Ordering::Relaxed);
        assert!(!status.started(2));
    }

    #[test]
    fn the_sleep_timer_pauses_when_it_runs_out_and_not_once_called_off() {
        let (events, _rx) = unbounded();
        let audio = spawn(1.0, false, Destination::default(), events, || {});
        // Called off: nothing happens at the time it was set for. (Far enough out that
        // the engine, slow to start on CI, doesn't find it already run out.)
        audio.send(AudioCmd::SleepAt(Some(Instant::now() + Duration::from_millis(500))));
        audio.send(AudioCmd::SleepAt(None));
        std::thread::sleep(Duration::from_millis(800));
        assert!(!audio.status.hushed.load(Ordering::Relaxed));
        // Idle, the engine still wakes for it.
        audio.send(AudioCmd::SleepAt(Some(Instant::now() + Duration::from_millis(30))));
        std::thread::sleep(Duration::from_millis(300));
        assert!(audio.status.hushed.load(Ordering::Relaxed));
    }

    #[test]
    fn only_a_length_the_stream_gave_counts_as_its_own() {
        let status = AudioStatus::default();
        // A music video's 5:00 the UI put in, for a song whose stream gives no length.
        status.duration_ms.store(300_000, Ordering::Relaxed);
        status.started_gen.store(2, Ordering::Release);
        status.playing.store(true, Ordering::Relaxed);
        assert_eq!(status.stream_duration(2), None);
        status.stream_ms.store(181_000, Ordering::Relaxed);
        assert_eq!(status.stream_duration(2), Some(Duration::from_secs(181)));
        // Not for the next song, until the engine starts it, with its own (here none).
        assert_eq!(status.stream_duration(3), None);
        status.stream_ms.store(0, Ordering::Relaxed);
        status.started_gen.store(3, Ordering::Release);
        assert_eq!(status.stream_duration(3), None);
    }

    #[test]
    fn outgoing_clock_survives_incoming_position_reset() {
        let status = AudioStatus::default();
        status.sample_outgoing(Duration::from_secs(180), false);
        status.set_position(0);
        assert_eq!(status.outgoing_position(), Duration::from_secs(180));
        status.set_position(2500);
        assert_eq!(status.outgoing_position(), Duration::from_secs(180));
    }

    #[test]
    fn paused_outgoing_clock_does_not_extrapolate() {
        let status = AudioStatus::default();
        status.sample_outgoing(Duration::from_secs(42), false);
        status.outgoing_sampled_at.store(0, Ordering::Relaxed);
        assert!(!status.outgoing_playing());
        assert_eq!(status.outgoing_position(), Duration::from_secs(42));
    }

    #[test]
    fn crossfade_ramps_mirror_each_other_and_end_the_fading_song() {
        use std::num::NonZero;
        // 1 kHz mono of full-scale samples: 1 ms = 1 sample.
        let ones = || rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(1000).unwrap(), vec![1.0; 1000]);
        let status = Arc::new(AudioStatus::default());
        let out = Arc::new(AtomicU32::new(0));
        let mut incoming = Meter::new(ones(), status.clone(), 100, Arc::new(AtomicU32::new(0)), false, Default::default());
        let mut outgoing = Meter::new(ones(), status, 0, out.clone(), false, Default::default());
        assert_eq!(outgoing.next(), Some(1.0));
        out.store(100, Ordering::Relaxed);
        let (a, b): (Vec<f32>, Vec<f32>) = (0..100).map(|_| (incoming.next().unwrap(), outgoing.next().unwrap())).unzip();
        assert_eq!(a[0], 0.0);
        assert_eq!(b[0], 1.0);
        // One comes up exactly as the other goes down.
        for (x, y) in a.iter().zip(&b) {
            assert!((x + y - 1.0).abs() < 1e-4);
        }
        assert!((b[50] - 0.5).abs() < 1e-4);
        assert_eq!(incoming.next(), Some(1.0));
        assert_eq!(outgoing.next(), None);
    }

    #[test]
    fn automix_envelopes_hold_then_exchange_at_sixty_five_percent() {
        use std::num::NonZero;
        let ones = || rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(1000).unwrap(), vec![1.0; 1000]);
        let status = Arc::new(AudioStatus::default());
        let out = Arc::new(AtomicU32::new(0));
        let mut incoming = Meter::new(ones(), status.clone(), 100, Arc::new(AtomicU32::new(0)), true, Default::default());
        let mut outgoing = Meter::new(ones(), status, 0, out.clone(), false, Default::default());
        assert_eq!(outgoing.next(), Some(1.0));
        out.store(100 | AUTOMIX_FADE, Ordering::Relaxed);
        let (a, b): (Vec<f32>, Vec<f32>) = (0..100).map(|_| (incoming.next().unwrap(), outgoing.next().unwrap())).unzip();
        // The outgoing song keeps the floor through the first third of the overlap.
        assert_eq!(a[25], 0.0);
        assert_eq!(b[25], 1.0);
        // Then an equal-power swap: no gap and no step at either end, and the combined
        // loudness of the two songs holds through the whole handoff.
        for (x, y) in a.iter().zip(&b) {
            assert!((x * x + y * y - 1.0).abs() < 1e-4);
        }
        assert!((a[65] - 0.5_f32.sqrt()).abs() < 1e-4);
        assert!((b[65] - 0.5_f32.sqrt()).abs() < 1e-4);
        assert_eq!(incoming.next(), Some(1.0));
        assert_eq!(outgoing.next(), None);
    }

    #[test]
    fn transition_fx_are_dry_outside_the_blend_and_keep_channels_separate() {
        let mut fx = MixFx::new(48_000, 2).unwrap();
        for i in 0..48_000 {
            let input = (i as f32 * 0.03).sin() * 0.5;
            assert_eq!(fx.process(input, None), input);
            assert_eq!(fx.process(0.0, None), 0.0);
        }
        fx.begin(120.0);
        let mut difference = 0.0;
        for frame in 0..48_000 {
            let input = (frame as f32 * 0.03).sin() * 0.5;
            let ramp = Some(Ramp::MixOut { from: 1.0, at: frame * 2, len: 96_000 });
            let left = fx.process(input, ramp);
            let right = fx.process(0.0, ramp);
            assert!(left.is_finite() && left.abs() < 1.0);
            assert_eq!(right, 0.0);
            difference += (left - input).abs();
        }
        assert!(difference > 10.0);
        assert_eq!(fx.process(0.25, None), 0.25);
        assert_eq!(fx.process(-0.25, None), -0.25);
    }

    #[test]
    fn automix_repeat_and_flanger_are_audible() {
        let mut fx = MixFx::new(48_000, 1).unwrap();
        fx.begin(120.0);
        // Two thirds through the blend: the wet path is up.
        let ramp = Some(Ramp::MixOut { from: 1.0, at: 60_000, len: 100_000 });
        let out: Vec<f32> = (0..30_000).map(|i| fx.process(if i == 0 { 1.0 } else { 0.0 }, ramp)).collect();
        // The flanger's short comb copy sits a few dozen frames behind the impulse.
        let comb: f32 = out[20..200].iter().map(|x| x.abs()).sum();
        assert!(comb > 0.01, "no flanged comb after the impulse: {comb}");
        // The beat repeat brings the impulse back a half beat later (12,000 frames).
        let echo: f32 = out[11_950..12_060].iter().map(|x| x.abs()).sum();
        assert!(echo > 0.01, "no half-beat repeat: {echo}");
    }

    #[test]
    fn enabled_effects_finish_without_changing_the_incoming_position() {
        use std::num::NonZero;
        let rate = 48_000;
        let source = |step: f32| rodio::buffer::SamplesBuffer::new(
            NonZero::new(1).unwrap(),
            NonZero::new(rate).unwrap(),
            (0..rate * 2).map(|i| (i as f32 * step).sin() * 0.3).collect::<Vec<_>>(),
        );
        let status = Arc::new(AudioStatus::default());
        status.automix.store(true, Ordering::Relaxed);
        let out = Arc::new(AtomicU32::new(0));
        let mut incoming = Meter::new(source(0.04), status.clone(), 1000, Default::default(), true, Default::default());
        let mut outgoing = Meter::new(source(0.03), status, 0, out.clone(), false, Arc::new(OnceLock::from(Some(120.0))));
        assert!(incoming.fx.is_some() && outgoing.fx.is_some());
        assert_eq!(outgoing.by_ref().take(12_000).count(), 12_000);
        out.store(1000 | AUTOMIX_FADE, Ordering::Relaxed);
        for _ in 0..rate {
            let mixed = incoming.next().unwrap() + outgoing.next().unwrap();
            assert!(mixed.is_finite() && mixed.abs() < 1.0);
        }
        assert_eq!(outgoing.next(), None);
        assert_eq!(incoming.next(), Some((rate as f32 * 0.04).sin() * 0.3));
        assert!(incoming.ramp.is_none());
    }

    #[test]
    fn a_quick_fade_retains_the_effect_instead_of_jumping_to_dry() {
        let mut fx = MixFx::new(48_000, 1).unwrap();
        fx.begin(120.0);
        let mut before = 0.0;
        for at in 0..36_000 {
            before = fx.process(0.4, Some(Ramp::MixOut { from: 1.0, at, len: 48_000 }));
        }
        let after = fx.process(0.4, Some(Ramp::Out { from: 0.3, at: 0, len: 1920 }));
        assert!((after - before).abs() < 0.01);
        assert!((after - 0.4).abs() > 0.05);
    }

    #[test]
    fn transition_buffers_are_bounded_and_do_not_grow() {
        for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
            let mut fx = MixFx::new(rate, 2).unwrap();
            let bytes = fx.ring.capacity() * std::mem::size_of::<f32>();
            assert!(bytes <= FX_MAX_FRAMES * 2 * 4);
            let address = fx.ring.as_ptr();
            fx.begin(70.0);
            assert!(fx.beat <= (fx.ring.len() / fx.channels - 1) as f32);
            for at in 0..rate * 2 {
                fx.process(0.1, Some(Ramp::MixOut { from: 1.0, at, len: rate * 2 }));
            }
            assert_eq!(fx.ring.as_ptr(), address);
            assert_eq!(fx.ring.capacity() * 4, bytes);
        }
        assert!(MixFx::new(48_000, 9).is_none());
    }

    #[test]
    fn unknown_tempo_uses_a_finite_tail_and_seek_clears_history() {
        let mut fx = MixFx::new(48_000, 1).unwrap();
        fx.begin(0.0);
        assert!(!fx.rhythmic);
        let mut tail = 0.0;
        for at in 0..48_000 {
            let input = if at == 24_000 { 0.5 } else { 0.0 };
            let sample = fx.process(input, Some(Ramp::MixOut { from: 1.0, at, len: 48_000 }));
            assert!(sample.is_finite() && sample.abs() <= 0.5);
            if at > 24_001 {
                tail += sample.abs();
            }
        }
        assert!(tail > 0.001);
        fx.reset();
        assert!(fx.ring.iter().all(|v| *v == 0.0));
        assert_eq!(fx.process(0.0, None), 0.0);
    }

    #[test]
    fn tempo_analysis_stops_after_its_windows_quiet_or_not() {
        for silence in [false, true] {
            let mut tempo = Tempo::new(20.0);
            let mut result = None;
            let mut windows = 0;
            while !tempo.done {
                for i in 0..300 {
                    result = tempo.push(if !silence && (i + windows * 300) % 25 == 0 { 1.0 } else { 0.0 });
                }
                windows += 1;
                assert!(windows <= TEMPO_PASSES as usize, "the analysis never stops");
            }
            // A beat answers in the first window; nothing but silence takes all four.
            assert_eq!(windows, if silence { TEMPO_PASSES as usize } else { 1 });
            if silence {
                assert!(result.is_none());
            } else {
                assert!((result.unwrap() - 120.0).abs() < 1.0);
            }
            let history = tempo.hist;
            for _ in 0..1000 {
                assert!(tempo.push(0.8).is_none());
            }
            assert_eq!(tempo.hist, history);
            assert_eq!(tempo.count, 300);
        }
    }

    #[test]
    fn replacing_a_decoder_reuses_its_completed_analysis() {
        use std::num::NonZero;
        for result in [Some(120.0), None] {
            let analysis = Arc::new(OnceLock::from(result));
            let source = rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap(), vec![0.0; 4096]);
            let status = Arc::new(AudioStatus::default());
            status.automix.store(true, Ordering::Relaxed);
            let mut meter = Meter::new(source, status, 0, Default::default(), false, analysis.clone());
            assert!(meter.tempo.done);
            assert_eq!(meter.by_ref().count(), 4096);
            assert_eq!(meter.tempo.count, 0);
            assert_eq!(analysis.get(), Some(&result));
        }
    }

    #[test]
    fn mix_status_is_bound_to_the_started_generation() {
        let status = AudioStatus::default();
        status.mix_duration_ms.store(12_345, Ordering::Relaxed);
        status.mix_active.store(true, Ordering::Relaxed);
        status.mix_generation.store(7, Ordering::Release);
        assert_eq!(status.mix_duration(6), None);
        assert_eq!(status.mix_duration(7), Some(12.345));
        assert!(status.mixing());
        status.mix_active.store(false, Ordering::Relaxed);
        assert!(!status.mixing());
    }

    #[test]
    fn normalization_brings_loud_and_quiet_songs_to_the_level() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let audio = AudioHandle { tx, status: Arc::new(AudioStatus::default()) };
        let status = &audio.status;
        let loud = Shared::new(1, 0, Some(7.29), crate::stream::Format::Aac, None, false);
        let quiet = Shared::new(1, 0, Some(-4.0), crate::stream::Format::Aac, None, false);
        let very_quiet = Shared::new(1, 0, Some(-15.0), crate::stream::Format::Aac, None, false);
        let unknown = Shared::new(1, 0, None, crate::stream::Format::Aac, None, false);
        audio.set_normalize(Normalize::Normal);
        assert!(status.limit.load(Ordering::Relaxed));
        assert!((norm_gain(status, Some(&loud)) - 0.432).abs() < 0.001);
        assert!((norm_gain(status, Some(&quiet)) - 1.585).abs() < 0.001);
        // Up by no more than 6 dB.
        assert_eq!(norm_db(status, Some(&very_quiet)), Some(MAX_BOOST_DB));
        assert_eq!(norm_gain(status, Some(&unknown)), 1.0);
        assert_eq!(norm_gain(status, None), 1.0);
        // Quiet: 5 dB lower, so a song 4 dB under the target comes down a little.
        audio.set_normalize(Normalize::Quiet);
        assert_eq!(norm_db(status, Some(&quiet)), Some(-1.0));
        assert!((norm_db(status, Some(&loud)).unwrap() + 12.29).abs() < 1e-4);
        audio.set_normalize(Normalize::Off);
        assert!(!status.limit.load(Ordering::Relaxed));
        assert_eq!(norm_gain(status, Some(&loud)), 1.0);
        assert_eq!(norm_gain(status, Some(&quiet)), 1.0);
        show_norm(status, Some(&loud));
        assert_eq!(audio.normalization(), None);
    }

    #[test]
    fn loud_sits_3_db_above_normal() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let audio = AudioHandle { tx, status: Arc::new(AudioStatus::default()) };
        let status = &audio.status;
        let song = |db| Shared::new(1, 0, Some(db), crate::stream::Format::Aac, None, false);
        assert_eq!(Normalize::default(), Normalize::Normal);
        audio.set_normalize(Normalize::Loud);
        // Quiet songs are turned up past the 0 dB ceiling, so the limiter's on.
        assert!(status.limit.load(Ordering::Relaxed));
        assert_eq!(norm_db(status, Some(&song(6.5))), Some(-3.5));
        assert_eq!(norm_db(status, Some(&song(1.0))), Some(2.0));
        // Up by no more than 6 dB here either.
        assert_eq!(norm_db(status, Some(&song(-5.0))), Some(MAX_BOOST_DB));
        assert_eq!(norm_db(status, Some(&Shared::new(1, 0, None, crate::stream::Format::Aac, None, false))), None);
        assert_eq!(norm_gain(status, None), 1.0);
        audio.set_normalize(Normalize::Off);
        assert!(!status.limit.load(Ordering::Relaxed));
        assert_eq!(norm_db(status, Some(&song(6.5))), None);
    }

    #[test]
    fn the_old_switch_keeps_its_meaning() {
        assert_eq!(Normalize::from_key("1"), Normalize::Normal);
        assert_eq!(Normalize::from_key("0"), Normalize::Off);
        assert_eq!(Normalize::from_key("quiet"), Normalize::Quiet);
        assert_eq!(Normalize::from_key("loud"), Normalize::Loud);
        assert_eq!(Normalize::from_key(""), Normalize::Normal);
        for l in Normalize::ALL {
            assert_eq!(Normalize::from_u8(l as u8), l);
        }
    }

    #[test]
    fn a_delayed_volume_edit_follows_the_slider_owner_it_was_sent_for() {
        let (tx, rx) = unbounded();
        let audio = AudioHandle { tx, status: Arc::new(AudioStatus::default()) };
        audio.set_volume(0.125);
        audio.status.volume.lock().unwrap().speaker = Some((1, 0.9));
        let AudioCmd::Volume { value, speaker, logarithmic } = rx.try_recv().unwrap() else { panic!("expected volume edit") };
        {
            let mut slider = audio.status.volume.lock().unwrap();
            assert!(!slider.edit(value, speaker, logarithmic, Some(1)));
            assert_eq!(slider.app, 0.125);
            assert_eq!(slider.level(), 0.9);
        }
        audio.set_volume(0.75);
        audio.status.volume.lock().unwrap().speaker = Some((2, 0.4));
        let AudioCmd::Volume { value, speaker, logarithmic } = rx.try_recv().unwrap() else { panic!("expected volume edit") };
        let mut slider = audio.status.volume.lock().unwrap();
        assert!(!slider.edit(value, speaker, logarithmic, Some(2)));
        assert_eq!(slider.level(), 0.4);
        assert!(slider.edit(0.6, Some(2), false, Some(2)));
        assert_eq!(slider.level(), 0.6);
    }

    #[test]
    fn resuming_on_local_output_restores_app_gain_before_playing() {
        let (mut output, _) = Output::new(Destination::default());
        let status = AudioStatus::default();
        *status.volume.lock().unwrap() = VolumeSlider { app: 0.5, speaker: Some((1, 0.9)), logarithmic: true };

        let player = Player::connect_new(&output.mixer);
        let old = Player::connect_new(&output.mixer);
        for p in [&player, &old] {
            p.set_volume(1.0);
            p.pause();
        }
        let fading = [Fading {
            player: old, song_ms: Default::default(), shared: None, norm: Default::default(),
            out: Default::default(), handoff: None, natural: false,
        }];

        resume_players(&mut output, &status, &player, &fading, 1.0);
        assert!(status.volume.lock().unwrap().speaker.is_none());
        for p in [&player, &fading[0].player] {
            assert_eq!(p.volume(), 0.125);
            assert!(!p.is_paused());
        }
    }

    #[test]
    fn log_volume_keeps_local_loudness_without_touching_the_speaker() {
        let mut slider = VolumeSlider { app: 0.125, speaker: Some((1, 0.9)), logarithmic: false };
        slider.set_curve(true);
        assert!((slider.app - 0.5).abs() < 1e-6);
        assert_eq!(slider.level(), 0.9);
        slider.speaker = None;
        assert!((slider.level().powi(3) - 0.125).abs() < 1e-6);
        slider.set_curve(true);
        assert!((slider.level() - 0.5).abs() < 1e-6);
        slider.set_curve(false);
        assert!((slider.level() - 0.125).abs() < 1e-6);
        slider.edit(0.0, None, true, None);
        assert_eq!(slider.level(), 0.0);
    }

    #[test]
    fn the_sleep_timer_fades_out_over_its_last_minute() {
        let now = Instant::now();
        let t = SleepTimer::new(now + Duration::from_secs(15 * 60), now);
        // Full volume until the last minute.
        assert_eq!(t.gain(now), 1.0);
        assert_eq!(t.gain(t.at - SLEEP_FADE), 1.0);
        // Then down, a little at first and steadily on: half way it's an eighth (-18 dB).
        let half = t.gain(t.at - SLEEP_FADE / 2);
        assert!((half - 0.125).abs() < 1e-3, "{half}");
        assert!(t.gain(t.at - SLEEP_FADE / 4) < half);
        assert_eq!(t.gain(t.at), 0.0);
        assert_eq!(t.gain(t.at + Duration::from_secs(1)), 0.0);
        // A timer shorter than the fade starts at full volume and fades over what it has.
        let short = SleepTimer::new(now + Duration::from_secs(10), now);
        assert_eq!(short.gain(now), 1.0);
        let half = short.gain(now + Duration::from_secs(5));
        assert!((half - 0.125).abs() < 1e-3, "{half}");
    }

    #[test]
    fn after_the_sleep_timer_the_volume_comes_back_once_paused() {
        let now = Instant::now();
        // Gone off and pausing: it stays down through the pause's own fade.
        assert_eq!(sleep_gain(None, true, false, now), 0.0);
        // Paused, or no timer at all: full volume for the next time it plays.
        assert_eq!(sleep_gain(None, true, true, now), 1.0);
        assert_eq!(sleep_gain(None, false, false, now), 1.0);
        // A running timer decides, paused or not.
        let t = SleepTimer::new(now + SLEEP_FADE, now);
        assert!(sleep_gain(Some(t), false, true, now + SLEEP_FADE / 2) < 0.2);
    }

    #[test]
    fn only_silence_lasting_to_the_end_of_the_second_half_skips() {
        let s = Duration::from_secs;
        let len = Some(s(200));
        let mut from = None;
        // A quiet first half never counts.
        assert!(!silent_tail(&mut from, 0.0, s(10), len));
        assert!(!silent_tail(&mut from, 0.0, s(50), len));
        // A short pause in the second half, then music again, starts over.
        assert!(!silent_tail(&mut from, 0.0, s(120), len));
        assert!(!silent_tail(&mut from, 0.2, s(122), len));
        assert!(!silent_tail(&mut from, 0.0, s(124), len));
        assert!(!silent_tail(&mut from, 0.0, s(126), len));
        assert!(silent_tail(&mut from, 0.0, s(127), len));
        // No length, no way to tell the second half.
        let mut from = None;
        assert!(!silent_tail(&mut from, 0.0, s(190), None));
        assert!(!silent_tail(&mut from, 0.0, s(195), None));
    }

    /// Two seconds of a 173.3 Hz stereo sine at 48 kHz: from one spot to another, its
    /// samples don't line up, so cutting straight across would jump.
    fn sine() -> rodio::buffer::SamplesBuffer {
        use std::num::NonZero;
        let wave = (0..96_000).flat_map(|i| [(i as f32 * 173.3 * std::f32::consts::TAU / 48_000.0).sin() * 0.5; 2]).collect::<Vec<f32>>();
        rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap(), wave)
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn native_effects_follow_reverb_amount_not_room() {
        let status = AudioStatus::default();
        assert!(status.native_effects_bypassed());
        #[cfg(windows)]
        {
            status.automix.store(true, Ordering::Relaxed);
            assert!(status.native_effects_bypassed(), "CrossMix mode alone does not process the song");
        }
        status.reverb.set(1, reverb::RoomSize::Room);
        assert!(!status.native_effects_bypassed());
        status.reverb.set(0, reverb::RoomSize::BigHall);
        assert!(status.native_effects_bypassed());
        status.eq.set(true, &[3.0; eq::BANDS.len()], false);
        assert!(!status.native_effects_bypassed());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn native_dolby_feeds_both_visualizer_channels_without_playing_stereo() {
        use std::num::NonZero;
        let status = Arc::new(AudioStatus::default());
        let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(44_100).unwrap());
        let player = Player::connect_new(&mixer);
        let mut bridge = Bridge::new(source, Default::default(), &status);
        #[cfg(target_os = "macos")]
        let native = crate::native_atmos::Source::store(&[]).unwrap();
        #[cfg(windows)]
        let native = crate::native_atmos::Source::for_test();
        let mut stream = Shared::from_bytes(Vec::new(), 2000, None);
        Arc::get_mut(&mut stream).unwrap().native = Some(native.clone());
        player.append(Meter::new(sine(), status.clone(), 0, Default::default(), false, Default::default()).with_stream(&stream));
        player.play();
        assert!(bridge.by_ref().take(4096).any(|s| s.abs() > 0.1));
        native.active.store(true, Ordering::Release);
        status.native_dolby.store(true, Ordering::Release);
        // Open Now Playing after the handoff, when the resampler has drained stereo.
        bridge.by_ref().take(4096).for_each(drop);
        let _listening = status.spectrum.listen();
        assert!(bridge.by_ref().take(16_384).all(|s| s == 0.0), "stereo leaked into Dolby");
        let awake = || [status.spectrum.left(), status.spectrum.right()].iter().all(|lane| lane.iter().any(|&b| b > 0.3));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !awake() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(awake(), "the visualizer heard only the muted device feed");
        native.active.store(false, Ordering::Release);
        status.native_dolby.store(false, Ordering::Release);
        assert!(bridge.by_ref().take(4096).any(|s| s.abs() > 0.1), "stereo fallback stayed muted");
    }

    /// The largest step from a sample to the next one on its channel. The sine's own is about 0.011.
    fn largest_step(out: &[f32]) -> f32 {
        out.windows(3).map(|w| (w[2] - w[0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn a_seek_in_place_crossfades_instead_of_jumping() {
        let mut m = Meter::new(sine(), Arc::new(AudioStatus::default()), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        let mut out: Vec<f32> = m.by_ref().take(48_000).collect();
        rodio::Source::try_seek(&mut m, Duration::from_millis(213)).unwrap();
        out.extend(m.by_ref().take(4_800));
        assert!(largest_step(&out) < 0.03, "{}", largest_step(&out));
        // Nothing's lost or added: the new spot's samples, one for one.
        assert_eq!(out.len(), 52_800);
    }

    #[test]
    fn a_seek_between_left_and_right_keeps_them_apart() {
        // Left at 0.5, right at -0.5. At 44.1 kHz rodio seeks every 441 samples, so between
        // a left and its right every other time.
        use std::num::NonZero;
        let wave = (0..88_200).flat_map(|_| [0.5, -0.5]).collect::<Vec<f32>>();
        let buf = rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(44_100).unwrap(), wave);
        // Through `Tempo`, as songs play: its seek starts the new spot on the left.
        let t = tempo::Tempo::new(buf, Arc::new(tempo::Speed::default()), Duration::ZERO, Arc::new(AtomicU64::new(0)));
        let mut m = Meter::new(t, Arc::new(AudioStatus::default()), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        let mut out: Vec<f32> = m.by_ref().take(441).collect();
        rodio::Source::try_seek(&mut m, Duration::from_millis(500)).unwrap();
        out.extend(m.by_ref().take(4_410));
        for (i, s) in out.iter().enumerate() {
            assert!((s - if i % 2 == 0 { 0.5 } else { -0.5 }).abs() < 1e-5, "sample {i}: {s}");
        }
    }

    #[test]
    fn output_mode_roundtrips_keys_by_platform() {
        assert_eq!(OutputMode::Shared.key(), "shared");
        assert_eq!(OutputMode::WasapiExclusive.key(), "exclusive");
        assert_eq!(OutputMode::Asio.key(), "asio");
        assert_eq!(OutputMode::from_key("shared"), OutputMode::Shared);
        if cfg!(windows) {
            assert_eq!(OutputMode::from_key("exclusive"), OutputMode::WasapiExclusive);
            assert_eq!(OutputMode::from_key("asio"), OutputMode::Asio);
        } else {
            assert_eq!(OutputMode::from_key("exclusive"), OutputMode::Shared);
            assert_eq!(OutputMode::from_key("asio"), OutputMode::Shared);
        }
        assert_eq!(OutputMode::from_key("unknown"), OutputMode::Shared);
    }

    #[test]
    fn bit_perfect_bypasses_dsp_helpers() {
        let status = AudioStatus::default();
        status.normalize.store(Normalize::Normal as u8, Ordering::Relaxed);
        status.crossfade_ms.store(4_000, Ordering::Relaxed);
        status.speed.set(1.5);
        status.eq.set(true, &[6.0; eq::BANDS.len()], true);

        let shared = stream::Shared::new(0, 0, Some(6.0), stream::Format::Opus, None, false);
        assert!(norm_db(&status, Some(&shared)).is_some());
        assert_eq!(mix_ms(&status, Some(Duration::from_secs(120)), false), 4_000);
        assert!((status.speed() - 1.5).abs() < 1e-4);

        // With bit-perfect enabled, normalization, crossfade, speed, and EQ/limiter bypass cleanly.
        status.active_bit_perfect.store(true, Ordering::Relaxed);
        status.speed.set_bypass(true);
        assert_eq!(norm_db(&status, Some(&shared)), None);
        assert_eq!(norm_gain(&status, Some(&shared)), 1.0);
        assert_eq!(mix_ms(&status, Some(Duration::from_secs(120)), false), 0);
        assert_eq!(mix_ms(&status, Some(Duration::from_secs(120)), true), 0);
        assert_eq!(status.speed(), 1.0);

        let (player_mixer, player_source) = rodio::mixer::mixer(std::num::NonZero::new(1).unwrap(), std::num::NonZero::new(48_000).unwrap());
        let p = Player::connect_new(&player_mixer);
        p.append(rodio::buffer::SamplesBuffer::new(std::num::NonZero::new(1).unwrap(), std::num::NonZero::new(48_000).unwrap(), vec![0.25; 64]));
        p.play();
        let mut bridge = Bridge::new(player_source, Arc::new(std::sync::Mutex::new(None)), &status);
        let samples: Vec<f32> = bridge.by_ref().take(64).collect();
        assert!(samples.iter().all(|&s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn lock_volume_forces_unity_gain_and_ignores_slider_edits() {
        let (events, _rx) = unbounded();
        let handle = spawn_with_config(
            0.35,
            false,
            OutputConfig {
                destination: Destination::default(),
                mode: if cfg!(windows) { OutputMode::WasapiExclusive } else { OutputMode::Shared },
                asio_device: None,
                bit_perfect: true,
                lock_volume: true,
            },
            events,
            || {},
        );
        if cfg!(windows) {
            let wait_until = |timeout_ms: u64, cond: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                while Instant::now() < deadline {
                    if cond() {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                cond()
            };
            assert!(handle.status.volume_locked());
            assert_eq!(handle.volume(), 1.0);
            // Idle (no hardware stream open yet): DSP bypass is armed, not end-to-end bit-perfect.
            assert!(handle.status.bit_perfect());
            assert!(!handle.active_output().bit_perfect);
            handle.set_volume(0.1);
            // Queued direct AudioCmd::Volume commands must also respect volume lock before unlock arrives.
            handle.send(AudioCmd::Volume { value: 0.1, speaker: None, logarithmic: false });
            handle.send(AudioCmd::SetLockVolume(false));
            assert!(
                wait_until(1000, &|| !handle.status.volume_locked() && (handle.own_volume() - 0.35).abs() < 1e-5),
                "timed out waiting for SetLockVolume(false) to clear lock state"
            );
            assert!(!handle.status.volume_locked());
            assert!((handle.own_volume() - 0.35).abs() < 1e-5);
            assert!(handle.status.bit_perfect());
            assert!(!handle.active_output().bit_perfect);
        } else {
            assert!(!handle.status.volume_locked());
            assert!((handle.volume() - 0.35).abs() < 1e-5);
        }
    }

    #[test]
    fn a_failed_seek_in_place_plays_what_it_read_ahead() {
        // Ones, then twos: what's read before seeking past the end must still come out, in order.
        use std::num::NonZero;
        let samples: Vec<f32> = (0..2000).map(|i| if i < 1000 { 1.0 } else { 2.0 }).collect();
        let buf = rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(1000).unwrap(), samples.clone());
        let mut m = Meter::new(rodio::Source::buffered(buf), Arc::new(AudioStatus::default()), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        let mut out: Vec<f32> = m.by_ref().take(995).collect();
        // A buffered source can't seek.
        assert!(rodio::Source::try_seek(&mut m, Duration::from_millis(10)).is_err());
        out.extend(m.by_ref());
        assert_eq!(out, samples);
    }

    #[test]
    fn a_seek_to_a_new_decoder_crossfades_instead_of_jumping() {
        use std::num::NonZero;
        let (mixer, mut source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
        let status = Arc::new(AudioStatus::default());
        let norm = Arc::new(AtomicU32::new(1f32.to_bits()));
        let mut fade_out = Arc::new(AtomicU32::new(0));
        let mut fading = Vec::new();
        let mut player = Player::connect_new(&mixer);
        player.append(Meter::new(sine(), status.clone(), 0, fade_out.clone(), false, Default::default()).with_norm(norm.clone()));
        player.play();
        let mut out: Vec<f32> = source.by_ref().take(48_000).collect();
        let mut later = sine();
        rodio::Source::try_seek(&mut later, Duration::from_millis(213)).unwrap();
        let song_ms = Arc::new(AtomicU64::new(0));
        put_in(&mut player, &mixer, &mut fading, &mut fade_out, &norm, &status, &song_ms, &Shared::from_bytes(vec![], 0, None), later, true);
        out.extend(source.by_ref().take(9_600));
        assert!(largest_step(&out) < 0.03, "{}", largest_step(&out));
        // The old spot has faded out and is done.
        assert!(fading.iter().all(|f| f.player.empty()));
    }

    #[test]
    fn bit_perfect_seeks_alter_no_samples() {
        let status = Arc::new(AudioStatus::default());
        status.active_bit_perfect.store(true, Ordering::Relaxed);
        let mut m = Meter::new(sine(), status.clone(), 0, Arc::new(AtomicU32::new(0)), false, Default::default());
        let _: Vec<f32> = m.by_ref().take(48_000).collect();
        rodio::Source::try_seek(&mut m, Duration::from_millis(213)).unwrap();
        let out: Vec<f32> = m.by_ref().take(4_800).collect();
        // The new spot's samples exactly: no old-spot tail blended in.
        for (i, s) in out.iter().enumerate() {
            let frame = 10_224 + i / 2;
            let want = (frame as f32 * 173.3 * std::f32::consts::TAU / 48_000.0).sin() * 0.5;
            assert!((s - want).abs() < 1e-5, "sample {i}: {s} != {want}");
        }
        // And a replacement decoder overlaps nothing.
        use std::num::NonZero;
        let (mixer, _source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
        let norm = Arc::new(AtomicU32::new(1f32.to_bits()));
        let mut fade_out = Arc::new(AtomicU32::new(0));
        let mut fading = Vec::new();
        let mut player = Player::connect_new(&mixer);
        player.append(Meter::new(sine(), status.clone(), 0, fade_out.clone(), false, Default::default()).with_norm(norm.clone()));
        player.play();
        let song_ms = Arc::new(AtomicU64::new(0));
        put_in(&mut player, &mixer, &mut fading, &mut fade_out, &norm, &status, &song_ms, &Shared::from_bytes(vec![], 0, None), sine(), true);
        assert!(fading.is_empty());
    }

    #[test]
    fn check_bit_perfect_enforces_strict_end_to_end_conditions() {
        let unity = 1.0f32.to_bits();
        let zero = 0.0f32.to_bits();
        let ok = || {
            check_bit_perfect(
                true,  // bp_bypass
                true,  // stream_open
                true,  // want_lossless
                false, // want_atmos
                false, // want_downmixed
                44_100,
                2,
                Some(16),
                44_100,
                2,
                44_100,
                2,
                pcm::SampleFormat::I32.precision_bits(), // 16-bit FLAC -> 32-bit ASIO
                1.0,
                1.0,
                false,
                false,
                false,
                false,
                unity,
                false,
                zero,
            )
        };
        assert_eq!(ok(), Ok(()));

        // 24-bit Hi-Res FLAC -> 24-bit/32-bit DAC is bit-perfect; -> 16-bit DAC is NOT.
        assert_eq!(
            check_bit_perfect(true, true, true, false, false, 96_000, 2, Some(24), 96_000, 2, 96_000, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero),
            Ok(()),
        );
        assert!(check_bit_perfect(true, true, true, false, false, 96_000, 2, Some(24), 96_000, 2, 96_000, 2, 16, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());

        // Lossy sources, Dolby Atmos, unknown bit depth, and 32-bit integer sources fail.
        assert!(check_bit_perfect(true, true, false, false, false, 48_000, 2, None, 48_000, 2, 48_000, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, false, true, true, 48_000, 2, Some(16), 48_000, 2, 48_000, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 48_000, 2, None, 48_000, 2, 48_000, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 48_000, 2, Some(32), 48_000, 2, 48_000, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());

        // Channel conversions / hardware mismatches fail.
        assert!(check_bit_perfect(true, true, true, false, true, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 1, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 96_000, 2, Some(24), 48_000, 2, 48_000, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, zero).is_err());

        // Non-unity volume (< 100%, including 99.9% and sleep fade), pauses, fades, ring settle, and active norm glide fail.
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 0.999, 1.0, false, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 0.95, false, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, true, false, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, true, false, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, false, true, false, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, false, false, true, unity, false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, false, false, false, 0.7f32.to_bits(), false, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, false, false, false, unity, true, zero).is_err());
        assert!(check_bit_perfect(true, true, true, false, false, 44_100, 2, Some(16), 44_100, 2, 44_100, 2, 24, 1.0, 1.0, false, false, false, false, unity, false, 0.5f32.to_bits()).is_err());
    }

    /// Live Windows hardware E2E test covering real WASAPI Exclusive playback, dynamic
    /// rate switching (48 kHz <-> 44.1 kHz), in-place seek, Bit-perfect / Lock-volume toggles,
    /// Shared mode handoff, and COM ASIO probing for every registered driver.
    ///
    /// Needs real Windows audio hardware: `cargo test -- --ignored e2e_wasapi_exclusive_and_asio_hardware --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn e2e_wasapi_exclusive_and_asio_hardware() {
        let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Debug).try_init();
        let devices = output_devices(None);
        let drivers = asio_devices();
        println!("WASAPI devices ({}):", devices.len());
        for d in &devices {
            println!("  - {} ({})", d.name, d.id);
        }
        println!("ASIO drivers ({}):", drivers.len());
        for d in &drivers {
            println!("  - {} ({})", d.name, d.id);
        }
        assert!(!devices.is_empty(), "expected at least one Windows audio output device");

        // `bits > 16` tracks ride PcmF32 (decoded hi-res FLAC's own path) with samples that
        // are real 24-bit steps, so a "24-bit" claim exercises 24-bit preservation rather
        // than 16-bit data wearing 24-bit metadata.
        let pcm_track = |rate: u32, channels: u16, bits: Option<u32>, ms: u64| {
            let frames = (rate as u64 * ms / 1000) as usize;
            let hi_res = bits.is_some_and(|b| b > 16);
            let data: Vec<u8> = if hi_res {
                (0..frames * channels as usize)
                    .flat_map(|i| (((i as i32 % 8192 - 4096) as f32) / 8_388_608.0).to_le_bytes())
                    .collect()
            } else {
                vec![0u8; frames * channels as usize * 2]
            };
            let info = bits.map(|b| crate::hires::Info {
                source: "Test".into(),
                host: String::new(),
                codec: "FLAC".into(),
                quality: "FLAC".into(),
                bitrate_kbps: None,
                sample_rate: Some(rate),
                bit_depth: Some(b),
                channels: Some(channels as u8),
                atmos: false,
                size: data.len() as u64,
                duration_ms: ms,
            });
            let format = if hi_res {
                stream::Format::PcmF32 { rate, channels }
            } else {
                stream::Format::Pcm { rate, channels }
            };
            let shared = stream::Shared::from_bytes_with_format(data, ms, None, format, info);
            let decoder = stream::decoder(shared.clone(), true).expect("PCM decoder");
            (decoder, shared)
        };

        let wait_until = |timeout_ms: u64, cond: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            while Instant::now() < deadline {
                if cond() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            cond()
        };

        let (events_tx, events_rx) = unbounded();
        let handle = spawn_with_config(
            0.5,
            true,
            OutputConfig {
                destination: Destination::default(),
                mode: OutputMode::WasapiExclusive,
                asio_device: None,
                bit_perfect: true,
                lock_volume: false,
            },
            events_tx,
            || {},
        );

        let (dec48, sh48) = pcm_track(48_000, 2, Some(16), 2500);
        handle.status.wanted_gen.store(1, Ordering::Release);
        handle.send(AudioCmd::Start { generation: 1, decoder: dec48, shared: sh48, at: Duration::from_millis(10) });
        assert!(wait_until(2000, &|| handle.status.started(1)), "48 kHz track did not start");
        let out48 = handle.active_output();
        println!("Active (48 kHz): {out48:?}");
        assert!(out48.sample_rate > 0);
        if out48.fallback_reason.is_none() {
            assert_eq!(out48.mode, OutputMode::WasapiExclusive);
            assert_eq!(out48.sample_rate, 48_000, "negotiated rate must follow the track: {out48:?}");
            assert_eq!(out48.channels, 2, "negotiated channels must follow the track: {out48:?}");
            assert!(handle.status.bit_perfect());
        }

        // In-place seek over local stream (`has_local_stream()`).
        let seek_rev = handle.status.seek_revision.load(Ordering::Acquire);
        handle.send(AudioCmd::Seek(Duration::from_millis(400)));
        assert!(
            wait_until(1000, &|| {
                handle.status.seek_revision.load(Ordering::Acquire) > seek_rev
                    && handle.status.position() >= Duration::from_millis(350)
            }),
            "in-place seek did not update position: {:?}",
            handle.status.position(),
        );

        // Switch track sample rate dynamically to 44.1 kHz.
        let (dec44, sh44) = pcm_track(44_100, 2, Some(16), 2500);
        handle.status.wanted_gen.store(2, Ordering::Release);
        handle.send(AudioCmd::Start { generation: 2, decoder: dec44, shared: sh44, at: Duration::ZERO });
        assert!(wait_until(2000, &|| handle.status.started(2)), "44.1 kHz track did not start");
        let out44 = handle.active_output();
        println!("Active (44.1 kHz): {out44:?}");
        if out44.fallback_reason.is_none() {
            assert_eq!(out44.mode, OutputMode::WasapiExclusive, "44.1 kHz track did not negotiate Exclusive: {out44:?}");
            assert_eq!(out44.sample_rate, 44_100, "negotiated rate must follow the track: {out44:?}");
            assert_eq!(out44.channels, 2, "negotiated channels must follow the track: {out44:?}");
            assert!(out44.bit_perfect, "16-bit 44.1 kHz stereo should verify bit-perfect: {out44:?}");
        } else {
            assert_eq!(out44.mode, OutputMode::Shared, "a fallback must report Shared: {out44:?}");
        }

        // Verify mono 24-bit format & channel negotiation on real hardware.
        let (dec_mono, sh_mono) = pcm_track(44_100, 1, Some(24), 1500);
        handle.status.wanted_gen.store(3, Ordering::Release);
        handle.send(AudioCmd::Start { generation: 3, decoder: dec_mono, shared: sh_mono, at: Duration::ZERO });
        assert!(wait_until(2000, &|| handle.status.started(3)), "mono 24-bit track did not start");
        let out_mono = handle.active_output();
        println!("Active (mono 24-bit): {out_mono:?}");
        if out_mono.fallback_reason.is_none() {
            assert_eq!(out_mono.mode, OutputMode::WasapiExclusive, "mono track did not negotiate Exclusive: {out_mono:?}");
            assert_eq!(out_mono.sample_rate, 44_100, "negotiated rate must follow the track: {out_mono:?}");
            assert_eq!(out_mono.channels, 1, "negotiated channels must follow the track: {out_mono:?}");
            assert!(out_mono.bit_perfect, "24-bit mono needs 24-bit-capable hardware to verify: {out_mono:?}");
        } else {
            assert_eq!(out_mono.mode, OutputMode::Shared, "a fallback must report Shared: {out_mono:?}");
        }

        // Toggle lock volume live.
        handle.set_lock_volume(true);
        assert!(wait_until(1000, &|| out_mono.fallback_reason.is_some() || handle.status.volume_locked()));
        if out_mono.fallback_reason.is_none() {
            assert_eq!(handle.volume(), 1.0);
        }
        handle.set_lock_volume(false);
        assert!(wait_until(1000, &|| !handle.status.volume_locked()));

        // Probe every enumerated Windows output endpoint in Exclusive mode (or clean fallback).
        for (idx, d) in devices.iter().enumerate() {
            handle.send(AudioCmd::SetDestination(Destination::Local(Some(d.id.clone()))));
            let (dec_dev, sh_dev) = pcm_track(44_100, 2, Some(24), 1000);
            let song_gen = 4 + idx as u64;
            handle.status.wanted_gen.store(song_gen, Ordering::Release);
            handle.send(AudioCmd::Start { generation: song_gen, decoder: dec_dev, shared: sh_dev, at: Duration::ZERO });
            assert!(wait_until(2500, &|| handle.status.started(song_gen)), "WASAPI device {} did not start", d.name);
            println!("WASAPI device [{}]: {:?}", d.name, handle.active_output());
            handle.send(AudioCmd::Stop);
            assert!(wait_until(1500, &|| handle.active_output().sample_rate == 0));
        }
        handle.send(AudioCmd::SetDestination(Destination::default()));

        // Switch mid-song back to Shared mode and verify signal path transitions cleanly.
        let (dec_s, sh_s) = pcm_track(48_000, 2, Some(16), 2000);
        handle.status.wanted_gen.store(50, Ordering::Release);
        handle.send(AudioCmd::Start { generation: 50, decoder: dec_s, shared: sh_s, at: Duration::ZERO });
        assert!(wait_until(2000, &|| handle.status.started(50)));
        handle.set_output_mode(OutputMode::Shared, None);
        let switched = wait_until(2500, &|| handle.active_output().mode == OutputMode::Shared && handle.active_output().fallback_reason.is_none());
        let out_shared = handle.active_output();
        println!("Switched to Shared: {out_shared:?}");
        assert!(switched, "mode did not switch to Shared: {out_shared:?}");
        assert!(!handle.status.bit_perfect());

        handle.send(AudioCmd::Stop);
        std::thread::sleep(Duration::from_millis(80));
        // Switch back to Exclusive then Stop to verify exclusive lock release on Stop.
        handle.set_output_mode(OutputMode::WasapiExclusive, None);
        assert!(wait_until(1000, &|| handle.active_output().mode == OutputMode::WasapiExclusive && handle.active_output().sample_rate == 0));

        // Probe every registered ASIO driver through the audio engine as well.
        for (idx, d) in drivers.iter().enumerate() {
            handle.set_output_mode(OutputMode::Asio, Some(d.id.clone()));
            let (dec_asio, sh_asio) = pcm_track(48_000, 2, Some(24), 1000);
            let song_gen = 60 + idx as u64;
            handle.status.wanted_gen.store(song_gen, Ordering::Release);
            handle.send(AudioCmd::Start { generation: song_gen, decoder: dec_asio, shared: sh_asio, at: Duration::ZERO });
            assert!(wait_until(3000, &|| handle.status.started(song_gen) && handle.active_output().sample_rate > 0));
            let out_asio = handle.active_output();
            println!("ASIO test [{}]: {out_asio:?}", d.name);
            assert_eq!(out_asio.mode, OutputMode::Asio, "ASIO driver {} fell back: {:?}", d.name, out_asio.fallback_reason);
            assert!(out_asio.fallback_reason.is_none(), "ASIO driver {} reported fallback: {:?}", d.name, out_asio.fallback_reason);
            handle.send(AudioCmd::Stop);
            assert!(wait_until(1500, &|| handle.active_output().sample_rate == 0));
        }

        while let Ok(ev) = events_rx.try_recv() {
            if let AudioEvent::Error(e) = ev {
                println!("AudioEvent::Error: {e}");
            }
        }
    }

    #[test]
    fn pending_native_keeps_a_new_mixer_muted_until_teardown_confirms() {
        use std::num::NonZero;
        let status = AudioStatus::default();
        *status.volume.lock().unwrap() = VolumeSlider { app: 0.5, speaker: None, logarithmic: false };
        let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
        let output = Output::for_test(mixer, Arc::new(std::sync::Mutex::new(Some(source))));
        let player = Player::connect_new(&output.mixer);
        let samples: Vec<f32> = (0..1_024).map(|i| if i % 2 == 0 { 0.25 } else { -0.5 }).collect();
        let read = |raw: bool, pending: bool| -> Vec<f32> {
            status.active_bit_perfect.store(raw, Ordering::Relaxed);
            status.set_windows_native_pending(pending);
            sync_players_volume(&player, &[], &status, &output, 1.0);
            player.append(rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap(), samples.clone()));
            player.play();
            let source = output.take_source().expect("the mixer source stays available to the bridge");
            let mut bridge = Bridge::new(source, output.slot.clone(), &status);
            bridge.by_ref().take(samples.len()).collect()
        };

        let raw_muted = read(true, true);
        assert!(status.master_muted.load(Ordering::Acquire), "new mixer was not muted while a native graph retires");
        assert!(player.volume() > 0.0, "the saved player gain must survive the hold");
        assert!(raw_muted.iter().all(|&s| s == 0.0), "raw bit-perfect samples leaked while a native graph retires");
        let processed_muted = read(false, true);
        assert!(processed_muted.iter().all(|&s| s == 0.0), "processed samples leaked while a native graph retires");

        status.set_windows_native_pending(false);
        sync_players_volume(&player, &[], &status, &output, 1.0);
        assert!(!status.master_muted.load(Ordering::Acquire), "mixer stayed muted after teardown confirmation");

        let raw_unmuted = read(true, false);
        let want: Vec<f32> = samples.iter().map(|&s| s * 0.5).collect();
        assert!(raw_unmuted.len() == want.len() && raw_unmuted.iter().zip(&want).all(|(a, b)| a.to_bits() == b.to_bits()), "raw samples changed while unmuted: {raw_unmuted:?}");
        let processed_unmuted = read(false, false);
        assert!(processed_unmuted.iter().any(|&s| s != 0.0), "processed output stayed muted after teardown confirmation");
    }

    #[test]
    fn command_timeout_checks_pending_native_teardown_while_idle() {
        // A retiring native graph's flag clears from worker state that only the
        // end-of-tick sync reads, so idle must not wait an hour to notice.
        assert_eq!(command_timeout(false, false, true), Duration::from_millis(50));
        assert_eq!(command_timeout(false, true, true), Duration::from_millis(100));
        assert_eq!(command_timeout(true, false, true), Duration::from_millis(10));
        assert_eq!(command_timeout(false, true, false), Duration::from_millis(100));
        assert_eq!(command_timeout(true, false, false), Duration::from_millis(10));
        assert_eq!(command_timeout(false, false, false), Duration::from_secs(3600));
    }
}
