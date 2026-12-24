//! Windows endpoint capabilities for the automatic immersive route.
//!
//! The audio thread probes the selected endpoint (Win32 MMDevice plus the
//! WinRT spatial configuration) and publishes a snapshot. UI and backend read
//! that snapshot instead of touching COM from their own or realtime threads.

use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsEndpoint {
    /// cpal's WASAPI id (`wasapi:{MMDevice id}`), kept separate from the WinRT id.
    pub id: Arc<str>,
    /// Active Windows spatial format, readable where known.
    pub spatial: Option<Arc<str>>,
    pub channels: u16,
    pub display: bool,
    pub ddplus: bool,
}

impl Default for WindowsEndpoint {
    fn default() -> Self {
        Self { id: Arc::from(""), spatial: None, channels: 0, display: false, ddplus: false }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndpointInfo {
    pub endpoint: WindowsEndpoint,
    pub rate: u32,
    pub capacity: u32,
    pub spatial_supported: bool,
    pub dolby_decoders: bool,
}

impl EndpointInfo {
    /// Windows spatialization needs a live spatial client and a readable format.
    pub fn has_spatial_route(&self) -> bool {
        self.spatial_supported && self.endpoint.spatial.is_some() && self.capacity > 0 && self.rate > 0
    }

    pub fn has_surround(&self) -> bool {
        self.endpoint.channels >= 6 && self.rate > 0
    }

    /// A display endpoint that actually accepted a DD+ descriptor.
    pub fn safe_hdmi(&self) -> bool {
        self.endpoint.display && self.endpoint.ddplus
    }

    pub fn route_capable(&self) -> bool {
        self.has_spatial_route() || self.has_surround() || self.safe_hdmi()
    }
}

pub fn unavailable(id: &str) -> EndpointInfo {
    EndpointInfo {
        endpoint: WindowsEndpoint { id: Arc::from(id), ..Default::default() },
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RouteKind {
    #[default]
    None,
    Shared,
    Exclusive,
    Encoded,
}

/// Which endpoint routes can actually render an immersive source right now.
/// Shared mode may use spatial/surround directly; a display only counts as a
/// safe HDMI route when the listener opted that device in as a receiver, or
/// when the existing manual bit-perfect + lock path is armed in Exclusive mode.
/// `route_atmos` keeps that manual PCM path out of the Atmos request.
pub fn route_immersive(kind: RouteKind, info: &EndpointInfo, receiver_opted_in: bool, manual_armed: bool) -> bool {
    if !info.route_capable() {
        return false;
    }
    match kind {
        RouteKind::None => false,
        RouteKind::Shared => {
            // Local spatial/surround rendering needs a DD+/E-AC-3 decoder MFT;
            // HDMI can pass the stream to an opted-in receiver instead.
            (info.dolby_decoders && (info.has_spatial_route() || info.has_surround()))
                || (info.safe_hdmi() && receiver_opted_in)
        }
        RouteKind::Exclusive => info.safe_hdmi() && (receiver_opted_in || manual_armed),
        RouteKind::Encoded => info.safe_hdmi(),
    }
}

/// Whether the current route can render an Atmos source now. Manual bit-perfect
/// + volume lock on an Exclusive display stays an immersive PCM path, but with
/// the per-display DD+ switch off no fresh stream passes its gate, and native
/// Media Foundation only renders through a Shared sink.
pub fn route_atmos(kind: RouteKind, info: &EndpointInfo, receiver_opted_in: bool) -> bool {
    route_immersive(kind, info, receiver_opted_in, false)
}

/// Inputs to the receiver bitstream gate. Lending bit-perfect and the volume
/// lock is temporary and only when the listener's slider is already at unity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReceiverConditions {
    pub opted_in: bool,
    pub display: bool,
    pub ddplus: bool,
    pub slider_unity: bool,
    pub effects_clear: bool,
    pub speed_unity: bool,
    /// Normalization is not applying any gain for this song (off or no loudness),
    /// so lending bit-perfect cannot silently bypass it.
    pub normalization_clear: bool,
    /// Actual gain/level is already exactly unity before granting or while active.
    pub gain_unity: bool,
    pub muted: bool,
    pub sleeping: bool,
    pub fading: bool,
    pub ramping: bool,
    pub seeking: bool,
    pub hushed: bool,
    pub queued: bool,
    pub settling: bool,
    pub mixing: bool,
    pub encoded: bool,
    pub candidate: bool,
}

pub fn receiver_override_wanted(c: &ReceiverConditions) -> bool {
    c.opted_in && c.display && c.ddplus && c.slider_unity && c.effects_clear
        && c.speed_unity && c.normalization_clear && c.gain_unity
        && !c.muted && !c.sleeping && !c.fading && !c.ramping && !c.seeking && !c.hushed
        && !c.queued && !c.settling && !c.mixing && (c.encoded || c.candidate)
}

/// Inputs to the DD+ passthrough route gate for one sync tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PassthroughConditions {
    /// The listener enabled the per-display DD+ switch for this endpoint.
    pub switch_on: bool,
    /// The open Exclusive stream is on a display endpoint.
    pub display_audio: bool,
    /// The receiver override is lending bit-perfect mode and the volume lock.
    pub receiver_want: bool,
    /// The next song continues directly after a drained encoded song.
    pub direct: bool,
    /// An encoded stream is already open and draining.
    pub encoded: bool,
}

/// The per-display DD+ switch only counts on an opted-in display endpoint
/// that reports DD+ support.
pub fn receiver_switch_on(opted_in: bool, display: bool, ddplus: bool) -> bool {
    opted_in && display && ddplus
}

/// Whether this tick may enter or keep the DD+ passthrough branch. The
/// per-display switch also vetoes an exclusive display's manual
/// bit-perfect/volume-lock path; an encoded stream that is already draining
/// and the direct continuation after a drained song stay with the renderer.
pub fn passthrough_route_allowed(c: &PassthroughConditions) -> bool {
    c.direct || c.receiver_want || (c.display_audio && (c.switch_on || c.encoded))
}

pub fn raw_device_id(id: &str) -> &str {
    id.strip_prefix("wasapi:").unwrap_or(id)
}

/// WinRT's device interface id. The raw MMDevice id alone is accepted by
/// `GetForDeviceId` but returns a false negative and a zero GUID.
pub fn winrt_device_id(cpal_id: &str) -> String {
    format!(r"\\?\SWD#MMDEVAPI#{}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}", raw_device_id(cpal_id))
}

fn normalize_guid(s: &str) -> String {
    s.trim().trim_matches(|c| c == '{' || c == '}').to_ascii_lowercase()
}

/// Virtual endpoints can report spatial support while exposing the zero GUID.
pub fn is_zero_guid(s: &str) -> bool {
    let t = s.trim().trim_matches(|c| c == '{' || c == '}');
    t.is_empty() || t.chars().all(|c| c == '0' || c == '-')
}

pub fn friendly_spatial(raw: &str, names: &[(&str, &str)]) -> String {
    let key = normalize_guid(raw);
    for (guid, label) in names {
        if normalize_guid(guid) == key {
            return (*label).to_owned();
        }
    }
    raw.trim().to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointChange {
    None,
    Initial,
    Device,
    Format,
}

pub fn classify_endpoint_change(
    previous_id: Option<&str>,
    previous: &EndpointInfo,
    id: &str,
    next: &EndpointInfo,
    ok: bool,
) -> EndpointChange {
    match previous_id {
        None => EndpointChange::Initial,
        Some(prev) if prev.eq_ignore_ascii_case(id) => {
            if !ok || previous == next { EndpointChange::None } else { EndpointChange::Format }
        }
        Some(_) => EndpointChange::Device,
    }
}

#[derive(Default)]
pub struct EndpointState {
    pub probed_id: Option<String>,
    pub info: EndpointInfo,
    pub kind: RouteKind,
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::HSTRING;
    use windows::Media::Audio::{SpatialAudioDeviceConfiguration, SpatialAudioFormatSubtype};
    use windows::Win32::Media::Audio::{IAudioClient, IMMDeviceEnumerator, ISpatialAudioClient, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

    struct WinRtGuard(bool);

    impl WinRtGuard {
        fn init() -> Self {
            let ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
            Self(ok)
        }
    }

    impl Drop for WinRtGuard {
        fn drop(&mut self) {
            if self.0 {
                let _ = unsafe { RoUninitialize() };
            }
        }
    }

    fn push_name(out: &mut Vec<(String, &'static str)>, name: windows::core::Result<HSTRING>, label: &'static str) {
        if let Ok(guid) = name {
            let guid = guid.to_string_lossy();
            if !guid.trim().is_empty() {
                out.push((guid, label));
            }
        }
    }

    fn known_spatial_names() -> Vec<(String, &'static str)> {
        let mut names = Vec::new();
        push_name(&mut names, SpatialAudioFormatSubtype::WindowsSonic(), "Windows Sonic for Headphones");
        push_name(&mut names, SpatialAudioFormatSubtype::DolbyAtmosForHeadphones(), "Dolby Atmos for Headphones");
        push_name(&mut names, SpatialAudioFormatSubtype::DolbyAtmosForHomeTheater(), "Dolby Atmos for Home Theater");
        push_name(&mut names, SpatialAudioFormatSubtype::DolbyAtmosForSpeakers(), "Dolby Atmos for built-in speakers");
        push_name(&mut names, SpatialAudioFormatSubtype::DTSHeadphoneX(), "DTS Headphone:X");
        push_name(&mut names, SpatialAudioFormatSubtype::DTSXUltra(), "DTS:X Ultra");
        push_name(&mut names, SpatialAudioFormatSubtype::DTSXForHomeTheater(), "DTS:X for home theater");
        names
    }

    fn probe_spatial(cpal_id: &str) -> Option<(bool, Option<String>)> {
        let winrt_id = winrt_device_id(cpal_id);
        let id = HSTRING::from(winrt_id.as_str());
        let config = SpatialAudioDeviceConfiguration::GetForDeviceId(&id).ok()?;
        let supported = config.IsSpatialAudioSupported().ok()?;
        if !supported {
            return Some((false, None));
        }
        let raw = config.ActiveSpatialAudioFormat().ok()?;
        let raw = raw.to_string_lossy();
        let raw = raw.trim();
        if is_zero_guid(raw) {
            return Some((true, None));
        }
        let names = known_spatial_names();
        let borrowed = names.iter().map(|(guid, label)| (guid.as_str(), *label)).collect::<Vec<_>>();
        Some((true, Some(friendly_spatial(raw, &borrowed))))
    }

    pub fn probe(cpal_id: &str, previous: Option<&EndpointInfo>, exclusive: bool) -> Option<EndpointInfo> {
        let raw = raw_device_id(cpal_id);
        if raw.is_empty() {
            return None;
        }
        let _winrt = WinRtGuard::init();
        let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
        let device = unsafe { enumerator.GetDevice(&HSTRING::from(raw)) }.ok()?;
        let (mut channels, mut rate) = unsafe {
            match device.Activate::<IAudioClient>(CLSCTX_ALL, None) {
                Ok(client) => match client.GetMixFormat() {
                    Ok(mix) if !mix.is_null() => {
                        let channels = (*mix).nChannels;
                        let rate = (*mix).nSamplesPerSec;
                        CoTaskMemFree(Some(mix.cast()));
                        (channels, rate)
                    }
                    _ => (0, 0),
                },
                Err(_) => (0, 0),
            }
        };
        // Probing exclusive formats or spatial clients while our own exclusive
        // client owns the endpoint can fail transiently; keep the known values
        // until the endpoint is free instead of forcing a reopen loop. A new
        // endpoint with no prior snapshot still gets a full probe.
        let reuse = exclusive && previous.is_some();
        if (channels == 0 || rate == 0) && let Some(prev) = previous {
            channels = prev.endpoint.channels;
            rate = prev.rate;
        }
        if channels == 0 || rate == 0 {
            return None;
        }
        let capacity = if reuse {
            previous.map_or(0, |prev| prev.capacity)
        } else {
            unsafe { device.Activate::<ISpatialAudioClient>(CLSCTX_ALL, None) }
                .and_then(|spatial| unsafe { spatial.GetMaxDynamicObjectCount() })
                .ok()
                .or_else(|| previous.map(|prev| prev.capacity))
                .unwrap_or(0)
        };
        let (display, ddplus) = if reuse {
            previous.map_or((false, false), |prev| (prev.endpoint.display, prev.endpoint.ddplus))
        } else {
            crate::audio::wasapi::display_capability(&device)
        };
        let (spatial_supported, spatial) = match probe_spatial(cpal_id) {
            Some((supported, spatial)) => (supported, spatial.map(Arc::from)),
            None => previous.map_or((false, None), |prev| (prev.spatial_supported, prev.endpoint.spatial.clone())),
        };
        Some(EndpointInfo {
            endpoint: WindowsEndpoint { id: Arc::from(cpal_id), spatial, channels, display, ddplus },
            rate,
            capacity,
            spatial_supported,
            dolby_decoders: crate::native_atmos::dolby_decoders_available(),
        })
    }
}

#[cfg(windows)]
pub use win::probe;

#[cfg(windows)]
impl super::AudioStatus {
    pub fn windows_endpoint(&self) -> WindowsEndpoint {
        self.windows_endpoint.lock().unwrap().info.endpoint.clone()
    }

    pub fn windows_immersive(&self) -> bool {
        if !self.windows_effects_clear() {
            return false;
        }
        let (kind, info) = {
            let state = self.windows_endpoint.lock().unwrap();
            (state.kind, state.info.clone())
        };
        let opted_in = self.receiver_endpoints.lock().unwrap()
            .iter().any(|id| id.eq_ignore_ascii_case(&info.endpoint.id));
        let receiver = opted_in && super::slider_unity(&self.volume.lock().unwrap());
        route_atmos(kind, &info, receiver)
    }

    pub fn windows_dolby_decoders(&self) -> bool {
        self.windows_endpoint.lock().unwrap().info.dolby_decoders
    }

    pub fn windows_effects_clear(&self) -> bool {
        self.native_effects_bypassed()
    }

    pub(super) fn windows_endpoint_info(&self) -> EndpointInfo {
        self.windows_endpoint.lock().unwrap().info.clone()
    }

    /// The Media Foundation renderer only makes sense on the matching endpoint
    /// when it actually offers spatial objects or a multichannel bed.
    pub(super) fn windows_native_route(&self, device: Option<&str>) -> bool {
        let Some(device) = device else { return false };
        let info = self.windows_endpoint.lock().unwrap().info.clone();
        info.endpoint.id.eq_ignore_ascii_case(device) && (info.has_spatial_route() || info.has_surround())
    }

    pub(super) fn receiver_gate(&self, device: Option<&str>) -> (bool, bool, bool) {
        let Some(device) = device else { return (false, false, false) };
        let info = self.windows_endpoint.lock().unwrap().info.clone();
        let same = info.endpoint.id.eq_ignore_ascii_case(device);
        let display = same && info.endpoint.display;
        let ddplus = same && info.endpoint.ddplus;
        let opted_in = self.receiver_endpoints.lock().unwrap()
            .iter().any(|id| id.eq_ignore_ascii_case(device));
        (opted_in, display, ddplus)
    }

    pub(super) fn receiver_route(&self, device: Option<&str>) -> bool {
        let (opted_in, display, ddplus) = self.receiver_gate(device);
        receiver_switch_on(opted_in, display, ddplus)
    }

    pub(super) fn set_receiver_endpoints(&self, ids: Vec<String>) -> bool {
        let mut next: Vec<String> = Vec::new();
        for id in ids {
            if !id.is_empty() && !next.iter().any(|x| x.eq_ignore_ascii_case(&id)) {
                next.push(id);
            }
        }
        let mut list = self.receiver_endpoints.lock().unwrap();
        if *list == next {
            return false;
        }
        *list = next;
        true
    }

    pub(super) fn publish_windows_endpoint(&self, id: &str, info: EndpointInfo, ok: bool) -> EndpointChange {
        let mut state = self.windows_endpoint.lock().unwrap();
        if !ok {
            // Keep a known good snapshot across a temporary failure on the same
            // endpoint. A failed probe of a different/initial endpoint clears
            // the display and does not mark that endpoint as established.
            if state.probed_id.as_deref().is_some_and(|prev| prev.eq_ignore_ascii_case(id)) {
                return EndpointChange::None;
            }
            let had = state.probed_id.is_some() || state.info != EndpointInfo::default();
            state.probed_id = None;
            state.info = EndpointInfo::default();
            return if had { EndpointChange::Device } else { EndpointChange::None };
        }
        let change = classify_endpoint_change(state.probed_id.as_deref(), &state.info, id, &info, true);
        if change != EndpointChange::None {
            state.probed_id = Some(id.to_owned());
            state.info = info;
        }
        change
    }

    pub(super) fn clear_windows_endpoint(&self) {
        let mut state = self.windows_endpoint.lock().unwrap();
        state.probed_id = None;
        state.info = EndpointInfo::default();
        state.kind = RouteKind::None;
    }

    pub(super) fn set_windows_route(&self, kind: RouteKind) {
        self.windows_endpoint.lock().unwrap().kind = kind;
    }

    pub(super) fn update_windows_route(&self, output: &super::Output) {
        self.set_windows_route(output.windows_route_kind());
    }
}

#[cfg(windows)]
impl super::Output {
    pub(super) fn windows_selected_id(&self) -> Option<String> {
        if self.destination.is_remote() || self.remote.is_some() || self.asio.is_some() || self.mode == super::OutputMode::Asio {
            return None;
        }
        if let Some(id) = self.device.as_deref()
            && id.starts_with("wasapi:")
        {
            return Some(id.to_owned());
        }
        super::target(super::card(&self.destination)).and_then(|d| super::device_id(&d))
    }

    pub(super) fn windows_probe_local(&self) -> bool {
        !self.destination.is_remote() && self.remote.is_none() && self.asio.is_none() && self.mode != super::OutputMode::Asio
    }

    pub(super) fn windows_route_kind(&self) -> RouteKind {
        if self.remote.is_some() || self.destination.is_remote() || self.asio.is_some()
            || self.mode == super::OutputMode::Asio || self.lost.load(std::sync::atomic::Ordering::Acquire)
        {
            return RouteKind::None;
        }
        if self.encoded() {
            return RouteKind::Encoded;
        }
        if self.sink.is_some() {
            return RouteKind::Shared;
        }
        if self.exclusive.is_some() {
            return RouteKind::Exclusive;
        }
        match self.mode {
            super::OutputMode::WasapiExclusive => RouteKind::Exclusive,
            super::OutputMode::Shared => RouteKind::Shared,
            super::OutputMode::Asio => RouteKind::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, spatial: Option<&str>, channels: u16, display: bool, ddplus: bool, rate: u32, capacity: u32) -> EndpointInfo {
        EndpointInfo {
            endpoint: WindowsEndpoint {
                id: Arc::from(id),
                spatial: spatial.map(Arc::from),
                channels,
                display,
                ddplus,
            },
            rate,
            capacity,
            spatial_supported: spatial.is_some(),
            dolby_decoders: true,
        }
    }

    #[test]
    fn winrt_id_keeps_cpal_id_separate_and_uses_full_swd_path() {
        let cpal = "wasapi:{0.0.0.00000000}.{5f3c1a2b-0000-4000-8000-000000000001}";
        assert_eq!(raw_device_id(cpal), "{0.0.0.00000000}.{5f3c1a2b-0000-4000-8000-000000000001}");
        assert_eq!(
            winrt_device_id(cpal),
            r"\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{5f3c1a2b-0000-4000-8000-000000000001}#{e6327cad-dcec-4949-ae8a-991e976a79d2}"
        );
        assert_eq!(winrt_device_id("raw-id"), r"\\?\SWD#MMDEVAPI#raw-id#{e6327cad-dcec-4949-ae8a-991e976a79d2}");
        assert_eq!(unavailable(cpal).endpoint.id.as_ref(), cpal);
    }

    #[test]
    fn zero_guid_is_treated_as_no_spatial_format() {
        assert!(is_zero_guid(""));
        assert!(is_zero_guid("   "));
        assert!(is_zero_guid("{00000000-0000-0000-0000-000000000000}"));
        assert!(is_zero_guid("00000000-0000-0000-0000-000000000000"));
        assert!(!is_zero_guid("{e6327cad-dcec-4949-ae8a-991e976a79d2}"));
    }

    #[test]
    fn spatial_names_are_readable_when_known() {
        let names = [("{aaaa}", "Dolby Atmos for Headphones"), ("{bbbb}", "Windows Sonic for Headphones")];
        assert_eq!(friendly_spatial("{AAAA}", &names), "Dolby Atmos for Headphones");
        assert_eq!(friendly_spatial("bbbb", &names), "Windows Sonic for Headphones");
        assert_eq!(friendly_spatial("{cccc}", &names), "{cccc}");
    }

    #[test]
    fn route_capability_requires_real_spatial_or_surround_or_hdmi() {
        let spatial = info("wasapi:a", Some("Dolby Atmos for Headphones"), 2, false, false, 48_000, 16);
        assert!(spatial.has_spatial_route() && spatial.route_capable());
        let no_capacity = info("wasapi:a", Some("Dolby Atmos for Headphones"), 2, false, false, 48_000, 0);
        assert!(!no_capacity.has_spatial_route() && !no_capacity.route_capable());
        let surround = info("wasapi:b", None, 6, false, false, 48_000, 0);
        assert!(surround.has_surround() && surround.route_capable());
        let hdmi = info("wasapi:c", None, 2, true, true, 48_000, 0);
        assert!(hdmi.safe_hdmi() && hdmi.route_capable());
        let stereo_display = info("wasapi:c", None, 2, true, false, 48_000, 0);
        assert!(!stereo_display.route_capable());
        let plain = info("wasapi:d", None, 2, false, false, 48_000, 0);
        assert!(!plain.route_capable());
    }

    #[test]
    fn immersive_route_respects_mode_and_receiver_opt_in() {
        let spatial = info("wasapi:a", Some("Dolby Atmos for Headphones"), 2, false, false, 48_000, 16);
        let surround = info("wasapi:b", None, 6, false, false, 48_000, 0);
        let hdmi = info("wasapi:c", None, 2, true, true, 48_000, 0);
        assert!(route_immersive(RouteKind::Shared, &spatial, false, false));
        assert!(route_immersive(RouteKind::Shared, &surround, false, false));
        assert!(!route_immersive(RouteKind::Shared, &hdmi, false, false));
        assert!(!route_immersive(RouteKind::Shared, &hdmi, false, true));
        assert!(route_immersive(RouteKind::Shared, &hdmi, true, false));
        assert!(!route_immersive(RouteKind::Exclusive, &hdmi, false, false));
        assert!(route_immersive(RouteKind::Exclusive, &hdmi, false, true));
        assert!(route_immersive(RouteKind::Exclusive, &hdmi, true, false));
        assert!(!route_immersive(RouteKind::Exclusive, &spatial, true, false));
        assert!(route_immersive(RouteKind::Encoded, &hdmi, false, false));
        assert!(!route_immersive(RouteKind::None, &spatial, true, true));
    }

    #[test]
    fn shared_spatial_and_surround_routes_need_local_dolby_decoders() {
        let mut spatial = info("wasapi:a", Some("Dolby Atmos for Headphones"), 2, false, false, 48_000, 16);
        let mut surround = info("wasapi:b", None, 6, false, false, 48_000, 0);
        let mut hdmi = info("wasapi:c", None, 2, true, true, 48_000, 0);
        spatial.dolby_decoders = false;
        surround.dolby_decoders = false;
        hdmi.dolby_decoders = false;
        // Endpoint capability is unchanged, but shared rendering has no decoder.
        assert!(spatial.route_capable() && surround.route_capable() && hdmi.route_capable());
        assert!(!route_immersive(RouteKind::Shared, &spatial, false, false));
        assert!(!route_immersive(RouteKind::Shared, &surround, false, false));
        assert!(route_immersive(RouteKind::Shared, &hdmi, true, false));
        assert!(route_immersive(RouteKind::Exclusive, &hdmi, false, true));
        assert!(route_immersive(RouteKind::Encoded, &hdmi, false, false));
        spatial.dolby_decoders = true;
        surround.dolby_decoders = true;
        assert!(route_immersive(RouteKind::Shared, &spatial, false, false));
        assert!(route_immersive(RouteKind::Shared, &surround, false, false));
    }

    #[test]
    fn receiver_override_needs_unity_clear_effects_and_no_mute() {
        let ready = ReceiverConditions {
            opted_in: true, display: true, ddplus: true, slider_unity: true, effects_clear: true,
            speed_unity: true, normalization_clear: true, gain_unity: true,
            candidate: true, ..Default::default()
        };
        assert!(receiver_override_wanted(&ready));
        assert!(receiver_override_wanted(&ReceiverConditions { encoded: true, candidate: false, ..ready }));
        assert!(!receiver_override_wanted(&ReceiverConditions { candidate: false, ..ready }));
        for blocked in [
            ReceiverConditions { opted_in: false, ..ready },
            ReceiverConditions { display: false, ..ready },
            ReceiverConditions { ddplus: false, ..ready },
            ReceiverConditions { slider_unity: false, ..ready },
            ReceiverConditions { effects_clear: false, ..ready },
            ReceiverConditions { speed_unity: false, ..ready },
            ReceiverConditions { normalization_clear: false, ..ready },
            ReceiverConditions { gain_unity: false, ..ready },
            ReceiverConditions { muted: true, ..ready },
            ReceiverConditions { sleeping: true, ..ready },
            ReceiverConditions { fading: true, ..ready },
            ReceiverConditions { ramping: true, ..ready },
            ReceiverConditions { seeking: true, ..ready },
            ReceiverConditions { hushed: true, ..ready },
            ReceiverConditions { queued: true, ..ready },
            ReceiverConditions { settling: true, ..ready },
            ReceiverConditions { mixing: true, ..ready },
        ] {
            assert!(!receiver_override_wanted(&blocked), "{blocked:?}");
        }
    }

    #[test]
    fn display_manual_passthrough_requires_per_display_switch() {
        let manual = PassthroughConditions { display_audio: true, ..Default::default() };
        assert!(!passthrough_route_allowed(&manual), "manual bit-perfect on a display must not bypass the switch");
        assert!(passthrough_route_allowed(&PassthroughConditions { switch_on: true, ..manual }));
        // The receiver override already requires the switch; it does not depend on this flag twice.
        assert!(passthrough_route_allowed(&PassthroughConditions { receiver_want: true, ..Default::default() }));
        // Shared PCM never takes the display bitstream from these flags.
        assert!(!passthrough_route_allowed(&PassthroughConditions { switch_on: true, ..Default::default() }));
        assert!(receiver_switch_on(true, true, true));
        assert!(!receiver_switch_on(false, true, true));
        assert!(!receiver_switch_on(true, false, true));
        assert!(!receiver_switch_on(true, true, false));
        // Manual exclusive bit-perfect still selects the display's immersive route for PCM.
        let hdmi = info("wasapi:c", None, 2, true, true, 48_000, 0);
        assert!(route_immersive(RouteKind::Exclusive, &hdmi, false, true));
        assert!(!route_immersive(RouteKind::Exclusive, &hdmi, false, false));
    }

    #[test]
    fn automatic_quality_requires_renderable_atmos_route() {
        let spatial = info("wasapi:a", Some("Dolby Atmos for Headphones"), 2, false, false, 48_000, 16);
        let surround = info("wasapi:b", None, 6, false, false, 48_000, 0);
        let hdmi = info("wasapi:c", None, 2, true, true, 48_000, 0);
        let auto = |kind, info: &EndpointInfo, receiver_opted_in| {
            crate::backend::WindowsPolicy::new(
                crate::backend::WindowsQuality::Auto,
                route_atmos(kind, info, receiver_opted_in),
                info.dolby_decoders,
            )
        };
        // Manual bit-perfect + volume lock keeps Exclusive display PCM immersive,
        // but with the per-display switch off no fresh route renders Atmos.
        assert!(route_immersive(RouteKind::Exclusive, &hdmi, false, true));
        assert!(!auto(RouteKind::Exclusive, &hdmi, false).prefer_atmos());
        // Local Dolby decoders on a Shared spatial or surround route render it.
        assert!(auto(RouteKind::Shared, &spatial, false).prefer_atmos());
        assert!(auto(RouteKind::Shared, &surround, false).prefer_atmos());
        let mut no_decoders = spatial.clone();
        no_decoders.dolby_decoders = false;
        assert!(!auto(RouteKind::Shared, &no_decoders, false).prefer_atmos());
        // An opted-in display receiver's DD+ switch renders it in either mode.
        assert!(auto(RouteKind::Shared, &hdmi, true).prefer_atmos());
        assert!(auto(RouteKind::Exclusive, &hdmi, true).prefer_atmos());
        // An encoded output already carries the bitstream.
        assert!(auto(RouteKind::Encoded, &hdmi, false).prefer_atmos());
        // The explicit Atmos choice stays, and Stereo stays off, without a route.
        assert!(crate::backend::WindowsPolicy::new(crate::backend::WindowsQuality::Atmos, false, false).prefer_atmos());
        assert!(!crate::backend::WindowsPolicy::new(crate::backend::WindowsQuality::Stereo, true, true).prefer_atmos());
    }

    #[test]
    fn draining_and_direct_continuation_survive_switch_off() {
        let off = PassthroughConditions { switch_on: false, display_audio: true, ..Default::default() };
        assert!(passthrough_route_allowed(&PassthroughConditions { encoded: true, ..off }));
        assert!(passthrough_route_allowed(&PassthroughConditions { direct: true, ..off }));
        assert!(!passthrough_route_allowed(&off));
    }

    #[test]
    fn endpoint_changes_ignore_identical_probes_and_detect_same_id_format_changes() {
        let a = info("wasapi:a", Some("Dolby Atmos for Headphones"), 2, false, false, 48_000, 16);
        let same = a.clone();
        assert_eq!(classify_endpoint_change(None, &EndpointInfo::default(), "wasapi:a", &a, true), EndpointChange::Initial);
        assert_eq!(classify_endpoint_change(Some("wasapi:a"), &a, "WASAPI:A", &same, true), EndpointChange::None);
        let failed = unavailable("wasapi:a");
        assert_eq!(classify_endpoint_change(Some("wasapi:a"), &a, "wasapi:a", &failed, false), EndpointChange::None);
        let spatial_off = info("wasapi:a", None, 2, false, false, 48_000, 0);
        assert_eq!(classify_endpoint_change(Some("wasapi:a"), &a, "wasapi:a", &spatial_off, true), EndpointChange::Format);
        let rate_changed = info("wasapi:a", Some("Dolby Atmos for Headphones"), 2, false, false, 44_100, 16);
        assert_eq!(classify_endpoint_change(Some("wasapi:a"), &a, "wasapi:a", &rate_changed, true), EndpointChange::Format);
        let other = info("wasapi:b", None, 2, false, false, 48_000, 0);
        assert_eq!(classify_endpoint_change(Some("wasapi:a"), &a, "wasapi:b", &other, true), EndpointChange::Device);
    }
}
