//! The mixer still pulls the synchronized downmix. Media Foundation gets
//! the original MP4, and can take over only while both clocks advance.
mod bed;
mod foundation;
mod route;

pub use route::{BURST_BYTES, Route, can_pass};
use std::ops::Range;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}};
use std::time::{Duration, Instant};

// The DD+ carrier we negotiate is for six-channel, six-block programs only.
pub const DDPLUS_CHANNELS: u16 = 6;
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) fn dolby_decoders_available() -> bool {
    foundation::dolby_decoders_available()
}

pub struct Source {
    pub id: u64,
    file: Box<[u8]>,
    joc: bool,
    frames: Vec<Range<usize>>,
    pub active: AtomicBool,
    pub visual_gain: AtomicU32,
    #[cfg(test)]
    pub applied_gain: AtomicU32,
    #[cfg(test)]
    pub takeovers: AtomicU32,
    #[cfg(test)]
    force_bed: AtomicBool,
}

impl Source {
    fn new(file: &[u8], joc: bool, frames: Vec<Range<usize>>) -> Arc<Self> {
        // Stats can outlive the compressed buffer, and an upgrade keeps its song generation.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed), file: file.into(), joc, frames,
            active: AtomicBool::new(false), visual_gain: AtomicU32::new(1f32.to_bits()),
            #[cfg(test)]
            applied_gain: AtomicU32::new(f32::NAN.to_bits()),
            #[cfg(test)]
            takeovers: AtomicU32::new(0),
            #[cfg(test)]
            force_bed: AtomicBool::new(false),
        })
    }

    // The demuxer returns owned packets. Only index slices of the original
    // file, and only if they follow the same timeline as the selected track.
    pub fn from_mp4(file: &[u8], mut packets: Option<&[u8]>, joc: bool, samples: usize) -> Option<Arc<Self>> {
        if file.len() > u32::MAX as usize || !crate::stream::single_dolby_track(file) { return None; }
        let mut frames = Some(Vec::new());
        let mut decoded = 0usize;
        let mut rate = None;
        for mut payload in crate::dash::mdat_payloads(file) {
            if let Some(buf) = packets {
                packets = Some(buf.strip_prefix(payload)?);
            }
            while !payload.is_empty() {
                let h = filmcraft_ac3::parse_header(payload).ok()?;
                let (frame, rest) = payload.split_at_checked(h.frame_bytes)?;
                if frame.is_empty() { return None; }
                if h.is_primary() {
                    if !joc && h.channels() <= 2 { return None; }
                    if *rate.get_or_insert(h.sample_rate) != h.sample_rate { return None; }
                    decoded = decoded.checked_add(h.blocks as usize * 256)?;
                }
                // Short blocks and dependent substreams need different IEC grouping.
                if !h.is_eac3() || h.sample_rate != 48_000 || h.blocks != 6 || h.strmtyp != 0
                    || h.substreamid != 0 || h.channels() as u16 != DDPLUS_CHANNELS || frame.len() > BURST_BYTES - 8
                {
                    frames = None;
                } else if let Some(ranges) = &mut frames {
                    let start = frame.as_ptr() as usize - file.as_ptr() as usize;
                    ranges.push(start..start + frame.len());
                }
                payload = rest;
            }
        }
        if decoded == 0 || decoded != samples || packets.is_some_and(|p| !p.is_empty()) { return None; }
        Some(Self::new(file, joc, frames.unwrap_or_default()))
    }

    // A retiring renderer may still be muting itself. No other renderer
    // can use this song until the owner has actually let it go.
    pub fn claim(&self) -> bool {
        self.active.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    #[cfg(test)]
    pub fn for_test() -> Arc<Self> {
        Self::new(&[], true, Vec::new())
    }

    #[cfg(test)]
    pub fn force_bed_for_test(&self) {
        self.force_bed.store(true, Ordering::Release);
    }

    pub fn is_joc(&self) -> bool {
        self.joc
    }

    pub fn can_bitstream(&self) -> bool {
        !self.frames.is_empty()
    }

    pub fn frames(&self) -> usize {
        self.frames.len()
    }

    pub fn encoded_byte_rate(&self) -> u32 {
        let bytes: usize = self.frames.iter().map(Range::len).sum();
        (bytes as u64 * 1000 / (self.frames.len().max(1) as u64 * 32)) as u32
    }

    pub fn burst(&self, index: usize, out: &mut [u8]) -> bool {
        self.frames.get(index).and_then(|r| self.file.get(r.clone())).is_some_and(|f| route::pack(f, out))
    }
}

