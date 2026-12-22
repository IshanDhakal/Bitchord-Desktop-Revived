//! The MP4 describes the recording. Only the negotiated renderer input
//! tells us whether Windows kept its objects or decoded the channel bed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Objects,
    Surround51,
    Surround71,
    /// The renderer accepted multichannel PCM, but its speaker mask is missing,
    /// disagrees with the count, or names a layout we don't label as 5.1/7.1.
    Channels(u16),
    Passthrough,
}

#[derive(Clone, Copy)]
pub(super) enum Format {
    Pcm { channels: u32, mask: Option<u32> },
    Spatial { objects: u32, metadata: bool },
}

pub(super) fn select(joc: bool, input: Format, speakers: u16, capacity: u32) -> Option<Route> {
    match input {
        Format::Spatial { objects, metadata: true } if joc && objects > 0 && capacity >= objects => Some(Route::Objects),
        Format::Pcm { channels: n @ (6 | 8), mask } if n <= u32::from(speakers) || capacity > 0 => {
            // Channel count alone can't tell a 6.0 bed from 5.1.
            Some(match (n, mask) {
                (6, Some(0x3f | 0x60f)) => Route::Surround51,
                (8, Some(0x63f)) => Route::Surround71,
                _ => Route::Channels(n as u16),
            })
        }
        _ => None,
    }
}

// A running renderer's spatial objects are only claimable when the endpoint
// accepts the metadata format actually negotiated (including default graphs).
pub(super) fn verify_objects(route: Option<Route>, metadata_accepted: bool) -> Option<Route> {
    match route {
        Some(Route::Objects) if !metadata_accepted => None,
        route => route,
    }
}

// ISpatialAudioStreamAvailable takes the render-stream interface IID, not the
// decoder's metadata format GUID. Only an explicit unsupported-format/stream
// result rejects a candidate; an unavailable probe must keep explicit metadata
// candidates eligible so real working object renderers are not disabled.
pub(super) fn metadata_probe(code: i32) -> Option<bool> {
    const METADATA_FORMAT_NOT_SUPPORTED: i32 = 0x88890106u32 as i32;
    const STREAM_NOT_AVAILABLE: i32 = 0x88890107u32 as i32;
    const INVALID_LICENSE: i32 = 0x88890108u32 as i32;
    const METADATA_FORMAT_NOT_FOUND: i32 = 0x88890203u32 as i32;
    match code {
        0 => Some(true),
        METADATA_FORMAT_NOT_SUPPORTED | STREAM_NOT_AVAILABLE | INVALID_LICENSE | METADATA_FORMAT_NOT_FOUND => Some(false),
        _ => None,
    }
}

// A receiver owns the gain. Never replace a quiet mix with a full-level bitstream.
pub fn can_pass(bit_perfect: bool, locked: bool, gain: f32, mixing: bool) -> bool {
    bit_perfect && locked && gain == 1.0 && !mixing
}

pub const BURST_BYTES: usize = 24_576;

