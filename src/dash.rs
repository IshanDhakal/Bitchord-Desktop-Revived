//! Audio out of a DASH manifest: the addon hands over an MPD whose Dolby Atmos (E-AC-3
//! JOC) or hi-res FLAC rendition is fetched whole, decoded to stereo PCM, so the player
//! seeks and mixes it like any other file. Keep the original Dolby track for native
//! renderers; filmcraft-ac3 supplies the transport, visualizer and stereo fallback.

use std::collections::HashMap;
use std::time::Duration;

use bytes::Bytes;

use crate::video::{be32, be64};
use filmcraft_ac3::{Decoder, parse_header};
use futures_util::StreamExt;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// A rendition bigger than this isn't a song; don't hold it in memory.
const MAX_BYTES: usize = 96 * 1024 * 1024;
/// Encoded bytes demuxed into memory for one Dolby track. Streaming direct
/// renditions are already capped at MAX_BYTES; a larger local file extracts
/// only its table-referenced sample bytes within this bound, or keeps the
/// no-copy mdat scan when its tables are unsupported.
const MAX_DEMUX_BYTES: usize = MAX_BYTES;
/// Segments fetched at once from a CDN: the file is spread wide and six lanes
/// fill it fast.
const CDN_PARALLEL: usize = 6;
/// Segments fetched at once from a host that serves the audio itself. An addon
/// that proxies its own renditions fronts a small upstream pool, and six lanes
/// of ~900 KB segments is exactly the burst it exhausts under — the Android
/// app's player asks for one segment at a time and those addons hold up. Three
/// lanes measure a full ~35 MB rendition in well under half a minute on such a
/// host while still leaving it room to breathe.
const ADDON_PARALLEL: usize = 3;

pub struct Audio {
    #[cfg(any(windows, target_os = "macos"))]
    pub native: Option<std::sync::Arc<crate::native_atmos::Source>>,
    /// Interleaved PCM. FLAC is float32 to retain its decoded 24-bit precision;
    /// Dolby keeps the existing signed 16-bit downmix.
    pub pcm: Vec<u8>,
    pub progressive: Option<(bytes::Bytes, Vec<String>, Vec<f64>)>,
    pub decoded_float: bool,
    /// Bytes fetched from the encoded rendition, as distinct from decoded PCM size.
    pub source_size: u64,
    pub sample_rate: u32,
    pub duration_ms: u64,
    pub bitrate_kbps: u32,
    /// Bits per sample as the manifest states them (24 for hi-res FLAC).
    pub bit_depth: u32,
    /// Bits per sample the encoded FLAC STREAMINFO declares, which bit-perfect
    /// eligibility trusts; `None` when the header didn't say.
    pub verified_bit_depth: Option<u32>,
    pub channels: u16,
    pub codec: &'static str,
    pub atmos: bool,
}

/// Fetch the manifest's Dolby (E-)AC-3 or FLAC rendition and decode it to stereo PCM.
pub async fn fetch(http: &reqwest::Client, mpd_url: &str) -> anyhow::Result<Audio> {
    fetch_with_hints(http, mpd_url, None, None, None).await
}

/// Addon metadata fills in MPDs that omit format details; explicit MPD values
/// remain authoritative.
pub async fn fetch_with_hints(
    http: &reqwest::Client,
    mpd_url: &str,
    sample_rate: Option<u32>,
    bit_depth: Option<u32>,
    bitrate_kbps: Option<u32>,
) -> anyhow::Result<Audio> {
    let started = std::time::Instant::now();
    let response = http.get(mpd_url).timeout(FETCH_TIMEOUT).header("User-Agent", crate::hires::agent()).send().await.map_err(wire)?.error_for_status().map_err(wire)?;
    let base = response.url().clone();
    let text = response.text().await.map_err(wire)?;
    let manifest_fetch_ms = started.elapsed().as_millis();
    let parse_started = std::time::Instant::now();
    let plan = Plan::parse_with_hints(&text, base.as_str(), sample_rate, bit_depth, bitrate_kbps)?;
    log::debug!("DASH manifest ready: segments={} fetch_ms={} parse_ms={}", plan.segments.len(), manifest_fetch_ms, parse_started.elapsed().as_millis());
    // The host the rendition comes from decides the pace. A CDN spreads a file
    // wide enough for parallel lanes; an addon serving its own audio (the MPD
    // host matching the addon host that handed it out) is carrying every byte
    // through one small origin and gets the gentle walk.
    let lanes = if serves_own_audio(mpd_url) { ADDON_PARALLEL } else { CDN_PARALLEL };
    let init = get(http, &plan.init).await?;
    if plan.kind == Kind::Flac && plan.duration_ms > 0 && plan.starts.windows(2).all(|w| w[0] < w[1]) {
        let origin = plan.starts[0];
        let (channels, verified_bit_depth) = probe_flac_init(&init).unwrap_or((0, None));
        return Ok(Audio {
            #[cfg(any(windows, target_os = "macos"))]
            native: None,
            pcm: Vec::new(), decoded_float: true, source_size: 0,
            sample_rate: plan.sample_rate, duration_ms: plan.duration_ms,
            bitrate_kbps: plan.bandwidth / 1000, bit_depth: plan.bit_depth,
            verified_bit_depth,
            channels,
            codec: "FLAC", atmos: false,
            progressive: Some((init, plan.segments, plan.starts.into_iter().map(|t| t - origin).collect())),
        });
    }
    let segments_started = std::time::Instant::now();
    let mut fetched_bytes = init.len();
    let mut stream = futures_util::stream::iter(plan.segments.into_iter().enumerate().map(|(idx, u)| {
        let http = http.clone();
        async move { (idx, get(&http, &u).await) }
    })).buffer_unordered(lanes);
    let mut parts: Vec<Option<bytes::Bytes>> = Vec::new();
    while let Some((idx, result)) = stream.next().await {
        let part = result?;
        if idx == 0 {
            log::debug!("DASH first audio segment ready: bytes={} elapsed_ms={}", part.len(), segments_started.elapsed().as_millis());
        }
        fetched_bytes = fetched_bytes.saturating_add(part.len());
        anyhow::ensure!(fetched_bytes <= MAX_BYTES, "the rendition is too large");
        if parts.len() <= idx { parts.resize_with(idx + 1, || None); }
        parts[idx] = Some(part);
    }
    let download_ms = segments_started.elapsed().as_millis().max(1);
    log::debug!("DASH segments ready: count={} bytes={} concurrency={} elapsed_ms={} throughput_kbps={}", parts.len(), fetched_bytes, lanes, download_ms, fetched_bytes as u128 * 8 / download_ms);
    let mut encoded = Vec::with_capacity(parts.len() + 1);
    encoded.push(init);
    for part in parts {
        encoded.push(part.ok_or_else(|| anyhow::anyhow!("a DASH segment was not received"))?);
    }
    let kind = plan.kind;
    let stated_rate = plan.sample_rate;
    let bit_depth = plan.bit_depth;
    let bandwidth = plan.bandwidth;
    // The decoders write the little-endian bytes the player reads straight off, so the
    // sample vector is never held alongside a byte copy of itself.
    let source_size = fetched_bytes as u64;
    let decode_started = std::time::Instant::now();
    if kind == Kind::Dolby {
        return tokio::task::spawn_blocking(move || {
            let mut bytes = Vec::with_capacity(source_size as usize);
            for part in encoded { bytes.extend_from_slice(&part); }
            decode_dolby(bytes, bandwidth / 1000)
        }).await?;
    }
    let (pcm, sample_rate, src_channels, verified_bit_depth) = tokio::task::spawn_blocking(move || decode_flac(encoded)).await??;
    log::debug!("DASH decode complete: elapsed_ms={} pcm_bytes={}", decode_started.elapsed().as_millis(), pcm.len());
    anyhow::ensure!(!pcm.is_empty(), "the rendition decoded to nothing");
    let sample_rate = if sample_rate > 0 { sample_rate } else { stated_rate };
    anyhow::ensure!(sample_rate > 0, "the rendition states no sample rate");
    let duration_ms = pcm.len() as u64 / 8 * 1000 / sample_rate as u64;
    Ok(Audio {
        #[cfg(any(windows, target_os = "macos"))]
        native: None,
        pcm,
        progressive: None,
        decoded_float: true,
        source_size,
        sample_rate,
        duration_ms,
        bitrate_kbps: bandwidth / 1000,
        bit_depth,
        verified_bit_depth,
        channels: src_channels,
        codec: "FLAC",
        atmos: false,
    })
}

