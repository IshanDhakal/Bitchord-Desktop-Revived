//! On-demand 5.1 PCM WAV for the Media Foundation fallback renderer.
//! The mix keeps playing the stereo transport; this copy is only built when
//! the compressed graph cannot start, and feeds the same muted, synchronized
//! renderer pipeline through a memory stream.

use anyhow::{Context, Result, ensure};
use filmcraft_ac3::{Decoder, Header, parse_header};

pub(super) const SAMPLE_RATE: u32 = 48_000;
pub(super) const CHANNELS: u16 = 6;
const BITS: u16 = 16;
const BLOCK_ALIGN: usize = CHANNELS as usize * (BITS as usize / 8);
const FRAME_SAMPLES: usize = 1536;
const FRAME_BYTES: usize = FRAME_SAMPLES * BLOCK_ALIGN;
const WAV_HEADER_BYTES: usize = 68;
const CHANNEL_MASK: u32 = 0x3F;
// 5.1 PCM16 is 576 kB/s. Cap the fallback at about seven and a half minutes
// (256 MiB); longer sources keep using the stereo mixer.
const MAX_DATA_BYTES: usize = 256 * 1024 * 1024;

fn validate_frame(h: &Header) -> Result<()> {
    ensure!(h.is_primary(), "non-primary frame");
    // Six channels at 48 kHz uniquely names 3/2 + LFE in AC-3 / E-AC-3.
    ensure!(h.sample_rate == SAMPLE_RATE, "unsupported PCM bed sample rate {}", h.sample_rate);
    ensure!(h.channels() == CHANNELS as usize && h.acmod == 7 && h.lfeon,
        "unsupported PCM bed layout ({} channels)", h.channels());
    ensure!(h.blocks == 6 && h.samples() == FRAME_SAMPLES,
        "unexpected PCM bed frame sample count {}", h.samples());
    Ok(())
}

// WAVEFORMATEXTENSIBLE, 5.1 (L R C LFE Ls Rs), 48 kHz, 16-bit PCM.
fn wav_header(data_len: usize) -> Result<[u8; WAV_HEADER_BYTES]> {
    ensure!(data_len > 0, "empty PCM bed");
    ensure!(data_len % BLOCK_ALIGN == 0, "unaligned PCM bed");
    ensure!(data_len <= MAX_DATA_BYTES, "PCM bed exceeds memory cap");
    let riff = u32::try_from(60usize.checked_add(data_len).context("PCM bed size overflow")?)
        .context("PCM bed too large for WAV")?;
    let data = u32::try_from(data_len).context("PCM bed too large for WAV")?;
    let mut h = [0u8; WAV_HEADER_BYTES];
    h[..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&40u32.to_le_bytes());
    h[20..22].copy_from_slice(&0xFFFEu16.to_le_bytes());
    h[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    h[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&(SAMPLE_RATE * BLOCK_ALIGN as u32).to_le_bytes());
    h[32..34].copy_from_slice(&(BLOCK_ALIGN as u16).to_le_bytes());
    h[34..36].copy_from_slice(&BITS.to_le_bytes());
    h[36..38].copy_from_slice(&22u16.to_le_bytes());
    h[38..40].copy_from_slice(&BITS.to_le_bytes());
    h[40..44].copy_from_slice(&CHANNEL_MASK.to_le_bytes());
    // KSDATAFORMAT_SUBTYPE_PCM.
    h[44..60].copy_from_slice(&[
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00,
        0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
    ]);
    h[60..64].copy_from_slice(b"data");
    h[64..68].copy_from_slice(&data.to_le_bytes());
    Ok(h)
}

fn sample(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0) as i16
}

fn write_pcm(channels: &[Vec<f32>], out: &mut [u8]) -> Result<()> {
    ensure!(channels.len() == CHANNELS as usize, "unexpected PCM bed channel count");
    let samples = channels[0].len();
    ensure!(samples > 0 && channels.iter().all(|c| c.len() == samples), "unexpected PCM bed sample count");
    ensure!(out.len() == samples * BLOCK_ALIGN, "unexpected PCM bed frame size");
    for (i, slot) in out.chunks_exact_mut(BLOCK_ALIGN).enumerate() {
        for (ch, plane) in channels.iter().enumerate() {
            slot[ch * 2..ch * 2 + 2].copy_from_slice(&sample(plane[i]).to_le_bytes());
        }
    }
    Ok(())
}

