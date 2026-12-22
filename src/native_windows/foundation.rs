//! Media Foundation objects stay in one MTA worker, including teardown.
use super::{Control, Route, Source, bed, route::{self, Format}};
use anyhow::{Context, Result, ensure};
use std::sync::{LazyLock, Mutex, OnceLock};
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::core::{BOOL, GUID, HSTRING, Interface, PCWSTR, w};
use windows::Win32::Media::Audio::{IAudioClient, IMMDeviceEnumerator, ISpatialAudioClient,
    ISpatialAudioObjectRenderStreamForMetadata, MMDeviceEnumerator};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateGuid, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize, StructuredStorage::PROPVARIANT};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Variant::{VT_CLSID, VT_I8};
use windows::Win32::UI::Shell::SHCreateMemStream;

// Keep these system modules loaded for the lifetime of the delay imports.
static AVAILABLE: LazyLock<bool> = LazyLock::new(|| unsafe {
    [w!("mfplat.dll"), w!("mf.dll")].iter().all(|dll| LoadLibraryExW(*dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32).is_ok())
});

const MAX_DECODERS: usize = 8;
const MAX_OBJECT_CANDIDATES: usize = 6;
const MAX_OUTPUT_TYPES: u32 = 64;
const MAX_ATTEMPTS: usize = MAX_OBJECT_CANDIDATES + 2;
const PCM_MASK_51: u32 = 0x3F;

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}

struct Runtime;
impl Drop for Runtime {
    fn drop(&mut self) { unsafe { let _ = MFShutdown(); } }
}

static DOLBY_DECODERS: OnceLock<bool> = OnceLock::new();

// Endpoint probes run on every format change, while the installed decoder set is
// fixed for the process lifetime, so a failed probe is cached too.
pub(super) fn dolby_decoders_available() -> bool {
    *DOLBY_DECODERS.get_or_init(|| unsafe {
        if !*AVAILABLE { return false; }
        // Endpoint probing may have initialized COM already; only balance the
        // reference count this call actually added.
        let _com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok().then(|| Apartment);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            return false;
        }
        let _runtime = Runtime;
        let filter = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_Dolby_DDPlus };
        let mut array = std::ptr::null_mut();
        let mut count = 0u32;
        let result = MFTEnumEx(MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&filter), None, &mut array, &mut count);
        if let Err(e) = result {
            log::debug!("Dolby: DD+ decoder enumeration unavailable: {e}");
            return false;
        }
        if array.is_null() {
            log::debug!("Dolby: no DD+ decoder MFTs available");
            return false;
        }
        // Move each returned reference before freeing the COM array, the same
        // ownership transfer object_candidates relies on.
        let activations: Vec<IMFActivate> = std::slice::from_raw_parts_mut(array, count as usize)
            .iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(array.cast()));
        log::debug!("Dolby: {} DD+ decoder MFT(s) available", activations.len());
        !activations.is_empty()
    })
}

struct Endpoint {
    id: HSTRING,
    winrt_id: HSTRING,
    speakers: u16,
    capacity: u32,
    spatial: Option<ISpatialAudioClient>,
}

impl Endpoint {
    fn open(id: &str) -> Result<Self> {
        let winrt_id = HSTRING::from(crate::audio::winrt_device_id(id));
        let id = HSTRING::from(id);
        unsafe {
            let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = list.GetDevice(&id)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            ensure!(!mix.is_null(), "missing device format");
            let speakers = (*mix).nChannels;
            CoTaskMemFree(Some(mix.cast()));
            let spatial = device.Activate::<ISpatialAudioClient>(CLSCTX_ALL, None).ok();
            let capacity = spatial.as_ref().and_then(|s| s.GetMaxDynamicObjectCount().ok()).unwrap_or(0);
            ensure!(speakers >= 6 || capacity > 0, "stereo endpoint");
            Ok(Self { id, winrt_id, speakers, capacity, spatial })
        }
    }

    // The active spatial engine is asked about the decoder's metadata format
    // with the metadata render-stream interface IID and a VT_CLSID auxiliary
    // PROPVARIANT. The format GUID is not a stream interface UUID.
    fn accepts_metadata(&self, metadata: &GUID) -> bool {
        if *metadata == GUID::zeroed() || self.capacity == 0 { return false; }
        let Some(spatial) = &self.spatial else { return true };
        // The caller's GUID is borrowed. PROPVARIANT's Drop runs
        // PropVariantClear, which would CoTaskMemFree a VT_CLSID pointer; keep
        // this borrowed probe out of Drop because it owns no allocation.
        let mut aux = std::mem::ManuallyDrop::new(PROPVARIANT::default());
        let code = unsafe {
            {
                let inner = &mut *(*aux).Anonymous.Anonymous;
                inner.vt = VT_CLSID;
                inner.Anonymous.puuid = metadata as *const GUID as *mut GUID;
            }
            match spatial.IsSpatialAudioStreamAvailable(
                &<ISpatialAudioObjectRenderStreamForMetadata as Interface>::IID,
                Some(&*aux as *const PROPVARIANT),
            ) {
                Ok(()) => 0,
                Err(e) => e.code().0,
            }
        };
        // An unavailable probe keeps explicit metadata candidates eligible
        // so working MF object renderers are not disabled.
        route::metadata_probe(code).unwrap_or(true)
    }
}

fn metadata_format(ty: &IMFMediaType) -> Option<GUID> {
    unsafe {
        ty.GetGUID(&MF_MT_SPATIAL_AUDIO_OBJECT_METADATA_FORMAT_ID).ok().filter(|id| *id != GUID::zeroed())
    }
}

fn format(ty: &IMFMediaType) -> Result<Format> {
    unsafe {
        let subtype = ty.GetGUID(&MF_MT_SUBTYPE)?;
        if subtype == MFAudioFormat_Float_SpatialObjects {
            Ok(Format::Spatial {
                objects: ty.GetUINT32(&MF_MT_SPATIAL_AUDIO_MAX_DYNAMIC_OBJECTS)?,
                metadata: metadata_format(ty).is_some(),
            })
        } else {
            ensure!(subtype == MFAudioFormat_Float || subtype == MFAudioFormat_PCM, "unknown renderer format");
            let mask = ty.GetUINT32(&MF_MT_AUDIO_CHANNEL_MASK).ok();
            let channels = ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?;
            Ok(Format::Pcm { channels, mask })
        }
    }
}