/// A cached audio-only MP4 can carry the same E-AC-3 frames without a DASH manifest.
pub async fn fetch_dolby_mp4(http: &reqwest::Client, url: &str) -> anyhow::Result<Audio> {
    let download = || async {
        let mut response = http.get(url).timeout(Duration::from_secs(50)).header("User-Agent", crate::hires::agent())
            .send().await?.error_for_status()?;
        let content_length = response.content_length();
        anyhow::ensure!(content_length.is_none_or(|n| n <= MAX_BYTES as u64), "the rendition is too large");
        let mut bytes = Vec::with_capacity(content_length.unwrap_or(0) as usize);
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(bytes.len() + chunk.len() <= MAX_BYTES, "the rendition is too large");
            bytes.extend_from_slice(&chunk);
        }
        Ok::<_, anyhow::Error>(bytes)
    };
    let mut retry = true;
    let bytes = loop {
        match download().await {
            Ok(bytes) => break bytes,
            Err(e) => {
                let e = e.downcast::<reqwest::Error>()?;
                if !retry || !(e.is_timeout() || e.is_connect() || e.is_body() || e.is_decode() || e.status().is_some_and(|s| matches!(s.as_u16(), 502..=504))) {
                    return Err(wire(e));
                }
                retry = false;
                log::info!("Dolby media: transient transfer failure, retrying once");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    };
    tokio::task::spawn_blocking(move || decode_dolby_track(bytes, 0)).await?
}

#[cfg(target_os = "macos")]
fn native_source(bytes: &[u8]) -> Option<std::sync::Arc<crate::native_atmos::Source>> {
    crate::native_atmos::Source::store(bytes).map_err(|e| {
        log::warn!("Dolby: could not stage original audio ({:?}); using stereo downmix", e.kind());
    }).ok()
}

async fn get(http: &reqwest::Client, url: &str) -> anyhow::Result<bytes::Bytes> {
    // A segment 502/503/504 is the origin having a moment (an addon proxying its
    // own audio, mid-rendition): asked again at once it usually answers, and one
    // retry turns a whole-rendition failure back into the two-second delay it
    // should have been. Anything else, or a second refusal, is a real failure.
    let mut attempt = 0;
    loop {
        let r = http.get(url).timeout(FETCH_TIMEOUT).header("User-Agent", crate::hires::agent()).send().await.map_err(wire)?;
        let status = r.status();
        if matches!(status.as_u16(), 502..=504) && attempt == 0 {
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        }
        return r.error_for_status().map_err(wire)?.bytes().await.map_err(wire);
    }
}

/// Whether the MPD's host is one of the configured addons' own: such a host is
/// proxying the audio through the origin it also answers API calls on, rather
/// than handing out a CDN's links (the Tidal-hosted manifests the same addons
/// sometimes serve). The set is fed by `hires::note_media_host` as links are
/// seen, so a first-ever rendition from an unknown host takes the CDN pace —
/// right for the common case, and every later one walks gently.
fn serves_own_audio(mpd_url: &str) -> bool {
    let Some(host) = url::Url::parse(mpd_url).ok().and_then(|u| u.host_str().map(str::to_owned)) else { return false; };
    MEDIA_HOSTS.lock().unwrap_or_else(|p| p.into_inner()).contains(&host)
}

/// The hosts addons have been seen serving their own renditions from. Shared
/// process-wide because the addon list lives in the backend and `dash::fetch`
/// only ever sees one URL.
static MEDIA_HOSTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Record that an addon handed out a rendition served from its own host, so
/// `dash::fetch` paces that host's downloads accordingly. Called by the addon
/// client as each stream answer arrives.
pub fn note_media_host(addon_base: &str, rendition_url: &str) {
    let (Some(addon), Some(media)) = (url::Url::parse(addon_base).ok(), url::Url::parse(rendition_url).ok()) else { return };
    let (Some(addon_host), Some(media_host)) = (addon.host_str(), media.host_str()) else { return };
    if addon_host == media_host {
        let mut hosts = MEDIA_HOSTS.lock().unwrap_or_else(|p| p.into_inner());
        if !hosts.iter().any(|h| h == media_host) {
            hosts.push(media_host.to_owned());
        }
    }
}

/// Manifest and segment URLs can carry a token: a failure names its kind, never the
/// URL the reqwest error would print.
fn wire(e: reqwest::Error) -> anyhow::Error {
    if let Some(s) = e.status() {
        anyhow::Error::new(e.without_url()).context(format!("the rendition answered HTTP {}", s.as_u16()))
    } else if e.is_timeout() {
        anyhow::anyhow!("the rendition timed out")
    } else if e.is_connect() {
        anyhow::anyhow!("the rendition host didn't connect")
    } else {
        anyhow::anyhow!("the rendition download failed")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dolby,
    Flac,
}

/// The rendition's segment addresses and format, read out of the MPD.
struct Plan {
    init: String,
    segments: Vec<String>,
    starts: Vec<f64>,
    duration_ms: u64,
    bandwidth: u32,
    kind: Kind,
    sample_rate: u32,
    bit_depth: u32,
}

impl Plan {
    fn parse(xml: &str, mpd_url: &str) -> anyhow::Result<Self> {
        Self::parse_with_hints(xml, mpd_url, None, None, None)
    }

    fn parse_with_hints(xml: &str, mpd_url: &str, rate_hint: Option<u32>, depth_hint: Option<u32>, bitrate_hint: Option<u32>) -> anyhow::Result<Self> {
        let doc = roxmltree::Document::parse(xml)?;
        let mpd = doc.root_element();
        anyhow::ensure!(mpd.tag_name().name() == "MPD", "not a DASH manifest");
        let base = url::Url::parse(mpd_url)?;
        let period = mpd.children().find(|n| n.has_tag_name("Period")).ok_or_else(|| anyhow::anyhow!("the manifest has no period"))?;
        let period_ms = duration_attr(mpd.attribute("mediaPresentationDuration")).or_else(|| duration_attr(period.attribute("duration"))).unwrap_or(0);
        // A codec selects a decoder. Only the actual frames can confirm JOC.
        let mut reps: Vec<(roxmltree::Node, roxmltree::Node)> = period.children().filter(|n| n.has_tag_name("AdaptationSet")).flat_map(|a| a.children().filter(|n| n.has_tag_name("Representation")).map(move |r| (a, r))).filter(|(a, r)| {
            let mime = r.attribute("mimeType").or_else(|| a.attribute("mimeType")).unwrap_or("");
            mime.is_empty() || mime.starts_with("audio/")
        }).collect();
        let rank = |codecs: &str| match codecs {
            c if c.contains("ec-3") => 0,
            c if c.contains("ac-3") => 1,
            c if c.contains("flac") => 2,
            _ => 3,
        };
        reps.sort_by_key(|(_, r)| rank(r.attribute("codecs").unwrap_or("")));
        let (set, rep) = reps.into_iter().find(|(_, r)| rank(r.attribute("codecs").unwrap_or("")) < 3).ok_or_else(|| anyhow::anyhow!("the manifest has no Dolby or FLAC rendition"))?;
        let codecs = rep.attribute("codecs").unwrap_or("");
        let kind = if codecs.contains("ec-3") || codecs.contains("ac-3") { Kind::Dolby } else { Kind::Flac };
        let bandwidth = rep.attribute("bandwidth").and_then(|v| v.parse().ok()).or_else(|| bitrate_hint.map(|k| k.saturating_mul(1000))).unwrap_or(0);
        // The representation id carries `NAME,samplerate,bits` when the attributes don't.
        let id_field = |n: usize| rep.attribute("id").and_then(|id| id.split(',').nth(n)).and_then(|v| v.trim().parse::<u32>().ok());
        let sample_rate = rep.attribute("audioSamplingRate").or_else(|| set.attribute("audioSamplingRate")).and_then(|v| v.parse().ok()).or_else(|| id_field(1)).or(rate_hint).unwrap_or(match kind { Kind::Dolby => 48_000, Kind::Flac => 44_100 });
        let bit_depth = rep.attribute("audioBitsPerSample").or_else(|| set.attribute("audioBitsPerSample")).and_then(|v| v.parse().ok()).or_else(|| id_field(2)).or(depth_hint).unwrap_or(16);
        // SegmentTemplate and BaseURL may sit on any level from the representation up.
        fn up<'a, 'i>(n: roxmltree::Node<'a, 'i>, tag: &str) -> Option<roxmltree::Node<'a, 'i>> {
            let mut cur = Some(n);
            while let Some(c) = cur {
                if let Some(found) = c.children().find(|k| k.has_tag_name(tag)) {
                    return Some(found);
                }
                cur = c.parent();
            }
            None
        }
        let template = up(rep, "SegmentTemplate").ok_or_else(|| anyhow::anyhow!("the rendition has no segment template"))?;
        let base = {
            let mut cur = Some(rep);
            let mut found = None;
            while let Some(c) = cur {
                if let Some(b) = c.children().find(|k| k.has_tag_name("BaseURL")).and_then(|b| b.text()) {
                    found = Some(b.trim().to_owned());
                    break;
                }
                cur = c.parent();
            }
            match found {
                Some(b) => base.join(&b)?,
                None => base,
            }
        };
        let address = |pattern: &str, number: u64, time: u64| -> anyhow::Result<String> {
            let mut s = pattern.replace("$RepresentationID$", rep.attribute("id").unwrap_or(""));
            s = s.replace("$Bandwidth$", &bandwidth.to_string());
            s = s.replace("$Time$", &time.to_string());
            // $Number$ or $Number%05d$.
            while let Some(start) = s.find("$Number") {
                let end = s[start + 1..].find('$').map(|i| start + i + 2).ok_or_else(|| anyhow::anyhow!("unclosed $Number$"))?;
                let token = &s[start + 1..end - 1];
                let width = token.split('%').nth(1).and_then(|w| w.trim_start_matches('0').trim_end_matches('d').parse::<usize>().ok());
                let text = match width {
                    Some(w) => format!("{number:0w$}"),
                    None => number.to_string(),
                };
                s.replace_range(start..end, &text);
            }
            Ok(if url::Url::parse(&s).is_ok() { s } else { base.join(&s)?.into() })
        };
        let timescale: u64 = template.attribute("timescale").and_then(|v| v.parse().ok()).unwrap_or(1);
        let start: u64 = template.attribute("startNumber").and_then(|v| v.parse().ok()).unwrap_or(1);
        let init = address(template.attribute("initialization").ok_or_else(|| anyhow::anyhow!("no initialization segment"))?, start, 0)?;
        let media = template.attribute("media").ok_or_else(|| anyhow::anyhow!("no media template"))?;
        let mut segments = Vec::new();
        let mut starts = Vec::new();
        anyhow::ensure!(timescale > 0, "invalid DASH timescale");
        if let Some(timeline) = template.children().find(|n| n.has_tag_name("SegmentTimeline")) {
            let (mut time, mut number) = (0u64, start);
            for s in timeline.children().filter(|n| n.has_tag_name("S")) {
                if let Some(t) = s.attribute("t").and_then(|v| v.parse::<u64>().ok()) {
                    time = t;
                }
                let d: u64 = s.attribute("d").and_then(|v| v.parse().ok()).ok_or_else(|| anyhow::anyhow!("a segment has no duration"))?;
                anyhow::ensure!(d > 0, "invalid DASH segment duration");
                let r: i64 = s.attribute("r").and_then(|v| v.parse().ok()).unwrap_or(0);
                let count = if r < 0 {
                    // Repeats until the period ends.
                    ((period_ms as u128 * timescale as u128 / 1000).saturating_sub(time as u128) / d as u128) as u64
                } else {
                    r as u64 + 1
                };
                for _ in 0..count {
                    anyhow::ensure!(segments.len() < 100_000, "the rendition lists too many segments");
                    starts.push(time as f64 / timescale as f64);
                    segments.push(address(media, number, time)?);
                    time += d;
                    number += 1;
                }
            }
        } else if let Some(d) = template.attribute("duration").and_then(|v| v.parse::<u64>().ok()) {
            anyhow::ensure!(d > 0, "invalid DASH segment duration");
            let total = period_ms as u128 * timescale as u128 / 1000;
            let count = total.div_ceil(d as u128) as u64;
            anyhow::ensure!(count > 0 && count < 100_000, "the rendition's length is unknown");
            for i in 0..count {
                starts.push(i as f64 * d as f64 / timescale as f64);
                segments.push(address(media, start + i, i * d)?);
            }
        }
        anyhow::ensure!(!segments.is_empty(), "the rendition lists no segments");
        Ok(Self { init, segments, starts, duration_ms: period_ms, bandwidth, kind, sample_rate, bit_depth })
    }
}

/// `PT3M23.648S` and friends, in milliseconds.
fn duration_attr(v: Option<&str>) -> Option<u64> {
    let s = v?.strip_prefix("PT")?;
    let (mut ms, mut num) = (0u64, String::new());
    for c in s.chars() {
        match c {
            '0'..='9' | '.' => num.push(c),
            'H' => { ms += (num.parse::<f64>().ok()? * 3_600_000.0) as u64; num.clear(); }
            'M' => { ms += (num.parse::<f64>().ok()? * 60_000.0) as u64; num.clear(); }
            'S' => { ms += (num.parse::<f64>().ok()? * 1000.0) as u64; num.clear(); }
            _ => return None,
        }
    }
    Some(ms)
}

/// The decoder exposes the primary frame header but skips addbsi. Walk the
/// optional BSI fields (ATSC A/52, Annex E) to the type A extension.
/// A truncated header must never turn an ordinary bed into an Atmos claim.
fn has_joc(frame: &[u8], h: &filmcraft_ac3::Header) -> std::io::Result<bool> {
    use symphonia::core::io::{BitReaderLtr, ReadBitsLtr};
    if !h.is_eac3() || h.strmtyp != 0 || h.substreamid != 0 {
        return Ok(false);
    }
    let mut bits = BitReaderLtr::new(frame);
    bits.ignore_bits(50)?; // through dialnorm
    let mode = h.acmod;
    let programs = if mode == 0 { 2 } else { 1 };
    for program in 0..programs {
        if program != 0 { bits.ignore_bits(5)?; }
        if bits.read_bool()? { bits.ignore_bits(8)?; }
    }
    if bits.read_bool()? { // mixmdate
        if mode > 2 { bits.ignore_bits(2)?; }
        if mode > 2 && mode & 1 != 0 { bits.ignore_bits(6)?; }
        if mode & 4 != 0 { bits.ignore_bits(6)?; }
        if h.lfeon && bits.read_bool()? { bits.ignore_bits(5)?; }
        for _ in 0..=programs {
            if bits.read_bool()? { bits.ignore_bits(6)?; }
        }
        let mix_bits = match bits.read_bits_leq32(2)? {
            1 => 5,
            2 => 12,
            3 => (bits.read_bits_leq32(5)? + 2) * 8,
            _ => 0,
        };
        bits.ignore_bits(mix_bits)?;
        if mode < 2 {
            for _ in 0..programs {
                if bits.read_bool()? { bits.ignore_bits(14)?; }
            }
        }
        if bits.read_bool()? {
            for _ in 0..h.blocks {
                if h.blocks == 1 || bits.read_bool()? { bits.ignore_bits(5)?; }
            }
        }
    }
    if bits.read_bool()? { // infomdate
        bits.ignore_bits(match mode { 2 => 9, 6 | 7 => 7, _ => 5 })?;
        for _ in 0..programs {
            if bits.read_bool()? { bits.ignore_bits(8)?; }
        }
        if h.sample_rate >= 32_000 { bits.ignore_bits(1)?; }
    }
    if h.blocks != 6 { bits.ignore_bits(1)?; } // convsync
    if !bits.read_bool()? || bits.read_bits_leq32(6)? == 0 {
        return Ok(false);
    }
    let extensions = bits.read_bits_leq32(8)?;
    let complexity = bits.read_bits_leq32(8)?;
    Ok(extensions & 1 != 0 && (1..=16).contains(&complexity))
}

/// What a Dolby decode has so far: the stereo downmix, and what the first decoded
/// primary frame said about the stream.
struct DolbyMix {
    pcm: Vec<u8>,
    rate: u32,
    /// Coded channels of the source layout, before the stereo downmix.
    channels: u16,
    atmos: bool,
    codec: &'static str,
}

/// The next syncframe at or after `from` that both parses and fits inside the
/// payload. Steps a single byte past anything that only looks like one, so a
/// false syncword costs one byte rather than the rest of the payload.
fn next_syncframe(payload: &[u8], from: usize) -> Option<(usize, filmcraft_ac3::Header)> {
    let mut i = from;
    while i + 7 <= payload.len() {
        if payload[i] != 0x0B || payload[i + 1] != 0x77 {
            i += 1;
            continue;
        }
        let Ok(h) = parse_header(&payload[i..]) else { i += 1; continue };
        if h.frame_bytes == 0 || i + h.frame_bytes > payload.len() {
            i += 1;
            continue;
        }
        return Some((i, h));
    }
    None
}

/// Whether the payload holds at least one primary syncframe, by the same test the
/// decode applies — how a demuxed track proves it is the Dolby one.
fn has_primary_syncframe(payload: &[u8]) -> bool {
    let mut i = 0;
    while let Some((at, h)) = next_syncframe(payload, i) {
        if h.is_primary() {
            return true;
        }
        i = at + h.frame_bytes;
    }
    false
}

/// One payload's primary frames, decoded and folded into the running downmix in
/// byte order. The first decoded frame decides the codec label and the JOC claim.
fn decode_primary_frames(payload: &[u8], decoder: &mut Decoder, mix: &mut DolbyMix, pcm_limit: usize) -> anyhow::Result<()> {
    let mut i = 0;
    while let Some((at, h)) = next_syncframe(payload, i) {
        i = at + h.frame_bytes;
        if !h.is_primary() {
            continue;
        }
        let frame = &payload[at..at + h.frame_bytes];
        match decoder.decode(frame) {
            Ok(d) => {
                if mix.rate == 0 {
                    mix.rate = d.header.sample_rate;
                    mix.channels = d.header.channels().max(1) as u16;
                    if d.header.is_eac3() {
                        mix.codec = "E-AC-3";
                        mix.atmos = has_joc(frame, &d.header).unwrap_or(false);
                    }
                }
                downmix(&d.channels, &mut mix.pcm, pcm_limit)?;
            }
            // Enhanced coupling / AHT and the like: this copy can't play, so the
            // caller falls back to the addon's next one.
            Err(filmcraft_ac3::Error::Unsupported(why)) => anyhow::bail!("the Dolby stream uses {why}"),
            Err(_) => {}
        }
    }
    Ok(())
}

/// DASH and single-file responses share this path so a misleading codec
/// hint cannot affect the badge, upgrade ranking or native handoff.
fn decode_dolby(bytes: impl Into<Bytes>, bitrate_kbps: u32) -> anyhow::Result<Audio> {
    decode_dolby_with_limit(bytes, bitrate_kbps, usize::MAX)
}

fn decode_dolby_with_limit(bytes: impl Into<Bytes>, bitrate_kbps: u32, pcm_limit: usize) -> anyhow::Result<Audio> {
    let bytes = bytes.into();
    let mut decoder = Decoder::new();
    let mut mix = DolbyMix { pcm: Vec::new(), rate: 0, channels: 0, atmos: false, codec: "AC-3" };
    for payload in mdat_payloads(bytes.as_ref()) {
        decode_primary_frames(payload, &mut decoder, &mut mix, pcm_limit)?;
    }
    finish_dolby(bytes, bitrate_kbps, mix, true, None)
}

fn finish_dolby(bytes: Bytes, bitrate_kbps: u32, mix: DolbyMix, single: bool, _packets: Option<&[u8]>) -> anyhow::Result<Audio> {
    anyhow::ensure!(mix.rate > 0, "no Dolby syncframes in the rendition");
    let source_size = bytes.len() as u64;
    let duration_ms = mix.pcm.len() as u64 / 4 * 1000 / mix.rate as u64;
    anyhow::ensure!(duration_ms > 0, "the rendition decoded to nothing");
    Ok(Audio {
        #[cfg(target_os = "macos")]
        native: if mix.atmos && single { native_source(bytes.as_ref()) } else { None },
        #[cfg(windows)]
        native: if single {
            crate::native_atmos::Source::from_mp4(bytes, _packets, mix.atmos, mix.pcm.len() / 4)
        } else { None },
        pcm: mix.pcm, sample_rate: mix.rate, duration_ms, codec: mix.codec, atmos: mix.atmos, source_size,
        bitrate_kbps: if bitrate_kbps > 0 { bitrate_kbps } else { (source_size * 8 / duration_ms) as u32 },
        // Windows can also play ordinary DD+ in surround. The PCM transport
        // stays stereo independently of the encoded layout.
        bit_depth: 0, verified_bit_depth: None, channels: if cfg!(windows) || mix.atmos { mix.channels } else { 2 },
        decoded_float: false, progressive: None,
    })
}

/// One selected audio track out of a direct (non-DASH) Dolby MP4. A direct file can
/// carry several audio tracks, and the whole-file scan folds every track's frames
/// into one buffer in file order; the demuxer's track boundaries say which bytes
/// belong to which track, so the first track carrying a primary syncframe is the
/// one decoded, its frames in packet order. AVPlayer cannot be pointed at a chosen
/// track, so a file with more than one track stays on this stereo decode. A file
/// the demuxer cannot read keeps the whole-file scan.
pub(crate) fn decode_dolby_track(bytes: impl Into<Bytes>, bitrate_kbps: u32) -> anyhow::Result<Audio> {
    decode_dolby_track_with_limit(bytes, bitrate_kbps, usize::MAX)
}

/// The same decode for a local file: every PCM append is checked against
/// `pcm_limit` before growth, and the extracted track packets or bounded
/// sample-table extraction share the bound. Streaming callers keep the old
/// `decode_dolby_track` entry point and its limits.
pub(crate) fn decode_dolby_track_with_limit(bytes: impl Into<Bytes>, bitrate_kbps: u32, pcm_limit: usize) -> anyhow::Result<Audio> {
    let bytes = bytes.into();
    let limit = pcm_limit.min(MAX_DEMUX_BYTES);
    let staged = match demux_track_payloads(&bytes, limit) {
        Some(staged) => Some(staged),
        // Past the staging bound, follow the sample tables directly instead of
        // losing track boundaries to the whole-mdat scan.
        None if bytes.len() > limit => sample_table_track_payloads(bytes.as_ref(), limit),
        None => None,
    };
    let Some((tracks, payloads)) = staged else {
        log::debug!("Dolby MP4: not demuxable, scanning every mdat");
        return decode_dolby_with_limit(bytes, bitrate_kbps, pcm_limit);
    };
    let Some(track) = select_dolby_track(&tracks, &payloads) else {
        anyhow::bail!("no Dolby syncframes in the rendition");
    };
    let mut decoder = Decoder::new();
    let mut mix = DolbyMix { pcm: Vec::new(), rate: 0, channels: 0, atmos: false, codec: "AC-3" };
    let (buf, lens) = &payloads[&track];
    let mut start = 0usize;
    for &len in lens {
        let end = start.checked_add(len).ok_or_else(|| anyhow::anyhow!("Dolby track packet lengths overflow"))?;
        let payload = buf.get(start..end).ok_or_else(|| anyhow::anyhow!("Dolby track packet lies outside its payload"))?;
        decode_primary_frames(payload, &mut decoder, &mut mix, pcm_limit)?;
        start = end;
    }
    finish_dolby(bytes, bitrate_kbps, mix, tracks.len() == 1, Some(buf))
}

/// One track's packet bytes in one buffer, with each packet's length.
type TrackPayloads = HashMap<u32, (Vec<u8>, Vec<usize>)>;

/// Every track's packet payloads out of an MP4, read through the same demuxer the
/// FLAC path uses. `None` when the file doesn't demux.
fn demux_track_payloads(bytes: &Bytes, limit: usize) -> Option<(Vec<u32>, TrackPayloads)> {
    // Past the staging bound, skip the demuxer so the caller can follow its
    // sample table or mdat scan without paying to stage a track copy.
    if bytes.len() > limit { return None; }
    // A trait-object source must own its bytes. Bytes lets the demuxer share
    // the caller's immutable buffer instead of copying the whole file again.
    let whole = bytes.clone();
    let mss = MediaSourceStream::new(Box::new(SegmentedBytes::new(vec![whole])), Default::default());
    let mut hint = Hint::new();
    hint.mime_type("audio/mp4");
    let probed = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default()).ok()?;
    let mut format = probed.format;
    let tracks: Vec<u32> = format.tracks().iter().map(|track| track.id).collect();
    let mut payloads: TrackPayloads = HashMap::new();
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymphoniaError::ResetRequired) => continue,
            Err(_) => return None,
        };
        let (buf, lens) = payloads.entry(packet.track_id()).or_default();
        let total = buf.len().checked_add(packet.data.len()).filter(|&total| total <= limit)?;
        buf.reserve(total - buf.len());
        buf.extend_from_slice(&packet.data);
        lens.push(packet.data.len());
    }
    Some((tracks, payloads))
}

