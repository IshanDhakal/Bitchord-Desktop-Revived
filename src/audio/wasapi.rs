//! Windows WASAPI Exclusive output stream using Win32 Core Audio COM interfaces.
//!
//! Opens the picked endpoint (or Windows' default multimedia render endpoint) in
//! `AUDCLNT_SHAREMODE_EXCLUSIVE` with event-driven buffering, negotiating the closest
//! hardware sample format (`16-bit`, `24-bit` packed or 32-bit container, `32-bit` int/float)
//! and matching the track's sample rate whenever the hardware supports it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use crossbeam_channel::bounded;
use windows::core::{GUID, HRESULT, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    WaitForMultipleObjectsEx,
};

use super::pcm::{self, SampleFormat};

const WAVE_FORMAT_PCM_TAG: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

const AUDCLNT_E_DEVICE_INVALIDATED_CODE: u32 = 0x8889_0004;
const AUDCLNT_E_BUFFER_TOO_LARGE_CODE: u32 = 0x8889_0006;
const AUDCLNT_E_DEVICE_IN_USE_CODE: u32 = 0x8889_000A;
const AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED_CODE: u32 = 0x8889_000E;
const AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED_CODE: u32 = 0x8889_0019;

/// Hardware stream parameters negotiated with the exclusive endpoint.
#[derive(Clone, Debug)]
pub struct Negotiated {
    pub device_id: String,
    pub rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
    pub buffer_ms: u32,
    pub ring_ms: u32,
}

/// Active WASAPI Exclusive playback stream. Dropping it stops playback cleanly and
/// releases the hardware lock so other Windows applications can use the device again.
pub struct Stream {
    pub info: Negotiated,
    stop: Arc<AtomicBool>,
    stop_event: Arc<HandleGuard>,
    flusher: Option<pcm::FlushHandle>,
    #[cfg_attr(not(test), allow(dead_code))]
    rendered: Arc<AtomicUsize>,
    join: Option<JoinHandle<()>>,
}

impl Stream {
    pub fn flush(&self) {
        if let Some(flusher) = &self.flusher {
            flusher.flush();
        }
    }

