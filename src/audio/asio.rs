//! Pure-Rust Steinberg ASIO output driver over Windows COM (`HKLM\SOFTWARE\ASIO`).
//!
//! Talks directly to registered 64-bit/native in-process ASIO COM servers without linking
//! Steinberg's C++ SDK, negotiating the track's native sample rate and pushing audio through
//! the driver's `bufferSwitch` real-time callback.

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded, unbounded};
use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SAM_FLAGS, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetDesktopWindow, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows::core::{GUID, HRESULT, HSTRING, PWSTR, w};

use super::pcm::{self, SampleFormat};

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoCreateInstance(
        rclsid: *const GUID,
        punkouter: *mut c_void,
        dwclscontext: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

static HWND_PTR: AtomicIsize = AtomicIsize::new(0);

/// Records the main window handle so ASIO drivers receive a valid owner window for `init`
/// and `controlPanel`.
pub fn set_hwnd(hwnd: isize) {
    HWND_PTR.store(hwnd, Ordering::Relaxed);
}

fn owner_hwnd() -> *mut c_void {
    let h = HWND_PTR.load(Ordering::Relaxed);
    if h != 0 {
        h as *mut c_void
    } else {
        unsafe { GetDesktopWindow().0 }
    }
}

/// An installed ASIO driver discovered in the Windows Registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverInfo {
    /// Stable key `"asio:{CLSID}"`.
    pub id: String,
    pub name: String,
    pub clsid: String,
}

#[derive(Clone, Debug)]
pub struct Negotiated {
    pub device_id: String,
    pub device_name: String,
    pub rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
    /// Minimum integer-exact bit precision across all negotiated output channels.
    pub min_precision_bits: u32,
    pub buffer_frames: usize,
    pub latency_ms: u32,
    pub ring_ms: u32,
}

enum ControlMsg {
    OpenPanel,
    Stop,
}

const PANEL_IDLE: u8 = 0;
const PANEL_OPEN: u8 = 1;
const PANEL_STOPPING: u8 = 2;

