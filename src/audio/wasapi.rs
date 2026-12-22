//! Windows WASAPI Exclusive output stream using Win32 Core Audio COM interfaces.
//!
//! Opens the picked endpoint (or Windows' default multimedia render endpoint) in
//! `AUDCLNT_SHAREMODE_EXCLUSIVE` with event-driven buffering, negotiating the closest
//! hardware sample format (`16-bit`, `24-bit` packed or 32-bit container, `32-bit` int/float)
//! and matching the track's sample rate whenever the hardware supports it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use crossbeam_channel::bounded;
use crate::native_atmos::BURST_BYTES;
use windows::core::{GUID, HRESULT, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_EXCLUSIVE,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, IAudioClient, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    WAVEFORMATEXTENSIBLE_0, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{
    KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS,
    KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS_ATMOS, KSDATAFORMAT_SUBTYPE_PCM,
};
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
    pub display_audio: bool,
}

/// Only a returned final data buffer can finish a song. A failed write
/// or an interrupted wait hands control back to the engine instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EncodedEnd {
    Drained(u64),
    Cancelled,
    Aborted,
    Lost,
}

/// Active WASAPI Exclusive playback stream. Dropping it stops playback cleanly and
/// releases the hardware lock so other Windows applications can use the device again.
pub struct Stream {
    pub info: Negotiated,
    pub encoded: Option<Arc<crate::native_atmos::Source>>,
    stop: Arc<AtomicBool>,
    stop_event: Arc<HandleGuard>,
    flusher: Option<pcm::FlushHandle>,
    rendered: Arc<AtomicUsize>,
    encoded_end: Arc<OnceLock<EncodedEnd>>,
    join: Option<JoinHandle<()>>,
}

impl Stream {
    pub fn flush(&self) {
        if let Some(flusher) = &self.flusher {
            flusher.flush();
        }
    }

    pub fn rendered_periods(&self) -> usize {
        self.rendered.load(Ordering::Relaxed)
    }

    pub(super) fn encoded_end(&self) -> Option<EncodedEnd> {
        self.encoded_end.get().copied()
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
                encoded: None,
                stop: self.stop,
                stop_event: self.stop_event,
                flusher,
                rendered,
                encoded_end: Default::default(),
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

fn display_audio(device: &IMMDevice) -> windows::core::Result<bool> {
    use windows::Win32::Media::Audio::{DigitalAudioDisplayDevice, PKEY_AudioEndpoint_FormFactor};
    use windows::Win32::System::Com::{STGM_READ, StructuredStorage::{PropVariantClear, PropVariantToUInt32}};
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ)?;
        let mut value = store.GetValue(&PKEY_AudioEndpoint_FormFactor)?;
        let form = PropVariantToUInt32(&value);
        PropVariantClear(&mut value)?;
        Ok(form? == DigitalAudioDisplayDevice.0 as u32)
    }
}

/// What the system mixer offers this endpoint, read without opening or initializing a stream.
pub fn display_capability(device: &IMMDevice) -> (bool, bool) {
    let display = display_audio(device).unwrap_or(false);
    let ddplus = display && unsafe {
        device.Activate::<IAudioClient>(CLSCTX_ALL, None)
            .is_ok_and(|client| probe_ddplus_capability(&client))
    };
    (display, ddplus)
}

// IsFormatSupported alone must answer this probe. A device that rejects one
// DD+ descriptor still supports DD+ if it accepts the other.
fn probe_ddplus_capability(client: &IAudioClient) -> bool {
    ddplus_capability(|_, format| {
        let hr = unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, format.descriptor(), None) };
        hr == HRESULT(0)
    })
}