/// The first track, in the demuxer's order, whose payloads carry a primary
/// syncframe. Symphonia 0.5's MP4 reader leaves an E-AC-3 sample entry's codec
/// parameters empty, so there is no track type to ask — the frames themselves are
/// the track's credentials.
fn select_dolby_track(tracks: &[u32], payloads: &TrackPayloads) -> Option<u32> {
    tracks.iter().copied().find(|&track| payloads.get(&track).is_some_and(has_primary_payloads))
}

fn has_primary_payloads((buf, lens): &(Vec<u8>, Vec<usize>)) -> bool {
    let mut start = 0usize;
    lens.iter().any(|&len| {
        let Some(payload) = start.checked_add(len).and_then(|end| buf.get(start..end)) else { return false };
        let found = has_primary_syncframe(payload);
        start += len;
        found
    })
}

/// One box starting at `at`: kind, body and the offset just past it.
fn box_at(bytes: &[u8], at: usize) -> Option<(&[u8], &[u8], usize)> {
    let size = u64::from(be32(bytes, at)?);
    let left = (bytes.len() - at) as u64;
    let (header, end) = match size {
        0 => (8u64, left),
        1 => (16, be64(bytes, at + 8)?),
        n => (8, n),
    };
    if header > end || end > left { return None; }
    let kind = bytes.get(at + 4..at + 8)?;
    let body_start = at + header as usize;
    let end = at + end as usize;
    Some((kind, &bytes[body_start..end], end))
}