fn decode(file: &[u8], cancelled: impl Fn() -> bool, max_bytes: usize) -> Result<Vec<u8>> {
    ensure!(!cancelled(), "PCM bed cancelled");
    ensure!(crate::stream::single_dolby_track(file), "PCM bed source is not a single Dolby track");
    let payloads = crate::dash::mdat_payloads(file);
    ensure!(!payloads.is_empty(), "PCM bed source has no media data");

    // Validate every frame and size the output before allocating it.
    let mut frames = 0usize;
    for payload in &payloads {
        let mut rest = *payload;
        while !rest.is_empty() {
            ensure!(!cancelled(), "PCM bed cancelled");
            let h = parse_header(rest).context("invalid Dolby frame in PCM bed source")?;
            let (_, tail) = rest.split_at_checked(h.frame_bytes).context("truncated Dolby frame in PCM bed source")?;
            if h.is_primary() {
                validate_frame(&h)?;
                frames = frames.checked_add(1).context("PCM bed frame count overflow")?;
            }
            rest = tail;
        }
    }
    ensure!(frames > 0, "PCM bed source has no primary 5.1 frames");
    let data_len = frames.checked_mul(FRAME_BYTES).context("PCM bed size overflow")?;
    ensure!(data_len <= max_bytes.min(MAX_DATA_BYTES), "PCM bed exceeds memory cap");
    ensure!(!cancelled(), "PCM bed cancelled");
    let header = wav_header(data_len)?;
    let mut out = vec![0u8; WAV_HEADER_BYTES + data_len];
    out[..WAV_HEADER_BYTES].copy_from_slice(&header);

    let mut decoder = Decoder::new();
    let mut at = WAV_HEADER_BYTES;
    for payload in &payloads {
        let mut rest = *payload;
        while !rest.is_empty() {
            ensure!(!cancelled(), "PCM bed cancelled");
            let h = parse_header(rest).context("invalid Dolby frame in PCM bed source")?;
            let (frame, tail) = rest.split_at_checked(h.frame_bytes).context("truncated Dolby frame in PCM bed source")?;
            rest = tail;
            if !h.is_primary() { continue; }
            let decoded = decoder.decode(frame).context("cannot decode Dolby frame for PCM bed")?;
            ensure!(decoded.header.is_primary(), "decoder returned a non-primary frame");
            validate_frame(&decoded.header)?;
            ensure!(decoded.channels.len() == CHANNELS as usize, "decoder returned the wrong PCM bed channel count");
            ensure!(decoded.channels.iter().all(|c| c.len() == FRAME_SAMPLES), "decoder returned the wrong PCM bed sample count");
            write_pcm(&decoded.channels, &mut out[at..at + FRAME_BYTES])?;
            at += FRAME_BYTES;
        }
    }
    ensure!(at == out.len(), "PCM bed size changed while decoding");
    Ok(out)
}