// Installed decoders may be asynchronous MFTs: unlock their attribute store
// before format negotiation, as the Media Foundation pipeline does. Some
// decoders only expose their metadata outputs when given the endpoint before
// the input type is set; keep that a best-effort hint because legacy
// transforms may have no writable store, and the output checks still decide
// whether metadata is usable.
fn configure_decoder(decoder: &IMFTransform, endpoint: &Endpoint) -> Result<()> {
    unsafe {
        let Ok(attrs) = decoder.GetAttributes() else { return Ok(()) };
        if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).context("unlock asynchronous decoder")?;
        }
        let _ = attrs.SetString(&MFT_AUDIO_DECODER_AUDIO_ENDPOINT_ID, &endpoint.winrt_id);
    }
    Ok(())
}

struct ActivationGuard(IMFActivate);
impl Drop for ActivationGuard {
    fn drop(&mut self) { unsafe { let _ = self.0.ShutdownObject(); } }
}

#[derive(Clone)]
struct ObjectCandidate {
    activation: IMFActivate,
    metadata: GUID,
    objects: u32,
}

impl ObjectCandidate {
    unsafe fn open(&self, input: &IMFMediaType, endpoint: &Endpoint) -> Result<(IMFTransform, IMFMediaType)> {
        let decoder = self.activation.ActivateObject::<IMFTransform>().context("activate decoder")?;
        configure_decoder(&decoder, endpoint)?;
        decoder.SetInputType(0, input, 0).context("decoder rejected DD+ input")?;
        for i in 0..MAX_OUTPUT_TYPES {
            let Ok(ty) = decoder.GetOutputAvailableType(0, i) else { break };
            let Ok(fmt) = format(&ty) else { continue };
            let Format::Spatial { objects, metadata: true } = fmt else { continue };
            if objects != self.objects || metadata_format(&ty) != Some(self.metadata) { continue; }
            if !endpoint.accepts_metadata(&self.metadata) { continue; }
            if decoder.SetOutputType(0, &ty, 0).is_ok() {
                return Ok((decoder, ty));
            }
        }
        anyhow::bail!("decoder no longer offers an acceptable matching spatial output")
    }
}

// A higher-merit PCM decoder can hide an OEM decoder that preserves JOC.
// Ask each installed DD+ decoder about the actual compressed media type,
// keep only outputs whose metadata format the endpoint accepts, and bound
// both the number of decoders scanned and the candidates retained.
fn object_candidates(input: &IMFMediaType, endpoint: &Endpoint, joc: bool) -> Vec<ObjectCandidate> {
    let mut out = Vec::new();
    if !joc || endpoint.capacity == 0 { return out; }
    unsafe {
        let filter = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_Dolby_DDPlus };
        let mut array = std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnumEx(MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&filter), None, &mut array, &mut count).is_err() || array.is_null()
        {
            return out;
        }
        // Move each returned reference before freeing the COM array, including
        // candidates we won't need after the cap is reached.
        let activations: Vec<IMFActivate> = std::slice::from_raw_parts_mut(array, count as usize)
            .iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(array.cast()));
        for activation in activations.into_iter().take(MAX_DECODERS) {
            if out.len() >= MAX_OBJECT_CANDIDATES { break; }
            let guard = ActivationGuard(activation.clone());
            let Ok(decoder) = activation.ActivateObject::<IMFTransform>() else { continue };
            if configure_decoder(&decoder, endpoint).is_err() || decoder.SetInputType(0, input, 0).is_err() { continue; }
            let mut seen: Vec<GUID> = Vec::new();
            for i in 0..MAX_OUTPUT_TYPES {
                if out.len() >= MAX_OBJECT_CANDIDATES { break; }
                let Ok(ty) = decoder.GetOutputAvailableType(0, i) else { break };
                let Ok(fmt) = format(&ty) else { continue };
                if route::select(joc, fmt, endpoint.speakers, endpoint.capacity) != Some(Route::Objects) { continue; }
                let Format::Spatial { objects, metadata: true } = fmt else { continue };
                let Some(metadata) = metadata_format(&ty) else { continue };
                if seen.contains(&metadata) || !endpoint.accepts_metadata(&metadata) { continue; }
                seen.push(metadata);
                out.push(ObjectCandidate { activation: activation.clone(), metadata, objects });
            }
            drop(decoder);
            drop(guard);
        }
    }
    out
}

struct SourceGuard(Option<IMFMediaSource>);
impl Drop for SourceGuard {
    fn drop(&mut self) {
        if let Some(source) = &self.0 { unsafe { let _ = source.Shutdown(); } }
    }
}

struct SourceMedia {
    source: IMFMediaSource,
    pd: IMFPresentationDescriptor,
    sd: IMFStreamDescriptor,
    input: IMFMediaType,
}

unsafe fn stream_type(sd: &IMFStreamDescriptor) -> Result<IMFMediaType> {
    let handler = sd.GetMediaTypeHandler().context("stream media type handler")?;
    match handler.GetCurrentMediaType() {
        Ok(ty) => Ok(ty),
        Err(_) => {
            // Some handlers, including WAVE, report no current type until one
            // is selected; fall back to the first declared type.
            let ty = handler.GetMediaTypeByIndex(0).context("source has no audio media type")?;
            handler.SetCurrentMediaType(&ty).context("cannot select source media type")?;
            Ok(ty)
        }
    }
}

unsafe fn open_media_source(bytes: &[u8], name: PCWSTR)
    -> Result<(IMFMediaSource, IMFPresentationDescriptor, IMFStreamDescriptor, IMFMediaType)>
{
    let memory = SHCreateMemStream(Some(bytes)).context("memory stream")?;
    let stream = MFCreateMFByteStreamOnStream(&memory).context("byte stream")?;
    let mut kind = MF_OBJECT_INVALID;
    let mut object = None;
    MFCreateSourceResolver()?.CreateObjectFromByteStream(&stream, name,
        MF_RESOLUTION_MEDIASOURCE.0 as u32, None, &mut kind, &mut object).context("open media source")?;
    let source: IMFMediaSource = object.context("media source")?.cast().context("media source interface")?;
    let mut guard = SourceGuard(Some(source.clone()));
    let built = (|| -> Result<(IMFPresentationDescriptor, IMFStreamDescriptor, IMFMediaType)> {
        let pd = source.CreatePresentationDescriptor().context("presentation descriptor")?;
        ensure!(pd.GetStreamDescriptorCount().context("stream count")? == 1, "expected one audio track");
        let mut selected = BOOL::default();
        let mut descriptor = None;
        pd.GetStreamDescriptorByIndex(0, &mut selected, &mut descriptor).context("stream descriptor")?;
        ensure!(selected.as_bool(), "audio stream not selected");
        let sd = descriptor.context("missing stream")?;
        let input = stream_type(&sd)?;
        Ok((pd, sd, input))
    })();
    match built {
        Ok((pd, sd, input)) => {
            guard.0 = None;
            Ok((source, pd, sd, input))
        }
        Err(e) => Err(e),
    }
}