/// The unique box of `kind` in `boxes`, matching the complete-box walk the
/// local-file validation uses.
fn unique_box<'a>(mut boxes: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let mut found = None;
    while !boxes.is_empty() {
        let (found_kind, body, end) = box_at(boxes, 0)?;
        if found_kind == kind && found.replace(body).is_some() { return None; }
        boxes = &boxes[end..];
    }
    found
}

/// One audio track's referenced sample bytes copied out in sample order within
/// `limit`. `None` for tables this minimal sample-table reader does not cover,
/// or when the referenced bytes exceed the bound.
fn sample_table_track(body: &[u8], bytes: &[u8], limit: usize) -> Option<(Vec<u8>, Vec<usize>)> {
    let mdia = unique_box(body, b"mdia")?;
    if unique_box(mdia, b"hdlr")?.get(8..12)? != b"soun" { return Some((Vec::new(), Vec::new())); }
    let minf = unique_box(mdia, b"minf")?;
    let stbl = unique_box(minf, b"stbl")?;
    let stsz = unique_box(stbl, b"stsz")?;
    let fixed_size = be32(stsz, 4)?;
    let sample_count = be32(stsz, 8)?;
    let sizes = if fixed_size == 0 {
        let len = (sample_count as usize).checked_mul(4)?;
        stsz.get(12..12usize.checked_add(len)?)?
    } else {
        &[][..]
    };
    let stsc = unique_box(stbl, b"stsc")?;
    let stsc_count = be32(stsc, 4)?;
    let stsc_len = (stsc_count as usize).checked_mul(12)?;
    let stsc_entries = stsc.get(8..8usize.checked_add(stsc_len)?)?;
    let mut previous = 0;
    for i in 0..stsc_count as usize {
        let first_chunk = be32(stsc_entries, i * 12)?;
        let per_chunk = be32(stsc_entries, i * 12 + 4)?;
        if first_chunk == 0 || per_chunk == 0 || (i > 0 && first_chunk < previous) { return None; }
        previous = first_chunk;
    }
    let (offsets, stride, chunk_count) = match unique_box(stbl, b"stco") {
        Some(stco) => {
            let count = be32(stco, 4)?;
            let len = (count as usize).checked_mul(4)?;
            (stco.get(8..8usize.checked_add(len)?)?, 4usize, count)
        }
        None => {
            let co64 = unique_box(stbl, b"co64")?;
            let count = be32(co64, 4)?;
            let len = (count as usize).checked_mul(8)?;
            (co64.get(8..8usize.checked_add(len)?)?, 8usize, count)
        }
    };
    if sample_count == 0 { return Some((Vec::new(), Vec::new())); }
    if stsc_count == 0 { return None; }
    // Packet lengths stay alongside the copied bytes, so stage only a table whose
    // payload and length entries both fit the caller's bound. The sizes slice was
    // checked above, so a fixed-size table rejects a huge count before allocation.
    let (payload_bytes, packets) = if fixed_size > 0 {
        let packets = sample_count as usize;
        (packets.checked_mul(fixed_size as usize)?, packets)
    } else {
        let (mut payload_bytes, mut packets) = (0usize, 0usize);
        for size in sizes.chunks_exact(4) {
            let size = be32(size, 0)? as usize;
            if size > 0 {
                payload_bytes = payload_bytes.checked_add(size)?;
                packets = packets.checked_add(1)?;
            }
        }
        (payload_bytes, packets)
    };
    let staged = payload_bytes.checked_add(packets.checked_mul(std::mem::size_of::<usize>())?)?;
    if staged > limit { return None; }
    let mut buf = Vec::new();
    buf.try_reserve_exact(payload_bytes).ok()?;
    let mut lens = Vec::new();
    lens.try_reserve_exact(packets).ok()?;
    let mut sample = 0u32;
    let mut entry = 0usize;
    let mut first_chunk = be32(stsc_entries, 0)?;
    let mut per_chunk = be32(stsc_entries, 4)?;
    for chunk in 0..chunk_count {
        let number = chunk + 1;
        while entry + 1 < stsc_count as usize && be32(stsc_entries, (entry + 1) * 12)? <= number {
            entry += 1;
            first_chunk = be32(stsc_entries, entry * 12)?;
            per_chunk = be32(stsc_entries, entry * 12 + 4)?;
        }
        if number < first_chunk { continue; }
        let chunk_offset = if stride == 4 { u64::from(be32(offsets, chunk as usize * 4)?) } else { be64(offsets, chunk as usize * 8)? };
        let mut within = 0u64;
        for _ in 0..per_chunk {
            if sample >= sample_count { break; }
            let size = if fixed_size > 0 { fixed_size } else { be32(sizes, sample as usize * 4)? };
            if size == 0 {
                sample += 1;
                continue;
            }
            let start = usize::try_from(chunk_offset.checked_add(within)?).ok()?;
            let end = start.checked_add(size as usize)?;
            let data = bytes.get(start..end)?;
            let total = buf.len().checked_add(data.len())?;
            if total > limit { return None; }
            buf.extend_from_slice(data);
            lens.push(data.len());
            within += u64::from(size);
            sample += 1;
        }
        if sample >= sample_count { break; }
    }
    (sample == sample_count).then_some((buf, lens))
}