    #[cfg(test)]
    pub fn rendered_periods(&self) -> usize {
        self.rendered.load(Ordering::Relaxed)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.stop_event.signal();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Two-phase open: the audio thread negotiates the hardware format first, then receives
/// the `Bridge` built at that exact `(rate, channels)` so `Mixer` never resamples needlessly.
pub struct Pending {
    pub info: Negotiated,
    source_tx: crossbeam_channel::Sender<Option<(pcm::PreparedFeeder, pcm::RingConsumer)>>,
    start_rx: crossbeam_channel::Receiver<anyhow::Result<(Arc<AtomicUsize>, Option<pcm::FlushHandle>)>>,
    stop: Arc<AtomicBool>,
    stop_event: Arc<HandleGuard>,
    join: JoinHandle<()>,
    /// Streams a stalled feeder pull can be interrupted through at teardown.
    pull_kick: Option<crate::stream::PullShareds>,
}

impl Pending {
    /// Installs the sample source and waits for hardware `Start()` confirmation before feeding live PCM.
    pub fn start(self, source: impl Iterator<Item = f32> + Send + 'static) -> anyhow::Result<Stream> {
        let frames = ((self.info.rate as u64 * self.info.buffer_ms as u64) / 1000).max(1) as usize;
        let (prepared, consumer) = pcm::BufferedSource::prepare(Box::new(source), self.info.rate, self.info.channels, frames, self.pull_kick);
        if self.source_tx.send(Some((prepared, consumer))).is_err() {
            anyhow::bail!("WASAPI exclusive thread exited before starting");
        }
        match self.start_rx.recv() {
            Ok(Ok((rendered, flusher))) => Ok(Stream {
                info: self.info,
                stop: self.stop,
                stop_event: self.stop_event,
                flusher,
                rendered,
                join: Some(self.join),
            }),
            Ok(Err(e)) => {
                let _ = self.join.join();
                Err(e)
            }
            Err(_) => {
                let _ = self.join.join();
                anyhow::bail!("WASAPI exclusive thread exited before Start() completed")
            }
        }
    }

    /// Cancels a pending open without starting playback.
    pub fn abort(self) {
        let _ = self.source_tx.send(None);
        self.stop.store(true, Ordering::Release);
        self.stop_event.signal();
        let _ = self.join.join();
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct HandleGuard(isize);

// Safety: Win32 Event HANDLEs are thread-safe kernel handles signaled via SetEvent.
impl HandleGuard {
    fn raw(&self) -> HANDLE {
        HANDLE(self.0 as *mut c_void)
    }

    fn signal(&self) {
        if self.0 != 0 {
            unsafe {
                let _ = SetEvent(self.raw());
            }
        }
    }
}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        let h = self.raw();
        if !h.is_invalid() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

fn take_pwstr(pwstr: PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    let s = unsafe { pwstr.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(pwstr.as_ptr().cast())) };
    s
}

/// Probes and opens `preferred` (or Windows' default device) in WASAPI Exclusive mode.
/// `want_rate`, `want_channels`, and `want_bits` describe the playing track so the hardware
/// clock matches it natively whenever possible.
pub fn prepare(
    preferred: Option<&str>,
    want_rate: u32,
    want_channels: u16,
    want_bits: Option<u32>,
    on_lost: impl Fn() + Send + 'static,
    pull_kick: Option<crate::stream::PullShareds>,
) -> anyhow::Result<Pending> {
    let (ready_tx, ready_rx) = bounded::<anyhow::Result<(Negotiated, Arc<HandleGuard>)>>(1);
    let (source_tx, source_rx) = bounded::<Option<(pcm::PreparedFeeder, pcm::RingConsumer)>>(1);
    let (start_tx, start_rx) = bounded::<anyhow::Result<(Arc<AtomicUsize>, Option<pcm::FlushHandle>)>>(1);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let preferred = preferred.map(str::to_owned);

    let join = std::thread::Builder::new()
        .name("wasapi-exclusive".into())
        .spawn(move || {
            let _com = ComGuard::init();
            let stop_raw = match unsafe { CreateEventW(None, true, false, None) } {
                Ok(h) => h,
                Err(e) => {
                    let _ = ready_tx.send(Err(anyhow::anyhow!("CreateEventW: {e}")));
                    return;
                }
            };
            let stop_guard = Arc::new(HandleGuard(stop_raw.0 as isize));

            let setup = open_client(preferred.as_deref(), want_rate, want_channels, want_bits);
            let (client, render, audio_handle, negotiated) = match setup {
                Ok(v) => v,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let _audio_guard = HandleGuard(audio_handle.0 as isize);

            if ready_tx.send(Ok((negotiated.clone(), stop_guard.clone()))).is_err() {
                return;
            }
            let Some((prepared, mut ring)) = source_rx.recv().ok().flatten() else {
                return;
            };

            let buffer_frames = match unsafe { client.GetBufferSize() } {
                Ok(f) if f > 0 => f,
                Ok(_) => {
                    drop(prepared);
                    let _ = start_tx.send(Err(anyhow::anyhow!("WASAPI reported 0 buffer frames")));
                    return;
                }
                Err(e) => {
                    drop(prepared);
                    let _ = start_tx.send(Err(anyhow::anyhow!("WASAPI GetBufferSize failed: {e}")));
                    return;
                }
            };

            let rendered = Arc::new(AtomicUsize::new(0));
            // Pre-fill one full buffer of silence before Start() as WASAPI requires.
            unsafe {
                if render.GetBuffer(buffer_frames).is_ok() {
                    let _ = render.ReleaseBuffer(buffer_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                }
                if let Err(e) = client.Start() {
                    drop(prepared);
                    let _ = start_tx.send(Err(anyhow::anyhow!("WASAPI exclusive Start failed: {e}")));
                    return;
                }
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            }
            let feeder = match prepared.start() {
                Ok(f) => f,
                Err(e) => {
                    unsafe {
                        let _ = client.Stop();
                    }
                    let _ = start_tx.send(Err(e));
                    return;
                }
            };
            let flusher = feeder.flush_handle();
            if start_tx.send(Ok((rendered.clone(), flusher))).is_err() {
                unsafe {
                    let _ = client.Stop();
                }
                drop(feeder);
                return;
            }

            let channels = negotiated.channels as usize;
            let format = negotiated.format;
            let bytes_per_frame = channels * format.bytes_per_sample();
            let mut scratch = vec![0.0f32; buffer_frames as usize * channels];
            let handles = [audio_handle, stop_guard.raw()];
            let mut lost = false;
            let mut timeouts = 0u32;
            const WAIT_TIMEOUT_CODE: u32 = 258;
            const MAX_SILENT_TIMEOUTS: u32 = 10;

            while !stop_flag.load(Ordering::Acquire) {
                let wait = unsafe { WaitForMultipleObjectsEx(&handles, false, 200, false) };
                if stop_flag.load(Ordering::Acquire) || wait.0 == WAIT_OBJECT_0.0 + 1 {
                    break;
                }
                if wait != WAIT_OBJECT_0 {
                    if wait.0 == WAIT_TIMEOUT_CODE {
                        timeouts += 1;
                        if timeouts < MAX_SILENT_TIMEOUTS {
                            continue;
                        }
                        log::warn!("audio: WASAPI exclusive event timed out cleanly ({timeouts}x)");
                    } else {
                        log::warn!("audio: WASAPI exclusive wait failed ({:#x})", wait.0);
                    }
                    lost = true;
                    break;
                }
                timeouts = 0;

                // In event-driven Exclusive mode (`hnsBufferDuration == hnsPeriodicity`),
                // each wakeup hands over one whole `buffer_frames` period. Do not query
                // `GetCurrentPadding()`, which reports `buffer_frames` on many drivers
                // (dropping callbacks and stuttering playback).
                let ptr = match unsafe { render.GetBuffer(buffer_frames) } {
                    Ok(p) => p,
                    Err(e) if e.code().0 as u32 == AUDCLNT_E_BUFFER_TOO_LARGE_CODE => continue,
                    Err(e) => {
                        log::warn!("audio: WASAPI exclusive GetBuffer failed: {e}");
                        lost = true;
                        break;
                    }
                };
                ring.pop_or_zero(&mut scratch);
                let out = unsafe { std::slice::from_raw_parts_mut(ptr, buffer_frames as usize * bytes_per_frame) };
                pcm::write_interleaved(&scratch, out, format);
                if let Err(e) = unsafe { render.ReleaseBuffer(buffer_frames, 0) } {
                    log::warn!("audio: WASAPI exclusive ReleaseBuffer failed: {e}");
                    lost = true;
                    break;
                }
                rendered.fetch_add(1, Ordering::Relaxed);
            }

            unsafe {
                let _ = client.Stop();
            }
            drop(feeder);
            if lost && !stop_flag.load(Ordering::Acquire) {
                on_lost();
            }
        })?;

    match ready_rx.recv() {
        Ok(Ok((info, stop_event))) => Ok(Pending {
            info,
            source_tx,
            start_rx,
            stop,
            stop_event,
            join,
            pull_kick,
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            let _ = join.join();
            anyhow::bail!("WASAPI exclusive initialization terminated unexpectedly")
        }
    }
}

fn open_client(
    preferred: Option<&str>,
    want_rate: u32,
    want_channels: u16,
    want_bits: Option<u32>,
) -> anyhow::Result<(IAudioClient, IAudioRenderClient, HANDLE, Negotiated)> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| anyhow::anyhow!("couldn't create Windows audio enumerator: {e}"))?;

    let device: IMMDevice = match preferred {
        Some(id) => {
            let raw = id.strip_prefix("wasapi:").unwrap_or(id);
            unsafe { enumerator.GetDevice(&HSTRING::from(raw)) }
                .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) })
        }
        None => unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) },
    }
    .map_err(|e| anyhow::anyhow!("no active Windows audio device: {e}"))?;

    let raw_id = unsafe { device.GetId() }.map(take_pwstr).unwrap_or_default();
    let device_id = if raw_id.is_empty() {
        String::new()
    } else if raw_id.starts_with("wasapi:") {
        raw_id
    } else {
        format!("wasapi:{raw_id}")
    };

    // Activate IAudioClient on the target endpoint.
    let mut client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| anyhow::anyhow!("couldn't activate device: {e}"))?;

    let mut default_period = 0i64;
    let mut min_period = 0i64;
    unsafe { client.GetDevicePeriod(Some(&mut default_period), Some(&mut min_period)) }
        .map_err(|e| anyhow::anyhow!("GetDevicePeriod failed: {e}"))?;
    let periods = candidate_periods(default_period, min_period);

    let rates = pcm::fallback_rates(want_rate.max(8_000));
    let channels_try: Vec<u16> = if want_channels == 2 {
        vec![2]
    } else {
        vec![want_channels.max(1), 2, 1]
    };
    let formats = candidate_formats(want_bits);

    let mut last_err = anyhow::anyhow!("hardware rejected all exclusive audio formats");

    'outer: for &ch in &channels_try {
        for &rate in &rates {
            for &spec in &formats {
                let wf = build_wave_format(rate, ch, spec);
                let hr = unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, wf.as_ptr(), None) };
                if hr.0 != 0 {
                    log::debug!(
                        "audio: WASAPI exclusive rejected {} Hz / {} ch / {} ({:#010x})",
                        rate,
                        ch,
                        spec.sample.label(),
                        hr.0 as u32,
                    );
                    continue;
                }
                for &period in &periods {
                    match init_exclusive(&device, &mut client, wf.as_ptr(), rate, period) {
                        Ok(buffer_frames) => {
                            let event = unsafe { CreateEventW(None, false, false, None) }
                                .map_err(|e| anyhow::anyhow!("CreateEventW: {e}"))?;
                            if let Err(e) = unsafe { client.SetEventHandle(event) } {
                                unsafe {
                                    let _ = CloseHandle(event);
                                }
                                last_err = anyhow::anyhow!("SetEventHandle failed: {e}");
                                if let Ok(fresh) = unsafe { device.Activate(CLSCTX_ALL, None) } {
                                    client = fresh;
                                }
                                continue;
                            }
                            let render: IAudioRenderClient = match unsafe { client.GetService() } {
                                Ok(r) => r,
                                Err(e) => {
                                    unsafe {
                                        let _ = CloseHandle(event);
                                    }
                                    return Err(anyhow::anyhow!("IAudioRenderClient unavailable: {e}"));
                                }
                            };
                            let buffer_ms = (buffer_frames as u64 * 1000 / rate.max(1) as u64) as u32;
                            let ring_ms = pcm::ring_latency_ms(rate, buffer_frames as usize);
                            return Ok((
                                client,
                                render,
                                event,
                                Negotiated {
                                    device_id,
                                    rate,
                                    channels: ch,
                                    format: spec.sample,
                                    buffer_ms,
                                    ring_ms,
                                },
                            ));
                        }
                        Err(InitFailure::Fatal(msg)) => {
                            last_err = anyhow::anyhow!(msg);
                            break 'outer;
                        }
                        Err(InitFailure::Unsupported(msg)) => {
                            last_err = anyhow::anyhow!(msg);
                            // Re-activate client cleanly after a failed Initialize attempt.
                            if let Ok(fresh) = unsafe { device.Activate(CLSCTX_ALL, None) } {
                                client = fresh;
                            }
                        }
                    }
                }
            }
        }
    }

    Err(last_err)
}

