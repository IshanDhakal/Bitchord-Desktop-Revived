//! What is playing, analysed for drawing: the visualizer's bands of what reaches the
//! output, published by an analyzer thread and read by Now playing. A port of Sonora's
//! `sound::spectrum`.
//!
//! The tap sits in `Bridge`, after the mixer (so both songs of a crossfade are heard),
//! the players' volume and the equalizer: what the listener hears is what the spectrum
//! shows. With native Dolby the synchronized decoder feeds it before the stereo mute
//! instead. Samples cross to the analyzer over a ring that never blocks, allocates or
//! waits on a lock, and nothing is sent at all while nobody draws the visualizer.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rtrb::{Consumer, Producer, RingBuffer};
use rustfft::FftPlanner;
use rustfft::num_complex::Complex32;

const N_BANDS: usize = 32;
const FFT_SIZE: usize = 2048;
/// In samples of whatever the tap hears, so a stereo source gets four windows of slack: a
/// device fills its whole buffer in one go after a stall and anything past this is dropped.
const RING_CAPACITY: usize = FFT_SIZE * 16;
const MIN_FREQ: f32 = 100.;
const MAX_FREQ: f32 = 6_000.;
const GAIN: f32 = 8.;
/// The level past which a band is compressed towards the ceiling instead of cut at it. Loud
/// bands that are cut all sit at the same height, and neighbours there draw a flat crest.
const KNEE: f32 = 0.6;
const ATTACK: f32 = 0.9;
const DECAY: f32 = 0.12;
const IDLE_POLL: Duration = Duration::from_millis(4);
/// How long the analyzer sleeps on an empty ring once it has been empty for `QUIET_AFTER` polls
/// in a row, since paused the tap stays silent for hours. The ring holds far more audio.
const QUIET_POLL: Duration = Duration::from_millis(50);
const QUIET_AFTER: u32 = 250;
/// How long an analyzer with nobody listening and every band at rest sleeps before it looks
/// again. `listen` wakes it at once, so this only bounds how long a thread whose tap is gone
/// lingers.
const PARKED: Duration = Duration::from_secs(5);
/// How long the ring stays empty before the bands start to fall. It is longer than a device's
/// buffer, so the gaps between its pulls never count. A ring that empties after `HUSHED_FRAMES`
/// of silence falls at once instead.
const SILENT_AFTER: Duration = Duration::from_millis(250);
/// The level under which a sample counts as silence. An equalizer rings out below it within a few
/// milliseconds of a pause.
const HUSH: f32 = 1e-4;
/// How many silent frames in a row end a stretch of sound. A paused player sends silence until
/// its stream stops, at least four device buffers of it, so an empty ring after this many is a
/// pause rather than a gap between pulls.
const HUSHED_FRAMES: usize = 256;
/// How often a band falls by `DECAY` while nothing is heard. One window lasts about this long
/// at 48 kHz, so a paused track falls as fast as silence would.
const FALL_STEP: Duration = Duration::from_millis(43);
/// The level under which a falling band is put down to zero.
const FALLEN: f32 = 1e-3;

/// The band levels of one channel, published by the analyzer thread and read by the UI.
#[derive(Clone)]
struct Lane {
    bands: Arc<Vec<AtomicU32>>,
}

impl Lane {
    fn new() -> Self {
        Self {
            bands: Arc::new((0..N_BANDS).map(|_| AtomicU32::new(0)).collect()),
        }
    }

    fn read(&self) -> Vec<f32> {
        self.bands
            .iter()
            .map(|band| f32::from_bits(band.load(Ordering::Relaxed)))
            .collect()
    }

    fn set(&self, index: usize, value: f32) {
        self.bands[index].store(value.to_bits(), Ordering::Relaxed);
    }
}

/// The running spectrum of what is playing, one band set per channel. A mono source publishes
/// the same levels on both.
#[derive(Clone)]
pub struct Spectrum {
    left: Lane,
    right: Lane,
    /// How many `Listening` guards are held. The taps send nothing while there are none.
    listeners: Arc<AtomicUsize>,
    /// Only the current tap may publish. An idle device or a staged gapless decoder
    /// must not decay the playing decoder's bands back to zero.
    current: Arc<AtomicUsize>,
    /// The analyzer threads, which park while nobody listens and are woken by `listen`.
    analyzers: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

/// Keeps the taps feeding the analyzer while held. Dropping the last one stops them.
pub struct Listening(Arc<AtomicUsize>);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Spectrum {
    pub fn new() -> Self {
        Self {
            left: Lane::new(),
            right: Lane::new(),
            listeners: Arc::new(AtomicUsize::new(0)),
            current: Arc::default(),
            analyzers: Arc::default(),
        }
    }