/// A bounded fallback for a non-fragmented MP4 past the staging bound: read
/// each audio track's sample table in place and copy only the first track with
/// a primary syncframe, preserving its sample boundaries without staging the
/// whole file. Fragmented or unsupported tables keep the zero-copy mdat scan.
fn sample_table_track_payloads(bytes: &[u8], limit: usize) -> Option<(Vec<u32>, TrackPayloads)> {
    let mut rest = bytes;
    let mut moov = None;
    let mut fragmented = false;
    while !rest.is_empty() {
        let (kind, body, end) = box_at(rest, 0)?;
        match kind {
            b"moov" => if moov.replace(body).is_some() { return None; },
            b"moof" => fragmented = true,
            _ => {}
        }
        rest = &rest[end..];
    }
    if fragmented { return None; }
    let moov = moov?;
    let mut rest = moov;
    let mut tracks = Vec::new();
    let mut selected = None;
    while !rest.is_empty() {
        let (kind, body, end) = box_at(rest, 0)?;
        if kind == b"trak" {
            let track = tracks.len() as u32;
            tracks.push(track);
            if selected.is_none() {
                let payload = sample_table_track(body, bytes, limit)?;
                if has_primary_payloads(&payload) { selected = Some((track, payload)); }
            }
        }
        rest = &rest[end..];
    }
    let mut payloads = HashMap::new();
    if let Some((track, payload)) = selected { payloads.insert(track, payload); }
    Some((tracks, payloads))
}

/// A seekable view over the init segment and media fragments. Symphonia's MP4
/// reader can cross fragment boundaries without first copying the encoded track.
struct SegmentedBytes {
    parts: Vec<bytes::Bytes>,
    starts: Vec<u64>,
    len: u64,
    pos: u64,
}

impl SegmentedBytes {
    fn new(parts: Vec<bytes::Bytes>) -> Self {
        let parts: Vec<_> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        let mut starts = Vec::with_capacity(parts.len() + 1);
        starts.push(0);
        for part in &parts {
            starts.push(starts.last().copied().unwrap_or_default() + part.len() as u64);
        }
        let len = starts.last().copied().unwrap_or_default();
        Self { parts, starts, len, pos: 0 }
    }
}

impl std::io::Read for SegmentedBytes {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() || self.pos >= self.len { return Ok(0); }
        let mut written = 0;
        while written < out.len() && self.pos < self.len {
            let idx = self.starts.partition_point(|&start| start <= self.pos).saturating_sub(1);
            let offset = (self.pos - self.starts[idx]) as usize;
            let part = &self.parts[idx];
            let count = (part.len() - offset).min(out.len() - written);
            out[written..written + count].copy_from_slice(&part[offset..offset + count]);
            written += count;
            self.pos += count as u64;
        }
        Ok(written)
    }
}

impl std::io::Seek for SegmentedBytes {
    fn seek(&mut self, from: std::io::SeekFrom) -> std::io::Result<u64> {
        let pos = match from {
            std::io::SeekFrom::Start(pos) => pos as i128,
            std::io::SeekFrom::Current(off) => self.pos as i128 + off as i128,
            std::io::SeekFrom::End(off) => self.len as i128 + off as i128,
        };
        if pos < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = pos as u64;
        Ok(self.pos)
    }
}

impl MediaSource for SegmentedBytes {
    fn is_seekable(&self) -> bool { true }
    fn byte_len(&self) -> Option<u64> { Some(self.len) }
}

/// Reads native channel count and the STREAMINFO bits-per-sample from a fragmented
/// MP4 init segment when available.
fn probe_flac_init(init: &bytes::Bytes) -> Option<(u16, Option<u32>)> {
    let mss = MediaSourceStream::new(Box::new(SegmentedBytes::new(vec![init.clone()])), Default::default());
    let mut hint = Hint::new();
    hint.mime_type("audio/mp4");
    let probed = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default()).ok()?;
    let params = &probed.format.default_track()?.codec_params;
    let channels = params.channels.map(|c| c.count() as u16);
    // isomp4 fills in whichever field the FLAC-in-MP4 init exposed; 0 would mean
    // "not stated", not a depth, so it reads as unknown.
    let bits = params.bits_per_sample.or(params.bits_per_coded_sample).filter(|&b| b > 0);
    Some((channels?, bits))
}

/// The FLAC track inside the (fragmented) MP4, decoded to interleaved stereo float32
/// PCM. The encoded fragments stay separate and aren't copied into a second
/// whole-track buffer. Also returns the source's native channel count (0 if mixed)
/// and the STREAMINFO bits-per-sample when the init declared one.
fn decode_flac(parts: Vec<bytes::Bytes>) -> anyhow::Result<(Vec<u8>, u32, u16, Option<u32>)> {
    let mss = MediaSourceStream::new(Box::new(SegmentedBytes::new(parts)), Default::default());
    let mut hint = Hint::new();
    hint.mime_type("audio/mp4");
    let probed = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())?;
    let mut format = probed.format;
    let track = format.default_track().ok_or_else(|| anyhow::anyhow!("the FLAC rendition has no track"))?;
    let track_id = track.id;
    // The encoded depth the FLAC STREAMINFO states it (the manifest's declared
    // number stays advisory, so a wrong one can't pass 16-bit samples as 24-bit).
    let encoded_bits = track.codec_params.bits_per_sample.or(track.codec_params.bits_per_coded_sample).filter(|&b| b > 0);
    // Don't seed the rate from `codec_params.sample_rate`: a fragmented MP4's init often
    // states the container timescale there (48 kHz), not the FLAC's true rate, and the
    // player would then pull 44.1 kHz samples at 48 kHz — a song that plays sped up.
    // The decoded frames' spec is authoritative, so read the rate from them.
    let mut rate = 0u32;
    let mut src_channels: Option<u16> = None;
    let mut mixed_channels = false;
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut pcm: Vec<u8> = Vec::new();
    // Reused across frames, re-made only when a later frame needs more room.
    let mut buf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymphoniaError::ResetRequired) => continue,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            // A damaged packet shouldn't lose the rest of the song.
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(e) => return Err(e.into()),
        };
        let spec = *decoded.spec();
        // The decoded frame's own spec is the ground truth for the rate; use it over the
        // container's declared value so the PCM's length and its rate always agree.
        rate = spec.rate;
        let channels = spec.channels.count();
        match src_channels {
            None => src_channels = Some(channels as u16),
            Some(prev) if prev != channels as u16 => mixed_channels = true,
            _ => {}
        }
        let sb = match &mut buf {
            Some(sb) if sb.capacity() >= decoded.capacity() as usize * channels => sb,
            slot => slot.insert(SampleBuffer::new(decoded.capacity() as u64, spec)),
        };
        sb.copy_interleaved_ref(decoded);
        let samples = sb.samples();
        if channels < 2 {
            for &s in samples {
                let v = s.to_le_bytes();
                pcm.extend_from_slice(&v);
                pcm.extend_from_slice(&v);
            }
        } else {
            for frame in samples.chunks_exact(channels) {
                pcm.extend_from_slice(&frame[0].to_le_bytes());
                pcm.extend_from_slice(&frame[1].to_le_bytes());
            }
        }
    }
    anyhow::ensure!(rate > 0, "the FLAC rendition states no sample rate");
    let ch = if mixed_channels { 0 } else { src_channels.unwrap_or(0) };
    Ok((pcm, rate, ch, encoded_bits))
}

/// Top-level mdat payloads of an (fragmented) MP4.
pub(crate) fn mdat_payloads(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let size = u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        let kind = &bytes[i + 4..i + 8];
        let (header, size) = match size {
            1 if i + 16 <= bytes.len() => (16, u64::from_be_bytes(bytes[i + 8..i + 16].try_into().unwrap()) as usize),
            0 => (8, bytes.len() - i),
            _ => (8, size),
        };
        if size < header || size > bytes.len() - i {
            break;
        }
        if kind == b"mdat" {
            out.push(&bytes[i + header..i + size]);
        }
        i += size;
    }
    out
}

/// The bytes a stereo i16 downmix of `frames` adds, refusing overflow and any
/// total past the budget before the PCM buffer grows.
fn pcm_growth(current: usize, frames: usize, limit: usize) -> anyhow::Result<usize> {
    let added = frames.checked_mul(4).ok_or_else(|| anyhow::anyhow!("decoded PCM size overflow"))?;
    let next = current.checked_add(added).ok_or_else(|| anyhow::anyhow!("decoded PCM size overflow"))?;
    anyhow::ensure!(next <= limit, "decoded Dolby PCM exceeds the {limit}-byte budget");
    Ok(next)
}