fn song_input_type(song: &Source) -> Result<IMFMediaType> {
    unsafe {
        let (source, pd, sd, input) = open_media_source(&song.file, w!("song.mp4"))?;
        drop((pd, sd));
        let _guard = SourceGuard(Some(source));
        let codec = input.GetGUID(&MF_MT_SUBTYPE).context("source subtype")?;
        ensure!(codec == MFAudioFormat_Dolby_DDPlus || codec == MFAudioFormat_Dolby_AC3, "not a Dolby audio track");
        Ok(input)
    }
}

fn pcm_type() -> Result<IMFMediaType> {
    unsafe {
        let ty = MFCreateMediaType().context("PCM media type")?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(bed::CHANNELS))?;
        ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, bed::SAMPLE_RATE)?;
        ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        ty.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, u32::from(bed::CHANNELS) * 2)?;
        ty.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bed::SAMPLE_RATE * u32::from(bed::CHANNELS) * 2)?;
        ty.SetUINT32(&MF_MT_AUDIO_CHANNEL_MASK, PCM_MASK_51)?;
        ty.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        Ok(ty)
    }
}

fn is_pcm_bed(ty: &IMFMediaType) -> bool {
    unsafe {
        ty.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFAudioFormat_PCM)
            && ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok() == Some(u32::from(bed::CHANNELS))
            && ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok() == Some(bed::SAMPLE_RATE)
            && ty.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).ok() == Some(16)
    }
}

struct Pipeline {
    session: IMFMediaSession,
    source: Option<IMFMediaSource>,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        unsafe {
            let _ = self.session.Stop();
            if self.session.Close().is_ok() {
                let _ = self.wait(MESessionClosed, Duration::from_millis(500));
            }
            let _ = self.session.Shutdown();
            if let Some(source) = &self.source { let _ = source.Shutdown(); }
        }
    }
}

impl Pipeline {
    fn open_graph(
        bytes: &[u8],
        name: PCWSTR,
        endpoint: &Endpoint,
        connect: impl FnOnce(&SourceMedia, &IMFTopologyNode, &IMFTopologyNode, &IMFTopology) -> Result<()>,
    ) -> Result<Self> {
        unsafe {
            let mut p = Self { session: MFCreateMediaSession(None).context("media session")?, source: None };
            let (source, pd, sd, input) = open_media_source(bytes, name)?;
            let media = SourceMedia { source, pd, sd, input };
            p.source = Some(media.source.clone());
            let graph = MFCreateTopology().context("topology")?;
            let src = MFCreateTopologyNode(MF_TOPOLOGY_SOURCESTREAM_NODE).context("source node")?;
            src.SetUnknown(&MF_TOPONODE_SOURCE, &media.source)?;
            src.SetUnknown(&MF_TOPONODE_PRESENTATION_DESCRIPTOR, &media.pd)?;
            src.SetUnknown(&MF_TOPONODE_STREAM_DESCRIPTOR, &media.sd)?;
            graph.AddNode(&src)?;

            let renderer = MFCreateAudioRendererActivate().context("audio renderer activation")?;
            renderer.SetString(&MF_AUDIO_RENDERER_ATTRIBUTE_ENDPOINT_ID, &endpoint.id)?;
            renderer.SetGUID(&MF_AUDIO_RENDERER_ATTRIBUTE_SESSION_ID, &CoCreateGuid()?)?;
            renderer.SetUINT32(&MF_AUDIO_RENDERER_ATTRIBUTE_FLAGS, MF_AUDIO_RENDERER_ATTRIBUTE_FLAGS_NOPERSIST)?;
            let dst = MFCreateTopologyNode(MF_TOPOLOGY_OUTPUT_NODE).context("output node")?;
            dst.SetObject(&renderer)?;
            dst.SetUINT32(&MF_TOPONODE_STREAMID, 0)?;
            dst.SetUINT32(&MF_TOPONODE_NOSHUTDOWN_ON_REMOVE, 0)?;
            graph.AddNode(&dst)?;

            connect(&media, &src, &dst, &graph)?;
            p.session.SetTopology(0, &graph).context("set topology")?;
            p.wait(MESessionTopologyStatus, Duration::from_secs(6)).context("topology not ready")?;
            Ok(p)
        }
    }

    fn open_song(song: &Source, endpoint: &Endpoint, object: Option<(&IMFTransform, &IMFMediaType)>) -> Result<Self> {
        Self::open_graph(&song.file, w!("song.mp4"), endpoint,
            |media: &SourceMedia, src: &IMFTopologyNode, dst: &IMFTopologyNode, graph: &IMFTopology| -> Result<()> {
                unsafe {
                    let codec = media.input.GetGUID(&MF_MT_SUBTYPE).context("source subtype")?;
                    ensure!(codec == MFAudioFormat_Dolby_DDPlus || codec == MFAudioFormat_Dolby_AC3,
                        "not a Dolby audio track");
                    if let Some((decoder, ty)) = object {
                        let transform = MFCreateTopologyNode(MF_TOPOLOGY_TRANSFORM_NODE).context("transform node")?;
                        transform.SetObject(decoder).context("bind decoder")?;
                        transform.SetUINT32(&MF_TOPONODE_DECODER, 1)?;
                        transform.SetOutputPrefType(0, ty)?;
                        dst.SetInputPrefType(0, ty)?;
                        graph.AddNode(&transform)?;
                        src.ConnectOutput(0, &transform, 0).context("connect source to decoder")?;
                        transform.ConnectOutput(0, dst, 0).context("connect decoder to renderer")?;
                    } else {
                        src.ConnectOutput(0, dst, 0).context("connect source to renderer")?;
                    }
                    Ok(())
                }
            })
    }