    /// Has the taps feed the analyzer for as long as the returned guard is held. The first
    /// listener wakes the analyzer threads, which rest while there is none.
    pub fn listen(&self) -> Listening {
        if self.listeners.fetch_add(1, Ordering::Relaxed) == 0 {
            let analyzers = self
                .analyzers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for analyzer in analyzers.iter() {
                analyzer.thread().unpark();
            }
        }
        Listening(self.listeners.clone())
    }

    /// The left channel's bands.
    pub fn left(&self) -> Vec<f32> {
        self.left.read()
    }

    /// The right channel's bands.
    pub fn right(&self) -> Vec<f32> {
        self.right.read()
    }

    #[cfg(test)]
    pub(crate) fn set_test_right_band(&self, value: f32) {
        self.right.set(0, value);
    }

    /// Starts the analyzer thread and returns the tap that feeds it. The tap has to be told
    /// the format of what it is fed through `Tap::format` before the first sample, and again
    /// whenever that changes.
    pub fn attach(&self) -> Tap {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (feed, listener) = feed_channel(RING_CAPACITY);
        let target = self.clone();
        let spawned = std::thread::Builder::new()
            .name("spectrum".to_owned())
            .spawn(move || analyze(listener, target, id));
        match spawned {
            Ok(analyzer) => {
                let mut analyzers = self
                    .analyzers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                analyzers.retain(|analyzer| !analyzer.is_finished());
                if self.listeners.load(Ordering::Relaxed) > 0 {
                    analyzer.thread().unpark();
                }
                analyzers.push(analyzer);
            }
            Err(error) => log::error!("spectrum: cannot spawn analyzer thread: {error}"),
        }
        Tap {
            feed,
            id,
            current: self.current.clone(),
            listeners: self.listeners.clone(),
            on: false,
        }
    }
}

impl Default for Spectrum {
    fn default() -> Self {
        Self::new()
    }
}

/// Where the samples go in, on the device thread.
pub struct Tap {
    feed: Feed,
    id: usize,
    current: Arc<AtomicUsize>,
    listeners: Arc<AtomicUsize>,
    /// Whether the frame under way is sent, read once at its first sample.
    on: bool,
}

impl Tap {
    /// Declares the format of the frames that follow. Call it before the first sample and on
    /// every change; the analyzer takes it up from exactly the next frame.
    pub fn format(&mut self, rate: u32, channels: u16) {
        self.feed.format(rate, channels);
    }

    /// Starts a frame: looks once whether anyone listens, which is all it costs unheard.
    pub fn begin(&mut self) {
        self.on = self.listeners.load(Ordering::Relaxed) > 0;
        if self.on && self.current.load(Ordering::Relaxed) != self.id {
            self.current.store(self.id, Ordering::Release);
        }
    }

    /// Takes one sample of the frame `begin` started, `channel` being its place in it.
    pub fn push(&mut self, channel: u16, sample: f32) {
        if self.on {
            self.feed.push(channel, sample);
        }
    }
}

/// One channel's window of samples and the smoothing that follows it.
struct Side {
    lane: Lane,
    samples: [f32; FFT_SIZE],
    smoothed: [f32; N_BANDS],
}

impl Side {
    fn new(lane: Lane) -> Self {
        Self {
            lane,
            samples: [0.; FFT_SIZE],
            smoothed: [0.; N_BANDS],
        }
    }

    /// Whether every band has fallen to zero.
    fn at_rest(&self) -> bool {
        self.smoothed.iter().all(|level| *level == 0.)
    }

    /// Lowers every band one `DECAY` step towards zero, for a stretch with no samples.
    fn fall(&mut self, publish: bool) {
        for (band, level) in self.smoothed.iter_mut().enumerate() {
            *level = match *level * (1. - DECAY) {
                lower if lower < FALLEN => 0.,
                lower => lower,
            };
            if publish {
                self.lane.set(band, *level);
            }
        }
    }
}

fn hann_window() -> [f32; FFT_SIZE] {
    let mut window = [0f32; FFT_SIZE];
    for (i, value) in window.iter_mut().enumerate() {
        *value = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (FFT_SIZE - 1) as f32).cos();
    }
    window
}

