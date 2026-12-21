//! The stereo decoder remains the transport clock and a hot fallback. AVPlayer
//! owns the unmodified MP4 only while its clock follows that decoder.
use std::ffi::{CString, c_char, c_void};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU32, Ordering}};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn bc_atmos_open(path: *const c_char) -> *mut c_void;
    fn bc_atmos_clock(player: *mut c_void, playing: *mut bool) -> i64;
    fn bc_atmos_control(player: *mut c_void, seek: i64, run: bool, volume: f32);
    fn bc_atmos_close(player: *mut c_void);
}

// A TempPath removes each finished track. At quit, the audio thread may
// still hold the playing track or a prefetch. Only clean this process's dir.
static STAGING: Mutex<Option<tempfile::TempDir>> = Mutex::new(None);

extern "C" fn clean_staging() {
    if let Ok(mut dir) = STAGING.lock() {
        dir.take();
    }
}

fn staged_file() -> std::io::Result<tempfile::NamedTempFile> {
    let mut staging = STAGING.lock().unwrap();
    if staging.is_none() {
        let dir = tempfile::Builder::new().prefix("bitchord-atmos-")
            .permissions(std::fs::Permissions::from_mode(0o700)).tempdir()?;
        // SAFETY: the callback takes no arguments and uses process-lifetime
        // storage. Register before making the directory available to writers.
        if unsafe { libc::atexit(clean_staging) } != 0 {
            return Err(std::io::Error::other("could not register media cleanup"));
        }
        *staging = Some(dir);
    }
    tempfile::Builder::new().prefix("bitchord-").suffix(".m4a").tempfile_in(staging.as_ref().unwrap())
}

pub struct Source {
    file: tempfile::TempPath,
    pub active: AtomicBool,
    /// Player volume is applied downstream of the synchronized decoder's meter.
    pub visual_gain: AtomicU32,
}

impl Source {
    pub fn store(bytes: &[u8]) -> std::io::Result<Arc<Self>> {
        let mut file = staged_file()?;
        file.write_all(bytes)?;
        Ok(Arc::new(Self { file: file.into_temp_path(), active: AtomicBool::new(false), visual_gain: AtomicU32::new(1.0f32.to_bits()) }))
    }
}

struct Player {
    source: Arc<Source>,
    handle: *mut c_void,
    unsynced: Option<Instant>,
    last_seek: Option<Instant>,
    seek_target: i64,
    lead_ms: i64,
    last_clock: i64,
    last_tick: Instant,
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: open transfers exactly one retain to this thread-owned handle.
        unsafe { bc_atmos_close(self.handle) };
        self.source.active.store(false, Ordering::Release);
    }
}

#[derive(Default)]
pub struct Session {
    player: Option<Player>,
    failed: Option<std::sync::Weak<Source>>,
    transport: Option<(u64, Instant)>,
    seek_revision: u64,
}

impl Session {
    /// Milliseconds and playback state, or a negative clock while unavailable.
    pub fn clock(&self) -> (i64, bool) {
        let Some(player) = &self.player else { return (-1, false) };
        let mut playing = false;
        // SAFETY: only this thread accesses the retained handle, until Drop.
        let ms = unsafe { bc_atmos_clock(player.handle, &mut playing) };
        (ms, playing)
    }