fn candidate_periods(default_period: i64, min_period: i64) -> Vec<i64> {
    let base = default_period.max(min_period).max(50_000);
    let mut periods = Vec::with_capacity(5);
    for p in [400_000, 200_000, base.max(100_000), base, min_period.max(50_000)] {
        if p > 0 && !periods.contains(&p) {
            periods.push(p);
        }
    }
    periods
}

enum InitFailure {
    Unsupported(String),
    Fatal(String),
}

fn initialize_exclusive_period(
    device: &IMMDevice,
    client: &mut IAudioClient,
    period: i64,
    wf: *const WAVEFORMATEX,
) -> windows::core::Result<()> {
    for attempt in 0..4 {
        let res = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                period,
                period,
                wf,
                None,
            )
        };
        match res {
            Ok(()) => return Ok(()),
            Err(e) if e.code().0 as u32 == AUDCLNT_E_DEVICE_IN_USE_CODE && attempt < 3 => {
                // Re-activate a fresh IAudioClient before retrying per COM docs.
                *client = unsafe { device.Activate(CLSCTX_ALL, None) }?;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn init_exclusive(
    device: &IMMDevice,
    client: &mut IAudioClient,
    wf: *const WAVEFORMATEX,
    rate: u32,
    period: i64,
) -> Result<u32, InitFailure> {
    // A recently closed Shared stream can keep the endpoint busy for a few milliseconds.
    match initialize_exclusive_period(device, client, period, wf) {
        Ok(()) => unsafe { client.GetBufferSize() }
            .map_err(|e| InitFailure::Fatal(format!("GetBufferSize failed: {e}"))),
        Err(e) if e.code().0 as u32 == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED_CODE => {
            // Microsoft's required alignment dance: query aligned size, release and
            // re-activate IAudioClient, and re-initialize at that exact period.
            let frames = unsafe { client.GetBufferSize() }
                .map_err(|e| InitFailure::Unsupported(format!("GetBufferSize failed: {e}")))?;
            if frames == 0 {
                return Err(InitFailure::Unsupported("WASAPI reported 0 aligned buffer frames".into()));
            }
            *client = unsafe { device.Activate(CLSCTX_ALL, None) }
                .map_err(|e| InitFailure::Fatal(format!("couldn't re-activate device: {e}")))?;
            let aligned = ((10_000_000.0 * frames as f64 / rate.max(1) as f64) + 0.5) as i64;
            initialize_exclusive_period(device, client, aligned, wf)
                .map_err(|err| classify_init_error(err.code()))?;
            unsafe { client.GetBufferSize() }
                .map_err(|e| InitFailure::Fatal(format!("GetBufferSize failed: {e}")))
        }
        Err(e) => Err(classify_init_error(e.code())),
    }
}

fn classify_init_error(code: HRESULT) -> InitFailure {
    match code.0 as u32 {
        AUDCLNT_E_DEVICE_IN_USE_CODE => {
            InitFailure::Fatal("the audio device is in use by another application".into())
        }
        AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED_CODE => InitFailure::Fatal(
            "exclusive mode is disabled for this device in Windows Sound settings".into(),
        ),
        AUDCLNT_E_DEVICE_INVALIDATED_CODE => {
            InitFailure::Fatal("the audio device was disconnected".into())
        }
        _ => InitFailure::Unsupported(format!("WASAPI exclusive format rejected ({code:?})")),
    }
}

#[derive(Clone, Copy)]
struct FormatSpec {
    sample: SampleFormat,
    container_bits: u16,
    valid_bits: u16,
    float: bool,
    extensible: bool,
}

fn candidate_formats(want_bits: Option<u32>) -> Vec<FormatSpec> {
    let f32_ext = FormatSpec { sample: SampleFormat::F32, container_bits: 32, valid_bits: 32, float: true, extensible: true };
    let i32_ext = FormatSpec { sample: SampleFormat::I32, container_bits: 32, valid_bits: 32, float: false, extensible: true };
    let i24_in_32 = FormatSpec { sample: SampleFormat::I24In32, container_bits: 32, valid_bits: 24, float: false, extensible: true };
    let i24_packed = FormatSpec { sample: SampleFormat::I24, container_bits: 24, valid_bits: 24, float: false, extensible: true };
    let i16_ext = FormatSpec { sample: SampleFormat::I16, container_bits: 16, valid_bits: 16, float: false, extensible: true };
    let i16_pcm = FormatSpec { sample: SampleFormat::I16, container_bits: 16, valid_bits: 16, float: false, extensible: false };
    let f32_pcm = FormatSpec { sample: SampleFormat::F32, container_bits: 32, valid_bits: 32, float: true, extensible: false };

    match want_bits {
        Some(16) => vec![i16_ext, i16_pcm, i24_in_32, i24_packed, i32_ext, f32_ext, f32_pcm],
        Some(24) => vec![i24_in_32, i24_packed, i32_ext, f32_ext, f32_pcm, i16_ext, i16_pcm],
        _ => vec![f32_ext, f32_pcm, i32_ext, i24_in_32, i24_packed, i16_ext, i16_pcm],
    }
}

enum WaveFormat {
    Extensible(WAVEFORMATEXTENSIBLE),
    Plain(WAVEFORMATEX),
}

impl WaveFormat {
    fn as_ptr(&self) -> *const WAVEFORMATEX {
        match self {
            Self::Extensible(w) => (w as *const WAVEFORMATEXTENSIBLE).cast(),
            Self::Plain(w) => w as *const WAVEFORMATEX,
        }
    }
}

fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x0004,
        2 => 0x0003,
        4 => 0x0033,
        6 => 0x003F,
        8 => 0x063F,
        n => (1u32.checked_shl(n as u32)).map_or(0, |m| m - 1),
    }
}