/// The FFT bins each band covers: log-spaced between `MIN_FREQ` and `MAX_FREQ`, so the bars
/// read the way ears do, and clamped into the window for a rate that carries less.
fn band_edges(rate: f32) -> Vec<usize> {
    let nyquist = rate / 2.;
    let max_freq = MAX_FREQ.min(nyquist);
    let min_freq = MIN_FREQ.min(max_freq * 0.5).max(1.);
    let bin_hz = rate / FFT_SIZE as f32;

    (0..=N_BANDS)
        .map(|i| {
            let t = i as f32 / N_BANDS as f32;
            let freq = min_freq * (max_freq / min_freq).powf(t);
            ((freq / bin_hz) as usize).clamp(1, FFT_SIZE / 2 - 1)
        })
        .collect()
}

fn analyze(mut listener: Listener, spectrum: Spectrum, id: usize) {
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FFT_SIZE);
    let window = hann_window();
    let mut edges = Vec::new();
    // One accumulator per side: a source with more than two channels folds its odd lanes left
    // and its even ones right, which is close enough for a visualizer.
    let Spectrum {
        left,
        right,
        listeners,
        current,
        ..
    } = spectrum;
    let mut sides = [Side::new(left), Side::new(right)];
    let mut filled = 0usize;
    let mut buffer = vec![Complex32::default(); FFT_SIZE];
    // Held for the life of the analyzer, since `process` allocates a fresh one on every call.
    let mut scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
    let mut empty = 0u32;
    // When the ring last turned empty, and how many falls the bands took since. Nothing arrives
    // while a track is paused, so without them the last levels would hold.
    let mut silent: Option<Instant> = None;
    let mut fallen = 0u128;
    // How many frames in a row at the end of what was heard were silent.
    let mut hushed = 0usize;

    loop {
        let Some(heard) = listener.next() else {
            if listener.abandoned() {
                return;
            }
            empty = empty.saturating_add(1);
            let now = Instant::now();
            let quiet = now.duration_since(*silent.get_or_insert(now));
            let hold = match hushed >= HUSHED_FRAMES {
                true => Duration::ZERO,
                false => SILENT_AFTER,
            };
            let due = quiet.saturating_sub(hold).as_millis() / FALL_STEP.as_millis();
            while fallen < due {
                fallen += 1;
                let publish = current.load(Ordering::Acquire) == id;
                sides.iter_mut().for_each(|side| side.fall(publish));
            }
            // Nothing arrives until someone listens, and `listen` wakes the thread for that.
            if listeners.load(Ordering::Relaxed) == 0 && sides.iter().all(Side::at_rest) {
                std::thread::park_timeout(PARKED);
                empty = empty.max(QUIET_AFTER);
                continue;
            }
            std::thread::sleep(match empty > QUIET_AFTER {
                true => QUIET_POLL,
                false => IDLE_POLL,
            });
            continue;
        };
        let frame = match heard {
            Heard::Frame(frame) => frame,
            Heard::Format(layout) => {
                edges = band_edges(layout.rate.max(1) as f32);
                filled = 0;
                continue;
            }
        };
        empty = 0;
        silent = None;
        fallen = 0;
        hushed = match frame.iter().all(|sample| sample.abs() <= HUSH) {
            true => hushed.saturating_add(1),
            false => 0,
        };

        for (index, side) in sides.iter_mut().enumerate() {
            let mut sum = 0.;
            let mut taken = 0usize;
            for sample in frame.iter().skip(index).step_by(2) {
                sum += sample;
                taken += 1;
            }
            side.samples[filled] = match taken {
                0 => frame.iter().sum::<f32>() / frame.len() as f32,
                taken => sum / taken as f32,
            };
        }
        filled += 1;
        if filled < FFT_SIZE {
            continue;
        }
        filled = 0;
        if current.load(Ordering::Acquire) != id {
            continue;
        }

        for side in sides.iter_mut() {
            for ((slot, sample), weight) in buffer.iter_mut().zip(side.samples).zip(&window) {
                *slot = Complex32::new(sample * weight, 0.);
            }
            fft.process_with_scratch(&mut buffer, &mut scratch);

            for (band, edge) in edges.windows(2).enumerate() {
                let lo = edge[0];
                let hi = edge[1].max(lo + 1);
                let magnitude = buffer[lo..hi]
                    .iter()
                    .map(|bin| bin.norm())
                    .fold(0f32, f32::max);
                let target = soften((magnitude * GAIN / (FFT_SIZE as f32 / 2.)).sqrt());
                let rate = match target > side.smoothed[band] {
                    true => ATTACK,
                    false => DECAY,
                };
                side.smoothed[band] += (target - side.smoothed[band]) * rate;
                side.lane.set(band, side.smoothed[band]);
            }
        }
    }
}