/// The 5.1 bed (WAV order L R C LFE Ls Rs) folded to stereo, centre and surrounds
/// at -3 dB, LFE left out; smaller layouts keep their front pair.
fn downmix(channels: &[Vec<f32>], pcm: &mut Vec<u8>, limit: usize) -> anyhow::Result<()> {
    let n = channels.first().map_or(0, Vec::len);
    let next = pcm_growth(pcm.len(), n, limit)?;
    pcm.reserve_exact(next - pcm.len());
    let sample = |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16;
    let mut push = |l: f32, r: f32| {
        pcm.extend_from_slice(&sample(l).to_le_bytes());
        pcm.extend_from_slice(&sample(r).to_le_bytes());
    };
    const C: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match channels.len() {
        0 => {}
        1 => for i in 0..n { push(channels[0][i], channels[0][i]); },
        2 => for i in 0..n { push(channels[0][i], channels[1][i]); },
        // L R C
        3 => for i in 0..n { push(channels[0][i] + C * channels[2][i], channels[1][i] + C * channels[2][i]); },
        // L R Ls Rs
        4 => for i in 0..n { push(channels[0][i] + C * channels[2][i], channels[1][i] + C * channels[3][i]); },
        // L R C Ls Rs
        5 => for i in 0..n { push(channels[0][i] + C * (channels[2][i] + channels[3][i]), channels[1][i] + C * (channels[2][i] + channels[4][i])); },
        // L R C LFE Ls Rs
        _ => for i in 0..n { push(channels[0][i] + C * (channels[2][i] + channels[4][i]), channels[1][i] + C * (channels[2][i] + channels[5][i])); },
    }
    Ok(())
}

fn wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

#[cfg(test)]
fn test_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

/// A valid mono 48 kHz E-AC-3 syncframe with zero audio coefficients: 256
/// samples (one block), which the stereo i16 downmix turns into 1024 bytes.
#[cfg(test)]
pub(crate) fn test_dolby_frame() -> Vec<u8> {
    test_dolby_frame_with(false)
}

#[cfg(test)]
pub(crate) fn test_atmos_dolby_frame() -> Vec<u8> {
    test_dolby_frame_with(true)
}

#[cfg(test)]
fn test_dolby_frame_with(joc: bool) -> Vec<u8> {
    struct Bits { bytes: Vec<u8>, bit: usize }
    impl Bits {
        fn put(&mut self, bits: u32, value: u32) {
            for i in (0..bits).rev() {
                if self.bit.is_multiple_of(8) { self.bytes.push(0); }
                if (value >> i) & 1 != 0 {
                    let at = self.bit / 8;
                    self.bytes[at] |= 1 << (7 - self.bit % 8);
                }
                self.bit += 1;
            }
        }
    }
    let words: u32 = 32;
    let mut w = Bits { bytes: Vec::new(), bit: 0 };
    w.put(16, 0x0B77);
    w.put(2, 0); // strmtyp: independent
    w.put(3, 0); // substreamid
    w.put(11, words - 1);
    w.put(2, 0); // 48 kHz
    w.put(2, 0); // one block
    w.put(3, 1); // mono
    w.put(1, 0); // lfeon
    w.put(5, 16); // bsid: E-AC-3
    w.put(5, 31); // dialnorm
    w.put(1, 0); // compre
    w.put(1, 0); // mixmdate
    w.put(1, 0); // infomdate
    w.put(1, 0); // convsync
    if joc {
        w.put(1, 1); // addbsie
        w.put(6, 1); // addbsil: two bytes
        w.put(8, 1); // flag extension type A (JOC)
        w.put(8, 8); // complexity 1..=16
    } else {
        w.put(1, 0); // addbsie
    }
    w.put(2, 0); // snroffststr
    w.put(8, 0); // transproce … spxattene
    w.put(2, 1); // chexpstr[0]: D15 exponents
    w.put(1, 0); // convexpstre
    w.put(10, 0); // frmcsnroffst, frmfsnroffst
    w.put(1, 0); // dynrnge
    w.put(1, 0); // spxinu
    w.put(6, 0); // chbwcod
    w.put(4, 10); // absolute exponent
    for _ in 0..24 { w.put(7, 62); } // zero deltas
    w.put(2, 0); // gainrng
    w.put(1, 0); // convsnroffste
    let mut bytes = w.bytes;
    bytes.resize(words as usize * 2, 0);
    bytes
}