fn ddplus_capability(mut exact: impl FnMut(EncodedSubtype, &EncodedFormat) -> bool) -> bool {
    let mut supported = false;
    for subtype in [EncodedSubtype::Generic, EncodedSubtype::Atmos] {
        supported |= exact(subtype, &ddplus_format(subtype, DDPLUS_PROBE_BYTE_RATE));
    }
    supported
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EncodedSubtype {
    Generic,
    Atmos,
}

impl EncodedSubtype {
    fn guid(self) -> GUID {
        match self {
            Self::Generic => KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS,
            Self::Atmos => KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS_ATMOS,
        }
    }
}

// WAVEFORMATEXTENSIBLE_IEC61937 describes two formats: a 192 kHz stereo
// carrier and the DD+ program it carries. Never send bursts to a PCM client.
#[repr(C)]
struct EncodedFormat {
    carrier: WAVEFORMATEXTENSIBLE,
    sample_rate: u32,
    channels: u32,
    average_bytes: u32,
}

impl EncodedFormat {
    fn descriptor(&self) -> *const WAVEFORMATEX {
        std::ptr::addr_of!(self.carrier.Format)
    }
}

const CARRIER_RATE: u32 = 192_000;
const CARRIER_BLOCK_ALIGN: usize = 4;
const BURST_FRAMES: u32 = 6_144;
const BURST_PERIOD_HNS: i64 = 320_000;
const MAX_BURST_MULTIPLE: i64 = 5;
// Passive capability probes describe a typical 48 kHz six-channel DD+ program.
const DDPLUS_PROBE_BYTE_RATE: u32 = 96_000;

fn ddplus_format(subtype: EncodedSubtype, average_bytes: u32) -> EncodedFormat {
    EncodedFormat {
        carrier: WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE_TAG, nChannels: 2, nSamplesPerSec: CARRIER_RATE,
                nAvgBytesPerSec: 768_000, nBlockAlign: CARRIER_BLOCK_ALIGN as u16, wBitsPerSample: 16, cbSize: 34,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 16 },
            dwChannelMask: 0x003F,
            SubFormat: subtype.guid(),
        },
        sample_rate: 48_000, channels: u32::from(crate::native_atmos::DDPLUS_CHANNELS), average_bytes,
    }
}

// Drivers match the whole 52-byte descriptor. A truncated or approximate
// structure can be accepted by IsFormatSupported and misread by Initialize.
fn valid_encoded_format(format: &EncodedFormat, subtype: EncodedSubtype) -> bool {
    let carrier = &format.carrier;
    // The extensible header is packed; read each field out before comparing.
    let wf = carrier.Format;
    let valid_bits = unsafe { carrier.Samples.wValidBitsPerSample };
    let mask = carrier.dwChannelMask;
    let sub_format = carrier.SubFormat;
    wf.wFormatTag == WAVE_FORMAT_EXTENSIBLE_TAG
        && wf.nChannels == 2
        && wf.nSamplesPerSec == CARRIER_RATE
        && wf.nAvgBytesPerSec == CARRIER_RATE * CARRIER_BLOCK_ALIGN as u32
        && wf.nBlockAlign as usize == CARRIER_BLOCK_ALIGN
        && wf.wBitsPerSample == 16
        && wf.cbSize as usize == 34
        && valid_bits == 16
        && mask == 0x003F
        && sub_format == subtype.guid()
        && format.sample_rate == 48_000
        && format.channels == u32::from(crate::native_atmos::DDPLUS_CHANNELS)
}

fn aligned_burst_frames(frames: u32) -> bool {
    frames > 0 && frames % BURST_FRAMES == 0
}

// The JOC bitstream is the same under either descriptor; offer the Atmos
// subtype first so the endpoint can label the stream as Atmos, then fall back
// to generic DD+. Ordinary DD+ never tries Atmos, which would mislabel it.
fn carrier_candidates(joc: bool) -> &'static [EncodedSubtype] {
    if joc { &[EncodedSubtype::Atmos, EncodedSubtype::Generic] } else { &[EncodedSubtype::Generic] }
}