    // Explicit 5.1 PCM WAVE graph on the same renderer and media session path.
    fn open_bed(wave: &[u8], endpoint: &Endpoint) -> Result<Self> {
        Self::open_graph(wave, w!("wave.wav"), endpoint,
            |media: &SourceMedia, src: &IMFTopologyNode, dst: &IMFTopologyNode, _graph: &IMFTopology| -> Result<()> {
                unsafe {
                    let pcm = pcm_type()?;
                    ensure!(is_pcm_bed(&media.input), "unexpected PCM bed source format");
                    ensure!(route::select(false, format(&pcm)?, endpoint.speakers, endpoint.capacity) == Some(Route::Surround51),
                        "renderer cannot take 5.1 PCM bed");
                    src.SetOutputPrefType(0, &pcm)?;
                    dst.SetInputPrefType(0, &pcm)?;
                    src.ConnectOutput(0, dst, 0).context("connect PCM bed to renderer")?;
                    Ok(())
                }
            })
    }

    fn event(&self) -> Result<Option<MF_EVENT_TYPE>> {
        unsafe {
            let event = match self.session.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(None),
                other => other?,
            };
            event.GetStatus()?.ok()?;
            let ty = MF_EVENT_TYPE(event.GetType()? as i32);
            ensure!(ty != MEError, "Media Foundation error event");
            if ty == MESessionTopologyStatus && event.GetUINT32(&MF_EVENT_TOPOLOGY_STATUS)? != MF_TOPOSTATUS_READY.0 as u32 {
                return Ok(Some(MEUnknown));
            }
            Ok(Some(ty))
        }
    }

    fn wait(&self, wanted: MF_EVENT_TYPE, timeout: Duration) -> Result<()> {
        self.wait_until(wanted, timeout, || true)
    }

    fn wait_until(&self, wanted: MF_EVENT_TYPE, timeout: Duration, mut alive: impl FnMut() -> bool) -> Result<()> {
        let start = Instant::now();
        loop {
            ensure!(alive(), "renderer startup cancelled");
            ensure!(start.elapsed() < timeout, "Media Foundation event timeout: {wanted:?}");
            match self.event()? {
                Some(ev) if ev == wanted => {
                    ensure!(alive(), "renderer startup cancelled");
                    return Ok(());
                }
                Some(ev) if ev == MESessionEnded => anyhow::bail!("session ended during startup"),
                None => std::thread::sleep(Duration::from_millis(5)),
                _ => {}
            }
        }
    }

    // Mark the graph accepted under the control lock before issuing Start.
    // Cancellation publishes target=None without waiting and then watches
    // this flag until teardown; the MESessionStarted wait stays cancellable.
    fn start(&self, ms: u64, state: &Mutex<Control>) -> Result<()> {
        // Build the start position before taking the lock so the final
        // cancellation check is the last work before COM Start.
        let at = unsafe {
            let mut at = PROPVARIANT::default();
            let inner = &mut *at.Anonymous.Anonymous;
            inner.vt = VT_I8;
            inner.Anonymous.hVal = (ms as i64).saturating_mul(10_000);
            at
        };
        {
            let mut ctrl = state.lock().unwrap();
            ensure!(ctrl.authorize_start(), "renderer startup cancelled");
        }
        // Cancellation can land between authorization and Start. Recheck at
        // the last point before the COM call; `graph` already holds teardown
        // open so a cancellation that raced us still waits for this graph.
        ensure!(state.lock().unwrap().live(), "renderer startup cancelled");
        unsafe { self.session.Start(&GUID::zeroed(), &at)?; }
        self.wait_until(MESessionStarted, Duration::from_secs(4), || {
            state.lock().unwrap().live()
        })
    }

    fn route(&self, joc: bool, endpoint: &Endpoint) -> Result<Route> {
        unsafe {
            let graph = self.session.GetFullTopology(MFSESSION_GETFULLTOPOLOGY_CURRENT.0 as u32, 0)?;
            for i in 0..graph.GetNodeCount()? {
                let node = graph.GetNode(i)?;
                if node.GetNodeType()? == MF_TOPOLOGY_OUTPUT_NODE {
                    let sink: IMFStreamSink = node.GetObject()?.cast()?;
                    let input = sink.GetMediaTypeHandler()?.GetCurrentMediaType()?;
                    let selected = route::select(joc, format(&input)?, endpoint.speakers, endpoint.capacity);
                    // The default graph can insert a spatial decoder on its own;
                    // verify its running metadata against the endpoint too.
                    let accepted = metadata_format(&input).is_some_and(|id| endpoint.accepts_metadata(&id));
                    return route::verify_objects(selected, accepted)
                        .context("no usable spatial or surround renderer input");
                }
            }
            anyhow::bail!("no audio renderer")
        }
    }
}

// The session's policy volume is tied to our fresh NOPERSIST GUID and is
// independent of renderer channel count, which can change from 1 spatial
// channel to 8 PCM channels after startup. Stream gain vectors can reset to
// unity during that renegotiation, so there is no stream-volume fallback:
// without a verified session mute the mixer keeps playing.
struct Volume(IMFSimpleAudioVolume);

impl Volume {
    fn muted(session: &IMFMediaSession) -> Result<Self> {
        unsafe {
            let service: IMFGetService = session.cast().context("session volume service")?;
            let vol: IMFSimpleAudioVolume = service.GetService(&MR_POLICY_VOLUME_SERVICE)
                .context("session volume service unavailable")?;
            vol.SetMasterVolume(0.0).context("cannot mute session")?;
            ensure!(vol.GetMasterVolume().context("cannot verify session mute")? == 0.0, "session mute failed");
            Ok(Self(vol))
        }
    }

    fn set(&mut self, value: f32) -> Result<()> {
        unsafe { self.0.SetMasterVolume(value)? };
        Ok(())
    }

    fn verify_muted(&mut self) -> Result<()> {
        unsafe {
            ensure!(self.0.GetMasterVolume()? == 0.0, "session mute lost");
        }
        Ok(())
    }