/// IEC 61937-3: DD+ uses a byte length, not the AC-3 bit length. One
/// six-block frame takes 1536 sample periods on a 4x stereo carrier.
pub fn pack(frame: &[u8], out: &mut [u8]) -> bool {
    if out.len() != BURST_BYTES || frame.len() > BURST_BYTES - 8 || frame.len() % 2 != 0
        || !frame.starts_with(&[0x0b, 0x77])
    {
        return false;
    }
    out[..6].copy_from_slice(&[0x72, 0xf8, 0x1f, 0x4e, 0x15, 0]);
    out[6..8].copy_from_slice(&(frame.len() as u16).to_le_bytes());
    for (dst, src) in out[8..].chunks_exact_mut(2).zip(frame.chunks_exact(2)) {
        dst.copy_from_slice(&[src[1], src[0]]);
    }
    out[8 + frame.len()..].fill(0);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_capacity_alone_does_not_make_pcm_atmos() {
        let pcm = |channels, mask| Format::Pcm { channels, mask };
        assert_eq!(select(true, pcm(6, Some(0x3f)), 2, 128), Some(Route::Surround51));
        assert_eq!(select(true, pcm(6, Some(0x3f)), 2, 0), None);
        assert_eq!(select(true, pcm(2, Some(0x3)), 6, 128), None);
        assert_eq!(select(false, pcm(8, Some(0x63f)), 8, 0), Some(Route::Surround71));
        assert_eq!(select(false, pcm(8, Some(0x63f)), 6, 0), None);
    }

    #[test]
    fn pcm_layouts_follow_the_sink_mask_and_keep_unknown_counts_generic() {
        let pcm = |channels, mask| Format::Pcm { channels, mask };
        assert_eq!(select(true, pcm(6, Some(0x3f)), 2, 128), Some(Route::Surround51));
        assert_eq!(select(true, pcm(6, Some(0x60f)), 2, 128), Some(Route::Surround51));
        assert_eq!(select(true, pcm(8, Some(0x63f)), 2, 128), Some(Route::Surround71));
        // The renderer accepts 6- and 8-channel layouts without LFE; they must
        // stay usable PCM without claiming a 5.1 or 7.1 layout they lack.
        assert_eq!(select(true, pcm(6, Some(0x137)), 2, 128), Some(Route::Channels(6)));
        assert_eq!(select(true, pcm(8, Some(0x737)), 2, 128), Some(Route::Channels(8)));
        // Missing, zero, inconsistent and unfamiliar masks report their count.
        assert_eq!(select(true, pcm(6, None), 6, 0), Some(Route::Channels(6)));
        assert_eq!(select(true, pcm(8, Some(0)), 8, 0), Some(Route::Channels(8)));
        assert_eq!(select(true, pcm(6, Some(0x63f)), 6, 0), Some(Route::Channels(6)));
        assert_eq!(select(true, pcm(8, Some(0x3f)), 8, 0), Some(Route::Channels(8)));
        assert_eq!(select(true, pcm(4, Some(0x33)), 4, 0), None);
        assert_eq!(select(true, pcm(12, None), 12, 0), None);
    }

    #[test]
    fn pcm_layout_guards_keep_endpoint_and_channel_bounds() {
        let pcm = |channels, mask| Format::Pcm { channels, mask };
        assert_eq!(select(true, pcm(6, Some(0x137)), 2, 0), None);
        assert_eq!(select(true, pcm(8, Some(0x737)), 6, 0), None);
        assert_eq!(select(true, pcm(0, None), 8, 128), None);
        assert_eq!(select(true, pcm(1, Some(0x4)), 8, 128), None);
        assert_eq!(select(true, pcm(2, Some(0x3)), 8, 128), None);
        assert_eq!(select(true, pcm(u16::MAX as u32 + 1, None), 8, 128), None);
    }

    #[test]
    fn objects_require_an_atmos_source_metadata_and_a_live_spatial_output() {
        let spatial = Format::Spatial { objects: 16, metadata: true };
        assert_eq!(select(true, spatial, 2, 128), Some(Route::Objects));
        assert_eq!(select(false, spatial, 2, 128), None);
        assert_eq!(select(true, spatial, 2, 0), None);
        assert_eq!(select(true, Format::Spatial { objects: 16, metadata: false }, 2, 128), None);
        assert_eq!(select(true, Format::Spatial { objects: 0, metadata: true }, 2, 128), None);
    }

    #[test]
    fn running_objects_require_accepted_endpoint_metadata() {
        let spatial = Format::Spatial { objects: 16, metadata: true };
        let selected = select(true, spatial, 2, 128);
        assert_eq!(selected, Some(Route::Objects));
        assert_eq!(verify_objects(selected, true), Some(Route::Objects));
        assert_eq!(verify_objects(selected, false), None, "rejected metadata cannot be claimed via default graph");
        let pcm = select(true, Format::Pcm { channels: 6, mask: Some(0x3f) }, 2, 128);
        assert_eq!(verify_objects(pcm, false), Some(Route::Surround51), "PCM does not depend on spatial metadata");
    }

    #[test]
    fn metadata_probe_rejects_only_explicitly_unsupported_formats() {
        assert_eq!(metadata_probe(0), Some(true));
        assert_eq!(metadata_probe(0x88890106u32 as i32), Some(false));
        assert_eq!(metadata_probe(0x88890107u32 as i32), Some(false));
        assert_eq!(metadata_probe(0x88890108u32 as i32), Some(false), "invalid spatial license");
        assert_eq!(metadata_probe(0x88890203u32 as i32), Some(false));
        // E_NOTIMPL, E_NOINTERFACE, E_INVALIDARG, RPC errors and unrelated
        // Core Audio failures mean the probe could not answer; keep the
        // candidate rather than disabling a renderer that already works.
        for code in [0x80004001u32, 0x80004002, 0x80070057, 0x80010108, 0x88890104, 0x88890202, 0x8889010d] {
            assert_eq!(metadata_probe(code as i32), None, "{code:#x}");
        }
    }

    #[test]
    fn encoded_audio_never_bypasses_variable_gain_or_dsp() {
        assert!(can_pass(true, true, 1.0, false));
        assert!(!can_pass(false, true, 1.0, false));
        assert!(!can_pass(true, false, 1.0, false));
        assert!(!can_pass(true, true, 0.0, false));
        assert!(!can_pass(true, true, 0.9, false));
        assert!(!can_pass(true, true, 1.01, false));
        assert!(!can_pass(true, true, f32::NAN, false));
        assert!(!can_pass(true, true, 1.0, true));
    }

    #[test]
    fn ddplus_burst_matches_ffmpeg_and_clears_stale_data() {
        let mut frame = [0; 3072];
        frame[..8].copy_from_slice(&[0x0b, 0x77, 5, 0xff, 0x3f, 0x84, 0x7f, 0xfa]);
        let mut out = [0xff; 24576];
        assert!(pack(&frame, &mut out));
        assert_eq!(&out[..16], &[0x72, 0xf8, 0x1f, 0x4e, 0x15, 0, 0, 0x0c,
            0x77, 0x0b, 0xff, 5, 0x84, 0x3f, 0xfa, 0x7f]);
        assert!(out[16..].iter().all(|&v| v == 0));
        assert!(!pack(&frame[..3071], &mut out));
        assert!(!pack(&frame, &mut out[..1024]));
        assert!(!pack(&[], &mut out));
        assert!(!pack(&[0; 24570], &mut out));
    }
}