/// A minimal single-track E-AC-3 MP4 Symphonia can demux, with one packet per
/// passed frame. The moov carries the sample tables and mdat holds the frames.
#[cfg(test)]
pub(crate) fn test_dolby_mp4(frames: &[&[u8]]) -> Vec<u8> {
    fn put_u32(out: &mut [u8], at: usize, value: u32) {
        out[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
    assert!(!frames.is_empty());
    let ftyp = test_box(b"ftyp", b"M4A \0\0\0\0isom");
    let samples = frames.len() as u32;
    let duration = samples * 256;
    let build_moov = |chunk_offset: u32| {
        let mut mvhd = vec![0u8; 26];
        put_u32(&mut mvhd, 12, 48_000);
        put_u32(&mut mvhd, 16, duration);
        put_u32(&mut mvhd, 20, 0x0001_0000);
        mvhd[24] = 1;
        let mut tkhd = vec![0u8; 38];
        put_u32(&mut tkhd, 12, 1);
        put_u32(&mut tkhd, 20, duration);
        tkhd[36] = 1;
        let mut mdhd = vec![0u8; 24];
        put_u32(&mut mdhd, 12, 48_000);
        put_u32(&mut mdhd, 16, duration);
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(b"soun");
        let mvhd = test_box(b"mvhd", &mvhd);
        let tkhd = test_box(b"tkhd", &tkhd);
        let mdhd = test_box(b"mdhd", &mdhd);
        let hdlr = test_box(b"hdlr", &hdlr);
        let mut stsd = vec![0u8; 8];
        put_u32(&mut stsd, 4, 1);
        stsd.extend(test_box(b"ec-3", &[0; 28]));
        let stsd = test_box(b"stsd", &stsd);
        let mut stts = vec![0u8; 12];
        put_u32(&mut stts, 4, 1);
        put_u32(&mut stts, 8, samples);
        stts.extend(256u32.to_be_bytes());
        let stts = test_box(b"stts", &stts);
        let mut stsc = vec![0u8; 16];
        put_u32(&mut stsc, 4, 1);
        put_u32(&mut stsc, 8, 1);
        put_u32(&mut stsc, 12, samples);
        stsc.extend(1u32.to_be_bytes());
        let stsc = test_box(b"stsc", &stsc);
        let mut stsz = vec![0u8; 12];
        put_u32(&mut stsz, 8, samples);
        for frame in frames {
            stsz.extend((frame.len() as u32).to_be_bytes());
        }
        let stsz = test_box(b"stsz", &stsz);
        let mut stco = vec![0u8; 12];
        put_u32(&mut stco, 4, 1);
        put_u32(&mut stco, 8, chunk_offset);
        let stco = test_box(b"stco", &stco);
        let stbl = test_box(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
        let minf = test_box(b"minf", &stbl);
        let mdia = test_box(b"mdia", &[mdhd, hdlr, minf].concat());
        let trak = test_box(b"trak", &[tkhd, mdia].concat());
        test_box(b"moov", &[mvhd, trak].concat())
    };
    let moov_len = build_moov(0).len();
    let mdat = test_box(b"mdat", &frames.concat());
    let chunk_offset = (ftyp.len() + moov_len + 8) as u32;
    let moov = build_moov(chunk_offset);
    [ftyp, moov, mdat].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_durations() {
        assert_eq!(duration_attr(Some("PT3M23.648S")), Some(203_648));
        assert_eq!(duration_attr(Some("PT1H2M3S")), Some(3_723_000));
        assert_eq!(duration_attr(Some("PT0S")), Some(0));
        assert_eq!(duration_attr(None), None);
    }

    #[test]
    fn a_tidal_style_mpd() {
        let xml = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" mediaPresentationDuration="PT4S">
          <Period><AdaptationSet mimeType="audio/mp4">
            <Representation id="EAC3_JOC" codecs="ec-3" bandwidth="769208" audioSamplingRate="48000">
              <SegmentTemplate timescale="48000" startNumber="1" initialization="init.mp4" media="seg-$Number$.m4s">
                <SegmentTimeline><S d="192000" r="0"/></SegmentTimeline>
              </SegmentTemplate>
            </Representation>
          </AdaptationSet></Period>
        </MPD>"#;
        // Addon MPDs often use opaque, extensionless ticket URLs.
        let plan = Plan::parse(xml, "https://cdn.example.com/album/stream").unwrap();
        assert_eq!(plan.init, "https://cdn.example.com/album/init.mp4");
        assert_eq!(plan.segments, vec!["https://cdn.example.com/album/seg-1.m4s"]);
        assert_eq!(plan.bandwidth, 769_208);
    }

    #[test]
    fn addon_format_hints_fill_manifest_gaps() {
        let xml = r#"<MPD mediaPresentationDuration="PT2S"><Period><AdaptationSet mimeType="audio/mp4">
          <Representation id="flac" codecs="flac"><SegmentTemplate timescale="1000" initialization="init" media="part-$Number$.m4s" duration="2000"/></Representation>
        </AdaptationSet></Period></MPD>"#;
        let plan = Plan::parse_with_hints(xml, "https://media.example/manifest", Some(96_000), Some(24), Some(2304)).unwrap();
        assert_eq!(plan.sample_rate, 96_000);
        assert_eq!(plan.bit_depth, 24);
        assert_eq!(plan.bandwidth, 2_304_000);
    }

    #[test]
    fn joc_needs_extension_type_a_in_the_primary_eac3_frame() {
        // Two 48 kHz, 768 kbps headers, one with mixing metadata and
        // addbsi = [1, 16]. Neither the bitrate nor 5.1 establishes JOC.
        let plain = [0x0b, 0x77, 5, 0xff, 0x3f, 0x87, 0xc0, 0, 0, 4, 0, 0, 0x40, 8];
        let mut joc = [0x0b, 0x77, 5, 0xff, 0x3f, 0x84, 0x7f, 0xfa, 0x49, 0, 0x8c, 0x20, 0x80, 0x88, 0];
        let check = |frame: &[u8]| has_joc(frame, &parse_header(frame).unwrap()).unwrap_or(false);
        assert!(!check(&plain));
        assert!(check(&joc));
        assert!(!check(&joc[..14]));
        joc[13] = 0x08;
        assert!(!check(&joc));
        joc[13] = 0x80;
        assert!(!check(&joc));
        joc[13] = 0x88;
        joc[2] |= 0x40;
        assert!(!check(&joc));
    }

    #[test]
    fn mdat_walk() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16u32.to_be_bytes());
        bytes.extend_from_slice(b"moov");
        bytes.extend_from_slice(&[0; 8]);
        bytes.extend_from_slice(&12u32.to_be_bytes());
        bytes.extend_from_slice(b"mdat");
        bytes.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(mdat_payloads(&bytes), vec![&[1u8, 2, 3, 4][..]]);
    }

    #[test]
    fn flac_fragments_decode_without_the_rest_of_the_track() {
        // A generated 96 kHz, 24-bit signal below one 16-bit quantization step.
        let file = bytes::Bytes::from_static(include_bytes!("../tests/fixtures/dash-flac.mp4"));
        let mut fragments = Vec::new();
        let mut pos = 0;
        while pos + 8 <= file.len() {
            let size = u32::from_be_bytes(file[pos..pos + 4].try_into().unwrap()) as usize;
            if &file[pos + 4..pos + 8] == b"moof" {
                fragments.push(pos);
            }
            pos += size;
        }
        assert!(fragments.len() >= 3);
        for pair in fragments.windows(2) {
            let (pcm, rate, ch, bits) = decode_flac(vec![file.slice(..fragments[0]), file.slice(pair[0]..pair[1])]).unwrap();
            assert_eq!(rate, 96_000);
            assert!(ch > 0);
            // The fixture is 24-bit FLAC: the STREAMINFO depth the decoder reports.
            assert_eq!(bits, Some(24));
            assert!(!pcm.is_empty());
            assert_eq!(f32::from_le_bytes(pcm[..4].try_into().unwrap()), 2.0 / 8_388_608.0);
        }
    }

    #[test]
    fn the_first_track_with_a_syncframe_is_the_one_decoded() {
        // The E-AC-3 header the JOC check walks, padded to its stated frame size so
        // the scan accepts it as a whole frame.
        let head = [0x0b, 0x77, 5, 0xff, 0x3f, 0x84, 0x7f, 0xfa, 0x49, 0, 0x8c, 0x20, 0x80, 0x88, 0];
        let mut frame = vec![0u8; parse_header(&head).unwrap().frame_bytes];
        frame[..head.len()].copy_from_slice(&head);
        let frame_len = frame.len();
        let mut payloads = HashMap::from([
            (1u32, (vec![0u8; 64], vec![64usize])),
            (2u32, (frame, vec![frame_len])),
        ]);
        assert!(!has_primary_syncframe(&payloads[&1].0));
        assert!(has_primary_syncframe(&payloads[&2].0));
        assert_eq!(select_dolby_track(&[1, 2], &payloads), Some(2));
        payloads.get_mut(&2).unwrap().1.clear();
        assert_eq!(select_dolby_track(&[1, 2], &payloads), None);
    }

    #[test]
    fn the_verified_atmos_fixture_is_decoded_as_atmos() {
        let audio = decode_dolby_track(test_dolby_mp4(&[&test_atmos_dolby_frame()]), 0).unwrap();
        assert!(audio.atmos);
        assert_eq!(audio.pcm.len(), 256 * 4);
    }

    #[test]
    fn local_pcm_budget_is_checked_before_growth_in_both_decode_paths() {
        let frame = test_dolby_frame();
        let frame_pcm = 256 * 4;
        let two = Bytes::from(test_dolby_mp4(&[&frame, &frame]));
        assert!(demux_track_payloads(&two, 1024).is_some(), "the synthetic MP4 must exercise the demux path");
        assert!(demux_track_payloads(&two, 32).is_none(), "demux payloads have their own byte bound");
        assert!(downmix(&[vec![0.0; 256]], &mut Vec::new(), frame_pcm).is_ok());
        let mut pcm = Vec::new();
        assert!(downmix(&[vec![0.0; 256]], &mut pcm, frame_pcm - 1).is_err());
        assert!(pcm.is_empty(), "budget failure must happen before appending");
        assert!(pcm_growth(0, usize::MAX, usize::MAX).is_err());
        assert!(pcm_growth(usize::MAX, 1, usize::MAX).is_err());
        assert!(pcm_growth(0, 3, 12).is_ok());
        assert!(pcm_growth(0, 3, 11).is_err());

        let mut decoder = Decoder::new();
        let mut mix = DolbyMix { pcm: Vec::new(), rate: 0, channels: 0, atmos: false, codec: "AC-3" };
        let err = decode_primary_frames(&[frame.clone(), frame.clone()].concat(), &mut decoder, &mut mix, frame_pcm).unwrap_err();
        assert!(err.to_string().contains("budget"), "{err:#}");
        assert_eq!(mix.pcm.len(), frame_pcm, "the second frame must not grow the buffer");

        let err = match decode_dolby_track_with_limit(two.clone(), 0, frame_pcm) {
            Err(err) => err,
            Ok(_) => panic!("two frames must exceed the one-frame budget"),
        };
        assert_eq!(err.to_string(), "decoded Dolby PCM exceeds the 1024-byte budget");
        let one = decode_dolby_track_with_limit(test_dolby_mp4(&[&frame]), 0, frame_pcm).unwrap();
        assert_eq!(one.pcm.len(), frame_pcm);
        let fallback = Bytes::from(test_box(b"mdat", &[frame.clone(), frame.clone()].concat()));
        assert!(demux_track_payloads(&fallback, 1024).is_none(), "the fallback fixture has no moov");
        assert!(decode_dolby_track_with_limit(fallback, 0, frame_pcm).is_err());
        // Streaming callers keep the existing unbounded behavior.
        let full = decode_dolby_track(two, 0).unwrap();
        assert_eq!(full.pcm.len(), 2 * frame_pcm);
    }

    #[test]
    fn demux_staging_stops_at_the_bound_before_copying() {
        let frame = test_dolby_frame();
        let frame_pcm = 256 * 4;
        let two = test_dolby_mp4(&[&frame, &frame]);
        let mut padded = two.clone();
        padded.extend(test_box(b"free", &vec![0u8; 2048]));
        let padded = Bytes::from(padded);
        let limit = 2048;
        assert!(limit >= 2 * frame.len() && limit < padded.len());
        assert!(demux_track_payloads(&padded, limit).is_none(), "a file larger than the bound must skip demux staging");
        assert!(demux_track_payloads(&padded, padded.len()).is_some(), "within the bound the demux path still runs");
        let err = match decode_dolby_track_with_limit(padded.clone(), 0, frame_pcm) {
            Err(err) => err,
            Ok(_) => panic!("two frames must exceed the one-frame budget"),
        };
        assert_eq!(err.to_string(), "decoded Dolby PCM exceeds the 1024-byte budget");
        let fallback = decode_dolby_track_with_limit(padded.clone(), 0, limit).unwrap();
        assert_eq!(fallback.pcm.len(), 2 * frame_pcm);
    }

    #[test]
    fn an_unreferenced_mdat_frame_is_not_decoded_past_the_staging_bound() {
        let frame = test_dolby_frame();
        let frame_pcm = 256 * 4;
        let mut mp4 = test_dolby_mp4(&[&frame]);
        // Add a complete frame after the referenced sample and keep it inside mdat.
        let mdat = mp4.len() - frame.len() - 8;
        let size = u32::from_be_bytes(mp4[mdat..mdat + 4].try_into().unwrap());
        mp4[mdat..mdat + 4].copy_from_slice(&(size + frame.len() as u32).to_be_bytes());
        mp4.extend_from_slice(&frame);
        let mp4 = Bytes::from(mp4);
        let mut padded = mp4.to_vec();
        padded.extend(test_box(b"free", &vec![0u8; 2048]));
        let padded = Bytes::from(padded);
        assert!(padded.len() > 2 * frame_pcm);
        assert!(demux_track_payloads(&padded, frame_pcm).is_none(), "the file must skip demux staging");
        assert!(demux_track_payloads(&mp4, mp4.len()).is_some(), "the sample table demuxes the referenced frame alone");
        let audio = decode_dolby_track_with_limit(padded.clone(), 0, frame_pcm).unwrap();
        assert_eq!(audio.pcm.len(), frame_pcm);
        assert_eq!(audio.duration_ms, 256 * 1000 / 48_000);
        let roomy = decode_dolby_track_with_limit(padded.clone(), 0, 2 * frame_pcm).unwrap();
        assert_eq!(roomy.pcm.len(), frame_pcm);
        assert_eq!(roomy.duration_ms, 256 * 1000 / 48_000);
    }

    fn sample_table_trak(sample_count: u32, chunk_offset: u32) -> Vec<u8> {
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(b"soun");
        let mut stsz = vec![0u8; 12];
        stsz[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsz[8..12].copy_from_slice(&sample_count.to_be_bytes());
        let mut stsc = vec![0u8; 16];
        stsc[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsc[8..12].copy_from_slice(&1u32.to_be_bytes());
        stsc[12..16].copy_from_slice(&sample_count.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes());
        let mut stco = vec![0u8; 12];
        stco[4..8].copy_from_slice(&1u32.to_be_bytes());
        stco[8..12].copy_from_slice(&chunk_offset.to_be_bytes());
        let stbl = test_box(b"stbl", &[test_box(b"stsz", &stsz), test_box(b"stsc", &stsc), test_box(b"stco", &stco)].concat());
        let minf = test_box(b"minf", &stbl);
        test_box(b"mdia", &[test_box(b"hdlr", &hdlr), minf].concat())
    }

    #[test]
    fn sample_table_budget_includes_packet_length_metadata() {
        let sample_count = 8u32;
        let chunk_offset = 16usize;
        let payload = vec![0x5a; sample_count as usize];
        let mut bytes = vec![0u8; chunk_offset];
        bytes.extend_from_slice(&payload);
        let trak = sample_table_trak(sample_count, chunk_offset as u32);
        let exact = payload.len() + sample_count as usize * std::mem::size_of::<usize>();
        let (found, lens) = sample_table_track(&trak, &bytes, exact).expect("exact budget fits");
        assert_eq!(found, payload);
        assert_eq!(lens, vec![1; sample_count as usize]);
        assert!(sample_table_track(&trak, &bytes, exact - 1).is_none(), "packet lengths count against the staging bound");
    }

    #[test]
    fn a_demuxable_file_without_dolby_frames_selects_no_track() {
        let file = bytes::Bytes::from_static(include_bytes!("../tests/fixtures/dash-flac.mp4"));
        // The fixture demuxes (the FLAC test reads its fragments through the same
        // reader), so the demux path runs and selects no track rather than falling
        // back to scanning every mdat.
        let err = match decode_dolby_track(file, 0) {
            Err(e) => e,
            Ok(_) => panic!("a FLAC-only fixture has no Dolby track to decode"),
        };
        assert_eq!(err.to_string(), "no Dolby syncframes in the rendition");
    }

    #[test]
    fn segmented_mp4_reader_crosses_fragments_and_seeks() {
        use std::io::{Read, Seek, SeekFrom};
        let mut source = SegmentedBytes::new(vec![bytes::Bytes::from_static(b"init"), bytes::Bytes::from_static(b"-frag"), bytes::Bytes::from_static(b"-tail")]);
        let mut all = [0; 14];
        source.read_exact(&mut all).unwrap();
        assert_eq!(&all, b"init-frag-tail");
        source.seek(SeekFrom::Start(3)).unwrap();
        let mut crossing = [0; 5];
        source.read_exact(&mut crossing).unwrap();
        assert_eq!(&crossing, b"t-fra");
        assert_eq!(source.seek(SeekFrom::End(-4)).unwrap(), 10);
    }

    #[test]
    fn the_decoded_wav_plays_through_the_players_decoder() {
        let pcm: Vec<u8> = (0..480).flat_map(|i| [i as i16 * 10, -(i as i16) * 10]).flat_map(|s| s.to_le_bytes()).collect();
        let data = wav(&pcm, 48_000);
        assert_eq!(&data[0..4], b"RIFF");
        assert_eq!(&data[8..12], b"WAVE");
        assert_eq!(&data[12..16], b"fmt ");
        assert_eq!(&data[36..40], b"data");
        // Symphonia probe directly.
        use symphonia::core::io::MediaSourceStream;
        use symphonia::core::probe::Hint;
        let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(data.clone())), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("wav");
        let probed = symphonia::default::get_probe().format(&hint, mss, &Default::default(), &Default::default());
        assert!(probed.is_ok(), "symphonia wav probe failed: {:?}", probed.err());
    }

    #[test]
    #[ignore]
    fn live_blinding_lights_atmos_decodes_to_playable_pcm() {
        // Reads the local hires source and fetches a real Tidal Atmos stream.
        // Never committed with secrets; run manually when debugging.
        let data = std::fs::read(directories::ProjectDirs::from("", "", "bitchord").unwrap().data_dir().join("app.ron")).unwrap();
        let text = String::from_utf8_lossy(&data);
        let base = text.split("\"hires_source\":").nth(1).and_then(|s| s.split('"').nth(1)).unwrap().replace("\\n", "\n").lines().next().unwrap().to_owned();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let http = reqwest::Client::new();
            // Search + stream via the same endpoints the app uses.
            let mk = |q: &str| { let mut u = url::Url::parse(&base).unwrap(); { let mut p = u.path_segments_mut().unwrap(); p.pop_if_empty(); p.push("search"); } u.query_pairs_mut().append_pair("q", q).append_pair("quality", "LOSSLESS").append_pair("atmos", "auto"); u };
            let r = http.get(mk("Blinding Lights The Weeknd")).header("User-Agent", crate::hires::agent()).send().await.unwrap();
            let j: serde_json::Value = r.json().await.unwrap();
            let items = j["tracks"].as_array().or(j["results"].as_array()).cloned().unwrap_or_default();
            let hit = items.iter().find(|t| t["artist"].as_str().unwrap_or("").to_lowercase().contains("weeknd") && t["title"].as_str().unwrap_or("").eq_ignore_ascii_case("Blinding Lights")).unwrap();
            let id = hit["id"].as_str().unwrap();
            let mut su = url::Url::parse(&base).unwrap();
            { let mut p = su.path_segments_mut().unwrap(); p.pop_if_empty(); p.push("stream"); p.push(id); }
            su.query_pairs_mut().append_pair("quality", "LOSSLESS").append_pair("atmos", "auto");
            let sr = http.get(su).header("User-Agent", crate::hires::agent()).send().await.unwrap();
            let sj: serde_json::Value = sr.json().await.unwrap();
            assert!(sj["atmos"].as_bool().unwrap_or(false), "not atmos: {:?}", sj["codec"]);
            let mpd = sj["url"].as_str().unwrap();
            let audio = fetch(&http, mpd).await.unwrap();
            assert!(!audio.pcm.is_empty());
            let shared = crate::stream::Shared::from_bytes_with_format(audio.pcm, audio.duration_ms, None, crate::stream::Format::Pcm { rate: audio.sample_rate, channels: 2 }, None);
            let mut dec = crate::stream::decoder(shared, false).unwrap();
            assert!(dec.by_ref().take(4800).count() == 4800);
        });
    }
}