    pub fn update(&mut self, source: Option<&Arc<Source>>, ms: u64, paused: bool, volume: f32, level: f32, seek_revision: u64) -> bool {
        if self.player.as_ref().is_some_and(|p| !source.is_some_and(|s| Arc::ptr_eq(s, &p.source))) {
            self.player = None;
            self.transport = None;
        }
        let Some(source) = source else {
            self.transport = None;
            return false;
        };
        // The stereo meter already applied normalization and fading. Only
        // AVPlayer needs those factors on top of the player volume.
        source.visual_gain.store(volume.to_bits(), Ordering::Relaxed);
        let now = Instant::now();
        // AVPlayer can advance on its own while CoreAudio has stopped pulling
        // the transport. Don't loop the first samples or blacklist a good file.
        let progressed = self.transport.is_some_and(|(last, _)| ms > last);
        if paused || self.transport.is_none_or(|(last, _)| ms != last) {
            self.transport = Some((ms, now));
        } else if self.transport.is_some_and(|(_, since)| now.duration_since(since) > Duration::from_millis(250)) {
            self.player = None;
            return false;
        }
        if self.player.is_none() {
            if paused || !progressed || self.failed.as_ref().is_some_and(|s| s.as_ptr() == Arc::as_ptr(source)) {
                return false;
            }
            let Ok(path) = CString::new(source.file.as_os_str().as_encoded_bytes()) else { return false };
            let handle = unsafe { bc_atmos_open(path.as_ptr()) };
            if handle.is_null() {
                self.failed = Some(Arc::downgrade(source));
                log::warn!("AVPlayer unavailable; using stereo downmix");
                return false;
            }
            self.player = Some(Player {
                source: source.clone(), handle, unsynced: Some(now), last_seek: None,
                last_clock: -1, last_tick: now, seek_target: -1, lead_ms: 350,
            });
        }
        let (clock, playing) = self.clock();
        let p = self.player.as_mut().unwrap();
        #[cfg(test)]
        if std::env::var_os("YTM_NATIVE_TRACE").is_some() {
            eprintln!("target={ms} clock={clock} playing={playing}");
        }
        let active = source.active.load(Ordering::Acquire);
        if clock != p.last_clock || paused {
            p.last_tick = now;
            p.last_clock = clock;
        }
        // Loading a large asset can take several seconds. Give the first
        // seek its own sync budget, keeping stereo audible throughout.
        if clock >= 0 && p.last_seek.is_none() && !paused {
            p.unsynced = Some(now);
        }
        let budget = if clock < 0 { Duration::from_secs(10) } else { Duration::from_secs(4) };
        if clock == -2 || (!paused && p.unsynced.is_some_and(|t| now.duration_since(t) > budget)) {
            log::warn!("AVPlayer failed or lost sync; continuing with stereo downmix");
            self.failed = Some(Arc::downgrade(source));
            self.player = None;
            return false;
        }
        if paused {
            unsafe { bc_atmos_control(p.handle, -1, false, 0.0) };
            p.unsynced = None;
            p.last_seek = None;
            return active;
        }
        // A seek can land under the drift tolerance, so the periodic drift
        // correction would never notice it. Force one seek for the new position.
        let seeked = seek_revision != self.seek_revision;
        if seeked {
            self.seek_revision = seek_revision;
            p.unsynced = Some(now);
        }
        let drift = clock.abs_diff(ms as i64);
        // AVPlayer reports "playing" while the decoder is still priming. Wait
        // for actual progress beyond the seek point before silencing stereo.
        let advancing = clock > p.seek_target + 15 && p.last_tick.elapsed() < Duration::from_millis(180);
        // Leave room for buffer-sized jitter at takeover so the two paths
        // don't alternate near the fallback threshold.
        let tolerance = if active { 140 } else { 100 };
        if !seeked && clock >= 0 && playing && advancing && drift < tolerance {
            p.unsynced = None;
            if !active {
                if !progressed {
                    return false;
                }
                // Let the already-queued stereo samples drain before raising AVPlayer.
                source.active.store(true, Ordering::Release);
                log::info!("Dolby: original MP4 playing via AVPlayer; multichannel spatialization allowed");
            } else {
                unsafe { bc_atmos_control(p.handle, -1, true, (volume * level).clamp(0.0, 1.0)) };
            }
            return true;
        }
        p.unsynced.get_or_insert(now);
        // Repeatedly seeking a player still priming the same frame prevents
        // it from advancing. A real transport jump still takes priority.
        let seek = if seeked || (clock >= 0 && p.last_seek.is_none_or(|last| {
            drift >= tolerance && (advancing || drift >= 900) && now.duration_since(last) > Duration::from_millis(650)
        })) {
            // Compensate for device-specific preroll, not a user seek. A
            // stalled device stays on the fallback rather than chasing forever.
            if !seeked && advancing && p.last_seek.is_some() && drift < 900 {
                p.lead_ms = (p.lead_ms + ms as i64 - clock).clamp(0, 800);
            }
            p.last_seek = Some(now);
            p.seek_target = ms as i64 + p.lead_ms;
            p.seek_target
        } else { -1 };
        unsafe { bc_atmos_control(p.handle, seek, clock >= 0, 0.0) };
        source.active.store(false, Ordering::Release);
        false
    }
}