pub(super) fn wave(file: &[u8], cancelled: impl Fn() -> bool) -> anyhow::Result<Vec<u8>> {
    decode(file, cancelled, MAX_DATA_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    // One 192 kbit/s, 48 kHz, 5.1 E-AC-3 frame with a separate impulse in each
    // channel (L R C LFE Ls Rs), generated from synthetic test tones.
    const IMPULSE_FRAME_HEX: &str = concat!(
        "0b77017f3f87c00020f639872a0c730e52881f000424445f878780a8acb7f878787e1e1e06fe1db57cfab9ff3abe21f3e7e7fceaf9f3e7c7fceaf9f3e7c3a58e",
        "014649e3d96b1a9142415063f4dfab994031c93a7104e82dd8df513d0ae241c345caec16b2b196f15654e5029ba39800ebc7aff73b57410bd7833fa9b56884f0",
        "96bec86a43ebe030dfdb5936b39b7554c9d8fa9eb42f9570d4cddf002030288eee57d567041e289f88eede5eee8c64f96b6900000000000000046e6e54864666",
        "f0d8dcd437d5f9ca57cfc64cf9f0e321be0b0629a321ca567c5ef529a4205b862b9063da449f1cf54b71725b547e3e640be21212de5e9e72270127850011ff61",
        "d9e9eb1dd8e0e524820201273e3789a1949803fc0f37604b3f7ee61150651ee43cc806ce738facb14c5181bc9feed0291e94b2fc8f9b4b96349e81fb837ad5ef",
        "392b7477ed4d3ad3cf2bbbb77d0feee090434724d14f380754b3041ccceed59d174a00edcd552385352b3a1e87ed8d046013f8f4e0df88cccaa1fc3c3c21e1e9",
        "0c4445483af72d7fceaf9f3e7cf9f3e7cf9f14961be3fe757cf9f3e7cf9f3e7cf867cfab909613ea50dd0355761cc9e5254b29ceb7ec1635ba25e3df4792b116",
        "a9c6a763da2ce40fdf812e92f33c516fc18e6e468a2e0ac56f8dc0a4bdefd7be60e839d679305010928142d50e89695f25532251578f70960fd26503d2aeeacb",
        "69c1261af80d451879377c8577a0e97a1186c3fcc9ce378362b1b09f5e4d5cb8c8eced9e9fa0b1b283067632b201204f5e8bdb1adb2bfa3cff849236b632e669",
        "a83aa08eceaf7080fc811f5887ff3abe7cf9f1896bbe0681c1fc4d76b344b1687bae222312ba0c6928c487bc9b8516037693f7c101d92d2ec49db2210378d0cb",
        "a44ade1cde37a7d573becd69c78a2b844e405a8123f5c22326c95596758d66b130e8d039ac659468a643db0b34ca4ba85caa479a3400cf5d0d16edfcd0000000",
        "0000000042020208404041080808210101031f3e7cf9f3eff9d5f3e7cf8ff9d5f3e7cf81b6b6c00000000000000001b6b6c0000000000000000000000000ce61",
    );

    fn frame() -> Vec<u8> {
        let hex = IMPULSE_FRAME_HEX.as_bytes();
        assert_eq!(hex.len(), 768 * 2);
        hex.chunks_exact(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap()).collect()
    }

    fn mp4_box(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let size = (body.len() as u32 + 8).to_be_bytes();
        [size.as_slice(), name, body].concat()
    }

    fn mp4(frames: &[u8]) -> Vec<u8> {
        let entry = mp4_box(b"ec-3", &[0; 28]);
        let stsd = mp4_box(b"stsd", &[&b"\0\0\0\0\0\0\0\x01"[..], &entry].concat());
        let hdlr = mp4_box(b"hdlr", b"\0\0\0\0\0\0\0\0soun");
        let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stsd));
        let track = mp4_box(b"trak", &mp4_box(b"mdia", &[hdlr, minf].concat()));
        [mp4_box(b"moov", &track), mp4_box(b"mdat", frames)].concat()
    }

    fn pcm_at(wav: &[u8], sample: usize, ch: usize) -> i16 {
        let at = WAV_HEADER_BYTES + sample * BLOCK_ALIGN + ch * 2;
        i16::from_le_bytes([wav[at], wav[at + 1]])
    }

    #[test]
    fn wave_decodes_distinct_channel_impulses_in_extensible_5_1() {
        let file = mp4(&frame());
        let wav = wave(&file, || false).unwrap();
        assert_eq!(wav.len(), WAV_HEADER_BYTES + FRAME_BYTES);
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize, WAV_HEADER_BYTES + FRAME_BYTES - 8);
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 40);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 0xFFFE);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 6);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 576_000);
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 12);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[36..38].try_into().unwrap()), 22);
        assert_eq!(u16::from_le_bytes(wav[38..40].try_into().unwrap()), 16);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 0x3F);
        assert_eq!(&wav[44..60], &[0x01, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
        assert_eq!(&wav[60..64], b"data");
        assert_eq!(u32::from_le_bytes(wav[64..68].try_into().unwrap()) as usize, FRAME_BYTES);
        let two = wave(&mp4(&[frame(), frame()].concat()), || false).unwrap();
        assert_eq!(two.len(), WAV_HEADER_BYTES + 2 * FRAME_BYTES);
        assert_eq!(u32::from_le_bytes(two[64..68].try_into().unwrap()) as usize, 2 * FRAME_BYTES);

        let mut positions = Vec::new();
        let mut peaks = Vec::new();
        for ch in 0..6 {
            let (peak_at, peak) = (0..FRAME_SAMPLES).map(|i| (i, pcm_at(&wav, i, ch)))
                .max_by_key(|(_, v)| v.unsigned_abs()).unwrap();
            positions.push(peak_at);
            peaks.push(peak);
        }
        // Filmcraft emits WAV order L R C LFE Ls Rs; the synthetic frame has
        // one impulse per channel at separated points.
        assert_eq!(positions, vec![322, 441, 562, 679, 802, 922]);
        assert!(peaks[0] > 25_000 && peaks[1] > 20_000 && peaks[2] > 17_000
            && peaks[4] > 12_000 && peaks[5] > 9_000 && (2_000..4_000).contains(&peaks[3].abs()),
            "unexpected channel peaks: {peaks:?}");
        for (ch, &at) in positions.iter().enumerate() {
            for other in 0..6 {
                if other != ch {
                    assert!(pcm_at(&wav, at, other).unsigned_abs() * 3 < peaks[ch].unsigned_abs(),
                        "impulse for channel {ch} at {at} bled into channel {other}");
                }
            }
        }
    }

    #[test]
    fn wave_skips_dependent_substreams_but_keeps_primary_frames() {
        let primary = frame();
        let mut dependent = primary.clone();
        dependent[2] |= 0x40; // strmtyp 1, dependent substream
        assert!(!parse_header(&dependent).unwrap().is_primary());
        let only_dependent = wave(&mp4(&dependent), || false).unwrap_err();
        assert!(format!("{only_dependent:#}").contains("no primary 5.1 frames"));
        let with_primary = wave(&mp4(&[dependent, primary.clone()].concat()), || false).unwrap();
        assert_eq!(with_primary, wave(&mp4(&primary), || false).unwrap());
    }

    #[test]
    fn wave_rejects_bad_layouts_sample_counts_and_malformed_mp4() {
        assert!(wave(&[], || false).is_err(), "empty input");
        assert!(wave(&frame(), || false).is_err(), "raw frame without MP4 container");
        assert!(wave(&mp4(&frame()[..767]), || false).is_err(), "truncated frame");

        let mut rate = frame();
        rate[4] = (rate[4] & 0x3F) | 0x40; // fscod 1 = 44.1 kHz
        assert!(format!("{:#}", wave(&mp4(&rate), || false).unwrap_err()).contains("sample rate"));

        let mut stereo = frame();
        stereo[4] = (stereo[4] & 0xF0) | (2 << 1); // acmod 2, no LFE = stereo
        assert!(format!("{:#}", wave(&mp4(&stereo), || false).unwrap_err()).contains("layout"));

        let mut short = frame();
        short[4] = (short[4] & 0xCF) | (2 << 4); // numblkscod 2 = three blocks, 768 samples
        assert!(format!("{:#}", wave(&mp4(&short), || false).unwrap_err()).contains("sample count"));

        let good = mp4(&frame());
        let two_tracks = {
            let entry = mp4_box(b"ec-3", &[0; 28]);
            let stsd = mp4_box(b"stsd", &[&b"\0\0\0\0\0\0\0\x01"[..], &entry].concat());
            let hdlr = mp4_box(b"hdlr", b"\0\0\0\0\0\0\0\0soun");
            let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stsd));
            let track = mp4_box(b"trak", &mp4_box(b"mdia", &[hdlr, minf].concat()));
            [mp4_box(b"moov", &[track.clone(), track].concat()), mp4_box(b"mdat", &frame())].concat()
        };
        assert!(wave(&two_tracks, || false).is_err(), "ambiguous two-track MP4");
        let mut trailing = good.clone();
        trailing.push(0); // breaks the last mdat box size
        assert!(wave(&trailing, || false).is_err(), "malformed trailing data");
    }

    #[test]
    fn wave_caps_memory_before_decoding_and_cancels_between_frames() {
        let one = frame();
        let one_file = mp4(&one);
        let two_file = mp4(&[one.clone(), one].concat());
        let one_cap = 1 * FRAME_BYTES;
        assert!(decode(&one_file, || false, one_cap).is_ok());
        let capped = decode(&two_file, || false, one_cap).unwrap_err();
        assert!(format!("{capped:#}").contains("memory cap"), "{capped:#}");

        let calls = Cell::new(0);
        let immediate = wave(&two_file, || { calls.set(calls.get() + 1); true }).unwrap_err();
        assert!(format!("{immediate:#}").contains("cancelled"));
        assert_eq!(calls.get(), 1, "cancellation was not checked before scanning");

        // Calls: 1 before scan, 2 per frame in the scan, 1 before allocation,
        // then 1 per decoded frame. Cancel at the second frame's decode.
        let calls = Cell::new(0);
        let late = wave(&two_file, || {
            calls.set(calls.get() + 1);
            calls.get() >= 6
        }).unwrap_err();
        assert!(format!("{late:#}").contains("cancelled"));
        assert_eq!(calls.get(), 6, "kept decoding after cancellation");
    }

    #[test]
    fn header_and_pcm_writer_guard_alignment_limits_and_clipping() {
        assert!(wav_header(0).is_err());
        assert!(wav_header(11).is_err());
        assert!(wav_header(MAX_DATA_BYTES + BLOCK_ALIGN).is_err());

        let mut planes = vec![vec![0.0f32; 8]; 6];
        for (ch, plane) in planes.iter_mut().enumerate() {
            plane[ch + 1] = [0.25, -0.5, 0.125, -0.25, 0.75, -0.75][ch];
        }
        let mut out = vec![0u8; 8 * BLOCK_ALIGN];
        write_pcm(&planes, &mut out).unwrap();
        for ch in 0..6 {
            for i in 0..8 {
                let at = i * BLOCK_ALIGN + ch * 2;
                let got = i16::from_le_bytes([out[at], out[at + 1]]);
                let want = if i == ch + 1 { sample(planes[ch][i]) } else { 0 };
                assert_eq!(got, want, "sample {i} channel {ch}");
            }
        }
        assert!(write_pcm(&planes[..5], &mut out).is_err());
        let short = vec![vec![0.0; 1535]; 6];
        assert!(write_pcm(&short, &mut out).is_err());
        assert!(write_pcm(&planes, &mut out[..BLOCK_ALIGN]).is_err());
        assert_eq!((sample(1.5), sample(-1.5), sample(f32::NAN)), (32767, -32767, 0));
    }

    #[test]
    #[ignore]
    fn e2e_wave_real_fixture() {
        let path = std::env::var_os("YTM_TEST_BED_FIXTURE").or_else(|| std::env::var_os("YTM_TEST_JOC"))
            .expect("set YTM_TEST_BED_FIXTURE or YTM_TEST_JOC to a Dolby MP4");
        let file = std::fs::read(path).unwrap();
        let wav = wave(&file, || false).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert!(wav.len() > WAV_HEADER_BYTES + FRAME_BYTES);
        assert_eq!((wav.len() - WAV_HEADER_BYTES) % BLOCK_ALIGN, 0);
        let samples = (wav.len() - WAV_HEADER_BYTES) / BLOCK_ALIGN;
        let peak = (0..6).flat_map(|ch| (0..samples).step_by(97).map(move |i| (i, ch)))
            .map(|(i, ch)| pcm_at(&wav, i, ch).unsigned_abs()).max().unwrap();
        println!("bed: {} samples, peak {peak}", samples);
        assert!(peak > 0, "decoded fixture was silent");
    }
}