#[derive(Clone, Copy)]
struct Transport {
    ms: u64,
    changed: Instant,
    volume: f32,
}

fn effective_gain(volume: f32, level: f32) -> Option<f32> {
    if !volume.is_finite() || !level.is_finite() || volume <= 0.0 || level <= 0.0 {
        return None;
    }
    let gain = volume * level;
    (gain.is_finite() && gain > 0.0).then(|| gain.clamp(0.0, 1.0))
}

struct Control {
    target: Option<Transport>,
    draining: Option<Instant>,
    route: Option<Route>,
    started: bool,
    // An accepted Start whose graph has not been stopped and released yet.
    // Cancellation publishes target=None immediately and waits for this.
    graph: bool,
}

impl Control {
    fn new(target: Transport) -> Self {
        Self { target: Some(target), draining: None, route: None, started: false, graph: false }
    }

    fn claim(&mut self, song: &Source, route: Route) -> bool {
        if self.target.is_none() || self.draining.is_some() || !song.claim() {
            return false;
        }
        self.route = Some(route);
        self.started = true;
        #[cfg(test)]
        song.takeovers.fetch_add(1, Ordering::Release);
        true
    }

    fn release(&mut self, song: &Source) {
        if self.route.take().is_some() {
            song.active.store(false, Ordering::Release);
        }
    }
}