    #[cfg(test)]
    fn read(&mut self) -> Result<f32> {
        Ok(unsafe { self.0.GetMasterVolume()? })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Object(usize),
    Default,
    Bed,
}

impl Stage {
    fn label(self, objects: usize) -> String {
        match self {
            Self::Object(i) => format!("spatial candidate {}/{}", i + 1, objects.max(1)),
            Self::Default => "default decoder graph".into(),
            Self::Bed => "5.1 PCM bed".into(),
        }
    }
}

fn plan(candidates: usize, force_bed: bool) -> Vec<Stage> {
    if force_bed { return vec![Stage::Bed]; }
    let mut stages: Vec<Stage> = (0..candidates.min(MAX_OBJECT_CANDIDATES)).map(Stage::Object).collect();
    stages.push(Stage::Default);
    stages.push(Stage::Bed);
    stages
}

fn may_start(state: &Mutex<Control>) -> bool {
    let ctrl = state.lock().unwrap();
    ctrl.target.is_some() && !ctrl.started && ctrl.draining.is_none()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteExpectation {
    Object,
    Song { joc: bool },
    Bed,
}

impl RouteExpectation {
    fn joc(self) -> bool {
        matches!(self, Self::Object | Self::Song { joc: true })
    }

    fn accepts(self, route: Route) -> bool {
        match self {
            // An explicit decoder candidate must actually run as objects; a
            // PCM result advances to the next candidate before default/bed.
            Self::Object => route == Route::Objects,
            // A JOC source's default graph may render objects or its 5.1 PCM
            // bed, never a 7.1 renegotiation. Plain 5.1 DD+ can negotiate
            // verified 7.1 PCM on a spatial endpoint.
            Self::Song { joc: true } => matches!(route, Route::Objects | Route::Surround51),
            Self::Song { joc: false } => matches!(route,
                Route::Surround51 | Route::Surround71 | Route::Channels(6 | 8)),
            Self::Bed => route == Route::Surround51,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Object => "Atmos objects",
            Self::Song { joc: true } => "Atmos objects or 5.1 PCM",
            Self::Song { joc: false } => "5.1/7.1 PCM",
            Self::Bed => "5.1 PCM bed",
        }
    }
}

// Only pre-takeover failures may advance to another stage. A cancelled,
// draining or already audible renderer is never retried.
fn run_stages(stages: &[Stage], state: &Mutex<Control>, mut attempt: impl FnMut(Stage) -> Result<()>) -> Result<()> {
    let objects = stages.iter().filter(|s| matches!(s, Stage::Object(_))).count();
    let stages = &stages[..stages.len().min(MAX_ATTEMPTS)];
    let mut last = None;
    for (index, &stage) in stages.iter().enumerate() {
        if !may_start(state) {
            return Err(last.unwrap_or_else(|| anyhow::anyhow!("renderer startup cancelled")));
        }
        let label = stage.label(objects);
        match attempt(stage) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let detail = format!("{e:#}");
                let e = e.context(label.clone());
                if !may_start(state) { return Err(e); }
                match stages.get(index + 1) {
                    Some(next) => {
                        log::info!("Dolby: {label} failed ({detail}); trying {}", next.label(objects));
                        last = Some(e);
                    }
                    None => {
                        log::info!("Dolby: {label} failed ({detail})");
                        return Err(e);
                    }
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no renderer stage available")))
}

fn run_song_attempt(
    song: &Source,
    endpoint: &Endpoint,
    state: &Mutex<Control>,
    label: &str,
    expect: RouteExpectation,
    open: impl FnOnce() -> Result<Pipeline>,
) -> Result<()> {
    let pipeline = open().with_context(|| format!("{label} open"))?;
    let mut gain = Volume::muted(&pipeline.session).with_context(|| format!("{label} mute"))?;
    let result = follow(&pipeline, endpoint, song, state, &mut gain, label, expect);
    // Stop and shut the graph down before clearing the source claim: even a
    // verified muted explicit spatial-object renderer can leak audio.
    let _ = gain.set(0.0);
    drop(gain);
    drop(pipeline);
    let mut control = state.lock().unwrap();
    control.graph = false;
    control.release(song);
    result
}

fn attempt_bed(song: &Source, endpoint: &Endpoint, state: &Mutex<Control>, label: &str) -> Result<()> {
    let wave = match bed::wave(&song.file, || !may_start(state)) {
        Ok(wave) => wave,
        Err(_) if !may_start(state) => return Ok(()),
        Err(e) => return Err(e).context("decode PCM bed"),
    };
    if !may_start(state) { return Ok(()); }
    log::debug!("Dolby: PCM bed decoded ({} bytes)", wave.len());
    // Moving the WAV into the FnOnce lets it drop right after the source has
    // copied it into its own memory stream, before playback starts.
    run_song_attempt(song, endpoint, state, label, RouteExpectation::Bed, move || {
        Pipeline::open_bed(&wave, endpoint)
    })
}

fn start_renderer(song: &Source, endpoint: &Endpoint, state: &Mutex<Control>) -> Result<()> {
    #[cfg(test)]
    let force_bed = song.force_bed.load(Ordering::Acquire);
    #[cfg(not(test))]
    let force_bed = false;

    let (candidates, input) = if force_bed || !song.joc || endpoint.capacity == 0 {
        (Vec::new(), None)
    } else {
        match song_input_type(song) {
            Ok(input) => {
                let candidates = object_candidates(&input, endpoint, true);
                (candidates, Some(input))
            }
            Err(e) => {
                log::debug!("Dolby: spatial decoder scan skipped ({e:#})");
                (Vec::new(), None)
            }
        }
    };
    let total = candidates.len();
    let stages = plan(total, force_bed);
    if force_bed { log::info!("Dolby: PCM bed fallback forced by test hook"); }
    run_stages(&stages, state, |stage| match stage {
        Stage::Object(i) => {
            let candidate = candidates.get(i).context("missing spatial candidate")?;
            let input = input.as_ref().context("missing MP4 track type")?;
            let _guard = ActivationGuard(candidate.activation.clone());
            run_song_attempt(song, endpoint, state, &stage.label(total), RouteExpectation::Object, || unsafe {
                let (decoder, ty) = candidate.open(input, endpoint)?;
                Pipeline::open_song(song, endpoint, Some((&decoder, &ty)))
            })
        }
        Stage::Default => run_song_attempt(song, endpoint, state, &stage.label(total), RouteExpectation::Song { joc: song.joc },
            || Pipeline::open_song(song, endpoint, None)),
        Stage::Bed => attempt_bed(song, endpoint, state, &stage.label(total)),
    })
}

pub(super) fn play(song: &Source, id: &str, state: &Mutex<Control>) -> Result<()> {
    ensure!(*AVAILABLE, "Media Feature Pack unavailable");
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _com = Apartment;
    let endpoint = Endpoint::open(id)?;
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    let _runtime = Runtime;
    start_renderer(song, &endpoint, state)
}

fn follow(
    pipeline: &Pipeline,
    endpoint: &Endpoint,
    song: &Source,
    state: &Mutex<Control>,
    gain: &mut Volume,
    label: &str,
    expect: RouteExpectation,
) -> Result<()> {
    let Some(first) = state.lock().unwrap().target else { return Ok(()) };
    let joc = expect.joc();
    let mut seek = first.ms + 45;
    pipeline.start(seek, state)?;
    // Reassert and read back mute immediately after Start before inspecting
    // the running format (for example spatial 1ch -> PCM 8ch).
    gain.set(0.0)?;
    gain.verify_muted()?;
    ensure!(state.lock().unwrap().target.is_some(), "renderer startup cancelled");
    let route = pipeline.route(joc, endpoint)?;
    ensure!(expect.accepts(route), "unexpected renderer route {route:?}, wanted {}", expect.description());
    #[cfg(test)]
    song.applied_gain.store(gain.read()?.to_bits(), Ordering::Release);
    let clock: IMFPresentationClock = unsafe { pipeline.session.GetClock()?.cast()? };
    let mut check = Instant::now();
    let mut last_tick = check;
    let mut last_ms = seek;
    let mut applied = 0.0;
    let mut retries = 0;
    let mut takeover = None;
    loop {
        while let Some(event) = pipeline.event()? {
            if event == MESessionEnded {
                ensure!(takeover.is_some(), "session ended before takeover");
                return Ok(());
            }
        }
        let (target, draining) = {
            let ctrl = state.lock().unwrap();
            (ctrl.target, ctrl.draining)
        };
        let Some(target) = target else { break };
        if let Some(started) = draining {
            // The mixer has stopped advancing. Only the renderer's end event
            // means its last samples have finished; its clock can reset to zero.
            ensure!(started.elapsed() < super::DRAIN_TIMEOUT, "renderer stalled while draining");
            if target.volume < applied {
                gain.set(target.volume)?;
                applied = target.volume;
            }
            std::thread::park_timeout(Duration::from_millis(12));
            continue;
        }
        ensure!(target.changed.elapsed() < Duration::from_millis(300), "mixer stopped");
        let ms = unsafe { clock.GetTime()? }.max(0) as u64 / 10_000;
        if ms != last_ms {
            last_ms = ms;
            last_tick = Instant::now();
        }
        ensure!(last_tick.elapsed() < Duration::from_millis(250), "renderer stalled");
        // A plain DD+ graph can renegotiate from spatial-1ch readiness to
        // 8-channel PCM when it starts. Recheck the running format before
        // takeover so mute is never lifted during that change.
        if takeover.is_none() || check.elapsed() > Duration::from_secs(1) {
            let live = pipeline.route(joc, endpoint)?;
            ensure!(expect.accepts(live) && live == route, "renderer format changed to {live:?}");
            check = Instant::now();
        }
        let drift = ms.abs_diff(target.ms);
        if ms > seek + 15 && target.ms > first.ms && drift < if takeover.is_some() { 140 } else { 95 } {
            if takeover.is_none() { gain.verify_muted()?; }
            let mut ctrl = state.lock().unwrap();
            let Some(latest) = ctrl.target else { break };
            if ctrl.draining.is_some() { continue; }
            if takeover.is_none() {
                if !ctrl.claim(song, route) {
                    drop(ctrl);
                    std::thread::park_timeout(Duration::from_millis(12));
                    continue;
                }
                log::info!("Dolby: running renderer {route:?}, clock={ms} ms, transport={} ms ({label})", target.ms);
                takeover = Some(Instant::now());
            }
            // Let queued stereo drain before lifting the renderer mute, and
            // only unmute after the running format still matches what we saw.
            drop(ctrl);
            if takeover.is_some_and(|started| started.elapsed() >= Duration::from_millis(45)) && applied != latest.volume {
                let live = pipeline.route(joc, endpoint)?;
                ensure!(expect.accepts(live) && live == route, "renderer format changed before unmute");
                // Recheck control immediately before raising; cancellation
                // publishes target=None and waits for this graph to stop.
                let ctrl = state.lock().unwrap();
                if ctrl.draining.is_some() { continue; }
                let Some(current) = ctrl.target else { break };
                let volume = current.volume;
                let allowed = ctrl.live();
                drop(ctrl);
                if applied != volume && allowed {
                    gain.set(volume)?;
                    applied = volume;
                    // The lock cannot be held across COM. If cancellation landed
                    // while gain was being raised, re-mute immediately and do not
                    // leave a positive applied gain behind.
                    let cancelled = state.lock().unwrap().target.is_none();
                    if cancelled {
                        gain.set(0.0)?;
                        applied = 0.0;
                        #[cfg(test)]
                        song.applied_gain.store(gain.read()?.to_bits(), Ordering::Release);
                        break;
                    }
                    #[cfg(test)]
                    song.applied_gain.store(gain.read()?.to_bits(), Ordering::Release);
                }
            }
        } else if drift >= 140 || takeover.is_some() || (drift >= 95 && ms > seek + 180) {
            if state.lock().unwrap().draining.is_some() { continue; }
            if route == Route::Objects {
                // A muted spatial-object restart can still leak audio, and
                // holding the claim through a failed restart would hide the
                // stereo fallback. Retire the graph before yielding instead.
                anyhow::bail!("spatial object renderer lost sync");
            }
            gain.set(0.0)?;
            let mut ctrl = state.lock().unwrap();
            if ctrl.target.is_none() { break; }
            ctrl.release(song);
            drop(ctrl);
            applied = 0.0;
            takeover = None;
            retries += 1;
            ensure!(retries <= 2, "lost sync (renderer {ms}, mixer {})", target.ms);
            seek = target.ms + 45;
            pipeline.start(seek, state)?;
            gain.verify_muted()?;
            last_tick = Instant::now();
        }
        std::thread::park_timeout(Duration::from_millis(12));
    }
    Ok(())
}

// A topology can resolve but fail at mute, Start, format verification or
// initial clock sync. The production path is tested through run_stages;
// this helper keeps the original spatial->default fallback checks.
#[cfg(test)]
fn with_decoder_fallback(spatial: bool, state: &Mutex<Control>, mut attempt: impl FnMut(bool) -> Result<()>) -> Result<()> {
    let stages: Vec<Stage> = if spatial { vec![Stage::Object(0), Stage::Default] } else { vec![Stage::Default] };
    run_stages(&stages, state, |stage| match stage {
        Stage::Object(_) => attempt(true),
        Stage::Default => attempt(false),
        Stage::Bed => anyhow::bail!("no PCM bed in this test"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Mutex<Control> {
        Mutex::new(Control::new(super::super::Transport { ms: 0, changed: Instant::now(), volume: 0.0 }))
    }

    #[test]
    fn spatial_start_failure_tries_default_decoder_once() {
        let mut attempts = Vec::new();
        with_decoder_fallback(true, &live(), |spatial| {
            attempts.push(spatial);
            ensure!(!spatial, "spatial session failed to start");
            Ok(())
        }).unwrap();
        assert_eq!(attempts, [true, false]);
    }

    #[test]
    fn no_decoder_retry_after_cancellation_or_takeover() {
        for cancel in [true, false] {
            let state = live();
            let song = Source::for_test();
            let result = with_decoder_fallback(true, &state, |spatial| {
                assert!(spatial, "unexpected second attempt");
                let mut ctrl = state.lock().unwrap();
                if cancel {
                    ctrl.target = None;
                } else {
                    assert!(ctrl.claim(&song, Route::Objects));
                    ctrl.release(&song);
                }
                anyhow::bail!("renderer stopped")
            });
            assert!(result.is_err());
        }
    }

    #[test]
    fn candidates_then_default_then_pcm_bed_in_bounded_order() {
        let stages = plan(2, false);
        assert_eq!(stages, vec![Stage::Object(0), Stage::Object(1), Stage::Default, Stage::Bed]);
        assert_eq!(plan(100, false).len(), MAX_ATTEMPTS);
        assert_eq!(&plan(100, false)[MAX_ATTEMPTS - 2..], &[Stage::Default, Stage::Bed]);
        assert_eq!(plan(3, true), vec![Stage::Bed], "forced bed skips objects and default graph");

        let state = live();
        let mut seen = Vec::new();
        run_stages(&stages, &state, |stage| {
            seen.push(stage);
            match stage {
                Stage::Bed => Ok(()),
                _ => anyhow::bail!("startup failed"),
            }
        }).unwrap();
        assert_eq!(seen, stages, "all explicit candidates and default graph failed before bed");

        let mut seen = Vec::new();
        run_stages(&stages, &state, |stage| {
            seen.push(stage);
            match stage {
                Stage::Object(1) | Stage::Bed => Ok(()),
                _ => anyhow::bail!("startup failed"),
            }
        }).unwrap();
        assert_eq!(seen, vec![Stage::Object(0), Stage::Object(1)], "successful alternate candidate stopped retries");

        let mut seen = Vec::new();
        run_stages(&stages, &state, |stage| {
            seen.push(stage);
            match stage {
                Stage::Default | Stage::Bed => Ok(()),
                _ => anyhow::bail!("startup failed"),
            }
        }).unwrap();
        assert_eq!(seen, vec![Stage::Object(0), Stage::Object(1), Stage::Default], "successful default graph skipped bed");

        let mut seen = Vec::new();
        let err = run_stages(&stages, &state, |stage| {
            seen.push(stage);
            anyhow::bail!("startup failed");
        }).unwrap_err();
        assert_eq!(seen, stages, "exhausted fallback stayed within the cap");
        assert!(format!("{err:#}").contains("5.1 PCM bed"), "final error names the failed stage: {err:#}");
    }

    #[test]
    fn zero_spatial_candidates_fallback_tries_default_then_bed_once() {
        // A 44.1 kHz spatial endpoint can have a decoder that exposes no spatial candidates.
        let stages = plan(0, false);
        assert_eq!(stages, vec![Stage::Default, Stage::Bed]);

        let state = live();
        let mut seen = Vec::new();
        run_stages(&stages, &state, |stage| {
            seen.push(stage);
            Ok(())
        }).unwrap();
        assert_eq!(seen, vec![Stage::Default], "successful default graph stopped before the bed");

        // The JOC default graph may still render its 5.1 PCM bed.
        assert!(RouteExpectation::Song { joc: true }.accepts(Route::Surround51));

        let state = live();
        let mut seen = Vec::new();
        let err = run_stages(&stages, &state, |stage| {
            seen.push(stage);
            anyhow::bail!("startup failed at {stage:?}")
        }).unwrap_err();
        assert_eq!(seen, vec![Stage::Default, Stage::Bed], "bed was tried exactly once after default failed");
        assert!(format!("{err:#}").contains("5.1 PCM bed"), "final error names the failed stage: {err:#}");
    }

    #[test]
    fn no_stage_retry_after_takeover_cancellation_or_drain() {
        let stages = plan(2, false);
        for stop_at in 0..stages.len() {
            for mode in 0..3 {
                let state = live();
                let song = Source::for_test();
                let mut seen = Vec::new();
                let result = run_stages(&stages, &state, |stage| {
                    seen.push(stage);
                    if seen.len() == stop_at + 1 {
                        let mut ctrl = state.lock().unwrap();
                        match mode {
                            0 => ctrl.target = None,
                            1 => {
                                assert!(ctrl.claim(&song, Route::Objects));
                                ctrl.release(&song);
                            }
                            _ => ctrl.draining = Some(Instant::now()),
                        }
                    }
                    anyhow::bail!("startup failed at {stage:?}")
                });
                assert!(result.is_err());
                assert_eq!(seen.len(), stop_at + 1, "retried stop_at={stop_at} mode={mode}: {seen:?}");
            }
        }
        // A cancelled session does not even start its first stage.
        let state = live();
        state.lock().unwrap().target = None;
        let mut seen = Vec::new();
        assert!(run_stages(&stages, &state, |stage| { seen.push(stage); Ok(()) }).is_err());
        assert!(seen.is_empty());
    }

    #[test]
    fn late_cancellation_after_start_authorization_prevents_retry() {
        let state = live();
        let stages = plan(0, false);
        let mut seen = Vec::new();
        let result = run_stages(&stages, &state, |stage| {
            seen.push(stage);
            let mut ctrl = state.lock().unwrap();
            assert!(ctrl.authorize_start());
            drop(ctrl);
            // Cancellation lands between authorization and the final pre-Start check.
            let mut ctrl = state.lock().unwrap();
            ctrl.target = None;
            let proceed = ctrl.live();
            ctrl.graph = false;
            drop(ctrl);
            ensure!(!proceed, "renderer startup cancelled");
            anyhow::bail!("start reached after cancellation")
        });
        assert!(result.is_err());
        assert_eq!(seen, vec![Stage::Default], "a cancelled late start must not try another stage");
    }

    #[test]
    fn stage_labels_name_the_negotiated_stage_without_endpoint_details() {
        assert_eq!(Stage::Object(0).label(2), "spatial candidate 1/2");
        assert_eq!(Stage::Object(1).label(2), "spatial candidate 2/2");
        assert_eq!(Stage::Default.label(2), "default decoder graph");
        assert_eq!(Stage::Bed.label(0), "5.1 PCM bed");
    }

    #[test]
    fn plain_tracks_and_beds_accept_only_their_expected_routes() {
        let plain = RouteExpectation::Song { joc: false };
        // A plain 5.1 DD+ default graph can renegotiate to verified 7.1 PCM on
        // a spatial endpoint; generic multichannel PCM is also acceptable.
        assert!(plain.accepts(Route::Surround51) && plain.accepts(Route::Surround71));
        assert!(plain.accepts(Route::Channels(6)) && plain.accepts(Route::Channels(8)));
        assert!(!plain.accepts(Route::Objects));
        assert!(!plain.accepts(Route::Channels(2)) && !plain.accepts(Route::Passthrough));

        let joc = RouteExpectation::Song { joc: true };
        assert!(joc.accepts(Route::Objects) && joc.accepts(Route::Surround51));
        // A JOC source's PCM fallback is its 5.1 bed, never 7.1 PCM.
        assert!(!joc.accepts(Route::Surround71) && !joc.accepts(Route::Channels(8)) && !joc.accepts(Route::Channels(6)));

        let bed = RouteExpectation::Bed;
        assert!(bed.accepts(Route::Surround51));
        assert!(!bed.accepts(Route::Objects) && !bed.accepts(Route::Channels(6)) && !bed.accepts(Route::Surround71));
        assert!(!bed.joc() && joc.joc() && !plain.joc());
    }

    #[test]
    fn explicit_object_candidates_must_negotiate_objects() {
        let object = RouteExpectation::Object;
        assert!(object.joc());
        assert!(object.accepts(Route::Objects));
        for route in [Route::Surround51, Route::Surround71, Route::Channels(6), Route::Channels(8), Route::Passthrough] {
            assert!(!object.accepts(route), "object candidate accepted {route:?}");
        }
        let joc_default = RouteExpectation::Song { joc: true };
        assert!(joc_default.accepts(Route::Objects) && joc_default.accepts(Route::Surround51));
        assert!(!joc_default.accepts(Route::Surround71) && !joc_default.accepts(Route::Channels(8)));
    }

    #[cfg(windows)]
    fn default_endpoint_id() -> String {
        use windows::Win32::Media::Audio::{eMultimedia, eRender};
        fn take(pwstr: windows::core::PWSTR) -> String {
            if pwstr.is_null() { return String::new(); }
            let s = unsafe { pwstr.to_string().unwrap_or_default() };
            unsafe { CoTaskMemFree(Some(pwstr.as_ptr().cast())) };
            s
        }
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _com = init.is_ok().then(|| Apartment);
        unsafe {
            let list: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let device = list.GetDefaultAudioEndpoint(eRender, eMultimedia).unwrap();
            take(device.GetId().unwrap())
        }
    }

    /// Needs YTM_DOLBY_FIXTURES with joc.mp4 and ddp.mp4 (or YTM_BED_FIXTURES names).
    /// The test-only hook forces the PCM WAVE bed and keeps volume at zero.
    #[test]
    #[ignore]
    fn e2e_windows_pcm_bed_muted_fixture() {
        let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
        let dir = std::path::PathBuf::from(std::env::var_os("YTM_DOLBY_FIXTURES").unwrap());
        let names: Vec<String> = std::env::var("YTM_BED_FIXTURES").map(|s| s.split(',').map(str::to_owned).collect())
            .unwrap_or_else(|_| vec!["joc".into(), "ddp".into()]);
        let endpoint = default_endpoint_id();
        assert!(!endpoint.is_empty(), "no default render endpoint");
        for name in names {
            let bytes = std::fs::read(dir.join(format!("{name}.mp4"))).unwrap();
            let audio = crate::dash::decode_dolby_track(&bytes, 0).unwrap();
            let song = audio.native.clone().expect("single-track Dolby source");
            song.force_bed_for_test();
            let control = std::sync::Arc::new(Mutex::new(Control::new(super::super::Transport {
                ms: 0, changed: Instant::now(), volume: 0.0,
            })));
            let worker_control = control.clone();
            let worker_song = song.clone();
            let worker_endpoint = endpoint.clone();
            let task = std::thread::spawn(move || play(&worker_song, &worker_endpoint, worker_control.as_ref()));
            let start = Instant::now();
            let mut active = false;
            while start.elapsed() < Duration::from_secs(7) {
                if task.is_finished() { break; }
                let elapsed = start.elapsed().as_millis() as u64;
                let mut ctrl = control.lock().unwrap();
                if ctrl.route == Some(Route::Surround51) {
                    active = true;
                    break;
                }
                if ctrl.target.is_none() { break; }
                ctrl.target = Some(super::super::Transport {
                    ms: 45 + elapsed, changed: Instant::now(), volume: 0.0,
                });
                drop(ctrl);
                std::thread::sleep(Duration::from_millis(15));
            }
            if active {
                let running = Instant::now();
                while running.elapsed() < Duration::from_millis(1500) {
                    let elapsed = start.elapsed().as_millis() as u64;
                    let mut ctrl = control.lock().unwrap();
                    if ctrl.target.is_none() { break; }
                    ctrl.target = Some(super::super::Transport {
                        ms: 45 + elapsed, changed: Instant::now(), volume: 0.0,
                    });
                    drop(ctrl);
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert!(song.active.load(Ordering::Acquire), "forced PCM bed left the song early");
                assert_eq!(song.applied_gain.load(Ordering::Acquire), 0f32.to_bits(), "forced PCM bed was not muted");
                assert_eq!(control.lock().unwrap().route, Some(Route::Surround51));
            }
            // Stop the worker on both success and timeout before joining.
            control.lock().unwrap().target = None;
            task.thread().unpark();
            let result = task.join().expect("renderer worker panicked");
            if let Err(e) = result {
                panic!("forced PCM bed playback failed for {name}: {e:#}");
            }
            assert!(active, "forced 5.1 PCM bed did not take over for {name}");
            assert!(!song.active.load(Ordering::Acquire), "stopped PCM bed kept its claim");
            println!("{name}: forced 5.1 PCM bed running Surround51, verified muted");
        }
    }
}