// A successful probe is still only a claim until exclusive Initialize returns
// a whole-burst buffer. Unsupported periods and unaligned buffers move on to
// the next period, then to the generic descriptor; endpoint-loss, in-use and
// policy errors end negotiation immediately.
fn negotiate_carrier<T>(
    joc: bool,
    average_bytes: u32,
    mut reactivate: impl FnMut() -> anyhow::Result<T>,
    mut probe: impl FnMut(EncodedSubtype, &EncodedFormat, &T) -> HRESULT,
    mut open: impl FnMut(&mut T, EncodedSubtype, &EncodedFormat, i64) -> Result<u32, InitFailure>,
) -> anyhow::Result<(T, u32, EncodedSubtype)> {
    let mut last = anyhow::anyhow!("no compatible DD+ burst period");
    for &subtype in carrier_candidates(joc) {
        let format = ddplus_format(subtype, average_bytes);
        anyhow::ensure!(valid_encoded_format(&format, subtype), "invalid IEC 61937 DD+ descriptor");
        let client = reactivate()?;
        let supported = probe(subtype, &format, &client);
        if supported != HRESULT(0) {
            last = anyhow::anyhow!("IEC 61937 DD+ {subtype:?} format rejected ({supported:?})");
            log::debug!("audio: WASAPI DD+ probe rejected {subtype:?} ({supported:?})");
            continue;
        }
        let mut probed = Some(client);
        for bursts in 1..=MAX_BURST_MULTIPLE {
            let mut current = match probed.take() {
                Some(client) => client,
                None => reactivate()?,
            };
            match open(&mut current, subtype, &format, BURST_PERIOD_HNS * bursts) {
                Ok(frames) if aligned_burst_frames(frames) => return Ok((current, frames, subtype)),
                Ok(frames) => last = anyhow::anyhow!("unaligned DD+ burst buffer ({frames} frames)"),
                Err(InitFailure::Fatal(msg)) => anyhow::bail!("{msg}"),
                Err(InitFailure::Unsupported(msg)) => last = anyhow::anyhow!("{msg}"),
            }
        }
        log::debug!("audio: WASAPI DD+ {subtype:?} did not open an aligned burst buffer: {last}");
    }
    Err(last)
}

fn open_bursts(device: &IMMDevice, song: &crate::native_atmos::Source) -> anyhow::Result<(IAudioClient, IAudioRenderClient, u32, EncodedSubtype)> {
    let (client, frames, subtype) = negotiate_carrier(
        song.is_joc(),
        song.encoded_byte_rate(),
        || unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }.map_err(anyhow::Error::from),
        |_, format, client| unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, format.descriptor(), None) },
        |client, _, format, period| init_exclusive(device, client, format.descriptor(), CARRIER_RATE, period),
    )?;
    let render = unsafe { client.GetService()? };
    Ok((client, render, frames, subtype))
}

// `first` is a song index. The driver's buffer starts at byte zero on
// every event, including the first event after a seek.
fn fill_bursts(buffer: &mut [u8], first: usize, total: usize,
               mut write: impl FnMut(usize, &mut [u8]) -> bool) -> Option<usize> {
    let mut written = 0;
    for (index, slot) in (first..total).zip(buffer.chunks_exact_mut(BURST_BYTES)) {
        if !write(index, slot) {
            return None;
        }
        written += 1;
    }
    buffer[written * BURST_BYTES..].fill(0);
    Some(written)
}

// One 32 ms DD+ burst matches 1536 stereo 48 kHz PCM frames.
const BURST_PCM_SAMPLES: usize = 1536 * 2;