struct Worker {
    source: Arc<Source>,
    generation: u64,
    control: Arc<Mutex<Control>>,
    task: std::thread::JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(120);
        // Publish cancellation before any wait so a stuck COM call cannot
        // hold back target=None.
        let waiting = {
            let mut control = self.control.lock().unwrap();
            control.target = None;
            control.draining = None;
            control.graph || control.route.is_some()
        };
        self.task.thread().unpark();
        // A slow driver mustn't stall the command loop indefinitely. Only
        // the worker can release its claim, even after this grace period.
        while waiting && Instant::now() < deadline {
            {
                let control = self.control.lock().unwrap();
                if !control.graph && control.route.is_none() { break; }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[derive(Default)]
pub struct Session {
    worker: Option<Worker>,
    failed: Option<(u64, u64)>,
}

impl Session {
    pub fn stop(&mut self) {
        self.worker = None;
        self.failed = None;
    }

    // Only an already audible renderer gets to finish after the mixer reaches
    // EOF. Keep the usual transport for volume changes and cancellation.
    pub fn draining(&self, source: &Arc<Source>, generation: u64) -> bool {
        let Some(w) = &self.worker else { return false };
        if w.generation != generation || !Arc::ptr_eq(&w.source, source) || w.task.is_finished() {
            return false;
        }
        let mut control = w.control.lock().unwrap();
        if control.route.is_none() { return false; }
        let started = *control.draining.get_or_insert_with(Instant::now);
        w.task.thread().unpark();
        started.elapsed() < DRAIN_TIMEOUT
    }

    pub fn update(&mut self, source: Option<&Arc<Source>>, device: Option<&str>, generation: u64,
                  ms: u64, volume: f32, level: f32) -> Option<Route> {
        let (Some(source), Some(device)) = (source, device) else {
            // A tick without an eligible source (DSP, fade, pause) is not a retry.
            self.worker = None;
            return None;
        };
        source.visual_gain.store(volume.to_bits(), Ordering::Relaxed);
        let Some(volume) = effective_gain(volume, level) else {
            // Never keep an MF worker at zero or invalid gain: the explicit
            // spatial-object graph can still leak audio with a verified mute.
            // Cancelling is not a decoder failure, so leave `failed` unset.
            self.worker = None;
            return None;
        };
        if let Some(w) = &self.worker {
            if w.generation != generation || !Arc::ptr_eq(&w.source, source) {
                self.stop();
            } else if w.task.is_finished() {
                self.stop();
                self.failed = Some((source.id, generation));
            }
        }
        if self.failed == Some((source.id, generation)) {
            return None;
        }
        let target = Transport { ms, changed: Instant::now(), volume };
        if let Some(w) = &self.worker {
            let mut control = w.control.lock().unwrap();
            let old = control.target?;
            control.target = Some(if ms == old.ms { Transport { changed: old.changed, ..target } } else { target });
            w.task.thread().unpark();
            return control.route;
        }
        let control = Arc::new(Mutex::new(Control::new(target)));
        let state = control.clone();
        let song = source.clone();
        let endpoint = device.strip_prefix("wasapi:").unwrap_or(device).to_owned();
        let task = std::thread::Builder::new().name("dolby-mf".into()).spawn(move || {
            if let Err(err) = foundation::play(&song, &endpoint, &state) {
                log::info!("Dolby: returning to the mixer: {err:#}");
            }
        }).map_err(|e| {
            log::warn!("Dolby: cannot start Media Foundation worker: {e}");
            self.failed = Some((source.id, generation));
        }).ok()?;
        self.worker = Some(Worker { source: source.clone(), generation, control, task });
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_exposes_joc_and_test_only_bed_force() {
        let stereo = Source::new(&[], false, Vec::new());
        assert!(!stereo.is_joc());
        assert!(!stereo.force_bed.load(Ordering::Acquire));
        stereo.force_bed_for_test();
        assert!(stereo.force_bed.load(Ordering::Acquire));
        assert!(Source::for_test().is_joc());
    }

    #[test]
    fn only_the_selected_complete_program_can_supply_bursts() {
        fn mp4_box(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let size = (body.len() as u32 + 8).to_be_bytes();
            [size.as_slice(), name, body].concat()
        }
        let entry = mp4_box(b"ec-3", &[0; 28]);
        let stsd = mp4_box(b"stsd", &[&b"\0\0\0\0\0\0\0\x01"[..], &entry].concat());
        let hdlr = mp4_box(b"hdlr", b"\0\0\0\0\0\0\0\0soun");
        let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stsd));
        let track = mp4_box(b"trak", &mp4_box(b"mdia", &[hdlr, minf].concat()));
        let mut frame = vec![0; 3072];
        frame[..8].copy_from_slice(&[0x0b, 0x77, 5, 0xff, 0x3f, 0x84, 0x7f, 0xfa]);
        let one = mp4_box(b"mdat", &frame);
        frame[8] = 0x3a;
        let two = mp4_box(b"mdat", &frame);
        let file = [mp4_box(b"moov", &track), one.clone(), two.clone()].concat();
        let mut packets = [&one[8..], &two[8..]].concat();
        let song = Source::from_mp4(&file, Some(&packets), false, 3072).unwrap();
        let mut burst = vec![0; BURST_BYTES];
        assert!(song.burst(1, &mut burst));
        assert_eq!(burst[17], 0x3a);
        assert!(Source::from_mp4(&file, Some(&packets), false, 1536).is_none());
        packets.rotate_left(3072);
        assert!(Source::from_mp4(&file, Some(&packets), false, 3072).is_none());
        let ambiguous = [mp4_box(b"moov", &track.repeat(2)), one, two].concat();
        assert!(Source::from_mp4(&ambiguous, None, false, 3072).is_none());
        assert!(crate::local::dolby_file(&ambiguous).is_none());
    }

    #[test]
    fn decoder_failure_waits_for_explicit_recovery() {
        let song = Source::for_test();
        let mut session = Session::default();
        let poll = |s: &mut Session| s.update(Some(&song), Some("wasapi:missing"), 1, 100, 0.25, 1.0);
        poll(&mut session);
        let until = Instant::now() + Duration::from_secs(3);
        while !session.worker.as_ref().unwrap().task.is_finished() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        poll(&mut session);
        poll(&mut session);
        assert!(session.worker.is_none(), "failed decoder retried on the mixer tick");
        session.stop();
        poll(&mut session);
        assert!(session.worker.is_some(), "no fresh attempt after a seek or resume");
    }

    #[test]
    fn only_the_current_renderer_can_delay_a_natural_end() {
        let song = Source::for_test();
        let control = Arc::new(Mutex::new(Control::new(Transport { ms: 500, changed: Instant::now(), volume: 0.25 })));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let task = std::thread::spawn(move || { let _ = rx.recv(); });
        let mut session = Session {
            worker: Some(Worker { source: song.clone(), generation: 7, control: control.clone(), task }),
            failed: None,
        };
        assert!(!session.draining(&song, 7));
        assert!(control.lock().unwrap().claim(&song, Route::Surround51));
        assert!(!session.draining(&Source::for_test(), 7));
        assert!(!session.draining(&song, 8));
        assert!(session.draining(&song, 7));
        let start = control.lock().unwrap().draining;
        assert_eq!(session.update(Some(&song), Some("endpoint"), 7, 500, 0.125, 1.0), Some(Route::Surround51));
        assert_eq!(control.lock().unwrap().target.unwrap().volume, 0.125);
        assert!(session.draining(&song, 7));
        assert_eq!(control.lock().unwrap().draining, start);
        control.lock().unwrap().draining = Some(Instant::now() - DRAIN_TIMEOUT);
        assert!(!session.draining(&song, 7), "a stalled renderer held up the next song");
        control.lock().unwrap().release(&song);
        assert!(!session.draining(&song, 7));
        session.stop();
        assert!(control.lock().unwrap().target.is_none());
        drop(tx);
    }

    fn spawn_cancel_worker(song: &Arc<Source>, control: &Arc<Mutex<Control>>) -> std::thread::JoinHandle<()> {
        let song = song.clone();
        let control = control.clone();
        std::thread::spawn(move || loop {
            let cancelled = {
                let mut ctrl = control.lock().unwrap();
                if ctrl.target.is_none() {
                    ctrl.graph = false;
                    ctrl.release(&song);
                    true
                } else {
                    false
                }
            };
            if cancelled { break; }
            std::thread::park_timeout(Duration::from_millis(5));
        })
    }

    #[test]
    fn zero_or_invalid_effective_gain_never_starts_a_worker() {
        let song = Source::for_test();
        let mut session = Session::default();
        let cases = [
            (0.0, 1.0), (0.75, 0.0), (-0.5, 1.0), (1.0, -0.25), (-0.5, -0.5),
            (f32::NAN, 1.0), (1.0, f32::NAN), (f32::INFINITY, 1.0), (1.0, f32::INFINITY),
            (f32::NEG_INFINITY, 1.0), (1.0, f32::NEG_INFINITY),
        ];
        for (volume, level) in cases {
            for generation in [1u64, 2, 5] {
                for ms in [0u64, 500, 12_345] {
                    assert_eq!(session.update(Some(&song), Some("wasapi:missing"), generation, ms, volume, level), None);
                    assert!(session.worker.is_none(), "worker started for gain {volume} * {level}");
                    assert!(session.failed.is_none());
                    assert!(!song.active.load(Ordering::Acquire));
                }
            }
        }
        // A seek or generation change while muted must not start a replacement
        // for a worker that was running at positive gain.
        assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 1, 100, 0.25, 1.0), None);
        assert!(session.worker.is_some());
        assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 2, 900, 0.0, 1.0), None);
        assert!(session.worker.is_none());
        assert!(session.failed.is_none());
        assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 2, 900, 1.0, -1.0), None);
        assert!(session.worker.is_none());
        session.stop();
    }

    #[test]
    fn mute_cancels_an_active_or_draining_worker_and_clears_its_route() {
        for draining in [false, true] {
            let song = Source::for_test();
            let target = Transport { ms: 500, changed: Instant::now(), volume: 0.25 };
            let control = Arc::new(Mutex::new(Control::new(target)));
            {
                let mut ctrl = control.lock().unwrap();
                ctrl.graph = true;
                assert!(ctrl.claim(&song, Route::Objects));
                if draining { ctrl.draining = Some(Instant::now()); }
            }
            assert!(song.active.load(Ordering::Acquire));
            let task = spawn_cancel_worker(&song, &control);
            let mut session = Session {
                worker: Some(Worker { source: song.clone(), generation: 7, control: control.clone(), task }),
                failed: None,
            };
            assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 7, 500, 0.0, 1.0), None);
            assert!(session.worker.is_none(), "mute kept the worker alive (draining={draining})");
            assert!(session.failed.is_none(), "mute latched a false failure (draining={draining})");
            let until = Instant::now() + Duration::from_secs(1);
            while control.lock().unwrap().route.is_some() {
                assert!(Instant::now() < until, "muted renderer kept its route");
                std::thread::yield_now();
            }
            assert!(!song.active.load(Ordering::Acquire), "muted renderer kept its source claim");
            let ctrl = control.lock().unwrap();
            assert!(ctrl.target.is_none());
            assert!(ctrl.draining.is_none());
        }
    }

    #[test]
    fn mute_cancels_a_starting_worker_without_latching_failure() {
        let song = Source::for_test();
        let target = Transport { ms: 120, changed: Instant::now(), volume: 0.5 };
        let control = Arc::new(Mutex::new(Control::new(target)));
        control.lock().unwrap().graph = true;
        let task = spawn_cancel_worker(&song, &control);
        let mut session = Session {
            worker: Some(Worker { source: song.clone(), generation: 9, control: control.clone(), task }),
            failed: None,
        };
        assert!(control.lock().unwrap().route.is_none());
        assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 9, 120, 0.0, 1.0), None);
        assert!(session.worker.is_none());
        assert!(session.failed.is_none());
        let ctrl = control.lock().unwrap();
        assert!(ctrl.target.is_none());
        assert!(ctrl.draining.is_none());
        assert!(ctrl.route.is_none());
        assert!(!ctrl.graph);
    }

    #[test]
    fn mute_waits_for_a_pending_preclaim_graph_to_stop() {
        let song = Source::for_test();
        let target = Transport { ms: 50, changed: Instant::now(), volume: 0.25 };
        let control = Arc::new(Mutex::new(Control::new(target)));
        control.lock().unwrap().graph = true;
        let observed = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let worker_control = control.clone();
        let worker_song = song.clone();
        let worker_observed = observed.clone();
        let worker_release = release.clone();
        let task = std::thread::spawn(move || {
            loop {
                if worker_control.lock().unwrap().target.is_none() { break; }
                std::thread::park_timeout(Duration::from_millis(5));
            }
            // target=None must be visible while teardown is still running.
            worker_observed.store(true, Ordering::Release);
            while !worker_release.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut ctrl = worker_control.lock().unwrap();
            ctrl.graph = false;
            ctrl.release(&worker_song);
        });
        let mut session = Session {
            worker: Some(Worker { source: song.clone(), generation: 11, control: control.clone(), task }),
            failed: None,
        };
        let update_song = song.clone();
        let update_control = control.clone();
        let updater = std::thread::spawn(move || {
            let result = session.update(Some(&update_song), Some("wasapi:missing"), 11, 50, 0.0, 1.0);
            (session, result)
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !observed.load(Ordering::Acquire) {
            assert!(Instant::now() < until, "cancellation did not publish target=None promptly");
            std::thread::yield_now();
        }
        assert!(!updater.is_finished(), "cancellation returned before the pending graph stopped");
        assert!(update_control.lock().unwrap().target.is_none());
        release.store(true, Ordering::Release);
        let (mut session, result) = updater.join().expect("update thread panicked");
        assert_eq!(result, None);
        assert!(session.worker.is_none());
        assert!(session.failed.is_none());
        let ctrl = control.lock().unwrap();
        assert!(!ctrl.graph);
        assert!(ctrl.route.is_none());
        session.stop();
    }

    #[test]
    fn unmute_restarts_a_cancelled_worker_at_the_current_position() {
        let song = Source::for_test();
        let mut session = Session::default();
        assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 4, 250, 0.5, 1.0), None);
        {
            let worker = session.worker.as_ref().expect("positive gain starts a worker");
            assert_eq!(worker.generation, 4);
            let ctrl = worker.control.lock().unwrap();
            let target = ctrl.target.expect("live transport");
            assert_eq!(target.ms, 250);
            assert!((target.volume - 0.5).abs() < f32::EPSILON);
        }
        assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 4, 250, 0.0, 1.0), None);
        assert!(session.worker.is_none());
        assert!(session.failed.is_none());
        assert_eq!(session.update(Some(&song), Some("wasapi:missing"), 4, 900, 0.25, 0.8), None);
        {
            let worker = session.worker.as_ref().expect("positive gain restarts a worker");
            assert_eq!(worker.generation, 4);
            let ctrl = worker.control.lock().unwrap();
            let target = ctrl.target.expect("restarted transport");
            assert_eq!(target.ms, 900);
            assert!((target.volume - 0.2).abs() < 1e-6);
        }
        assert!(session.failed.is_none());
        session.stop();
    }

    #[test]
    fn delayed_renderer_keeps_the_downmix_muted_until_it_yields() {
        let source = Source::for_test();
        let target = Transport { ms: 500, changed: Instant::now(), volume: 0.25 };
        let control = Arc::new(Mutex::new(Control::new(target)));
        assert!(control.lock().unwrap().claim(&source, Route::Surround51));
        let (tx, rx) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || { let _ = rx.recv(); });
        drop(Worker { source: source.clone(), generation: 1, control: control.clone(), task });
        let mut replacement = Control::new(target);
        assert!(source.active.load(Ordering::Acquire));
        assert!(!replacement.claim(&source, Route::Surround51));
        let mut old = control.lock().unwrap();
        old.release(&source);
        assert!(!old.claim(&source, Route::Surround51));
        assert!(replacement.claim(&source, Route::Surround51));
        old.release(&source);
        assert!(source.active.load(Ordering::Acquire));
        replacement.release(&source);
        assert!(!source.active.load(Ordering::Acquire));
        tx.send(()).unwrap();
    }
}