/// A band's level on a curve that is linear up to `KNEE` and eases towards 1 above it without
/// reaching it, so two loud bands still land at different heights.
fn soften(level: f32) -> f32 {
    match level <= KNEE {
        true => level,
        false => KNEE + (1. - KNEE) * ((level - KNEE) / (1. - KNEE)).tanh(),
    }
}

// ------------------------------------------------------------------ the ring

/// How many format changes can wait unread. A track brings one at most.
const MARKS: usize = 16;

/// The rate and channel count of the samples that follow a mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    rate: u32,
    channels: u16,
}

/// A format and the index of the first sample it applies to.
#[derive(Clone, Copy)]
struct Mark {
    at: u64,
    layout: Layout,
}

/// The device thread's end of the ring. It never blocks, allocates or frees.
struct Feed {
    samples: Producer<f32>,
    marks: Producer<Mark>,
    /// Samples pushed so far, which is the index the next one gets.
    pushed: u64,
    layout: Option<Layout>,
    /// Whether the analyzer has been sent `layout`.
    announced: bool,
    /// How many samples of the frame under way are still to come, zero when it was not let in.
    owed: u16,
}

/// The analyzer's end. It reads format changes and whole frames in the order the device
/// thread sent them.
struct Listener {
    samples: Consumer<f32>,
    marks: Consumer<Mark>,
    /// Samples popped so far, which is the index the next one has.
    popped: u64,
    layout: Option<Layout>,
    frame: Vec<f32>,
}

/// What a listener reads next.
enum Heard<'a> {
    /// The frames that follow are in this format.
    Format(Layout),
    /// One sample per channel.
    Frame(&'a [f32]),
}

/// A feed and its listener over a ring of `capacity` samples.
fn feed_channel(capacity: usize) -> (Feed, Listener) {
    let (samples, sample_rx) = RingBuffer::new(capacity);
    let (marks, mark_rx) = RingBuffer::new(MARKS);
    let feed = Feed {
        samples,
        marks,
        pushed: 0,
        layout: None,
        announced: false,
        owed: 0,
    };
    let listener = Listener {
        samples: sample_rx,
        marks: mark_rx,
        popped: 0,
        layout: None,
        frame: Vec::new(),
    };
    (feed, listener)
}

impl Feed {
    /// Declares the format of the frames from the next one on, finishing the frame under way
    /// with silence. Its room was taken when it was let in.
    fn format(&mut self, rate: u32, channels: u16) {
        self.finish();
        self.layout = Some(Layout { rate, channels });
        self.announced = false;
    }

    /// Takes one sample, `channel` being its place in its frame. A frame's first sample decides
    /// whether the whole frame fits, and finishes one a cleared chunk cut short with silence.
    #[inline]
    fn push(&mut self, channel: u16, sample: f32) {
        if channel == 0 {
            self.finish();
            self.owed = self.admit();
        }
        if self.owed > 0 && self.samples.push(sample).is_ok() {
            self.pushed += 1;
            self.owed -= 1;
        }
    }

    /// Pads the frame under way with silence, into the room taken when it was let in.
    fn finish(&mut self) {
        while self.owed > 0 && self.samples.push(0.).is_ok() {
            self.pushed += 1;
            self.owed -= 1;
        }
        self.owed = 0;
    }