// Advance the synchronized decoder only for bursts the driver accepted.
fn consume_ddplus_pcm(transport: &mut super::Bridge, bursts: usize,
                      position: &std::sync::atomic::AtomicU64) -> bool {
    let mut advanced = true;
    for _ in 0..bursts {
        let old = position.load(Ordering::Relaxed);
        transport.by_ref().take(BURST_PCM_SAMPLES).for_each(drop);
        advanced &= position.load(Ordering::Relaxed) > old;
    }
    advanced
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ddplus_period(buffer: &mut [u8], first: usize, song: &crate::native_atmos::Source,
                            transport: &mut super::Bridge, position: &std::sync::atomic::AtomicU64,
                            stop: &AtomicBool, status: &super::AudioStatus,
                            submit: impl FnOnce(&[u8]) -> bool) -> Option<usize> {
    // The mixer can lose its volume lock while a multi-burst period is filling.
    let allowed = || !stop.load(Ordering::Acquire) && !status.master_muted.load(Ordering::Acquire)
        && status.bit_perfect() && status.volume_locked() && !status.mixing();
    if !allowed() { return None; }
    let before = position.load(Ordering::Relaxed);
    if before.abs_diff(first as u64 * 32) > 33 {
        log::debug!("audio: DD+ transport moved away from its burst ({before} ms)");
        return None;
    }
    // Stage every burst before touching PCM: an aborted pull or failed write
    // leaves the transport at this period's first unsubmitted burst.
    let written = fill_bursts(buffer, first, song.frames(), |frame, slot| {
        allowed() && song.burst(frame, slot)
    })?;
    if written == 0 { return Some(0); }
    // Recheck permission, stop and clock immediately before submitting; only
    // an accepted ReleaseBuffer advances the stereo clock below.
    if !allowed() || position.load(Ordering::Relaxed) != before { return None; }
    if !submit(buffer) { return None; }
    if !consume_ddplus_pcm(transport, written, position) {
        log::debug!("audio: DD+ transport did not advance after {written} submitted bursts");
    }
    Some(written)
}

// In event-driven exclusive mode, the first event after a write hands us
// the other buffer while the last one plays. Feed silence there, then wait
// for the data buffer to come back. Stop and seek can still interrupt it.
fn drain_bursts(render: &IAudioRenderClient, frames: u32, handles: &[HANDLE; 2]) -> anyhow::Result<bool> {
    unsafe {
        render.GetBuffer(frames)?;
        render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        let wait = WaitForMultipleObjectsEx(handles, false, 500, false);
        anyhow::ensure!(wait == WAIT_OBJECT_0 || wait.0 == WAIT_OBJECT_0.0 + 1, "DD+ drain wait failed ({:#x})", wait.0);
        Ok(wait == WAIT_OBJECT_0)
    }
}

/// Exclusively own the selected display endpoint. Each WASAPI event consumes
/// exactly the same duration of stereo transport as the DD+ bursts it sends.
pub fn passthrough(
    device_id: String,
    source: Arc<crate::native_atmos::Source>,
    position: Arc<std::sync::atomic::AtomicU64>,
    mut transport: super::Bridge,
    status: Arc<super::AudioStatus>,
    on_lost: impl Fn() + Send + 'static,
) -> anyhow::Result<Stream> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_event = Arc::new(HandleGuard(unsafe { CreateEventW(None, true, false, None)? }.0 as isize));
    let rendered = Arc::new(AtomicUsize::new(0));
    let encoded_end = Arc::new(OnceLock::new());
    let generation = status.started_gen.load(Ordering::Acquire);
    let (ready, rx) = bounded(1);
    let (done, cancel, count, ended) = (stop.clone(), stop_event.clone(), rendered.clone(), encoded_end.clone());
    let id = device_id.clone();
    let song = source.clone();
    let join = std::thread::Builder::new().name("wasapi-ddplus".into()).spawn(move || {
        let _com = ComGuard::init();
        let setup = || -> anyhow::Result<_> {
            unsafe {
                let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = list.GetDevice(&HSTRING::from(id.strip_prefix("wasapi:").unwrap_or(&id)))?;
                anyhow::ensure!(display_audio(&device)?, "not a display endpoint");
                let (client, render, frames, subtype) = open_bursts(&device, &song)?;
                log::info!("Dolby: IEC 61937 carrier negotiated ({subtype:?}, {frames} frames)");
                let event = HandleGuard(CreateEventW(None, false, false, None)?.0 as isize);
                client.SetEventHandle(event.raw())?;
                render.GetBuffer(frames)?;
                render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                client.Start()?;
                Ok((client, render, event, frames))
            }
        };
        let (client, render, event, frames) = match setup() {
            Ok(v) => v,
            Err(err) => { let _ = ready.send(Err(err)); return; }
        };
        if !song.claim() {
            unsafe { let _ = client.Stop(); }
            let _ = ready.send(Err(anyhow::anyhow!("previous renderer still owns the song")));
            return;
        }
        song.visual_gain.store(1f32.to_bits(), Ordering::Relaxed);
        let buffer_ms = frames * 1000 / CARRIER_RATE;
        if ready.send(Ok(buffer_ms)).is_err() {
            unsafe { let _ = client.Stop(); }
            song.active.store(false, Ordering::Release);
            drop(transport);
            return;
        }
        let total = song.frames();
        let mut index = (position.load(Ordering::Relaxed) / 32) as usize;
        let mut buffer = vec![0u8; frames as usize * CARRIER_BLOCK_ALIGN];
        let handles = [event.raw(), cancel.raw()];
        let mut lost = false;
        let mut drained = false;
        while !done.load(Ordering::Acquire) {
            let wait = unsafe { WaitForMultipleObjectsEx(&handles, false, 500, false) };
            if done.load(Ordering::Acquire) || wait.0 == WAIT_OBJECT_0.0 + 1 {
                break;
            }
            if wait != WAIT_OBJECT_0 {
                log::warn!("audio: WASAPI DD+ event wait failed ({:#x})", wait.0);
                lost = true;
                break;
            }
            if index >= total {
                if index == total && count.load(Ordering::Relaxed) > 0 {
                    match drain_bursts(&render, frames, &handles) {
                        Ok(played) => drained = played,
                        Err(e) => {
                            log::warn!("audio: WASAPI DD+ drain failed: {e}");
                            lost = true;
                        }
                    }
                }
                break;
            }
            let Some(written) = ddplus_period(&mut buffer, index, &song, &mut transport, &position, &done, &status, |staged| unsafe {
                let ptr = match render.GetBuffer(frames) {
                    Ok(p) => p,
                    Err(e) => {
                        log::warn!("audio: WASAPI DD+ GetBuffer failed: {e}");
                        lost = true;
                        return false;
                    }
                };
                std::ptr::copy_nonoverlapping(staged.as_ptr(), ptr, staged.len());
                match render.ReleaseBuffer(frames, 0) {
                    Ok(()) => true,
                    Err(e) => {
                        log::warn!("audio: WASAPI DD+ ReleaseBuffer failed: {e}");
                        lost = true;
                        false
                    }
                }
            }) else { break };
            if written == 0 { break; }
            count.fetch_add(written, Ordering::Release);
            index += written;
        }
        unsafe { let _ = client.Stop(); }
        song.active.store(false, Ordering::Release);
        drop(transport);
        let outcome = if done.load(Ordering::Acquire) {
            EncodedEnd::Cancelled
        } else if lost {
            EncodedEnd::Lost
        } else if drained {
            EncodedEnd::Drained(generation)
        } else {
            EncodedEnd::Aborted
        };
        let _ = ended.set(outcome);
        if lost && !done.load(Ordering::Acquire) { on_lost(); }
    })?;
    let buffer_ms = match rx.recv()? {
        Ok(ms) => ms,
        Err(e) => {
            let _ = join.join();
            return Err(e);
        }
    };
    Ok(Stream {
        info: Negotiated { device_id, rate: CARRIER_RATE, channels: 2, format: SampleFormat::I16,
            buffer_ms, ring_ms: 0, display_audio: true },
        encoded: Some(source), stop, stop_event, flusher: None, rendered, encoded_end, join: Some(join),
    })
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
                                    display_audio: display_audio(&device).unwrap_or(false),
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
    #[test]
    fn ddplus_periods_are_contiguous_from_start_and_after_seek() {
        for units in 1..=5 {
            for start in [0, 156] {
                let mut period = vec![0xff; units * BURST_BYTES];
                let mut next = start;
                let mut received = Vec::new();
                while next < 719 {
                    let written = fill_bursts(&mut period, next, 719, |i, slot| {
                        slot[..2].copy_from_slice(&(i as u16).to_le_bytes());
                        true
                    }).unwrap();
                    assert!(written > 0);
                    for slot in period.chunks_exact(BURST_BYTES).take(written) {
                        received.push(u16::from_le_bytes([slot[0], slot[1]]));
                    }
                    assert!(period[written * BURST_BYTES..].iter().all(|&b| b == 0));
                    next += written;
                }
                assert_eq!(received, (start as u16..719).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn ddplus_cancellation_never_submits_a_partial_period() {
        let mut period = vec![0xff; 3 * BURST_BYTES];
        assert_eq!(fill_bursts(&mut period, 156, 719, |i, _| i != 157), None);
    }

    use {Call::*, EncodedSubtype::*, OpenResult::*};

    #[test]
    fn ddplus_descriptor_is_exact_for_both_subtypes_and_rejects_drift() {
        for (subtype, guid) in [
            (Generic, KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS),
            (Atmos, KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS_ATMOS),
        ] {
            let fmt = ddplus_format(subtype, 96_000);
            assert_eq!(std::mem::size_of::<EncodedFormat>(), 52);
            assert!(valid_encoded_format(&fmt, subtype));
            let wf = fmt.carrier.Format;
            assert_eq!((wf.wFormatTag, wf.nChannels, wf.nSamplesPerSec, wf.nAvgBytesPerSec), (0xFFFE, 2, 192_000, 768_000));
            assert_eq!((wf.nBlockAlign, wf.wBitsPerSample, wf.cbSize), (4, 16, 34));
            assert_eq!(unsafe { fmt.carrier.Samples.wValidBitsPerSample }, 16);
            assert_eq!((fmt.carrier.dwChannelMask, fmt.carrier.SubFormat), (0x003F, guid));
            assert_eq!((fmt.sample_rate, fmt.channels, fmt.average_bytes), (48_000, 6, 96_000));
            // IsFormatSupported reads cbSize bytes after WAVEFORMATEX, so the
            // carrier must sit at offset zero of the 52-byte allocation.
            assert_eq!(std::ptr::addr_of!(fmt.carrier.Format) as usize, std::ptr::addr_of!(fmt) as usize);
        }
        let fmt = |subtype| ddplus_format(subtype, 96_000);
        assert!(!valid_encoded_format(&fmt(Atmos), Generic) && !valid_encoded_format(&fmt(Generic), Atmos), "subtypes are not interchangeable");
        assert_eq!(BURST_FRAMES as usize * CARRIER_BLOCK_ALIGN, BURST_BYTES);
        let edits: [&dyn Fn(&mut EncodedFormat); 12] = [
            &|f| f.carrier.Format.wFormatTag = 0x0001,
            &|f| f.carrier.Format.nChannels = 1,
            &|f| f.carrier.Format.nSamplesPerSec = 48_000,
            &|f| f.carrier.Format.nAvgBytesPerSec = 768_002,
            &|f| f.carrier.Format.nBlockAlign = 2,
            &|f| f.carrier.Format.wBitsPerSample = 24,
            &|f| f.carrier.Format.cbSize = 22,
            &|f| unsafe { f.carrier.Samples.wValidBitsPerSample = 24 },
            &|f| f.carrier.dwChannelMask = 0x0003,
            &|f| f.carrier.SubFormat = KSDATAFORMAT_SUBTYPE_IEC61937_DOLBY_DIGITAL_PLUS,
            &|f| f.sample_rate = 44_100,
            &|f| f.channels = 2,
        ];
        for (i, edit) in edits.iter().enumerate() {
            let mut format = fmt(Atmos);
            edit(&mut format);
            assert!(!valid_encoded_format(&format, Atmos), "edit {i} accepted");
        }
    }

    #[test]
    fn burst_buffers_must_be_whole_bursts() {
        assert!(aligned_burst_frames(BURST_FRAMES) && aligned_burst_frames(BURST_FRAMES * 5));
        for frames in [0, 1, BURST_FRAMES - 1, BURST_FRAMES + 1, 6_000, BURST_FRAMES * 2 - 1, BURST_FRAMES * 3 + 100] {
            assert!(!aligned_burst_frames(frames), "{frames} frames accepted");
        }
    }

    #[test]
    fn only_joc_programs_offer_the_atmos_subtype() {
        assert_eq!(carrier_candidates(false), &[Generic]);
        assert_eq!(carrier_candidates(true), &[Atmos, Generic]);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Call { Probe(EncodedSubtype), Open(EncodedSubtype, i64) }

    #[derive(Clone, Copy)]
    enum OpenResult { Frames(u32), Unsupported, Fatal }

    // Every descriptor handed to the fake driver is validated here, so each
    // case also checks the exact 52-byte format and its program bytes.
    fn drive(
        joc: bool, average_bytes: u32,
        probe: impl Fn(EncodedSubtype) -> HRESULT,
        open: impl Fn(EncodedSubtype, i64) -> OpenResult,
    ) -> (anyhow::Result<(u32, EncodedSubtype)>, Vec<Call>) {
        let calls = std::cell::RefCell::new(Vec::new());
        let result = negotiate_carrier(
            joc, average_bytes, || Ok(()),
            |subtype, format, _| {
                assert!(valid_encoded_format(format, subtype));
                assert_eq!(format.average_bytes, average_bytes);
                calls.borrow_mut().push(Probe(subtype));
                probe(subtype)
            },
            |_, subtype, format, period| {
                assert!(valid_encoded_format(format, subtype));
                calls.borrow_mut().push(Open(subtype, period));
                match open(subtype, period) {
                    Frames(frames) => Ok(frames),
                    Unsupported => Err(InitFailure::Unsupported("rejected".into())),
                    Fatal => Err(InitFailure::Fatal("the audio device is in use".into())),
                }
            },
        );
        (result.map(|(_, frames, subtype)| (frames, subtype)), calls.into_inner())
    }

    #[test]
    fn exact_aligned_success_never_falls_back_or_mislabels() {
        let (result, log) = drive(true, 96_000, |_| HRESULT(0), |_, _| Frames(6_144));
        assert_eq!(result.unwrap(), (6_144, Atmos));
        assert_eq!(log, [Probe(Atmos), Open(Atmos, 320_000)]);
        let (result, log) = drive(true, 96_000, |_| HRESULT(0),
            |_, period| Frames(if period == 320_000 { 6_000 } else { 12_288 }));
        assert_eq!(result.unwrap(), (12_288, Atmos));
        assert_eq!(log, [Probe(Atmos), Open(Atmos, 320_000), Open(Atmos, 640_000)]);
        let (result, log) = drive(false, 64_000, |_| HRESULT(0), |_, _| Frames(6_144));
        assert_eq!(result.unwrap(), (6_144, Generic));
        assert_eq!(log, [Probe(Generic), Open(Generic, 320_000)]);
    }

    #[test]
    fn joc_falls_back_when_atmos_probe_is_not_an_exact_accept() {
        // S_FALSE is a closest-match answer, not acceptance; driver errors are rejections too.
        for reply in [HRESULT(1), HRESULT(0x8889_0008u32 as i32), HRESULT(0x8007_0057u32 as i32)] {
            let (result, log) = drive(true, 96_000,
                |s| if s == Atmos { reply } else { HRESULT(0) },
                |_, _| Frames(3 * 6_144));
            assert_eq!(result.unwrap(), (3 * 6_144, Generic));
            assert_eq!(log, [Probe(Atmos), Probe(Generic), Open(Generic, 320_000)]);
        }
    }

    #[test]
    fn joc_falls_back_after_unsupported_and_unaligned_atmos_openings() {
        let (result, log) = drive(true, 96_000, |_| HRESULT(0), |s, period| match (s, period) {
            (Atmos, 320_000 | 640_000) => Unsupported,
            (Atmos, _) => Frames(6_000),
            (Generic, 320_000) => Frames(6_144),
            _ => unreachable!(),
        });
        assert_eq!(result.unwrap(), (6_144, Generic));
        assert_eq!(log, [
            Probe(Atmos), Open(Atmos, 320_000), Open(Atmos, 640_000), Open(Atmos, 960_000),
            Open(Atmos, 1_280_000), Open(Atmos, 1_600_000), Probe(Generic), Open(Generic, 320_000),
        ]);
    }

    #[test]
    fn rejections_stop_without_retrying_or_mislabeling() {
        // Fatal endpoint errors do not fall back; a rejected generic probe never tries Atmos.
        let (result, log) = drive(true, 96_000, |_| HRESULT(0), |_, _| Fatal);
        assert!(result.unwrap_err().to_string().contains("in use"));
        assert_eq!(log, [Probe(Atmos), Open(Atmos, 320_000)]);
        let (result, log) = drive(false, 64_000, |_| HRESULT(0x8889_0008u32 as i32), |_, _| unreachable!());
        assert!(result.is_err());
        assert_eq!(log, [Probe(Generic)]);
    }

    #[test]
    fn joc_fails_after_trying_every_period_of_both_subtypes() {
        let (result, log) = drive(true, 96_000, |_| HRESULT(0), |_, _| Frames(6_000));
        assert!(result.is_err());
        assert_eq!(log.len(), 2 * (1 + 5), "every period of both subtypes is tried");
        assert_eq!((log[0], log[5]), (Probe(Atmos), Open(Atmos, 1_600_000)));
        assert_eq!(&log[6..], [
            Probe(Generic), Open(Generic, 320_000), Open(Generic, 640_000), Open(Generic, 960_000),
            Open(Generic, 1_280_000), Open(Generic, 1_600_000),
        ]);
    }

    #[test]
    fn capability_probes_both_ddplus_subtypes_and_accepts_either() {
        for (generic, atmos, expected) in [(false, false, false), (true, false, true), (false, true, true), (true, true, true)] {
            let mut log = Vec::new();
            let supported = ddplus_capability(|subtype, format| {
                assert!(valid_encoded_format(format, subtype));
                assert_eq!(format.average_bytes, DDPLUS_PROBE_BYTE_RATE);
                log.push(subtype);
                if subtype == Generic { generic } else { atmos }
            });
            assert_eq!(supported, expected);
            assert_eq!(log, [Generic, Atmos], "passive detection checks both descriptors");
        }
    }

    use super::*;

    #[test]
    fn only_a_returned_buffer_for_the_live_program_can_finish_ddplus() {
        use crate::audio::{AudioStatus, Output};
        use crate::native_atmos::Source;
        use crate::stream::Shared;
        use std::num::NonZero;
        let (mixer, slot) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
        let mut output = Output::for_test(mixer, Arc::new(std::sync::Mutex::new(Some(slot))));
        let song = Source::for_test();
        let mut track = Shared::from_bytes(vec![0; 16], 32, None);
        Arc::get_mut(&mut track).unwrap().native = Some(song.clone());
        let status = AudioStatus::default();
        let plain = Shared::from_bytes(vec![0; 16], 32, None);
        assert!(!output.defer_to_renderer(&status, Some(&track), &plain));
        for end in [None, Some(EncodedEnd::Aborted), Some(EncodedEnd::Lost), Some(EncodedEnd::Cancelled),
                    Some(EncodedEnd::Drained(6)), Some(EncodedEnd::Drained(7))] {
            let encoded_end = Arc::new(OnceLock::new());
            if let Some(outcome) = end { encoded_end.set(outcome).unwrap(); }
            output.exclusive = Some(Stream {
                info: Negotiated { device_id: String::new(), rate: CARRIER_RATE, channels: 2, format: SampleFormat::I16,
                    buffer_ms: 32, ring_ms: 0, display_audio: true },
                stop: Default::default(), stop_event: Arc::new(HandleGuard(0)), flusher: None, join: None,
                rendered: Arc::new(AtomicUsize::new(1)), encoded: Some(song.clone()), encoded_end,
            });
            assert!(output.defer_to_renderer(&status, Some(&track), &plain));
            output.sync_mode_flags(&status);
            let active = status.active_output.lock().unwrap().clone();
            assert_eq!(active.program_channels, end.is_none().then_some(crate::native_atmos::DDPLUS_CHANNELS));
            assert_eq!(active.sample_rate, if end.is_none() { CARRIER_RATE } else { 0 });
            assert!(!output.drained(7, Some(&plain)));
            assert_eq!(output.drained(7, Some(&track)), end == Some(EncodedEnd::Drained(7)));
            output.exclusive.as_mut().unwrap().encoded = Some(Source::for_test());
            assert!(!output.drained(7, Some(&track)), "a replaced rendition cannot finish its replacement");
        }
    }

    /// Run on an exclusive endpoint with silence. The device clock, not the
    /// number of callbacks, tells us whether the last period finished.
    #[test]
    #[ignore]
    fn e2e_windows_dolby_drain() -> anyhow::Result<()> {
        use windows::Win32::Media::Audio::IAudioClock;
        let _com = ComGuard::init();
        let (client, render, event, info) = open_client(None, 48_000, 2, Some(16))?;
        let event = HandleGuard(event.0 as isize);
        let cancel = HandleGuard(unsafe { CreateEventW(None, true, false, None)? }.0 as isize);
        let handles = [event.raw(), cancel.raw()];
        unsafe {
            let clock: IAudioClock = client.GetService()?;
            let frequency = clock.GetFrequency()?;
            let frames = client.GetBufferSize()?;
            let target = 8 * u64::from(frames) * frequency / u64::from(info.rate);
            for i in 0..8 {
                render.GetBuffer(frames)?;
                render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                if i == 0 { client.Start()?; }
                assert_eq!(WaitForMultipleObjectsEx(&handles, false, 500, false), WAIT_OBJECT_0);
            }
            let mut before = 0;
            clock.GetPosition(&mut before, None)?;
            assert!(drain_bursts(&render, frames, &handles)?);
            let mut played = 0;
            clock.GetPosition(&mut played, None)?;
            client.Stop()?;
            println!("WASAPI tail: {before} before drain, {played} after, target {target} ticks");
            assert!(played + frequency / 1000 >= target, "stopped while the last period was playing");
        }
        Ok(())
    }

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