/// Active ASIO playback stream. Dropping it stops the ASIO driver and closes its STA owner thread.
pub struct Stream {
    pub info: Negotiated,
    slot: usize,
    ctrl_tx: Sender<ControlMsg>,
    flusher: Option<pcm::FlushHandle>,
    feeder_slot: Arc<Mutex<Option<pcm::BufferedSource>>>,
    panel_state: Arc<AtomicU8>,
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Stream {
    pub fn open_panel(&self) {
        let _ = self.ctrl_tx.send(ControlMsg::OpenPanel);
    }

    pub fn flush(&self) {
        if let Some(flusher) = &self.flusher {
            flusher.flush();
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.ctrl_tx.send(ControlMsg::Stop);
        // Atomically race Stop against OpenPanel admission so Stop never joins on a modal dialog.
        let wait = Instant::now();
        loop {
            match self.panel_state.compare_exchange(PANEL_IDLE, PANEL_STOPPING, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) | Err(PANEL_STOPPING) => {
                    if let Some(join) = self.join.take() {
                        let _ = join.join();
                    }
                    return;
                }
                Err(_) => {
                    if wait.elapsed() >= Duration::from_millis(120) {
                        deactivate_slot(self.slot);
                        drop(self.feeder_slot.lock().unwrap().take());
                        self.join.take();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

/// Two-phase open matching `wasapi::Pending`.
pub struct Pending {
    pub info: Negotiated,
    slot: usize,
    source_tx: Sender<Option<(pcm::PreparedFeeder, pcm::RingConsumer)>>,
    start_rx: crossbeam_channel::Receiver<anyhow::Result<Option<pcm::FlushHandle>>>,
    ctrl_tx: Sender<ControlMsg>,
    feeder_slot: Arc<Mutex<Option<pcm::BufferedSource>>>,
    panel_state: Arc<AtomicU8>,
    stop_flag: Arc<AtomicBool>,
    join: JoinHandle<()>,
    /// Streams a stalled feeder pull can be interrupted through at teardown.
    pull_kick: Option<crate::stream::PullShareds>,
}

impl Pending {
    pub fn start(self, source: impl Iterator<Item = f32> + Send + 'static) -> anyhow::Result<Stream> {
        let (prepared, consumer) = pcm::BufferedSource::prepare(
            Box::new(source),
            self.info.rate,
            self.info.channels,
            self.info.buffer_frames,
            self.pull_kick,
        );
        if self.source_tx.send(Some((prepared, consumer))).is_err() {
            anyhow::bail!("ASIO driver thread exited before starting");
        }
        match self.start_rx.recv() {
            Ok(Ok(flusher)) => Ok(Stream {
                info: self.info,
                slot: self.slot,
                ctrl_tx: self.ctrl_tx,
                flusher,
                feeder_slot: self.feeder_slot,
                panel_state: self.panel_state,
                stop_flag: self.stop_flag,
                join: Some(self.join),
            }),
            Ok(Err(e)) => {
                let _ = self.join.join();
                Err(e)
            }
            Err(_) => {
                let _ = self.join.join();
                anyhow::bail!("ASIO driver thread exited before Start() completed")
            }
        }
    }

    pub fn abort(self) {
        let _ = self.source_tx.send(None);
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.ctrl_tx.send(ControlMsg::Stop);
        let _ = self.join.join();
    }
}

struct ComStaGuard(bool);

impl ComStaGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn read_reg_sz(hkey: HKEY, value: &HSTRING) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut size = (buf.len() * 2) as u32;
    let err = unsafe {
        RegGetValueW(
            hkey,
            None,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if err.is_err() {
        return None;
    }
    let len = (size as usize) / 2;
    let s = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
    let s = s.trim_end_matches('\0').trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// Lists all ASIO drivers registered under `HKEY_LOCAL_MACHINE\SOFTWARE\ASIO`.
pub fn drivers() -> Vec<DriverInfo> {
    let mut root = HKEY::default();
    let res = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\ASIO"), None, KEY_READ, &mut root) };
    if res.is_err() {
        return Vec::new();
    }
    let _root_guard = RegKeyGuard(root);

    let clsid_key = HSTRING::from("CLSID");
    let desc_key = HSTRING::from("Description");
    let mut out = Vec::new();
    let mut index = 0u32;

    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let err = unsafe {
            RegEnumKeyExW(
                root,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        index += 1;
        if err == ERROR_NO_MORE_ITEMS {
            break;
        }
        if err.is_err() {
            continue;
        }
        let subname = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let mut sub = HKEY::default();
        let sub_hstr = HSTRING::from(subname.as_str());
        let open = unsafe { RegOpenKeyExW(root, &sub_hstr, None, REG_SAM_FLAGS(KEY_READ.0), &mut sub) };
        if open.is_err() {
            continue;
        }
        let _sub_guard = RegKeyGuard(sub);
        let Some(clsid) = read_reg_sz(sub, &clsid_key) else {
            continue;
        };
        if unsafe { CLSIDFromString(&HSTRING::from(clsid.as_str())) }.is_err() {
            continue;
        }
        let name = read_reg_sz(sub, &desc_key).unwrap_or(subname);
        out.push(DriverInfo {
            id: format!("asio:{clsid}"),
            name,
            clsid,
        });
    }

    out.sort_by_key(|d| d.name.to_lowercase());
    out
}

fn find_driver(preferred: Option<&str>) -> anyhow::Result<DriverInfo> {
    let list = drivers();
    if list.is_empty() {
        anyhow::bail!("no ASIO drivers are installed");
    }
    if let Some(want) = preferred {
        let raw = want.strip_prefix("asio:").unwrap_or(want);
        if let Some(d) = list
            .iter()
            .find(|d| d.id.eq_ignore_ascii_case(want) || d.clsid.eq_ignore_ascii_case(raw) || d.name.eq_ignore_ascii_case(raw))
        {
            return Ok(d.clone());
        }
        anyhow::bail!("the selected ASIO driver is not available");
    }
    Ok(list.into_iter().next().unwrap())
}

// ------------------------------------------------------------------ Raw IASIO COM ABI

const ASE_OK: i32 = 0;
const ASE_SUCCESS: i32 = 0x3f48_47a0;
const ASE_NOT_PRESENT: i32 = -1000;

const K_SELECTOR_SUPPORTED: i32 = 1;
const K_ENGINE_VERSION: i32 = 2;
const K_RESET_REQUEST: i32 = 3;
const K_BUFFER_SIZE_CHANGE: i32 = 4;
const K_RESYNC_REQUEST: i32 = 5;
const K_LATENCIES_CHANGED: i32 = 6;
const K_SUPPORTS_TIME_INFO: i32 = 7;

#[inline]
fn is_asio_ok(err: i32) -> bool {
    err == ASE_OK || err == ASE_SUCCESS
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct AsioSamples {
    hi: u32,
    lo: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct AsioTimeStamp {
    hi: u32,
    lo: u32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct AsioClockSource {
    index: i32,
    associated_channel: i32,
    associated_group: i32,
    is_current_source: i32,
    name: [u8; 32],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct AsioChannelInfo {
    channel: i32,
    is_input: i32,
    is_active: i32,
    channel_group: i32,
    sample_type: i32,
    name: [u8; 32],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct AsioBufferInfo {
    is_input: i32,
    channel_num: i32,
    buffers: [*mut c_void; 2],
}

#[repr(C, packed(4))]
struct AsioTimeInfo {
    speed: f64,
    system_time: AsioTimeStamp,
    sample_position: AsioSamples,
    sample_rate: f64,
    flags: u32,
    reserved: [u8; 12],
}

#[repr(C, packed(4))]
struct AsioTimeCode {
    speed: f64,
    time_code_samples: AsioSamples,
    flags: u32,
    future: [u8; 64],
}

#[repr(C, packed(4))]
struct AsioTime {
    reserved: [i32; 4],
    time_info: AsioTimeInfo,
    time_code: AsioTimeCode,
}

#[repr(C)]
struct AsioCallbacks {
    buffer_switch: unsafe extern "C" fn(double_buffer_index: i32, direct_process: i32),
    sample_rate_did_change: unsafe extern "C" fn(s_rate: f64),
    asio_message: unsafe extern "C" fn(selector: i32, value: i32, message: *mut c_void, opt: *mut f64) -> i32,
    buffer_switch_time_info: unsafe extern "C" fn(params: *mut AsioTime, double_buffer_index: i32, direct_process: i32) -> *mut AsioTime,
}

macro_rules! define_iasio_vtbl {
    ($abi:literal) => {
        #[repr(C)]
        struct IAsioVtbl {
            query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
            add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
            release: unsafe extern "system" fn(*mut c_void) -> u32,
            init: unsafe extern $abi fn(*mut c_void, *mut c_void) -> i32,
            get_driver_name: unsafe extern $abi fn(*mut c_void, *mut c_char),
            get_driver_version: unsafe extern $abi fn(*mut c_void) -> i32,
            get_error_message: unsafe extern $abi fn(*mut c_void, *mut c_char),
            start: unsafe extern $abi fn(*mut c_void) -> i32,
            stop: unsafe extern $abi fn(*mut c_void) -> i32,
            get_channels: unsafe extern $abi fn(*mut c_void, *mut i32, *mut i32) -> i32,
            get_latencies: unsafe extern $abi fn(*mut c_void, *mut i32, *mut i32) -> i32,
            get_buffer_size: unsafe extern $abi fn(*mut c_void, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
            can_sample_rate: unsafe extern $abi fn(*mut c_void, f64) -> i32,
            get_sample_rate: unsafe extern $abi fn(*mut c_void, *mut f64) -> i32,
            set_sample_rate: unsafe extern $abi fn(*mut c_void, f64) -> i32,
            get_clock_sources: unsafe extern $abi fn(*mut c_void, *mut AsioClockSource, *mut i32) -> i32,
            set_clock_source: unsafe extern $abi fn(*mut c_void, i32) -> i32,
            get_sample_position: unsafe extern $abi fn(*mut c_void, *mut AsioSamples, *mut AsioTimeStamp) -> i32,
            get_channel_info: unsafe extern $abi fn(*mut c_void, *mut AsioChannelInfo) -> i32,
            create_buffers: unsafe extern $abi fn(*mut c_void, *mut AsioBufferInfo, i32, i32, *mut AsioCallbacks) -> i32,
            dispose_buffers: unsafe extern $abi fn(*mut c_void) -> i32,
            control_panel: unsafe extern $abi fn(*mut c_void) -> i32,
            future: unsafe extern $abi fn(*mut c_void, i32, *mut c_void) -> i32,
            output_ready: unsafe extern $abi fn(*mut c_void) -> i32,
        }
    };
}

#[cfg(target_arch = "x86")]
define_iasio_vtbl!("thiscall");
#[cfg(not(target_arch = "x86"))]
define_iasio_vtbl!("system");

struct AsioCom {
    raw: *mut c_void,
}

impl AsioCom {
    fn create(clsid_str: &str) -> anyhow::Result<Self> {
        let clsid = unsafe { CLSIDFromString(&HSTRING::from(clsid_str)) }
            .map_err(|e| anyhow::anyhow!("invalid ASIO CLSID {clsid_str}: {e}"))?;
        let mut raw = ptr::null_mut();
        let hr = unsafe { CoCreateInstance(&clsid, ptr::null_mut(), CLSCTX_INPROC_SERVER.0, &clsid, &mut raw) };
        if hr.is_err() || raw.is_null() {
            anyhow::bail!("couldn't load ASIO COM driver ({hr:?})");
        }
        Ok(Self { raw })
    }

    #[inline]
    unsafe fn vtbl(&self) -> &IAsioVtbl {
        unsafe { &**(self.raw as *const *const IAsioVtbl) }
    }

    fn init(&self, hwnd: *mut c_void) -> bool {
        unsafe { (self.vtbl().init)(self.raw, hwnd) != 0 }
    }

    fn error_message(&self) -> String {
        let mut buf = [0 as c_char; 128];
        unsafe { (self.vtbl().get_error_message)(self.raw, buf.as_mut_ptr()) };
        unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().trim().to_owned()
    }

    fn get_channels(&self) -> Result<(i32, i32), i32> {
        let (mut ins, mut outs) = (0, 0);
        let err = unsafe { (self.vtbl().get_channels)(self.raw, &mut ins, &mut outs) };
        if is_asio_ok(err) { Ok((ins, outs)) } else { Err(err) }
    }

    fn get_latencies(&self) -> Result<(i32, i32), i32> {
        let (mut in_lat, mut out_lat) = (0, 0);
        let err = unsafe { (self.vtbl().get_latencies)(self.raw, &mut in_lat, &mut out_lat) };
        if is_asio_ok(err) { Ok((in_lat, out_lat)) } else { Err(err) }
    }

    fn get_buffer_size(&self) -> Result<(i32, i32, i32, i32), i32> {
        let (mut min, mut max, mut pref, mut gran) = (0, 0, 0, 0);
        let err = unsafe { (self.vtbl().get_buffer_size)(self.raw, &mut min, &mut max, &mut pref, &mut gran) };
        if is_asio_ok(err) { Ok((min, max, pref, gran)) } else { Err(err) }
    }

    fn can_sample_rate(&self, rate: f64) -> bool {
        is_asio_ok(unsafe { (self.vtbl().can_sample_rate)(self.raw, rate) })
    }

    fn get_sample_rate(&self) -> Result<f64, i32> {
        let mut rate = 0.0;
        let err = unsafe { (self.vtbl().get_sample_rate)(self.raw, &mut rate) };
        if is_asio_ok(err) { Ok(rate) } else { Err(err) }
    }

    fn set_sample_rate(&self, rate: f64) -> i32 {
        unsafe { (self.vtbl().set_sample_rate)(self.raw, rate) }
    }

    fn get_channel_info(&self, channel: i32, is_input: bool) -> Result<AsioChannelInfo, i32> {
        let mut info = AsioChannelInfo {
            channel,
            is_input: i32::from(is_input),
            is_active: 0,
            channel_group: 0,
            sample_type: 0,
            name: [0; 32],
        };
        let err = unsafe { (self.vtbl().get_channel_info)(self.raw, &mut info) };
        if is_asio_ok(err) { Ok(info) } else { Err(err) }
    }

    fn create_buffers(&self, infos: &mut [AsioBufferInfo], buffer_size: i32, callbacks: &mut AsioCallbacks) -> i32 {
        unsafe { (self.vtbl().create_buffers)(self.raw, infos.as_mut_ptr(), infos.len() as i32, buffer_size, callbacks) }
    }

    fn dispose_buffers(&self) -> i32 {
        unsafe { (self.vtbl().dispose_buffers)(self.raw) }
    }

    fn start(&self) -> i32 {
        unsafe { (self.vtbl().start)(self.raw) }
    }

    fn stop(&self) -> i32 {
        unsafe { (self.vtbl().stop)(self.raw) }
    }

    fn control_panel(&self) -> i32 {
        unsafe { (self.vtbl().control_panel)(self.raw) }
    }
}

impl Drop for AsioCom {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.vtbl().release)(self.raw);
        }
    }
}

fn map_sample_type(ty: i32) -> Option<SampleFormat> {
    match ty {
        0 => Some(SampleFormat::I16Be),
        1 => Some(SampleFormat::I24Be),
        2 => Some(SampleFormat::I32Be),
        3 => Some(SampleFormat::F32Be),
        4 => Some(SampleFormat::F64Be),
        16 => Some(SampleFormat::I16),
        17 => Some(SampleFormat::I24),
        18 => Some(SampleFormat::I32),
        19 => Some(SampleFormat::F32),
        20 => Some(SampleFormat::F64),
        24 => Some(SampleFormat::I32Lsb16),
        25 => Some(SampleFormat::I32Lsb18),
        26 => Some(SampleFormat::I32Lsb20),
        27 => Some(SampleFormat::I32Lsb24),
        _ => None,
    }
}

// ------------------------------------------------------------------ Real-time callback context

struct CallbackCtx {
    active: AtomicBool,
    in_switch: AtomicBool,
    iasio_raw: AtomicUsize,
    use_output_ready: AtomicBool,
    active_rate: u32,
    channels: usize,
    buffer_size: usize,
    formats: Vec<SampleFormat>,
    buffers: Vec<[*mut u8; 2]>,
    // Accessed solely under `in_switch` compare_exchange or consumer ownership.
    consumer: UnsafeCell<pcm::RingConsumer>,
    scratch: UnsafeCell<Vec<f32>>,
    reset_sent: AtomicBool,
    on_lost: Arc<dyn Fn() + Send + Sync>,
}

const MAX_SLOTS: usize = 8;

static SLOT_CTXS: [AtomicPtr<CallbackCtx>; MAX_SLOTS] = [const { AtomicPtr::new(ptr::null_mut()) }; MAX_SLOTS];
static SLOT_REFS: [AtomicUsize; MAX_SLOTS] = [const { AtomicUsize::new(0) }; MAX_SLOTS];
static SLOT_IN_USE: [AtomicBool; MAX_SLOTS] = [const { AtomicBool::new(false) }; MAX_SLOTS];

struct SlotGuard(Option<usize>);

impl SlotGuard {
    fn index(&self) -> usize {
        self.0.expect("active ASIO slot")
    }

    fn disarm(&mut self) -> usize {
        self.0.take().expect("active ASIO slot")
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Some(slot) = self.0.take() {
            SLOT_CTXS[slot].store(ptr::null_mut(), Ordering::SeqCst);
            SLOT_IN_USE[slot].store(false, Ordering::Release);
        }
    }
}

fn acquire_slot() -> anyhow::Result<SlotGuard> {
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        for (i, busy) in SLOT_IN_USE.iter().enumerate() {
            if busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return Ok(SlotGuard(Some(i)));
            }
        }
        if Instant::now() >= deadline {
            anyhow::bail!("ASIO driver callback slots exhausted");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct CtxRef {
    slot: usize,
    ptr: *const CallbackCtx,
}

impl Drop for CtxRef {
    fn drop(&mut self) {
        SLOT_REFS[self.slot].fetch_sub(1, Ordering::SeqCst);
    }
}

/// Acquires a ref-counted handle to a driver instance's own callback context BEFORE dereferencing it.
fn acquire_ctx(slot: usize) -> Option<CtxRef> {
    SLOT_REFS[slot].fetch_add(1, Ordering::SeqCst);
    let ptr = SLOT_CTXS[slot].load(Ordering::SeqCst);
    if ptr.is_null() {
        SLOT_REFS[slot].fetch_sub(1, Ordering::SeqCst);
        return None;
    }
    Some(CtxRef { slot, ptr })
}

fn deactivate_slot(slot: usize) {
    SLOT_REFS[slot].fetch_add(1, Ordering::SeqCst);
    let ptr = SLOT_CTXS[slot].swap(ptr::null_mut(), Ordering::SeqCst);
    if !ptr.is_null() {
        unsafe {
            (*ptr).active.store(false, Ordering::Release);
            (*ptr).iasio_raw.store(0, Ordering::Release);
        }
    }
    SLOT_REFS[slot].fetch_sub(1, Ordering::SeqCst);
}

fn notify_lost(ctx: &CallbackCtx) {
    if ctx.active.load(Ordering::Acquire) && !ctx.reset_sent.swap(true, Ordering::AcqRel) {
        (ctx.on_lost)();
    }
}

unsafe extern "C" fn cb_buffer_switch<const SLOT: usize>(double_buffer_index: i32, _direct_process: i32) {
    let Some(ctx_ref) = acquire_ctx(SLOT) else {
        return;
    };
    let ctx = unsafe { &*ctx_ref.ptr };

    if !ctx.active.load(Ordering::Acquire) {
        return;
    }
    let half = if double_buffer_index == 0 { 0 } else { 1 };
    let total = ctx.buffer_size * ctx.channels;

    if ctx.in_switch.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        return;
    }
    let scratch = unsafe { &mut *ctx.scratch.get() };
    let consumer = unsafe { &mut *ctx.consumer.get() };
    consumer.pop_or_zero(&mut scratch[..total]);
    for ch in 0..ctx.channels {
        let buf_ptr = ctx.buffers[ch][half];
        if !buf_ptr.is_null() {
            unsafe {
                pcm::write_planar_channel(
                    &scratch[..total],
                    ch,
                    ctx.channels,
                    ctx.buffer_size,
                    buf_ptr,
                    ctx.formats[ch],
                );
            }
        }
    }
    ctx.in_switch.store(false, Ordering::Release);

    if ctx.use_output_ready.load(Ordering::Relaxed) {
        let raw = ctx.iasio_raw.load(Ordering::Acquire) as *mut c_void;
        if !raw.is_null() {
            let vtbl = unsafe { &**(raw as *const *const IAsioVtbl) };
            let err = unsafe { (vtbl.output_ready)(raw) };
            if err == ASE_NOT_PRESENT {
                ctx.use_output_ready.store(false, Ordering::Relaxed);
            }
        }
    }
}

unsafe extern "C" fn cb_sample_rate_changed<const SLOT: usize>(s_rate: f64) {
    let Some(ctx_ref) = acquire_ctx(SLOT) else {
        return;
    };
    let ctx = unsafe { &*ctx_ref.ptr };
    if s_rate.is_finite() && s_rate > 0.0 && s_rate.round() as u32 == ctx.active_rate {
        return;
    }
    notify_lost(ctx);
}

unsafe extern "C" fn cb_asio_message<const SLOT: usize>(selector: i32, value: i32, _message: *mut c_void, _opt: *mut f64) -> i32 {
    match selector {
        K_SELECTOR_SUPPORTED => i32::from(matches!(
            value,
            K_ENGINE_VERSION
                | K_RESET_REQUEST
                | K_BUFFER_SIZE_CHANGE
                | K_RESYNC_REQUEST
                | K_LATENCIES_CHANGED
                | K_SUPPORTS_TIME_INFO
        )),
        K_ENGINE_VERSION => 2,
        K_SUPPORTS_TIME_INFO => 1,
        K_RESET_REQUEST | K_BUFFER_SIZE_CHANGE => {
            if let Some(ctx_ref) = acquire_ctx(SLOT) {
                notify_lost(unsafe { &*ctx_ref.ptr });
            }
            1
        }
        K_RESYNC_REQUEST | K_LATENCIES_CHANGED => 1,
        _ => 0,
    }
}

unsafe extern "C" fn cb_buffer_switch_time_info<const SLOT: usize>(
    params: *mut AsioTime,
    double_buffer_index: i32,
    direct_process: i32,
) -> *mut AsioTime {
    unsafe { cb_buffer_switch::<SLOT>(double_buffer_index, direct_process) };
    params
}

fn make_callbacks(slot: usize) -> AsioCallbacks {
    macro_rules! slot_cb {
        ($n:expr) => {
            AsioCallbacks {
                buffer_switch: cb_buffer_switch::<$n>,
                sample_rate_did_change: cb_sample_rate_changed::<$n>,
                asio_message: cb_asio_message::<$n>,
                buffer_switch_time_info: cb_buffer_switch_time_info::<$n>,
            }
        };
    }
    match slot {
        0 => slot_cb!(0),
        1 => slot_cb!(1),
        2 => slot_cb!(2),
        3 => slot_cb!(3),
        4 => slot_cb!(4),
        5 => slot_cb!(5),
        6 => slot_cb!(6),
        7 => slot_cb!(7),
        _ => unreachable!("ASIO slot out of range"),
    }
}

/// Opens the picked ASIO driver (or first available) in two phases, matching `want_rate`.
pub fn prepare(
    preferred: Option<&str>,
    want_rate: u32,
    want_channels: u16,
    on_lost: impl Fn() + Send + Sync + 'static,
    pull_kick: Option<crate::stream::PullShareds>,
) -> anyhow::Result<Pending> {
    let driver = find_driver(preferred)?;
    let (ready_tx, ready_rx) = bounded::<anyhow::Result<(Negotiated, usize)>>(1);
    let (source_tx, source_rx) = bounded::<Option<(pcm::PreparedFeeder, pcm::RingConsumer)>>(1);
    let (start_tx, start_rx) = bounded::<anyhow::Result<Option<pcm::FlushHandle>>>(1);
    let (ctrl_tx, ctrl_rx) = unbounded::<ControlMsg>();
    let feeder_slot = Arc::new(Mutex::new(None));
    let feeder_w = feeder_slot.clone();
    let panel_state = Arc::new(AtomicU8::new(PANEL_IDLE));
    let panel_w = panel_state.clone();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_w = stop_flag.clone();
    let on_lost: Arc<dyn Fn() + Send + Sync> = Arc::new(on_lost);

    let join = std::thread::Builder::new()
        .name("asio-audio".into())
        .spawn(move || {
            let _com = ComStaGuard::init();
            let mut slot_guard = match acquire_slot() {
                Ok(g) => g,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let slot = slot_guard.index();
            let setup = setup_driver(&driver, slot, want_rate, want_channels);
            let (asio, infos, callbacks, negotiated, formats) = match setup {
                Ok(v) => v,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };

            if ready_tx.send(Ok((negotiated.clone(), slot))).is_err() {
                let _ = asio.dispose_buffers();
                drop(asio);
                return;
            }
            let Some((prepared, consumer)) = source_rx.recv().ok().flatten() else {
                let _ = asio.dispose_buffers();
                drop(asio);
                return;
            };

            let buffer_ptrs: Vec<[*mut u8; 2]> = infos
                .iter()
                .map(|i| [i.buffers[0].cast::<u8>(), i.buffers[1].cast::<u8>()])
                .collect();
            let buffer_size = negotiated.buffer_frames;

            let scratch_vec = vec![0.0f32; buffer_size * negotiated.channels as usize];
            let ctx = Box::new(CallbackCtx {
                active: AtomicBool::new(true),
                in_switch: AtomicBool::new(false),
                iasio_raw: AtomicUsize::new(asio.raw as usize),
                use_output_ready: AtomicBool::new(true),
                active_rate: negotiated.rate,
                channels: negotiated.channels as usize,
                buffer_size,
                formats,
                buffers: buffer_ptrs,
                consumer: UnsafeCell::new(consumer),
                scratch: UnsafeCell::new(scratch_vec),
                reset_sent: AtomicBool::new(false),
                on_lost: on_lost.clone(),
            });
            let ctx_ptr = Box::into_raw(ctx);
            SLOT_CTXS[slot].store(ctx_ptr, Ordering::SeqCst);

            let start_err = asio.start();
            if !is_asio_ok(start_err) {
                let msg = format!("ASIO start failed ({start_err}): {}", asio.error_message());
                log::warn!("audio: {msg}");
                let owned_slot = slot_guard.disarm();
                unsafe {
                    teardown_asio(owned_slot, asio, ctx_ptr, infos, callbacks);
                }
                drop(prepared);
                let _ = start_tx.send(Err(anyhow::anyhow!(msg)));
                return;
            }
            let feeder = match prepared.start() {
                Ok(f) => f,
                Err(e) => {
                    let owned_slot = slot_guard.disarm();
                    unsafe {
                        teardown_asio(owned_slot, asio, ctx_ptr, infos, callbacks);
                    }
                    let _ = start_tx.send(Err(e));
                    return;
                }
            };
            let flusher = feeder.flush_handle();
            *feeder_w.lock().unwrap() = Some(feeder);
            if start_tx.send(Ok(flusher)).is_err() {
                let owned_slot = slot_guard.disarm();
                unsafe {
                    teardown_asio(owned_slot, asio, ctx_ptr, infos, callbacks);
                }
                drop(feeder_w.lock().unwrap().take());
                return;
            }

            // Keep pumping Win32 STA messages while waiting for Stop / OpenPanel.
            let mut msg = MSG::default();
            'wait: loop {
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if stop_w.load(Ordering::Acquire) {
                    break 'wait;
                }
                match ctrl_rx.recv_timeout(Duration::from_millis(25)) {
                    Ok(ControlMsg::OpenPanel) => {
                        if panel_w.compare_exchange(PANEL_IDLE, PANEL_OPEN, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                            let _ = asio.control_panel();
                            // Preserve PANEL_STOPPING if Stream::drop raced while the dialog was open.
                            let _ = panel_w.compare_exchange(PANEL_OPEN, PANEL_IDLE, Ordering::AcqRel, Ordering::Acquire);
                        }
                    }
                    Ok(ControlMsg::Stop) | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                        break 'wait;
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                }
            }

            let owned_slot = slot_guard.disarm();
            unsafe {
                teardown_asio(owned_slot, asio, ctx_ptr, infos, callbacks);
            }
            drop(feeder_w.lock().unwrap().take());
        })?;

    match ready_rx.recv() {
        Ok(Ok((info, slot))) => Ok(Pending {
            info,
            slot,
            source_tx,
            start_rx,
            ctrl_tx,
            feeder_slot,
            panel_state,
            stop_flag,
            join,
            pull_kick,
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            let _ = join.join();
            anyhow::bail!("ASIO initialization terminated unexpectedly")
        }
    }
}

unsafe fn teardown_asio(
    slot: usize,
    asio: AsioCom,
    ctx_ptr: *mut CallbackCtx,
    infos: Vec<AsioBufferInfo>,
    callbacks: Box<AsioCallbacks>,
) {
    unsafe {
        (*ctx_ptr).active.store(false, Ordering::Release);
        (*ctx_ptr).iasio_raw.store(0, Ordering::Release);
    }
    SLOT_CTXS[slot].store(ptr::null_mut(), Ordering::SeqCst);
    let _ = asio.stop();
    let waited = Instant::now();
    while SLOT_REFS[slot].load(Ordering::SeqCst) > 0 && waited.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(2));
    }
    if SLOT_REFS[slot].load(Ordering::SeqCst) == 0 {
        let _ = asio.dispose_buffers();
        unsafe {
            drop(Box::from_raw(ctx_ptr));
        }
        drop(infos);
        drop(callbacks);
        drop(asio);
        SLOT_IN_USE[slot].store(false, Ordering::Release);
    } else {
        // Keep the COM driver, buffers, callbacks, and slot locked if a third-party callback never returned.
        log::warn!("audio: ASIO callback stayed active past teardown deadline; retaining driver and allocations");
        std::mem::forget(asio);
        std::mem::forget(infos);
        std::mem::forget(callbacks);
    }
}

fn setup_driver(
    driver: &DriverInfo,
    slot: usize,
    want_rate: u32,
    want_channels: u16,
) -> anyhow::Result<(AsioCom, Vec<AsioBufferInfo>, Box<AsioCallbacks>, Negotiated, Vec<SampleFormat>)> {
    let asio = AsioCom::create(&driver.clsid)?;
    if !asio.init(owner_hwnd()) {
        let msg = asio.error_message();
        anyhow::bail!(
            "couldn't initialize {} ({})",
            driver.name,
            if msg.is_empty() { "driver refused init" } else { &msg }
        );
    }

    let (_, out_channels) = asio
        .get_channels()
        .map_err(|e| anyhow::anyhow!("ASIO getChannels failed ({e})"))?;
    if out_channels <= 0 {
        anyhow::bail!("{} has no output channels", driver.name);
    }
    let channels = (want_channels as i32).clamp(1, out_channels).min(8) as u16;

    // Try track's native sample rate first, then fall back gracefully.
    let mut active_rate = None;
    for candidate in pcm::fallback_rates(want_rate.max(8_000)) {
        if asio.can_sample_rate(candidate as f64) {
            let err = asio.set_sample_rate(candidate as f64);
            if is_asio_ok(err) {
                active_rate = Some(candidate);
                break;
            }
        }
    }
    let rate = match active_rate {
        Some(r) => asio.get_sample_rate().ok().map(|v| v.round() as u32).filter(|&v| v > 0).unwrap_or(r),
        None => asio
            .get_sample_rate()
            .ok()
            .map(|v| v.round() as u32)
            .filter(|&v| v > 0)
            .ok_or_else(|| anyhow::anyhow!("{} refused sample rate {want_rate} Hz", driver.name))?,
    };

    let (min_sz, max_sz, pref_sz, gran) = asio
        .get_buffer_size()
        .map_err(|e| anyhow::anyhow!("ASIO getBufferSize failed ({e})"))?;
    let primary_sz = pick_buffer_size(min_sz, max_sz, pref_sz, gran);

    let mut formats = Vec::with_capacity(channels as usize);
    let mut infos = Vec::with_capacity(channels as usize);
    for ch in 0..channels as i32 {
        let info = asio
            .get_channel_info(ch, false)
            .map_err(|e| anyhow::anyhow!("ASIO getChannelInfo failed ({e})"))?;
        let fmt = map_sample_type(info.sample_type)
            .ok_or_else(|| anyhow::anyhow!("unsupported ASIO sample format ({})", info.sample_type))?;
        formats.push(fmt);
        infos.push(AsioBufferInfo {
            is_input: 0,
            channel_num: ch,
            buffers: [ptr::null_mut(); 2],
        });
    }

    let mut callbacks = Box::new(make_callbacks(slot));

    let mut size_candidates = vec![primary_sz];
    for alt in [pref_sz, min_sz, max_sz] {
        if alt > 0 && !size_candidates.contains(&alt) {
            size_candidates.push(alt);
        }
    }
    let mut buffer_size = primary_sz;
    let mut created = false;
    let mut last_err = ASE_OK;
    for sz in size_candidates {
        for info in &mut infos {
            info.buffers = [ptr::null_mut(); 2];
        }
        let err = asio.create_buffers(&mut infos, sz, &mut callbacks);
        if is_asio_ok(err) {
            buffer_size = sz;
            created = true;
            break;
        }
        last_err = err;
    }
    if !created {
        let msg = asio.error_message();
        anyhow::bail!(
            "ASIO createBuffers failed ({last_err}): {}",
            if msg.is_empty() { "hardware busy or unavailable" } else { &msg }
        );
    }

    let out_lat_frames = asio.get_latencies().map(|(_, o)| o.max(0) as u32).unwrap_or(buffer_size as u32);
    let buffer_ms = (buffer_size as u64 * 1000 / rate.max(1) as u64) as u32;
    let latency_ms = (out_lat_frames as u64 * 1000 / rate.max(1) as u64) as u32;
    let min_precision_bits = formats.iter().map(|f| f.precision_bits()).min().unwrap_or(0);
    let negotiated = Negotiated {
        device_id: driver.id.clone(),
        device_name: driver.name.clone(),
        rate,
        channels,
        format: formats[0],
        min_precision_bits,
        buffer_frames: buffer_size as usize,
        latency_ms: latency_ms.max(buffer_ms),
        ring_ms: pcm::ring_latency_ms(rate, buffer_size as usize),
    };

    Ok((asio, infos, callbacks, negotiated, formats))
}

/// Opens the driver's native ASIO Control Panel when no ASIO stream is currently open.
pub fn open_control_panel_offline(preferred: Option<&str>) -> anyhow::Result<()> {
    let driver = find_driver(preferred)?;
    std::thread::Builder::new()
        .name("asio-panel".into())
        .spawn(move || {
            let _com = ComStaGuard::init();
            let Ok(asio) = AsioCom::create(&driver.clsid) else { return };
            if !asio.init(owner_hwnd()) {
                return;
            }
            let _ = asio.control_panel();
            // Pump messages briefly for drivers that spawn a modeless child window.
            let until = Instant::now() + Duration::from_secs(10);
            let mut msg = MSG::default();
            while Instant::now() < until {
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })?;
    Ok(())
}

fn pick_buffer_size(min_sz: i32, max_sz: i32, pref_sz: i32, gran: i32) -> i32 {
    let lo = min_sz.max(16);
    let hi = max_sz.max(lo);
    if pref_sz >= lo && pref_sz <= hi {
        return pref_sz;
    }
    let target = 512.clamp(lo, hi);
    if gran == -1 {
        let mut p = 1i32;
        while p < target && p.saturating_mul(2) <= hi {
            p *= 2;
        }
        if p < lo {
            p = (lo as u32).next_power_of_two().min(hi as u32) as i32;
        }
        return p.clamp(lo, hi);
    }
    let step = gran.max(1);
    let k = (target - lo) / step;
    (lo + k * step).clamp(lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_size_picker_respects_driver_limits_and_granularity() {
        // Normal preferred size inside range is honored verbatim.
        assert_eq!(pick_buffer_size(64, 2048, 256, 64), 256);
        // Zero preference with power-of-two granularity selects clean 512.
        assert_eq!(pick_buffer_size(64, 2048, 0, -1), 512);
        // Fixed small buffer size below 32 must stay within max_sz.
        assert_eq!(pick_buffer_size(16, 16, 16, 0), 16);
        // Linear granularity aligns steps starting at min_sz.
        assert_eq!(pick_buffer_size(96, 4096, 0, 16), 512);
        assert_eq!(pick_buffer_size(512, 2048, 128, 256), 512);
    }

    #[test]
    fn sample_types_and_asio_messages_cover_standard_drivers() {
        assert_eq!(map_sample_type(16), Some(SampleFormat::I16));
        assert_eq!(map_sample_type(18), Some(SampleFormat::I32));
        assert_eq!(map_sample_type(27), Some(SampleFormat::I32Lsb24));
        assert_eq!(map_sample_type(3), Some(SampleFormat::F32Be));
        assert_eq!(map_sample_type(99), None);

        unsafe {
            assert_eq!(cb_asio_message::<0>(K_SELECTOR_SUPPORTED, K_BUFFER_SIZE_CHANGE, ptr::null_mut(), ptr::null_mut()), 1);
            assert_eq!(cb_asio_message::<0>(K_ENGINE_VERSION, 0, ptr::null_mut(), ptr::null_mut()), 2);
            assert_eq!(cb_asio_message::<0>(K_SUPPORTS_TIME_INFO, 0, ptr::null_mut(), ptr::null_mut()), 1);
        }
    }
}