/// Decodes one FLAC fragment at a time. FLAC frames do not depend on samples
/// from earlier fragments, so a seek can start with the fragment it needs.
pub struct Source {
    shared: std::sync::Arc<crate::stream::Shared>,
    reader: crate::stream::StreamReader,
    init: bytes::Bytes,
    starts: std::sync::Arc<[f64]>,
    rate: u32,
    source_channels: u16,
    /// The STREAMINFO depth of the init segment: the encoded truth eligibility
    /// checks against, as distinct from the manifest's declared number.
    bit_depth: Option<u32>,
    next: usize,
    pcm: Vec<u8>,
    offset: usize,
}

impl Source {
    pub fn new(shared: std::sync::Arc<crate::stream::Shared>, init: bytes::Bytes, starts: std::sync::Arc<[f64]>, rate: u32, seekable: bool) -> anyhow::Result<Self> {
        let reader = crate::stream::StreamReader::new(shared.clone());
        let (source_channels, bit_depth) = probe_flac_init(&init).unwrap_or((2, None));
        let mut source = Self { shared, reader, init, starts, rate, source_channels, bit_depth, next: 0, pcm: Vec::new(), offset: 0 };
        if !seekable {
            source.load()?;
        }
        Ok(source)
    }

    pub fn downmixed(&self) -> bool {
        self.source_channels != 2
    }

    pub fn encoded_bit_depth(&self) -> Option<u32> {
        self.bit_depth
    }

    pub(crate) fn warm_next(&mut self) -> std::io::Result<()> {
        if self.next < self.starts.len() {
            self.reader.block_at(self.next)?;
        }
        Ok(())
    }

    fn load(&mut self) -> anyhow::Result<()> {
        let part = self.reader.block_at(self.next)?;
        let (pcm, rate, src_channels, _) = decode_flac(vec![self.init.clone(), part])?;
        anyhow::ensure!(!pcm.is_empty(), "empty DASH audio fragment");
        self.rate = rate;
        self.source_channels = src_channels;
        self.pcm = pcm;
        self.offset = 0;
        self.next += 1;
        Ok(())
    }
}

impl Iterator for Source {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.offset >= self.pcm.len() {
            if self.next >= self.starts.len() {
                return None;
            }
            if self.load().is_err() {
                self.shared.dash_decode_failed();
                return None;
            }
        }
        let sample = f32::from_le_bytes(self.pcm[self.offset..self.offset + 4].try_into().ok()?);
        self.offset += 4;
        Some(sample)
    }
}

impl rodio::Source for Source {
    fn current_span_len(&self) -> Option<usize> {
        Some(((self.pcm.len() - self.offset) / 4).max(2))
    }

    fn channels(&self) -> rodio::ChannelCount {
        std::num::NonZeroU16::new(2).unwrap()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        std::num::NonZeroU32::new(self.rate).unwrap_or(std::num::NonZeroU32::MIN)
    }

    fn total_duration(&self) -> Option<Duration> {
        Some(Duration::from_millis(self.shared.duration_ms))
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let seconds = pos.as_secs_f64();
        let idx = self.starts.partition_point(|&start| start <= seconds).saturating_sub(1);
        if self.pcm.is_empty() || self.next != idx + 1 {
            self.next = idx;
            self.load().map_err(|e| rodio::source::SeekError::Other(std::sync::Arc::new(std::io::Error::other(e))))?;
        }
        let frames = ((seconds - self.starts[idx]).max(0.0) * self.rate as f64) as usize;
        self.offset = frames.saturating_mul(8).min(self.pcm.len());
        Ok(())
    }
}