    /// The samples a frame starting now may send: all its channels, or none when they do not
    /// fit or there is no format to send them in.
    fn admit(&mut self) -> u16 {
        let Some(layout) = self.layout else {
            return 0;
        };
        if self.samples.slots() < usize::from(layout.channels) {
            return 0;
        }
        if !self.announced {
            let mark = Mark {
                at: self.pushed,
                layout,
            };
            if self.marks.push(mark).is_err() {
                return 0;
            }
            self.announced = true;
        }
        layout.channels
    }
}

impl Listener {
    /// The next format change or whole frame, or `None` until more arrives. Samples from before
    /// the first format are dropped.
    fn next(&mut self) -> Option<Heard<'_>> {
        if self
            .layout
            .is_some_and(|layout| self.frame.len() == usize::from(layout.channels))
        {
            self.frame.clear();
        }
        loop {
            // The device thread pushes a mark before the samples it covers, so once a sample is
            // in, the mark for it is too. A mark only ever falls between frames.
            let sample = *self.samples.peek().ok()?;
            if self.frame.is_empty()
                && let Ok(mark) = self.marks.peek()
                && mark.at <= self.popped
            {
                let layout = mark.layout;
                self.marks.pop().ok();
                self.layout = Some(layout);
                return Some(Heard::Format(layout));
            }
            self.samples.pop().ok();
            self.popped += 1;
            let Some(layout) = self.layout else {
                continue;
            };
            self.frame.push(sample);
            if self.frame.len() == usize::from(layout.channels) {
                return Some(Heard::Frame(&self.frame));
            }
        }
    }

    /// Whether the device thread is gone. What it sent and is still unread is not worth keeping.
    fn abandoned(&self) -> bool {
        self.samples.is_abandoned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_edges_are_log_spaced_and_inside_the_window() {
        let edges = band_edges(48_000.0);
        assert_eq!(edges.len(), N_BANDS + 1);
        // Neighbouring bands can share a bin at the low end (the first two both land on
        // bin 4 here), but the edges never go backwards, and none reaches past the window.
        assert!(edges.windows(2).all(|pair| pair[1] >= pair[0]));
        assert!(edges.iter().all(|&edge| (1..FFT_SIZE / 2).contains(&edge)));
        // A rate that carries less than the top of the range folds it inside the nyquist
        // rather than past it.
        let narrow = band_edges(6_000.0);
        assert_eq!(narrow.last(), Some(&(FFT_SIZE / 2 - 1)));
    }

    #[test]
    fn soften_compresses_loud_bands_without_cutting_them() {
        assert_eq!(soften(0.5), 0.5);
        assert!(soften(KNEE + 0.2) > KNEE);
        assert!(soften(KNEE + 0.2) < KNEE + 0.2);
        assert!(soften(1.0) < 1.0);
        // Past tanh's saturation a f32 lands on the ceiling exactly, never over it.
        assert!(soften(4.0) <= 1.0);
    }

    /// A whole round trip: a sine's energy lands in its band, and the silence that follows
    /// lets the bands fall back to rest. Offline and hermetic — its own thread, no device.
    #[test]
    fn a_tap_feeds_the_analyzer_and_silence_fells_the_bands() {
        let spectrum = Spectrum::new();
        let _listening = spectrum.listen();
        let mut tap = spectrum.attach();
        tap.format(48_000, 2);
        let sine = |phase: f32| 0.5 * (std::f32::consts::TAU * 440.0 * phase).sin();
        // Half a second of a 440 Hz sine on both channels: the ring holds less, so some of
        // it is dropped, which only costs time.
        for frame in 0..24_000u32 {
            tap.begin();
            let s = sine(frame as f32 / 48_000.0);
            tap.push(0, s);
            tap.push(1, s);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while (!spectrum.left().iter().any(|&band| band > 0.3)
            || !spectrum.right().iter().any(|&band| band > 0.3))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            spectrum.left().iter().any(|&band| band > 0.3),
            "the sine never showed: {:?}",
            spectrum.left()
        );
        assert!(
            spectrum.right().iter().any(|&band| band > 0.3),
            "a stereo source publishes both channels"
        );
        // Silence, but the tap still sending it: the ring empties and the bands fall.
        for _ in 0..48_000u32 {
            tap.begin();
            tap.push(0, 0.0);
            tap.push(1, 0.0);
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while spectrum.left().iter().any(|&band| band > 0.05) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            spectrum.left().iter().all(|&band| band <= 0.05),
            "the bands never fell: {:?}",
            spectrum.left()
        );
    }
}