fn build_wave_format(rate: u32, channels: u16, spec: FormatSpec) -> WaveFormat {
    let block_align = channels * (spec.container_bits / 8);
    let avg_bytes = rate.saturating_mul(block_align as u32);
    if !spec.extensible && channels <= 2 {
        return WaveFormat::Plain(WAVEFORMATEX {
            wFormatTag: if spec.float { WAVE_FORMAT_IEEE_FLOAT_TAG } else { WAVE_FORMAT_PCM_TAG },
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: avg_bytes,
            nBlockAlign: block_align,
            wBitsPerSample: spec.container_bits,
            cbSize: 0,
        });
    }
    let subformat: GUID = if spec.float {
        KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    } else {
        KSDATAFORMAT_SUBTYPE_PCM
    };
    WaveFormat::Extensible(WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE_TAG,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: avg_bytes,
            nBlockAlign: block_align,
            wBitsPerSample: spec.container_bits,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: spec.valid_bits },
        dwChannelMask: channel_mask(channels),
        SubFormat: subformat,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Probes the active Windows WASAPI endpoint in Exclusive Event-Driven mode to
    /// observe period limits, `GetCurrentPadding()` behavior, and callback pacing.
    /// Run manually with: `cargo test wasapi::tests::e2e_wasapi_buffer_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn e2e_wasapi_buffer_probe() {
        let _com = ComGuard::init();
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.unwrap();
        let device: IMMDevice = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.unwrap();
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.unwrap();
        let (mut def_p, mut min_p) = (0i64, 0i64);
        unsafe { client.GetDevicePeriod(Some(&mut def_p), Some(&mut min_p)) }.unwrap();
        println!("WASAPI periods (100ns): default={def_p} ({:.2} ms) min={min_p} ({:.2} ms)", def_p as f64 / 10_000.0, min_p as f64 / 10_000.0);

        for test_p in [400_000i64, 200_000, def_p.max(min_p)] {
            let mut c: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }.unwrap();
            let spec = FormatSpec { sample: SampleFormat::I16, container_bits: 16, valid_bits: 16, float: false, extensible: true };
            let wf = build_wave_format(44_100, 2, spec);
            let res = init_exclusive(&device, &mut c, wf.as_ptr(), 44_100, test_p);
            match res {
                Ok(frames) => println!("period {test_p} accepted -> buffer_frames={frames} ({:.2} ms)", frames as f64 * 1000.0 / 44_100.0),
                Err(InitFailure::Fatal(m)) | Err(InitFailure::Unsupported(m)) => println!("period {test_p} rejected -> {m}"),
            }
        }

        // Open with open_client and sample GetCurrentPadding on real event callbacks.
        let (client, render, event, neg) = open_client(None, 44_100, 2, Some(16)).unwrap();
        let _ev = HandleGuard(event.0 as isize);
        let frames = unsafe { client.GetBufferSize() }.unwrap();
        println!("open_client negotiated: {neg:?}, buffer_frames={frames}");
        unsafe {
            if render.GetBuffer(frames).is_ok() {
                let _ = render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
            }
            client.Start().unwrap();
        }
        let handles = [event];
        let mut pads = Vec::new();
        let mut errs = Vec::new();
        for i in 0..25 {
            let w = unsafe { WaitForMultipleObjectsEx(&handles, false, 200, false) };
            if w != WAIT_OBJECT_0 {
                errs.push(format!("cb {i}: wait={w:?}"));
                continue;
            }
            let pad = unsafe { client.GetCurrentPadding() };
            pads.push(pad.map_err(|e| format!("{:?}", e.code())));
            if let Ok(p) = unsafe { render.GetBuffer(frames) } {
                let bytes = frames as usize * neg.channels as usize * neg.format.bytes_per_sample();
                unsafe {
                    std::ptr::write_bytes(p, 0, bytes);
                    let _ = render.ReleaseBuffer(frames, 0);
                }
            } else {
                errs.push(format!("cb {i}: GetBuffer({frames}) failed"));
            }
        }
        unsafe { let _ = client.Stop(); }
        drop((render, client));
        println!("pads: {pads:?}");
        println!("errs: {errs:?}");

        // End-to-end stream check through prepare() + BufferedSource ring feeder.
        let lost = Arc::new(AtomicBool::new(false));
        let lost_flag = lost.clone();
        let pending = prepare(None, 44_100, 2, Some(16), move || lost_flag.store(true, Ordering::Release), None).unwrap();
        println!("prepare() negotiated: {:?}", pending.info);
        assert!(pending.info.buffer_ms > 0);
        assert!(pending.info.ring_ms >= 100);
        let samples = std::iter::repeat(0.0f32);
        let stream = pending.start(samples).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(800);
        while stream.rendered_periods() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let count = stream.rendered_periods();
        println!("rendered_periods observed: {count}");
        assert!(count >= 3, "expected rendered periods, saw only {count}");
        drop(stream);
        assert!(!lost.load(Ordering::Acquire), "WASAPI exclusive reported lost during smooth streaming");
    }

    #[test]
    fn candidate_periods_puts_buffered_periods_ahead_of_default() {
        let p = candidate_periods(100_000, 30_000);
        assert_eq!(p, vec![400_000, 200_000, 100_000, 50_000]);
        let p_big = candidate_periods(500_000, 100_000);
        assert_eq!(p_big, vec![400_000, 200_000, 500_000, 100_000]);
    }

    #[test]
    fn wave_format_matches_extensible_and_plain_layouts() {
        let fmts16 = candidate_formats(Some(16));
        assert_eq!(fmts16[0].sample, SampleFormat::I16);
        let fmts24 = candidate_formats(Some(24));
        assert_eq!(fmts24[0].sample, SampleFormat::I24In32);
        assert_eq!(fmts24[0].container_bits, 32);
        assert_eq!(fmts24[0].valid_bits, 24);

        let wf_ext = build_wave_format(96_000, 6, fmts24[0]);
        match wf_ext {
            WaveFormat::Extensible(w) => {
                let tag = w.Format.wFormatTag;
                let align = w.Format.nBlockAlign;
                let avg = w.Format.nAvgBytesPerSec;
                let valid = unsafe { w.Samples.wValidBitsPerSample };
                let mask = w.dwChannelMask;
                assert_eq!(tag, WAVE_FORMAT_EXTENSIBLE_TAG);
                assert_eq!(align, 24);
                assert_eq!(avg, 96_000 * 24);
                assert_eq!(valid, 24);
                assert_eq!(mask, 0x003F);
            }
            WaveFormat::Plain(_) => panic!("6ch 24in32 must use WAVEFORMATEXTENSIBLE"),
        }
    }
}
