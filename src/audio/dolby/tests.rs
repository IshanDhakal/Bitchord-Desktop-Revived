use super::*;
use sha2::{Digest, Sha256};

#[test]
fn a_staged_song_does_not_cut_off_an_encoded_tail() {
    let mut playback = Playback::default();
    assert!(playback.passthrough_allowed(7, 3, false, false));
    assert!(playback.passthrough_allowed(7, 3, true, true));
    // Re-priming would discard the next source already attached to the PCM player.
    assert!(!playback.passthrough_allowed(7, 3, false, true));
    playback.failed_on(7, 3);
    assert!(!playback.passthrough_allowed(7, 3, false, false));
    assert!(playback.passthrough_allowed(7, 5, false, false), "returned to Exclusive on the same song");
    assert!(playback.passthrough_allowed(8, 3, false, false), "different rendition");
    playback.reset();
    assert!(playback.passthrough_allowed(7, 3, false, false));
}

#[test]
fn a_route_cannot_follow_an_upgrade_or_gapless_advance() {
    let status = AudioStatus::default();
    assert!(status.publish_route(Some(Playing { generation: 7, source: 42, route: Route::Surround51 })));
    assert_eq!(status.windows_route(7, Some(42)), Some(Route::Surround51));
    assert_eq!(status.windows_route(8, Some(42)), None);
    assert_eq!(status.windows_route(7, Some(43)), None);
    assert_eq!(status.windows_route(7, None), None);
    assert!(status.publish_route(Some(Playing { generation: 7, source: 43, route: Route::Surround51 })));
    assert_eq!(status.windows_route(7, Some(43)), Some(Route::Surround51));
    assert!(status.publish_route(None));
    assert_eq!(status.windows_route(7, Some(43)), None);
}

#[test]
fn rejected_format_change_restores_the_live_queue_and_clock() {
    use std::num::NonZero;
    let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
    let mut output = Output::for_test(mixer, Arc::new(std::sync::Mutex::new(Some(source))));
    let samples = rodio::buffer::SamplesBuffer::new(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap(),
        vec![0.125, -0.125, 0.25, -0.25, 0.5, -0.5]);
    let player = ddplus_player(&output.mixer, samples);
    let mut original = output.take_source().unwrap();
    assert_eq!((original.next(), original.next()), (Some(0.125), Some(-0.125)));
    *output.slot.lock().unwrap() = Some(original);
    output.notice = Some("original notice".into());
    let snapshot = PreviousMixer::save(&output);
    let (other, other_source) = rodio::mixer::mixer(NonZero::new(1).unwrap(), NonZero::new(44_100).unwrap());
    output.mixer = other;
    output.mixer_rate = 44_100;
    output.mixer_channels = 1;
    output.want_rate = 44_100;
    output.want_bits = Some(24);
    output.notice = Some("speculative fallback".into());
    output.fallback_reason = Some("new format rejected".into());
    output.slot = Arc::new(std::sync::Mutex::new(Some(other_source)));
    snapshot.restore(&mut output);
    assert_eq!(output.notice.as_deref(), Some("original notice"));
    assert!(output.fallback_reason.is_none());
    assert_eq!((output.mixer_rate, output.mixer_channels, output.want_rate, output.want_bits), (48_000, 2, 48_000, None));
    assert!(!player.empty());
    let mut restored = output.take_source().unwrap();
    assert_eq!((restored.next(), restored.next()), (Some(0.25), Some(-0.25)));
}

/// Needs an exclusive endpoint supporting both rates. Use silence even if
/// the hardware ignores Windows' volume setting.
#[test]
#[ignore]
fn e2e_windows_format_rollback() {
    use std::num::NonZero;
    let (tx, _rx) = unbounded();
    let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
    let mut output = Output::for_test(mixer, Arc::new(std::sync::Mutex::new(Some(source))));
    output.mode = OutputMode::WasapiExclusive;
    let status = AudioStatus::default();
    status.master_muted.store(true, Ordering::Release);
    let shared = Shared::from_bytes_with_format(vec![0; 48_000 * 4 * 10], 10_000, None,
        stream::Format::Pcm { rate: 48_000, channels: 2 }, None);
    let clock = Arc::new(AtomicU64::new(0));
    let decoder = stream::decoder(shared.clone(), true).unwrap();
    let player = ddplus_player(&output.mixer, tempo::Tempo::new(decoder, status.speed.clone(), Duration::ZERO, clock.clone()));
    player.set_volume(0.0);
    let advance = |from: u64| {
        let start = Instant::now();
        while clock.load(Ordering::Relaxed) < from + 300 {
            assert!(start.elapsed() < Duration::from_secs(3), "original queue stalled");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    assert!(output.open(tx.clone(), &status));
    assert_eq!(output.exclusive.as_ref().unwrap().info.rate, 48_000);
    advance(0);
    let previous = PreviousMixer::save(&output);
    let candidate = TrackSpec { rate: 44_100, channels: 2, bits: Some(16), lossless: true, atmos: false, downmixed: false };
    assert!(output.open_for_track(tx.clone(), &status, None, candidate));
    assert_eq!(output.exclusive.as_ref().unwrap().info.rate, 44_100);
    let paused_at = clock.load(Ordering::Relaxed);
    previous.restore(&mut output);
    reopen_pcm(&mut output, tx, &status, &player, &[], 1.0, Some(&shared), &AtomicU32::new(1f32.to_bits()), None);
    assert_eq!(output.exclusive.as_ref().unwrap().info.rate, 48_000);
    advance(paused_at);
    println!("WASAPI 48 → 44.1 → 48 kHz: original clock resumed from {paused_at} to {} ms", clock.load(Ordering::Relaxed));
}

#[test]
fn ddplus_handoff_rewinds_the_decoder_to_the_audible_burst() {
    let status = AudioStatus::default();
    status.latency_ms.store(145, Ordering::Relaxed);
    let mut samples = vec![0u8; 6 * 48_000 * 4];
    for (ms, value) in [(0, 100i16), (32, 200), (4992, 300)] {
        let byte = ms * 48 * 4;
        samples[byte..byte + 2].copy_from_slice(&value.to_le_bytes());
    }
    let shared = Shared::from_bytes_with_format(samples, 6000, None,
        stream::Format::Pcm { rate: 48_000, channels: 2 }, None);
    for (raw, from, expected, value) in [(125, 0, 0, 100.0), (180, 0, 32, 200.0),
        (5000, 5000, 4992, 300.0), (5145, 5000, 4992, 300.0)]
    {
        let (mut transport, clock) = ddplus_transport(&shared, &status,
            Duration::from_millis(raw), Duration::from_millis(from)).unwrap();
        assert_eq!(clock.load(Ordering::Relaxed), expected);
        assert_eq!(transport.next(), Some(value / 32768.0));
        transport.by_ref().take(3071).for_each(drop);
        assert!(clock.load(Ordering::Relaxed).abs_diff(expected + 32) <= 1);
    }
}

#[test]
#[ignore]
fn e2e_windows_dolby_restore_shared_gain() {
    use std::num::NonZero;
    let (tx, _rx) = unbounded();
    let shared = Shared::from_bytes(vec![], 1000, Some(6.0));
    for saved in [0.0, 0.25] {
        let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
        let player = Player::connect_new(&mixer);
        let mut output = Output::for_test(mixer, Arc::new(std::sync::Mutex::new(Some(source))));
        let status = AudioStatus::default();
        status.active_bit_perfect.store(true, Ordering::Relaxed);
        status.active_volume_locked.store(true, Ordering::Relaxed);
        status.normalize.store(Normalize::Normal as u8, Ordering::Relaxed);
        *status.volume.lock().unwrap() = VolumeSlider { app: saved, speaker: None, logarithmic: false };
        let norm = AtomicU32::new(1f32.to_bits());
        assert_eq!(player.volume(), 1.0);
        reopen_pcm(&mut output, tx.clone(), &status, &player, &[], 1.0, Some(&shared), &norm, None);
        assert!(output.sink.is_some());
        assert!(!status.volume_locked() && !status.bit_perfect());
        assert_eq!(player.volume(), saved);
        assert_eq!(status.master_muted.load(Ordering::Relaxed), saved == 0.0);
        assert!((f32::from_bits(norm.load(Ordering::Relaxed)) - 0.5011872).abs() < 0.0001);
    }
}

// Only the endpoint is simulated. Pull the actual stereo mixer and
// compare every driver period with FFmpeg, including a short last fill.
fn check_ddplus_periods(shared: &Arc<Shared>, reference: &[u8]) {
    use std::num::NonZero;
    let song = shared.native.as_ref().unwrap();
    assert_eq!(reference.len(), song.frames() * 24576);
    assert_eq!(shared.duration_ms, song.frames() as u64 * 32);
    let status = Arc::new(AudioStatus::default());
    status.active_bit_perfect.store(true, Ordering::Relaxed);
    status.latency_ms.store(145, Ordering::Relaxed);
    let stop = AtomicBool::new(false);
    assert!(song.claim());
    for units in 1..=5 {
        let period = units * 24576;
        let mut out = vec![0xff; period];
        for (start, ms) in [(0, 0), (156, 5000)] {
            let from = Duration::from_millis(ms);
            let (transport, clock) = ddplus_transport(shared, &status, from + Duration::from_millis(125), from).unwrap();
            let (mixer, source) = rodio::mixer::mixer(NonZero::new(2).unwrap(), NonZero::new(48_000).unwrap());
            let meter = Meter::new(transport, status.clone(), 0, Default::default(), false, shared.tempo.clone()).with_stream(shared);
            let _player = ddplus_player(&mixer, meter);
            let mut bridge = Bridge::new(source, Default::default(), &status);
            let mut next = (clock.load(Ordering::Relaxed) / 32) as usize;
            assert_eq!(next, start);
            let mut submits = 0usize;
            status.active_volume_locked.store(false, Ordering::Relaxed);
            assert!(wasapi::ddplus_period(&mut out, next, song, &mut bridge, &clock, &stop, &status, |staged| {
                assert_eq!(staged.len(), period);
                submits += 1;
                true
            }).is_none());
            assert_eq!((submits, clock.load(Ordering::Relaxed)), (0, start as u64 * 32),
                "a lost guard submitted audio or advanced PCM");
            status.active_volume_locked.store(true, Ordering::Relaxed);
            assert!(wasapi::ddplus_period(&mut out, next, song, &mut bridge, &clock, &stop, &status, |staged| {
                assert_eq!(staged.len(), period);
                submits += 1;
                false
            }).is_none());
            assert_eq!((submits, clock.load(Ordering::Relaxed)), (1, start as u64 * 32),
                "a failed driver write advanced PCM");
            stop.store(true, Ordering::Relaxed);
            assert!(wasapi::ddplus_period(&mut out, next, song, &mut bridge, &clock, &stop, &status, |_| {
                submits += 1;
                true
            }).is_none());
            assert_eq!((submits, clock.load(Ordering::Relaxed)), (1, start as u64 * 32),
                "a stopped output submitted audio or advanced PCM");
            stop.store(false, Ordering::Relaxed);
            clock.store(start as u64 * 32 + 64, Ordering::Relaxed);
            assert!(wasapi::ddplus_period(&mut out, next, song, &mut bridge, &clock, &stop, &status, |_| {
                submits += 1;
                true
            }).is_none());
            assert_eq!((submits, clock.load(Ordering::Relaxed)), (1, start as u64 * 32 + 64),
                "a moved clock submitted audio");
            clock.store(start as u64 * 32, Ordering::Relaxed);
            let before_period = submits;
            for expected in reference[start * 24576..].chunks(period) {
                let period_clock = clock.load(Ordering::Relaxed);
                let count = wasapi::ddplus_period(&mut out, next, song, &mut bridge, &clock, &stop, &status, |staged| {
                    assert_eq!(staged.len(), period);
                    assert_eq!(clock.load(Ordering::Relaxed), period_clock,
                        "PCM advanced before the driver accepted burst {next}");
                    submits += 1;
                    true
                }).unwrap();
                assert_eq!(count * 24576, expected.len());
                assert!(&out[..expected.len()] == expected, "IEC 61937 mismatch at burst {next}");
                assert!(out[expected.len()..].iter().all(|&byte| byte == 0));
                next += count;
                let ms = clock.load(Ordering::Relaxed);
                assert!(ms.abs_diff(next as u64 * 32) <= 1, "after burst {next} the transport was at {ms} ms");
            }
            assert_eq!(submits - before_period, reference[start * 24576..].chunks(period).count());
            assert_eq!(next, song.frames());
        }
    }
    song.active.store(false, Ordering::Release);
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

fn wait_for(why: &str, timeout: Duration, test: &dyn Fn() -> bool) {
    let until = Instant::now() + timeout;
    while !test() {
        assert!(Instant::now() < until, "timed out: {why}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait(why: &str, test: &dyn Fn() -> bool) {
    wait_for(why, Duration::from_secs(6), test);
}

fn stereo_route(status: &AudioStatus) -> Option<Route> {
    status.windows_dolby.lock().unwrap().map(|playing| playing.route)
}

/// Waits for the background Windows endpoint probe to select `expected_id`
/// and publish its channel count or active spatial format.
fn wait_windows_endpoint(status: &AudioStatus, expected_id: &str) {
    wait_for(&format!("Windows endpoint {expected_id:?}"), PROBE_TIMEOUT, &|| {
        let ep = status.windows_endpoint();
        device_id_matches(Some(ep.id.as_ref()), Some(expected_id)) && (ep.channels > 0 || ep.spatial.is_some())
    });
}

fn windows_endpoint_diag(status: &AudioStatus) -> String {
    let ep = status.windows_endpoint();
    format!("id={} spatial={:?} channels={} display={} ddplus={} immersive={} effects_clear={}",
        ep.id, ep.spatial, ep.channels, ep.display, ep.ddplus,
        status.windows_immersive(), status.windows_effects_clear())
}

fn wait_stereo_endpoint(status: &AudioStatus, expected_id: &str) {
    wait_windows_endpoint(status, expected_id);
    wait_for("ordinary stereo endpoint state", PROBE_TIMEOUT, &|| {
        let ep = status.windows_endpoint();
        ep.channels == 2 && ep.spatial.is_none() && !status.windows_immersive()
    });
}

/// Watches a track on a stereo endpoint past the native-takeover window:
/// it must advance with no native route or immersive eligibility, and keep the
/// endpoint stereo and in the expected mute state.
fn check_windows_stereo(status: &AudioStatus, generation: u64, native_id: Option<u64>, name: &str,
                        source: Option<&Arc<crate::native_atmos::Source>>, endpoint: &str, settle_ms: u64,
                        muted: bool) {
    let takeovers = source.map(|s| s.takeovers.load(Ordering::Acquire));
    let check = |phase: &str| {
        assert!(stereo_route(status).is_none(), "{name}: false native route {phase}");
        assert!(!status.native_dolby.load(Ordering::Acquire), "{name}: native Dolby flag {phase}");
        assert!(!status.windows_immersive(), "{name}: auto immersive eligibility present {phase}");
        assert_eq!(status.master_muted.load(Ordering::Acquire), muted, "{name}: stereo endpoint mute state {phase}");
        if let Some(source) = source {
            assert!(!source.active.load(Ordering::Acquire), "{name}: native renderer claimed the track {phase}");
            assert_eq!(source.takeovers.load(Ordering::Acquire), takeovers.unwrap(), "{name}: native takeover on stereo endpoint {phase}");
        }
    };
    let until = Instant::now() + PROBE_TIMEOUT;
    let settled = status.position_ms.load(Ordering::Relaxed) + settle_ms;
    while status.position_ms.load(Ordering::Relaxed) <= settled {
        assert!(Instant::now() < until, "{name}: timed out waiting for stereo playback to advance");
        check("during stereo playback");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ep = status.windows_endpoint();
    check("after settling");
    assert_eq!(status.windows_route(generation, native_id), None, "{name}: native route published on stereo endpoint");
    assert!(device_id_matches(Some(ep.id.as_ref()), Some(endpoint)), "{name}: endpoint changed to {:?}", ep.id);
    assert!(ep.spatial.is_none(), "{name}: stereo endpoint reported spatial format {:?}", ep.spatial);
}

const SILENT_FRAME_BYTES: usize = 3072;
const SILENT_DOWNMIX_LSB: u16 = 4;
const JOC_SILENCE_FRAME_SHA256: &str = "60c850b9c29dca542cc4b42c711a027ac579eb024656c229bc268e1fbce8ba47";
const DDP_SILENCE_FRAME_SHA256: &str = "bba31282307f40759546137833d394520489ad38d2c67f374ce6d3aa5236519b";
const QUIET_JOC_FILE_SHA256: &str = "47eba3ce01f95e0f3d9528c237dd837c1819ede21b2127aa047a845461515a8e";
const PROTECTED_MARKER_FILE_SHA256: &str = "4a3738262f250b95ec5bdbe3e3833764402141902dad3c16093c95f6ec3dde75";

/// Fixtures for the only ignored tests that raise the volume above zero. Each
/// one must prove near-silence in the app's stereo i16 downmix and in the
/// decoded six-channel bed; the quiet MP4s must also repeat one recorded
/// silent E-AC-3 lead-in frame, so a filename or metadata cannot hide music.
struct SilentFixture {
    audio: crate::dash::Audio,
    bytes: bytes::Bytes,
    frames: usize,
}

fn silent_fixture(name: &str) -> SilentFixture {
    let dir = std::path::PathBuf::from(std::env::var_os("YTM_DOLBY_FIXTURES").expect("YTM_DOLBY_FIXTURES"));
    let bytes = bytes::Bytes::from(std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}")));
    let expected = match name {
        "quiet-joc.mp4" | "quiet-dash.mp4" => Some((JOC_SILENCE_FRAME_SHA256, 719usize)),
        "quiet-ddp.mp4" => Some((DDP_SILENCE_FRAME_SHA256, 719usize)),
        "silence.mp4" => None,
        _ => panic!("{name}: not an approved positive-gain silent fixture"),
    };
    let payloads = crate::dash::mdat_payloads(bytes.as_ref());
    assert!(!payloads.is_empty(), "{name}: no MP4 media data");
    let mut first: Option<&[u8]> = None;
    let mut frames = 0usize;
    let mut decoder = filmcraft_ac3::Decoder::new();
    let mut peak = 0f32;
    for payload in payloads {
        let mut rest = payload;
        while !rest.is_empty() {
            let header = filmcraft_ac3::parse_header(rest)
                .unwrap_or_else(|e| panic!("{name}: invalid Dolby frame: {e:?}"));
            assert!(header.frame_bytes > 0, "{name}: empty Dolby frame");
            let (frame, tail) = rest.split_at_checked(header.frame_bytes)
                .unwrap_or_else(|| panic!("{name}: truncated Dolby frame"));
            rest = tail;
            frames += 1;
            if expected.is_some() {
                assert_eq!(frame.len(), SILENT_FRAME_BYTES, "{name}: frame {frames} is not {SILENT_FRAME_BYTES} bytes");
                match first {
                    Some(known) => assert!(known == frame, "{name}: frame {frames} differs from the silent lead-in frame"),
                    None => first = Some(frame),
                }
            }
            if header.is_primary() {
                let decoded = decoder.decode(frame)
                    .unwrap_or_else(|e| panic!("{name}: frame {frames} decode failed: {e:?}"));
                assert_eq!(decoded.channels.len(), 6, "{name}: frame {frames} decoded to {} channels", decoded.channels.len());
                for channel in &decoded.channels {
                    for &sample in channel {
                        assert!(sample.is_finite(), "{name}: non-finite decoded sample");
                        peak = peak.max(sample.abs());
                    }
                }
            }
        }
    }
    assert!(frames > 0, "{name}: no Dolby frames");
    if let Some((hash, count)) = expected {
        assert_eq!(frames, count, "{name}: expected {count} mdat frames, found {frames}");
        let digest = format!("{:x}", Sha256::digest(first.expect("silent lead-in frame")));
        assert_eq!(digest, hash, "{name}: silent frame digest {digest} does not match the approved frame");
    }
    // The decoded bed is six channels; hold its peak below -96 dBFS so
    // positive playback can never turn a song on.
    assert!(peak <= 10f32.powf(-96.0 / 20.0), "{name}: decoded 6-channel peak {peak} is not silent");
    let audio = crate::dash::decode_dolby_track(bytes.clone(), 0)
        .unwrap_or_else(|e| panic!("{name}: stereo decode failed: {e:#}"));
    assert!(!audio.pcm.is_empty() && audio.pcm.len() % 4 == 0, "{name}: invalid stereo i16 downmix");
    let downmix_lsb = audio.pcm.chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    assert!(downmix_lsb <= SILENT_DOWNMIX_LSB, "{name}: stereo i16 downmix peak {downmix_lsb} LSB exceeds {SILENT_DOWNMIX_LSB} LSB");
    SilentFixture { audio, bytes, frames }
}

// Build the IEC 61937 stream for a repeated, hash-verified silence frame so the
// period/seek checks still run when no FFmpeg reference was shipped beside it.
fn silence_reference(fixture: &SilentFixture) -> Vec<u8> {
    let payloads = crate::dash::mdat_payloads(&fixture.bytes);
    let frame = payloads.first()
        .and_then(|payload| payload.get(..SILENT_FRAME_BYTES))
        .expect("validated silence frame");
    let mut burst = vec![0u8; crate::native_atmos::BURST_BYTES];
    burst[..6].copy_from_slice(&[0x72, 0xf8, 0x1f, 0x4e, 0x15, 0]);
    burst[6..8].copy_from_slice(&(frame.len() as u16).to_le_bytes());
    for (dst, src) in burst[8..].chunks_exact_mut(2).zip(frame.chunks_exact(2)) {
        dst.copy_from_slice(&[src[1], src[0]]);
    }
    burst.repeat(fixture.frames)
}

fn positive_gain_applied(source: &crate::native_atmos::Source, expected: f32) -> bool {
    let applied = f32::from_bits(source.applied_gain.load(Ordering::Acquire));
    applied.is_finite() && (applied - expected).abs() <= 1e-4
}

/// YTM_DOLBY_FIXTURES: guarded quiet-joc.mp4 and quiet-ddp.mp4 at positive
/// gain (0.01 linear); the selected endpoint must match YTM_DOLBY_DEVICE_ID
/// case-insensitively and exactly, with no fallback to the Windows default.
/// YTM_REQUIRE_OBJECTS requires the JOC track to use Route::Objects;
/// YTM_REQUIRE_SPATIAL_NAME checks a substring of the active spatial format.
/// AC-3 is covered only after mute is verified; no unguarded music is raised.
#[test]
#[ignore]
fn e2e_windows_dolby() {
    use crate::native_atmos::Route;
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
    let dir = std::path::PathBuf::from(std::env::var_os("YTM_DOLBY_FIXTURES").unwrap());
    let default_id = device_id(&target(None).expect("default Windows output")).expect("default output id");
    let pinned = std::env::var("YTM_DOLBY_DEVICE_ID").ok().filter(|id| !id.is_empty());
    let (destination, selected_id) = match &pinned {
        Some(id) => (Destination::Local(Some(id.clone())), id.clone()),
        None => (Destination::default(), default_id.clone()),
    };
    println!("Windows endpoint audit: default_id={default_id} selected_id={selected_id} pinned={}", pinned.is_some());
    // `target` silently falls back to the Windows default for a missing preferred
    // id; require the resolved endpoint to be the case-insensitive exact match.
    let resolved_id = device_id(&target(pinned.as_deref()).expect("selected Windows output"))
        .expect("selected output id");
    assert!(
        device_id_matches(Some(&resolved_id), Some(&selected_id)),
        "selected Windows endpoint {selected_id:?} fell back to {resolved_id:?} (default {default_id:?})"
    );
    // Guard every positive-gain fixture before any output gain exists.
    let quiet_joc = silent_fixture("quiet-joc.mp4");
    let quiet_ddp = silent_fixture("quiet-ddp.mp4");
    let (tx, _rx) = unbounded();
    let handle = spawn(0.01, false, destination, tx, || {});
    let status = &handle.status;
    // The fresh-profile default: CrossMix mode, with no mix in progress yet.
    status.automix.store(true, Ordering::Relaxed);
    let route = || stereo_route(status);
    let require_spatial = std::env::var_os("YTM_REQUIRE_OBJECTS").is_some()
        || std::env::var_os("YTM_REQUIRE_SPATIAL_NAME").is_some();
    wait_for(&format!("Windows endpoint {selected_id:?}"), PROBE_TIMEOUT, &|| {
        let ep = status.windows_endpoint();
        assert!(
            ep.id.is_empty() || device_id_matches(Some(ep.id.as_ref()), Some(&selected_id)),
            "selected Windows endpoint {selected_id:?} fell back to {:?} (default {default_id:?}): {}",
            ep.id, windows_endpoint_diag(status)
        );
        device_id_matches(Some(ep.id.as_ref()), Some(&selected_id)) && (ep.channels > 0 || ep.spatial.is_some())
    });
    let ep = status.windows_endpoint();
    assert!(
        device_id_matches(Some(ep.id.as_ref()), Some(&selected_id)),
        "selected Windows endpoint {selected_id:?} is not active (status {:?}, default {default_id:?}): {}",
        ep.id, windows_endpoint_diag(status)
    );
    // A real multichannel speaker endpoint (>= 6 channels) is eligible without
    // an active spatial format; only the env requirements demand that format.
    wait_for("Windows endpoint eligibility", PROBE_TIMEOUT, &|| {
        status.windows_immersive()
            && (!require_spatial || status.windows_endpoint().spatial.is_some())
    });
    println!("Windows selected endpoint: {}", windows_endpoint_diag(status));
    assert!(status.windows_effects_clear(), "Windows native eligibility should start with clear effects: {}", windows_endpoint_diag(status));
    if let Some(required) = std::env::var_os("YTM_REQUIRE_SPATIAL_NAME") {
        let spatial = status.windows_endpoint().spatial.unwrap_or_default();
        let required = required.to_string_lossy();
        assert!(spatial.to_lowercase().contains(&required.to_lowercase()),
            "active spatial format {spatial:?} does not contain YTM_REQUIRE_SPATIAL_NAME {required:?}");
    }
    wait_for("positive Windows gain", PROBE_TIMEOUT, &|| {
        !status.master_muted.load(Ordering::Acquire)
            && handle.volume() == 0.01 && handle.own_volume() == 0.01
    });
    let mut previous = None;
    for (generation, name, stem, joc, fixture) in [
        (1u64, "joc", "quiet-joc", true, quiet_joc),
        (2, "ddp", "quiet-ddp", false, quiet_ddp),
    ] {
        let spdif = std::fs::read(dir.join(format!("{stem}.spdif"))).ok();
        let silent_ref = spdif.is_none().then(|| silence_reference(&fixture));
        let SilentFixture { audio, .. } = fixture;
        assert_eq!(audio.atmos, joc);
        assert!(audio.native.is_some());
        let format = stream::Format::Pcm { rate: audio.sample_rate, channels: 2 };
        let shared = Shared::from_rendition(audio, None, format, None);
        let decoder = stream::decoder(shared.clone(), true).unwrap();
        let stats = stream::Stats::of(&shared, &decoder);
        if let Some(source) = &shared.native {
            assert!(source.can_bitstream());
            if let Some(reference) = spdif {
                check_ddplus_periods(&shared, &reference);
                println!("{name}: {} DD+ bursts match FFmpeg, 10 period/seek cases", reference.len() / 24576);
            } else if let Some(reference) = silent_ref {
                check_ddplus_periods(&shared, &reference);
                println!("{name}: {} DD+ bursts match verified silence frame, 10 period/seek cases", reference.len() / 24576);
            }
        }
        status.wanted_gen.store(generation, Ordering::Release);
        handle.send(AudioCmd::Start { generation, decoder, shared: shared.clone(), at: Duration::ZERO });
        wait("track start", &|| status.started(generation) && status.position_ms.load(Ordering::Relaxed) > 300);
        if let Some(old) = previous.take() {
            let old: Arc<crate::native_atmos::Source> = old;
            assert!(!old.active.load(Ordering::Acquire));
        }
        previous = shared.native.clone();
        wait("native renderer takeover", &|| route().is_some());
        let first = route().unwrap();
        assert_eq!(status.windows_route(generation, stats.native_id), Some(first));
        println!("{name}: {first:?}, {:?}", handle.active_output());
        // Plain 5.1 DD+ can negotiate verified 7.1 PCM on a spatial endpoint; a
        // JOC track's PCM fallback is its 5.1 bed, never 7.1.
        assert!(
            if joc { first == Route::Surround51 || first == Route::Objects }
            else { matches!(first, Route::Surround51 | Route::Surround71) },
            "unexpected verified route for {name}: {first:?}"
        );
        if joc && std::env::var_os("YTM_REQUIRE_OBJECTS").is_some() {
            assert_eq!(first, Route::Objects);
        }
        let source = shared.native.as_ref().unwrap();
        assert!(source.active.load(Ordering::Acquire));
        assert!(!status.master_muted.load(Ordering::Acquire), "{name}: positive gain must not be muted");
        wait_for("positive gain applied", PROBE_TIMEOUT, &|| positive_gain_applied(source, 0.01));
        let epoch = status.output_epoch.load(Ordering::Acquire);
        let takeovers = source.takeovers.load(Ordering::Acquire);
        let at = status.position_ms.load(Ordering::Relaxed);
        // The backend may abandon an otherwise eligible upgrade before the
        // audio thread gets to it. Opening it would interrupt the live renderer.
        let candidate = Shared::from_bytes_with_format(vec![0; 44_100 * 4], 1000, None,
            stream::Format::Pcm { rate: 44_100, channels: 2 }, Some(crate::hires::Info {
                source: "Test".into(), host: String::new(), codec: "FLAC".into(), quality: "Lossless".into(),
                bitrate_kbps: None, sample_rate: Some(44_100), bit_depth: Some(16), channels: Some(2),
                atmos: false, size: 44_100 * 4, duration_ms: 1000,
            }));
        let decoder = stream::decoder(candidate.clone(), true).unwrap();
        let (accepted, receiver) = tokio::sync::oneshot::channel();
        drop(receiver);
        handle.send(AudioCmd::Upgrade { generation, decoder, shared: candidate.clone(), at: Duration::ZERO,
            seekable: true, seek: status.seek_revision.load(Ordering::Acquire), accepted: Some(accepted),
            revision: status.quality_revision.load(Ordering::Acquire), mode: stream::UpgradeMode::Lossless });
        handle.send(AudioCmd::DeviceLost(epoch.wrapping_sub(1)));
        handle.send(AudioCmd::Start { generation: generation + 99, decoder: stream::decoder(shared.clone(), true).unwrap(),
            shared: shared.clone(), at: Duration::ZERO });
        wait("stale commands left the renderer running", &|| status.position_ms.load(Ordering::Relaxed) > at + 350
            && route() == Some(first) && source.active.load(Ordering::Acquire));
        assert_eq!(source.takeovers.load(Ordering::Acquire), takeovers);
        assert_eq!(status.output_epoch.load(Ordering::Acquire), epoch);
        assert!(candidate.is_stopped());
        // Muting must release the explicit renderer while stereo advances, and
        // unmuting must reclaim the same source at the current position.
        let restart_takeovers = source.takeovers.load(Ordering::Acquire);
        let restart_epoch = status.output_epoch.load(Ordering::Acquire);
        let muted_at = status.position_ms.load(Ordering::Relaxed);
        handle.set_volume(0.0);
        wait_for("mute releases the native renderer", PROBE_TIMEOUT, &|| {
            status.master_muted.load(Ordering::Acquire)
                && !source.active.load(Ordering::Acquire)
                && route().is_none()
                && status.windows_route(generation, stats.native_id).is_none()
                && !status.native_dolby.load(Ordering::Acquire)
        });
        assert_eq!(source.takeovers.load(Ordering::Acquire), restart_takeovers, "{name}: native takeover while muted");
        wait("muted stereo playback advances", &|| {
            status.position_ms.load(Ordering::Relaxed) > muted_at + 300
                && status.master_muted.load(Ordering::Acquire)
                && !source.active.load(Ordering::Acquire)
                && route().is_none()
                && status.windows_route(generation, stats.native_id).is_none()
                && !status.native_dolby.load(Ordering::Acquire)
                && source.takeovers.load(Ordering::Acquire) == restart_takeovers
                && status.output_epoch.load(Ordering::Acquire) == restart_epoch
                && status.windows_immersive()
        });
        let muted_position = status.position_ms.load(Ordering::Relaxed);
        handle.set_volume(0.01);
        wait_for("same-source native re-takeover after unmute", PROBE_TIMEOUT, &|| {
            !status.master_muted.load(Ordering::Acquire)
                && route() == Some(first)
                && source.active.load(Ordering::Acquire)
                && source.takeovers.load(Ordering::Acquire) > restart_takeovers
                && positive_gain_applied(source, 0.01)
        });
        assert!(status.position_ms.load(Ordering::Relaxed) >= muted_position, "{name}: native re-takeover jumped backwards");
        let unmuted_at = status.position_ms.load(Ordering::Relaxed);
        wait("unmuted native playback advances", &|| {
            status.position_ms.load(Ordering::Relaxed) > unmuted_at + 250
                && route() == Some(first)
                && source.active.load(Ordering::Acquire)
                && !status.master_muted.load(Ordering::Acquire)
        });
        handle.send(AudioCmd::Pause);
        wait("pause", &|| !source.active.load(Ordering::Acquire) && !status.playing.load(Ordering::Relaxed));
        let revision = status.seek_revision.load(Ordering::Acquire);
        handle.send(AudioCmd::Seek(Duration::from_secs(5)));
        wait("paused seek", &|| status.seek_revision.load(Ordering::Acquire) > revision);
        assert_eq!(route(), None);
        handle.send(AudioCmd::Resume);
        wait("resume after seek", &|| route() == Some(first) && status.position_ms.load(Ordering::Relaxed) >= 5300);
        status.reverb.set(20, reverb::RoomSize::Room);
        wait_for("reverb drops Windows native eligibility", PROBE_TIMEOUT, &|| {
            !status.windows_effects_clear() && !status.windows_immersive()
        });
        wait("return to mixer for reverb", &|| route().is_none() && !source.active.load(Ordering::Acquire));
        let then = status.position_ms.load(Ordering::Relaxed);
        wait("stereo fallback advances", &|| status.position_ms.load(Ordering::Relaxed) > then + 300);
        status.reverb.set(0, reverb::RoomSize::Room);
        wait("native recovery", &|| route() == Some(first));
        wait_for("reverb recovery restores Windows native eligibility", PROBE_TIMEOUT, &|| {
            status.windows_effects_clear() && status.windows_immersive()
        });
        let epoch = status.output_epoch.load(Ordering::Acquire);
        handle.send(AudioCmd::DeviceLost(epoch));
        wait("output recovery", &|| status.output_epoch.load(Ordering::Acquire) != epoch
            && status.position_ms.load(Ordering::Relaxed) > then + 1500 && route() == Some(first));
        if joc {
            // Re-select the endpoint explicitly: keeps a pinned endpoint in place
            // while still exercising the explicit local destination path.
            let epoch = status.output_epoch.load(Ordering::Acquire);
            handle.set_output(Destination::Local(Some(selected_id.clone())), OutputMode::Shared, None);
            wait("explicit endpoint", &|| status.output_epoch.load(Ordering::Acquire) != epoch && route() == Some(first));
            wait_for("explicit endpoint probe", PROBE_TIMEOUT, &|| {
                let ep = status.windows_endpoint();
                assert!(
                    ep.id.is_empty() || device_id_matches(Some(ep.id.as_ref()), Some(&selected_id)),
                    "explicit endpoint {selected_id:?} fell back to {:?} (default {default_id:?}): {}",
                    ep.id, windows_endpoint_diag(status)
                );
                device_id_matches(Some(ep.id.as_ref()), Some(&selected_id)) && status.windows_immersive()
                    && (!require_spatial || ep.spatial.is_some())
            });
            println!("Windows explicit endpoint: {}", windows_endpoint_diag(status));
            let revision = status.seek_revision.load(Ordering::Acquire);
            handle.send(AudioCmd::Seek(Duration::from_secs(10)));
            wait("running seek", &|| status.seek_revision.load(Ordering::Acquire) != revision
                && status.position_ms.load(Ordering::Relaxed) >= 10_400 && route() == Some(first));
            handle.set_speed(1.25);
            wait_for("speed drops Windows native eligibility", PROBE_TIMEOUT, &|| {
                !status.windows_effects_clear() && !status.windows_immersive()
            });
            wait("speed fallback", &|| route().is_none() && !source.active.load(Ordering::Acquire));
            handle.set_speed(1.0);
            wait("normal speed recovery", &|| route() == Some(first));
            wait_for("speed recovery restores Windows native eligibility", PROBE_TIMEOUT, &|| {
                status.windows_effects_clear() && status.windows_immersive()
            });
        }
    }
    handle.send(AudioCmd::Stop);
    wait("stopped", &|| !status.playing.load(Ordering::Relaxed) && route().is_none());
    // Keep the AC-3 phase covered, but never raise it: its file is not part of
    // the guarded silent fixtures. Mute first and require that mute took effect.
    handle.set_volume(0.0);
    wait_for("mute before AC-3 phase", PROBE_TIMEOUT, &|| {
        status.master_muted.load(Ordering::Acquire)
            && handle.volume() == 0.0
            && !status.playing.load(Ordering::Relaxed)
            && route().is_none()
    });
    let bytes = bytes::Bytes::from(std::fs::read(dir.join("ac3.mp4")).unwrap());
    let audio = crate::dash::decode_dolby_track(bytes.clone(), 0).unwrap();
    assert!(!audio.atmos);
    assert!(audio.native.as_ref().is_none_or(|s| !s.can_bitstream()));
    let format = stream::Format::Pcm { rate: audio.sample_rate, channels: 2 };
    let shared = Shared::from_rendition(audio, None, format, None);
    let decoder = stream::decoder(shared.clone(), true).unwrap();
    status.wanted_gen.store(3, Ordering::Release);
    handle.send(AudioCmd::Start { generation: 3, decoder, shared, at: Duration::ZERO });
    wait("muted AC-3 start", &|| status.started(3) && status.position_ms.load(Ordering::Relaxed) > 300);
    assert!(status.master_muted.load(Ordering::Acquire));
    assert_eq!(route(), None);
    handle.send(AudioCmd::Stop);
    wait("stopped", &|| !status.playing.load(Ordering::Relaxed) && route().is_none());
}

/// YTM_DOLBY_FIXTURES as for `e2e_windows_dolby`, on a real endpoint with Windows
/// spatial sound disabled (ordinary stereo). Set YTM_STEREO_DEVICE_ID to that
/// endpoint's full cpal `wasapi:` ID when it is not the Windows default. The
/// guarded quiet fixtures play at positive gain (0.01 linear) and must stay on
/// the stereo mixer without a native claim; the same handle also checks
/// mute/unmute and a switch to the default endpoint when it is eligible. When
/// YTM_STEREO_DEVICE_ID is unset only the default endpoint is used. AC-3 is
/// kept covered but only after zero gain is confirmed. No Windows default or
/// preference is changed.
#[test]
#[ignore]
fn e2e_windows_stereo_endpoint() {
    use crate::native_atmos::Route;
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
    let dir = std::path::PathBuf::from(std::env::var_os("YTM_DOLBY_FIXTURES").unwrap());
    let stereo_id = std::env::var("YTM_STEREO_DEVICE_ID").ok().filter(|id| !id.is_empty());
    let destination = match &stereo_id {
        Some(id) => Destination::Local(Some(id.clone())),
        None => Destination::default(),
    };
    let default_id = device_id(&target(None).expect("default Windows output")).expect("default output id");
    let expected = stereo_id.clone().unwrap_or_else(|| default_id.clone());
    let quiet_joc = silent_fixture("quiet-joc.mp4");
    let quiet_ddp = silent_fixture("quiet-ddp.mp4");
    let (tx, _rx) = unbounded();
    let handle = spawn(0.01, false, destination, tx, || {});
    let status = &handle.status;
    status.automix.store(true, Ordering::Relaxed);
    let route = || stereo_route(status);
    // Capabilities are probed asynchronously; wait for ordinary stereo state.
    wait_stereo_endpoint(status, &expected);
    wait_for("positive Windows gain", PROBE_TIMEOUT, &|| {
        !status.master_muted.load(Ordering::Acquire)
            && handle.volume() == 0.01 && handle.own_volume() == 0.01
    });
    println!("Windows stereo endpoint: {}", windows_endpoint_diag(status));
    assert!(status.windows_effects_clear(), "effects should start clear: {}", windows_endpoint_diag(status));
    let mut previous = None;
    let mut last: Option<(u64, Option<u64>, Arc<Shared>)> = None;
    for (generation, name, joc, fixture) in [
        (1u64, "joc", true, quiet_joc),
        (2, "ddp", false, quiet_ddp),
    ] {
        let SilentFixture { audio, .. } = fixture;
        assert_eq!(audio.atmos, joc);
        assert!(audio.native.is_some());
        let format = stream::Format::Pcm { rate: audio.sample_rate, channels: 2 };
        let shared = Shared::from_rendition(audio, None, format, None);
        let decoder = stream::decoder(shared.clone(), true).unwrap();
        let stats = stream::Stats::of(&shared, &decoder);
        if let Some(source) = &shared.native {
            assert!(source.can_bitstream());
        }
        status.wanted_gen.store(generation, Ordering::Release);
        handle.send(AudioCmd::Start { generation, decoder, shared: shared.clone(), at: Duration::ZERO });
        wait("track start", &|| status.started(generation) && status.position_ms.load(Ordering::Relaxed) > 300);
        if let Some(old) = previous.take() {
            let old: Arc<crate::native_atmos::Source> = old;
            assert!(!old.active.load(Ordering::Acquire));
        }
        previous = shared.native.clone();
        check_windows_stereo(status, generation, stats.native_id, name, shared.native.as_ref(), &expected, 1750, false);
        let out = handle.active_output();
        assert_eq!(out.mode, OutputMode::Shared, "{name}: stereo endpoint ran outside the shared mixer: {out:?}");
        assert_eq!(out.channels, 2, "{name}: expected a stereo mixer, got {out:?}");
        assert!(out.program_channels.is_none(), "{name}: unexpected encoded program on stereo endpoint: {out:?}");
        println!("{name}: stereo advancing at {} ms, no native claim, auto eligibility false", status.position_ms.load(Ordering::Relaxed));
        last = Some((generation, stats.native_id, shared));
    }
    let (last_generation, last_native_id, last_shared) = last.expect("stereo fixtures");
    let last_source = last_shared.native.as_ref();
    handle.set_volume(0.0);
    wait_for("stereo mute takes effect", PROBE_TIMEOUT, &|| {
        status.master_muted.load(Ordering::Acquire) && handle.volume() == 0.0
    });
    check_windows_stereo(status, last_generation, last_native_id, "ddp muted", last_source, &expected, 750, true);
    handle.set_volume(0.01);
    wait_for("stereo unmute restores positive gain", PROBE_TIMEOUT, &|| {
        !status.master_muted.load(Ordering::Acquire) && handle.volume() == 0.01
    });
    check_windows_stereo(status, last_generation, last_native_id, "ddp unmuted", last_source, &expected, 750, false);
    if let Some(stereo_id) = stereo_id.as_ref() {
        // Reuse the same handle to compare the alternate stereo endpoint
        // with the real default one. Only the handle's destination changes.
        let fixture = silent_fixture("quiet-joc.mp4");
        let SilentFixture { audio, .. } = fixture;
        assert!(audio.atmos && audio.native.is_some());
        let format = stream::Format::Pcm { rate: audio.sample_rate, channels: 2 };
        let shared = Shared::from_rendition(audio, None, format, None);
        let decoder = stream::decoder(shared.clone(), true).unwrap();
        let stats = stream::Stats::of(&shared, &decoder);
        let generation = 4;
        status.wanted_gen.store(generation, Ordering::Release);
        handle.send(AudioCmd::Start { generation, decoder, shared: shared.clone(), at: Duration::ZERO });
        wait("joc on stereo endpoint", &|| status.started(generation) && status.position_ms.load(Ordering::Relaxed) > 300);
        let source = shared.native.as_ref().unwrap();
        check_windows_stereo(status, generation, stats.native_id, "joc on stereo", Some(source), stereo_id, 1250, false);

        handle.set_output(Destination::default(), OutputMode::Shared, None);
        wait_windows_endpoint(status, &default_id);
        let require_objects = std::env::var_os("YTM_REQUIRE_OBJECTS").is_some();
        let require_spatial = require_objects || std::env::var_os("YTM_REQUIRE_SPATIAL_NAME").is_some();
        // Wait for default eligibility, not necessarily a spatial format: a
        // multichannel speaker endpoint (>= 6ch) is eligible with spatial off.
        // With either env set, never settle for a non-spatial default.
        let until = Instant::now() + PROBE_TIMEOUT;
        let eligible = loop {
            let ep = status.windows_endpoint();
            if status.windows_immersive() && (!require_spatial || ep.spatial.is_some()) {
                break true;
            }
            if Instant::now() >= until {
                assert!(!require_spatial,
                    "default endpoint never became active spatial with YTM_REQUIRE_OBJECTS/YTM_REQUIRE_SPATIAL_NAME set: {}",
                    windows_endpoint_diag(status));
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let default_ep = status.windows_endpoint();
        println!("Windows default endpoint during switch: {}", windows_endpoint_diag(status));
        if eligible {
            if let Some(required) = std::env::var_os("YTM_REQUIRE_SPATIAL_NAME") {
                let spatial = default_ep.spatial.as_deref().unwrap_or_default();
                let required = required.to_string_lossy();
                assert!(spatial.to_lowercase().contains(&required.to_lowercase()),
                    "default spatial format {spatial:?} does not contain YTM_REQUIRE_SPATIAL_NAME {required:?}");
            }
            wait_for("positive native takeover on eligible default endpoint", PROBE_TIMEOUT, &|| {
                route().is_some() && status.windows_immersive() && status.windows_effects_clear()
                    && !status.master_muted.load(Ordering::Acquire)
                    && source.active.load(Ordering::Acquire)
                    && source.takeovers.load(Ordering::Acquire) > 0
                    && positive_gain_applied(source, 0.01)
            });
            let first = route().unwrap();
            // A spatial JOC default renders objects or its 5.1 PCM bed; a
            // non-spatial multichannel default may negotiate verified 7.1 PCM.
            assert!(
                if default_ep.spatial.is_some() {
                    first == Route::Surround51 || first == Route::Objects
                } else {
                    matches!(first, Route::Surround51 | Route::Surround71)
                },
                "unexpected native route on default endpoint: {first:?}"
            );
            if require_objects {
                assert_eq!(first, Route::Objects, "JOC track on default endpoint did not render objects");
            }
            assert_eq!(status.windows_route(generation, stats.native_id), Some(first));
            assert!(source.active.load(Ordering::Acquire), "default endpoint did not claim the JOC track");
            assert!(!status.master_muted.load(Ordering::Acquire), "default endpoint muted positive playback");
            assert!(positive_gain_applied(source, 0.01), "default endpoint renderer gain: {:?}", f32::from_bits(source.applied_gain.load(Ordering::Acquire)));
            println!("default endpoint while playing: {first:?}, {:?}", handle.active_output());

            handle.set_output(Destination::Local(Some(stereo_id.clone())), OutputMode::Shared, None);
            wait_stereo_endpoint(status, stereo_id);
            check_windows_stereo(status, generation, stats.native_id, "joc after switch", Some(source), stereo_id, 750, false);
            println!("stereo endpoint restored: advancing at {} ms, auto eligibility false", status.position_ms.load(Ordering::Relaxed));
        } else {
            assert!(default_ep.spatial.is_none(), "non-eligible default endpoint reports spatial format {:?}", default_ep.spatial);
            assert!(stereo_route(status).is_none(), "false native claim on non-eligible default endpoint: {:?}", stereo_route(status));
            assert!(!status.master_muted.load(Ordering::Acquire), "switch test must stay at positive gain");
            assert!(!source.active.load(Ordering::Acquire), "non-eligible default endpoint claimed the JOC track");
            println!("default endpoint is not eligible; restoring stereo: {}", windows_endpoint_diag(status));
            handle.set_output(Destination::Local(Some(stereo_id.clone())), OutputMode::Shared, None);
            wait_stereo_endpoint(status, stereo_id);
            check_windows_stereo(status, generation, stats.native_id, "joc after switch", Some(source), stereo_id, 750, false);
        }
    }
    // Keep the AC-3 phase covered, but never raise it: its file is not part of
    // the guarded silent fixtures. Mute first and require that mute took effect.
    handle.set_volume(0.0);
    wait_for("mute before AC-3 phase", PROBE_TIMEOUT, &|| {
        status.master_muted.load(Ordering::Acquire)
            && handle.volume() == 0.0
            && route().is_none()
    });
    let bytes = bytes::Bytes::from(std::fs::read(dir.join("ac3.mp4")).unwrap());
    let audio = crate::dash::decode_dolby_track(bytes.clone(), 0).unwrap();
    assert!(!audio.atmos);
    assert!(audio.native.as_ref().is_none_or(|s| !s.can_bitstream()));
    let format = stream::Format::Pcm { rate: audio.sample_rate, channels: 2 };
    let shared = Shared::from_rendition(audio, None, format, None);
    let decoder = stream::decoder(shared.clone(), true).unwrap();
    let stats = stream::Stats::of(&shared, &decoder);
    let generation = 5;
    status.wanted_gen.store(generation, Ordering::Release);
    handle.send(AudioCmd::Start { generation, decoder, shared, at: Duration::ZERO });
    wait("muted AC-3 start", &|| status.started(generation) && status.position_ms.load(Ordering::Relaxed) > 300);
    check_windows_stereo(status, generation, stats.native_id, "ac3 muted", None, &expected, 750, true);
    let out = handle.active_output();
    assert_eq!(out.mode, OutputMode::Shared, "ac3 muted: stereo endpoint ran outside the shared mixer: {out:?}");
    assert_eq!(out.channels, 2, "ac3 muted: expected a stereo mixer, got {out:?}");
    assert!(out.program_channels.is_none(), "ac3 muted: unexpected encoded program on stereo endpoint: {out:?}");
    println!("ac3: stereo advancing at {} ms, no native claim, auto eligibility false", status.position_ms.load(Ordering::Relaxed));
    handle.send(AudioCmd::Stop);
    wait("stopped", &|| !status.playing.load(Ordering::Relaxed) && route().is_none());
}

/// Direct spatial-to-spatial endpoint switching during active positive-gain
/// (0.01 linear) Media Foundation playback on guarded quiet-joc.mp4.
/// YTM_AIRPODS_ID names endpoint A (AirPods, Windows Sonic) and
/// YTM_DOLBY_DEVICE_ID names endpoint B (Dolby Atmos for Headphones), both
/// full cpal `wasapi:...` ids. Only this handle switches endpoints, and it
/// raises volume only for the guarded silent fixture.
#[test]
#[ignore]
fn e2e_windows_spatial_endpoint_switch() {
    use crate::native_atmos::Route;
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
    let a = std::env::var("YTM_AIRPODS_ID").unwrap_or_default();
    let b = std::env::var("YTM_DOLBY_DEVICE_ID").unwrap_or_default();
    assert!(!a.is_empty() && !b.is_empty(), "YTM_AIRPODS_ID and YTM_DOLBY_DEVICE_ID must both be set");
    assert!(!device_id_matches(Some(&a), Some(&b)), "endpoints must differ: {a:?} and {b:?}");
    let fixture = silent_fixture("quiet-joc.mp4");
    let SilentFixture { audio, .. } = fixture;
    assert!(audio.atmos && audio.native.is_some(), "quiet-joc.mp4 must be a native Atmos track");
    let format = stream::Format::Pcm { rate: audio.sample_rate, channels: 2 };
    let shared = Shared::from_rendition(audio, None, format, None);
    let decoder = stream::decoder(shared.clone(), true).unwrap();
    let stats = stream::Stats::of(&shared, &decoder);
    let source = shared.native.as_ref().expect("native JOC source").clone();
    assert!(source.can_bitstream());
    let (tx, _rx) = unbounded();
    let handle = spawn(0.01, false, Destination::Local(Some(a.clone())), tx, || {});
    let status = &handle.status;
    status.automix.store(true, Ordering::Relaxed);
    let route = || stereo_route(status);
    let check_safety = |phase: &str| {
        let out = handle.active_output();
        assert_eq!(handle.volume(), 0.01, "{phase}: handle volume");
        assert_eq!(handle.own_volume(), 0.01, "{phase}: own volume");
        assert!(!status.bit_perfect(), "{phase}: bit-perfect");
        assert!(!status.volume_locked(), "{phase}: volume lock");
        assert!(!out.bit_perfect, "{phase}: output reports bit-perfect: {out:?}");
        assert_eq!(out.mode, OutputMode::Shared, "{phase}: output mode {out:?}");
        assert!(!status.master_muted.load(Ordering::Acquire), "{phase}: positive gain muted");
    };
    let wait_spatial = |id: &str, why: &str| {
        wait_for(why, PROBE_TIMEOUT, &|| {
            let ep = status.windows_endpoint();
            device_id_matches(Some(ep.id.as_ref()), Some(id))
                && ep.spatial.is_some()
                && status.windows_immersive()
                && status.windows_effects_clear()
        });
        let ep = status.windows_endpoint();
        assert!(device_id_matches(Some(ep.id.as_ref()), Some(id)), "{why}: endpoint fell back: {}", windows_endpoint_diag(status));
        assert!(
            ep.spatial.is_some() && status.windows_immersive() && status.windows_effects_clear(),
            "{why}: endpoint did not settle spatial and immersive: {}", windows_endpoint_diag(status)
        );
    };
    check_safety("startup");
    wait_for("positive Windows gain", PROBE_TIMEOUT, &|| {
        !status.master_muted.load(Ordering::Acquire) && handle.volume() == 0.01
    });
    wait_spatial(&a, "AirPods Windows Sonic probe");
    let id_a = status.windows_endpoint().id;
    status.wanted_gen.store(1, Ordering::Release);
    handle.send(AudioCmd::Start { generation: 1, decoder, shared: shared.clone(), at: Duration::ZERO });
    wait("track start", &|| status.started(1) && status.position_ms.load(Ordering::Relaxed) > 300);
    wait("AirPods native takeover", &|| route().is_some());
    wait_for("AirPods positive renderer gain", PROBE_TIMEOUT, &|| {
        route().is_some() && source.active.load(Ordering::Acquire) && positive_gain_applied(&source, 0.01)
    });
    let route_a = route().expect("AirPods native route");
    // Windows Sonic's 5.1 bed is expected; keep the generic JOC route rule.
    assert!(matches!(route_a, Route::Surround51 | Route::Objects), "unexpected verified JOC route on AirPods: {route_a:?}");
    assert_eq!(status.windows_route(1, stats.native_id), Some(route_a));
    assert!(source.active.load(Ordering::Acquire), "AirPods renderer did not claim the source");
    assert!(!status.master_muted.load(Ordering::Acquire), "playback must not stay muted on AirPods");
    assert!(positive_gain_applied(&source, 0.01), "AirPods renderer gain: {:?}", f32::from_bits(source.applied_gain.load(Ordering::Acquire)));
    check_safety("AirPods native playback");
    let epoch_a = status.output_epoch.load(Ordering::Acquire);
    let takeovers_a = source.takeovers.load(Ordering::Acquire);
    let at_a = status.position_ms.load(Ordering::Relaxed);
    wait("AirPods playback advances", &|| {
        status.position_ms.load(Ordering::Relaxed) > at_a + 300
            && route() == Some(route_a)
            && source.active.load(Ordering::Acquire)
            && positive_gain_applied(&source, 0.01)
            && !status.master_muted.load(Ordering::Acquire)
            && status.output_epoch.load(Ordering::Acquire) == epoch_a
            && handle.active_output().mode == OutputMode::Shared
    });

    handle.set_output(Destination::Local(Some(b.clone())), OutputMode::Shared, None);
    wait_spatial(&b, "Dolby Atmos endpoint probe");
    let id_b = status.windows_endpoint().id;
    // Objects after an AirPods renderer require a fresh decoder configured for
    // endpoint B before its input type is set.
    wait_for("Dolby Atmos native renderer", PROBE_TIMEOUT, &|| {
        status.output_epoch.load(Ordering::Acquire) != epoch_a
            && route() == Some(Route::Objects)
            && source.active.load(Ordering::Acquire)
            && source.takeovers.load(Ordering::Acquire) > takeovers_a
            && positive_gain_applied(&source, 0.01)
            && !status.master_muted.load(Ordering::Acquire)
            && handle.active_output().mode == OutputMode::Shared
    });
    let route_b = route().expect("Dolby Atmos native route");
    assert_eq!(route_b, Route::Objects, "Dolby Atmos did not render objects after AirPods");
    assert_eq!(status.windows_route(1, stats.native_id), Some(Route::Objects));
    assert!(source.active.load(Ordering::Acquire), "Dolby Atmos renderer did not claim the same source");
    assert!(positive_gain_applied(&source, 0.01), "Dolby Atmos renderer gain: {:?}", f32::from_bits(source.applied_gain.load(Ordering::Acquire)));
    check_safety("Dolby Atmos native playback");
    let epoch_b = status.output_epoch.load(Ordering::Acquire);
    let takeovers_b = source.takeovers.load(Ordering::Acquire);
    assert!(takeovers_b > takeovers_a, "no fresh takeover on Dolby Atmos: {takeovers_a} -> {takeovers_b}");
    let at_b = status.position_ms.load(Ordering::Relaxed);
    wait("Dolby Atmos playback advances", &|| {
        status.position_ms.load(Ordering::Relaxed) > at_b + 300
            && route() == Some(Route::Objects)
            && source.active.load(Ordering::Acquire)
            && positive_gain_applied(&source, 0.01)
            && !status.master_muted.load(Ordering::Acquire)
            && status.output_epoch.load(Ordering::Acquire) == epoch_b
            && handle.active_output().mode == OutputMode::Shared
    });
    check_safety("Dolby Atmos after advancing");

    handle.set_output(Destination::Local(Some(a.clone())), OutputMode::Shared, None);
    wait_spatial(&a, "AirPods Windows Sonic probe after return");
    let id_a_back = status.windows_endpoint().id;
    wait_for("AirPods native renderer after return", PROBE_TIMEOUT, &|| {
        status.output_epoch.load(Ordering::Acquire) != epoch_b
            && route() == Some(route_a)
            && source.active.load(Ordering::Acquire)
            && source.takeovers.load(Ordering::Acquire) > takeovers_b
            && positive_gain_applied(&source, 0.01)
            && !status.master_muted.load(Ordering::Acquire)
            && handle.active_output().mode == OutputMode::Shared
    });
    let route_back = route().expect("restored AirPods native route");
    assert_eq!(route_back, route_a, "AirPods renderer did not restore its original route");
    assert_eq!(status.windows_route(1, stats.native_id), Some(route_a));
    assert!(source.active.load(Ordering::Acquire), "AirPods renderer did not reclaim the same source");
    assert!(positive_gain_applied(&source, 0.01), "returned AirPods renderer gain: {:?}", f32::from_bits(source.applied_gain.load(Ordering::Acquire)));
    check_safety("AirPods native playback after return");
    let epoch_back = status.output_epoch.load(Ordering::Acquire);
    let takeovers_back = source.takeovers.load(Ordering::Acquire);
    assert!(takeovers_back > takeovers_b, "no fresh takeover back on AirPods: {takeovers_b} -> {takeovers_back}");
    let at_back = status.position_ms.load(Ordering::Relaxed);
    wait("AirPods playback advances after return", &|| {
        status.position_ms.load(Ordering::Relaxed) > at_back + 300
            && route() == Some(route_a)
            && source.active.load(Ordering::Acquire)
            && positive_gain_applied(&source, 0.01)
            && !status.master_muted.load(Ordering::Acquire)
            && status.output_epoch.load(Ordering::Acquire) == epoch_back
            && handle.active_output().mode == OutputMode::Shared
    });
    check_safety("before muted switch");

    // A switch while muted must also stay silent and never claim the source.
    let muted_takeovers = source.takeovers.load(Ordering::Acquire);
    let muted_at = status.position_ms.load(Ordering::Relaxed);
    handle.set_volume(0.0);
    wait_for("mute releases the AirPods renderer", PROBE_TIMEOUT, &|| {
        status.master_muted.load(Ordering::Acquire)
            && !source.active.load(Ordering::Acquire)
            && route().is_none()
            && !status.native_dolby.load(Ordering::Acquire)
    });
    wait("muted AirPods playback advances", &|| {
        status.position_ms.load(Ordering::Relaxed) > muted_at + 300
            && status.master_muted.load(Ordering::Acquire)
            && !source.active.load(Ordering::Acquire)
            && route().is_none()
            && source.takeovers.load(Ordering::Acquire) == muted_takeovers
            && status.output_epoch.load(Ordering::Acquire) == epoch_back
    });
    handle.set_output(Destination::Local(Some(b.clone())), OutputMode::Shared, None);
    wait_spatial(&b, "Dolby Atmos endpoint probe while muted");
    let id_b_muted = status.windows_endpoint().id;
    wait_for("muted switch opens Dolby Atmos output", PROBE_TIMEOUT, &|| {
        status.output_epoch.load(Ordering::Acquire) != epoch_back
            && device_id_matches(Some(status.windows_endpoint().id.as_ref()), Some(&b))
            && status.windows_immersive() && status.windows_effects_clear()
            && status.master_muted.load(Ordering::Acquire)
            && !source.active.load(Ordering::Acquire)
            && route().is_none()
            && source.takeovers.load(Ordering::Acquire) == muted_takeovers
    });
    let epoch_b_muted = status.output_epoch.load(Ordering::Acquire);
    let at_muted_b = status.position_ms.load(Ordering::Relaxed);
    wait("muted playback advances on Dolby Atmos", &|| {
        status.position_ms.load(Ordering::Relaxed) > at_muted_b + 300
            && status.master_muted.load(Ordering::Acquire)
            && !source.active.load(Ordering::Acquire)
            && route().is_none()
            && status.windows_route(1, stats.native_id).is_none()
            && source.takeovers.load(Ordering::Acquire) == muted_takeovers
            && status.output_epoch.load(Ordering::Acquire) == epoch_b_muted
            && device_id_matches(Some(status.windows_endpoint().id.as_ref()), Some(&b))
    });
    handle.set_volume(0.01);
    wait_for("unmute retakes Dolby Atmos with Objects", PROBE_TIMEOUT, &|| {
        !status.master_muted.load(Ordering::Acquire)
            && route() == Some(Route::Objects)
            && source.active.load(Ordering::Acquire)
            && source.takeovers.load(Ordering::Acquire) > muted_takeovers
            && positive_gain_applied(&source, 0.01)
            && status.output_epoch.load(Ordering::Acquire) == epoch_b_muted
            && handle.active_output().mode == OutputMode::Shared
    });
    check_safety("Dolby Atmos after muted switch and unmute");
    let takeovers_unmuted = source.takeovers.load(Ordering::Acquire);
    let at_unmuted = status.position_ms.load(Ordering::Relaxed);
    wait("Dolby Atmos playback advances after unmute", &|| {
        status.position_ms.load(Ordering::Relaxed) > at_unmuted + 300
            && route() == Some(Route::Objects)
            && source.active.load(Ordering::Acquire)
            && positive_gain_applied(&source, 0.01)
            && !status.master_muted.load(Ordering::Acquire)
            && status.output_epoch.load(Ordering::Acquire) == epoch_b_muted
            && handle.active_output().mode == OutputMode::Shared
    });
    check_safety("before stop");
    println!(
        "spatial switch ok: A={id_a} {route_a:?} epoch={epoch_a} takeovers={takeovers_a} -> B={id_b} {route_b:?} epoch={epoch_b} takeovers={takeovers_b} -> A={id_a_back} {route_back:?} epoch={epoch_back} takeovers={takeovers_back} -> muted B={id_b_muted} epoch={epoch_b_muted} -> Objects takeovers={takeovers_unmuted} at {} ms",
        status.position_ms.load(Ordering::Relaxed)
    );
    handle.send(AudioCmd::Stop);
    wait("stopped", &|| !status.playing.load(Ordering::Relaxed) && route().is_none()
        && !source.active.load(Ordering::Acquire));
}

/// Guarded quiet-dash.mp4 and silence.mp4 for the local-file path, positive
/// stream gain readback, mute release and re-takeover on the same source, and
/// a stalled transport. Only the guarded fixtures ever see positive gain.
#[test]
#[ignore]
fn e2e_windows_dolby_local() {
    use crate::native_atmos::{Route, Session};
    let id = device_id(&target(None).unwrap()).unwrap();
    let mut session = Session::default();
    for (name, file, joc) in [
        ("dash", "quiet-dash.mp4", true),
        ("silence", "silence.mp4", false),
    ] {
        let fixture = silent_fixture(file);
        let shared = crate::local::dolby_file(fixture.bytes.clone()).expect("local Dolby track");
        let info = shared.info.as_ref().unwrap();
        assert_eq!(info.atmos, joc);
        assert!(info.dolby());
        let decoder = stream::decoder(shared.clone(), true).unwrap();
        assert_eq!(rodio::Source::channels(&decoder).get(), 2, "stereo transport, regardless of encoded layout");
        let stats = stream::Stats::of(&shared, &decoder);
        assert_eq!((stats.channels, stats.encoded_channels), (2, Some(6)));
        assert_eq!(shared.total, shared.duration_ms * 48 * 4, "transport plays the full track");
        assert_eq!(info.channels, Some(6), "preserve the encoded bed even for ordinary DD+");
        assert!(decoder.source_spec(&shared).downmixed);
        let song = shared.native.as_ref().unwrap();
        let since = Instant::now();
        let mut ms;
        let route = loop {
            ms = since.elapsed().as_millis() as u64;
            assert!(ms < 7000, "native route timed out for {name}");
            if let Some(route) = session.update(Some(song), Some(&id), 1, ms, 0.01, 1.0) {
                break route;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // Ordinary DD+ may settle on verified 7.1 PCM (8-channel renderer
        // input); the JOC fixture keeps Objects or its 5.1 PCM bed.
        assert!(
            if info.atmos { route == Route::Surround51 || route == Route::Objects }
            else { matches!(route, Route::Surround51 | Route::Surround71) },
            "unexpected verified route for {name}: {route:?}"
        );
        if info.atmos && std::env::var_os("YTM_REQUIRE_OBJECTS").is_some() {
            assert_eq!(route, Route::Objects, "{name} did not render objects");
        }
        let gain_started = Instant::now();
        while !(song.active.load(Ordering::Acquire) && positive_gain_applied(song, 0.01)) {
            assert!(gain_started.elapsed() < Duration::from_secs(3), "{name}: positive gain did not apply");
            ms = since.elapsed().as_millis() as u64;
            assert_eq!(session.update(Some(song), Some(&id), 1, ms, 0.01, 1.0), Some(route),
                "{name}: positive route changed before gain applied");
            std::thread::sleep(Duration::from_millis(20));
        }
        let positive_until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < positive_until {
            ms = since.elapsed().as_millis() as u64;
            assert_eq!(session.update(Some(song), Some(&id), 1, ms, 0.01, 1.0), Some(route),
                "{name}: positive route dropped");
            assert!(song.active.load(Ordering::Acquire), "{name}: positive source released early");
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("{name}: running {route:?}, positive gain verified");

        // Effective gain zero must cancel the worker while the transport clock
        // keeps advancing; unmute must reclaim the same source at that position.
        let takeovers_before = song.takeovers.load(Ordering::Acquire);
        let mute_started = Instant::now();
        loop {
            ms = since.elapsed().as_millis() as u64;
            assert_eq!(session.update(Some(song), Some(&id), 1, ms, 0.0, 1.0), None,
                "{name}: route live at zero gain");
            assert_eq!(song.takeovers.load(Ordering::Acquire), takeovers_before, "{name}: takeover while muted");
            if !song.active.load(Ordering::Acquire) { break; }
            assert!(mute_started.elapsed() < Duration::from_secs(2), "{name}: mute kept the renderer active");
            std::thread::sleep(Duration::from_millis(20));
        }
        let muted_ms = ms;
        let muted_until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < muted_until {
            ms = since.elapsed().as_millis() as u64;
            assert_eq!(session.update(Some(song), Some(&id), 1, ms, 0.0, 1.0), None,
                "{name}: route published while muted");
            assert!(!song.active.load(Ordering::Acquire), "{name}: source active while muted");
            assert_eq!(song.takeovers.load(Ordering::Acquire), takeovers_before, "{name}: takeover while muted");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ms > muted_ms, "{name}: transport clock froze while muted");
        let unmute_started = Instant::now();
        let unmuted_ms;
        loop {
            ms = since.elapsed().as_millis() as u64;
            let result = session.update(Some(song), Some(&id), 1, ms, 0.01, 1.0);
            if result == Some(route) && song.active.load(Ordering::Acquire)
                && song.takeovers.load(Ordering::Acquire) > takeovers_before
                && positive_gain_applied(song, 0.01)
            {
                unmuted_ms = ms;
                break;
            }
            assert!(result.is_none() || result == Some(route), "{name}: unexpected route after unmute: {result:?}");
            assert!(unmute_started.elapsed() < Duration::from_secs(7), "{name}: native route timed out after unmute");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(unmuted_ms > muted_ms + 200, "{name}: unmute did not restart at the advancing position: {muted_ms} -> {unmuted_ms}");
        println!("{name}: same-source re-takeover after mute at {unmuted_ms} ms");

        // Freeze the clock at positive gain: the worker must release the source
        // and stay released, not just pass through a retry gap.
        let frozen_ms = unmuted_ms;
        let frozen_at = Instant::now();
        let mut inactive_since: Option<Instant> = None;
        loop {
            let result = session.update(Some(song), Some(&id), 1, frozen_ms, 0.01, 1.0);
            if song.active.load(Ordering::Acquire) || result.is_some() {
                inactive_since = None;
            } else if inactive_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(400) {
                break;
            }
            assert!(frozen_at.elapsed() < Duration::from_secs(4), "{name}: a frozen transport kept playing");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!song.active.load(Ordering::Acquire), "a frozen transport kept playing");
        assert_eq!(session.update(Some(song), Some("wasapi:missing"), 2, frozen_ms, 0.01, 1.0), None);
        assert!(!song.active.load(Ordering::Acquire), "missing device left the source claimed");
        session.stop();
        assert!(!song.active.load(Ordering::Acquire));
    }
    assert!(crate::local::dolby_file(bytes::Bytes::from_static(include_bytes!("../../../tests/fixtures/dash-flac.mp4"))).is_none());
}

/// Production mute-leak coverage on YTM_DOLBY_DEVICE_ID with only the
/// preflight-verified quiet joc.mp4 (whole-file SHA-256 `47eba3ce01f95e0f3d9528c237dd837c1819ede21b2127aa047a845461515a8e`),
/// or the isolated low-level marker (`4a3738262f250b95ec5bdbe3e3833764402141902dad3c16093c95f6ec3dde75`)
/// only when YTM_PROTECTED_MARKER=1 and YTM_AIRPODS_ID is absent; always
/// spawned at zero gain (never raised). Native eligibility must stay reported
/// while startup, paused and running seeks, DSP, device loss, reselect, speed
/// and optional AirPods switching all advance muted, with no MF claim,
/// takeover, applied gain or published route. YTM_AIRPODS_ID optionally adds
/// a switch to that endpoint and back.
#[test]
#[ignore]
fn e2e_windows_muted_transport() {
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Info).try_init();
    let selected_id = std::env::var("YTM_DOLBY_DEVICE_ID").ok().filter(|id| !id.is_empty())
        .expect("YTM_DOLBY_DEVICE_ID must name the selected endpoint");
    let airpods = std::env::var("YTM_AIRPODS_ID").ok().filter(|id| !id.is_empty());
    if let Some(pods) = &airpods {
        assert!(!device_id_matches(Some(&selected_id), Some(pods)),
            "YTM_AIRPODS_ID must differ from YTM_DOLBY_DEVICE_ID");
    }
    let default_id = device_id(&target(None).expect("default Windows output")).expect("default output id");
    let resolved_id = device_id(&target(Some(selected_id.as_str())).expect("selected Windows output")).expect("selected output id");
    assert!(device_id_matches(Some(&resolved_id), Some(&selected_id)),
        "selected Windows endpoint {selected_id:?} fell back to {resolved_id:?} (default {default_id:?})");
    println!("Windows muted transport audit: default_id={default_id} selected_id={selected_id} airpods={airpods:?}");
    let dir = std::path::PathBuf::from(std::env::var_os("YTM_DOLBY_FIXTURES").expect("YTM_DOLBY_FIXTURES"));
    let bytes = bytes::Bytes::from(std::fs::read(dir.join("joc.mp4")).expect("joc.mp4 fixture"));
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let marker_allowed = std::env::var("YTM_PROTECTED_MARKER").ok().as_deref() == Some("1") && airpods.is_none();
    assert!(
        digest == QUIET_JOC_FILE_SHA256 || (marker_allowed && digest == PROTECTED_MARKER_FILE_SHA256),
        "joc.mp4 digest {digest} is neither the quiet JOC fixture nor the protected isolated marker \
         (YTM_PROTECTED_MARKER=1 and no YTM_AIRPODS_ID required)"
    );
    let audio = crate::dash::decode_dolby_track(bytes.clone(), 0).expect("original JOC track");
    assert!(audio.atmos && audio.native.is_some(), "joc.mp4 must be a native Atmos track");
    let format = stream::Format::Pcm { rate: audio.sample_rate, channels: 2 };
    let shared = Shared::from_rendition(audio, None, format, None);
    let decoder = stream::decoder(shared.clone(), true).unwrap();
    let stats = stream::Stats::of(&shared, &decoder);
    let native_id = stats.native_id.expect("JOC native source id");
    let source = shared.native.as_ref().expect("native JOC source").clone();
    assert!(source.can_bitstream());
    assert!(f32::from_bits(source.applied_gain.load(Ordering::Acquire)).is_nan());
    assert_eq!(source.takeovers.load(Ordering::Acquire), 0);
    let (tx, _rx) = unbounded();
    let handle = spawn(0.0, false, Destination::Local(Some(selected_id.clone())), tx, || {});
    let status = &handle.status;
    status.automix.store(true, Ordering::Relaxed);
    wait_for(&format!("Windows endpoint {selected_id:?}"), PROBE_TIMEOUT, &|| {
        let ep = status.windows_endpoint();
        device_id_matches(Some(ep.id.as_ref()), Some(&selected_id)) && (ep.channels > 0 || ep.spatial.is_some())
    });
    wait_for("Windows muted endpoint eligibility", PROBE_TIMEOUT, &|| {
        status.windows_immersive() && status.windows_effects_clear()
    });
    if let Some(required) = std::env::var_os("YTM_REQUIRE_SPATIAL_NAME") {
        let spatial = status.windows_endpoint().spatial.unwrap_or_default();
        let required = required.to_string_lossy();
        assert!(spatial.to_lowercase().contains(&required.to_lowercase()),
            "active spatial format {spatial:?} does not contain YTM_REQUIRE_SPATIAL_NAME {required:?}");
    }
    wait_for("muted startup gain", PROBE_TIMEOUT, &|| {
        status.master_muted.load(Ordering::Acquire) && handle.volume() == 0.0 && handle.own_volume() == 0.0
    });
    println!("Windows muted endpoint: {}", windows_endpoint_diag(status));
    let check = |phase: &str, endpoint: &str, eligible: bool| {
        let ep = status.windows_endpoint();
        assert!(device_id_matches(Some(ep.id.as_ref()), Some(endpoint)),
            "{phase}: endpoint changed to {:?} (wanted {endpoint:?}): {}", ep.id, windows_endpoint_diag(status));
        assert!(ep.channels > 0 || ep.spatial.is_some(),
            "{phase}: endpoint capabilities missing: {}", windows_endpoint_diag(status));
        assert!(status.master_muted.load(Ordering::Acquire), "{phase}: not master muted");
        assert_eq!(handle.volume(), 0.0, "{phase}: handle volume");
        assert_eq!(handle.own_volume(), 0.0, "{phase}: own volume");
        assert!(!source.active.load(Ordering::Acquire), "{phase}: source was claimed");
        assert_eq!(source.takeovers.load(Ordering::Acquire), 0, "{phase}: native takeover recorded");
        let applied = f32::from_bits(source.applied_gain.load(Ordering::Acquire));
        assert!(applied.is_nan(), "{phase}: native gain was applied: {applied:?}");
        assert!(stereo_route(status).is_none(), "{phase}: live native route published");
        assert!(!status.native_dolby.load(Ordering::Acquire), "{phase}: native Dolby flag set");
        assert_eq!(status.windows_route(1, Some(native_id)), None, "{phase}: native route published");
        if eligible {
            assert!(status.windows_immersive(), "{phase}: native route not eligible: {}", windows_endpoint_diag(status));
            assert!(status.windows_effects_clear(), "{phase}: effects not clear: {}", windows_endpoint_diag(status));
        } else {
            assert!(!status.windows_effects_clear() || !status.windows_immersive(),
                "{phase}: expected native eligibility to drop: {}", windows_endpoint_diag(status));
        }
    };
    let advance = |why: &str, endpoint: &str, eligible: bool| {
        let from = status.position_ms.load(Ordering::Relaxed);
        wait_for(why, PROBE_TIMEOUT, &|| {
            check(why, endpoint, eligible);
            status.position_ms.load(Ordering::Relaxed) > from + 300
                && status.playing.load(Ordering::Acquire)
        });
        check(why, endpoint, eligible);
        status.position_ms.load(Ordering::Relaxed)
    };
    check("startup", &selected_id, true);
    let mut epochs_changed = 0u32;
    status.wanted_gen.store(1, Ordering::Release);
    handle.send(AudioCmd::Start { generation: 1, decoder, shared: shared.clone(), at: Duration::ZERO });
    wait("muted track start", &|| {
        status.started(1) && status.playing.load(Ordering::Acquire)
            && status.position_ms.load(Ordering::Relaxed) > 300
    });
    let epoch0 = status.output_epoch.load(Ordering::Acquire);
    check("track start", &selected_id, true);
    advance("muted startup playback", &selected_id, true);
    assert_eq!(status.output_epoch.load(Ordering::Acquire), epoch0, "startup unexpectedly reopened output");

    // Paused seek and resume.
    let epoch = status.output_epoch.load(Ordering::Acquire);
    handle.send(AudioCmd::Pause);
    wait("pause", &|| !status.playing.load(Ordering::Acquire) && !source.active.load(Ordering::Acquire));
    check("paused", &selected_id, true);
    let revision = status.seek_revision.load(Ordering::Acquire);
    handle.send(AudioCmd::Seek(Duration::from_secs(5)));
    wait_for("paused seek", PROBE_TIMEOUT, &|| {
        status.seek_revision.load(Ordering::Acquire) > revision
            && status.position_ms.load(Ordering::Relaxed) >= 5000
            && !status.playing.load(Ordering::Acquire)
    });
    assert_eq!(status.output_epoch.load(Ordering::Acquire), epoch, "paused seek reopened output");
    check("paused seek", &selected_id, true);
    handle.send(AudioCmd::Resume);
    wait("resume after paused seek", &|| {
        status.playing.load(Ordering::Acquire) && status.position_ms.load(Ordering::Relaxed) > 5300
    });
    check("resume after paused seek", &selected_id, true);
    advance("muted playback after paused seek", &selected_id, true);

    // Running seek.
    let epoch = status.output_epoch.load(Ordering::Acquire);
    let revision = status.seek_revision.load(Ordering::Acquire);
    handle.send(AudioCmd::Seek(Duration::from_secs(10)));
    wait_for("running seek", PROBE_TIMEOUT, &|| {
        status.seek_revision.load(Ordering::Acquire) > revision
            && status.position_ms.load(Ordering::Relaxed) >= 10_400
            && status.playing.load(Ordering::Acquire)
    });
    assert_eq!(status.output_epoch.load(Ordering::Acquire), epoch, "running seek reopened output");
    check("running seek", &selected_id, true);
    advance("muted playback after running seek", &selected_id, true);

    // DSP (reverb) drops eligibility but must still never claim or gain the source.
    let epoch = status.output_epoch.load(Ordering::Acquire);
    status.reverb.set(20, reverb::RoomSize::Room);
    wait_for("reverb drops native eligibility", PROBE_TIMEOUT, &|| {
        !status.windows_effects_clear() && !status.windows_immersive()
    });
    check("reverb DSP", &selected_id, false);
    advance("muted playback with DSP", &selected_id, false);
    status.reverb.set(0, reverb::RoomSize::Room);
    wait_for("reverb restores native eligibility", PROBE_TIMEOUT, &|| {
        status.windows_effects_clear() && status.windows_immersive()
    });
    assert_eq!(status.output_epoch.load(Ordering::Acquire), epoch, "DSP change reopened output");
    check("reverb restored", &selected_id, true);
    advance("muted playback after DSP", &selected_id, true);

    // Device loss and recovery.
    let epoch = status.output_epoch.load(Ordering::Acquire);
    let at_loss = status.position_ms.load(Ordering::Relaxed);
    handle.send(AudioCmd::DeviceLost(epoch));
    wait_for("device loss recovery", PROBE_TIMEOUT, &|| {
        status.output_epoch.load(Ordering::Acquire) != epoch
            && status.position_ms.load(Ordering::Relaxed) > at_loss + 500
            && status.playing.load(Ordering::Acquire)
            && status.windows_immersive() && status.windows_effects_clear()
    });
    epochs_changed += 1;
    check("device loss recovery", &selected_id, true);
    advance("muted playback after device recovery", &selected_id, true);

    // Explicit reselect of the same endpoint.
    let epoch = status.output_epoch.load(Ordering::Acquire);
    handle.set_output(Destination::Local(Some(selected_id.clone())), OutputMode::Shared, None);
    wait_for("explicit endpoint reselect", PROBE_TIMEOUT, &|| {
        status.output_epoch.load(Ordering::Acquire) != epoch
            && device_id_matches(Some(status.windows_endpoint().id.as_ref()), Some(&selected_id))
            && status.windows_immersive() && status.windows_effects_clear()
            && status.playing.load(Ordering::Acquire)
    });
    epochs_changed += 1;
    check("explicit endpoint reselect", &selected_id, true);
    advance("muted playback after reselect", &selected_id, true);

    // Speed changes.
    let epoch = status.output_epoch.load(Ordering::Acquire);
    handle.set_speed(1.25);
    wait_for("speed drops native eligibility", PROBE_TIMEOUT, &|| {
        !status.windows_effects_clear() && !status.windows_immersive()
    });
    check("speed change", &selected_id, false);
    advance("muted playback at faster speed", &selected_id, false);
    handle.set_speed(1.0);
    wait_for("speed restores native eligibility", PROBE_TIMEOUT, &|| {
        status.windows_effects_clear() && status.windows_immersive()
    });
    assert_eq!(status.output_epoch.load(Ordering::Acquire), epoch, "speed change reopened output");
    check("speed restored", &selected_id, true);
    advance("muted playback after speed restore", &selected_id, true);

    // Optional AirPods endpoint and back.
    if let Some(pods) = airpods.as_ref() {
        let epoch = status.output_epoch.load(Ordering::Acquire);
        handle.set_output(Destination::Local(Some(pods.clone())), OutputMode::Shared, None);
        wait_for("AirPods endpoint switch", PROBE_TIMEOUT, &|| {
            let ep = status.windows_endpoint();
            device_id_matches(Some(ep.id.as_ref()), Some(pods)) && (ep.channels > 0 || ep.spatial.is_some())
                && status.output_epoch.load(Ordering::Acquire) != epoch
                && status.windows_immersive() && status.windows_effects_clear()
                && status.playing.load(Ordering::Acquire)
        });
        epochs_changed += 1;
        println!("Windows muted AirPods endpoint: {}", windows_endpoint_diag(status));
        check("AirPods switch", pods, true);
        advance("muted playback on AirPods", pods, true);
        let epoch = status.output_epoch.load(Ordering::Acquire);
        handle.set_output(Destination::Local(Some(selected_id.clone())), OutputMode::Shared, None);
        wait_for("return to selected endpoint", PROBE_TIMEOUT, &|| {
            let ep = status.windows_endpoint();
            device_id_matches(Some(ep.id.as_ref()), Some(&selected_id)) && (ep.channels > 0 || ep.spatial.is_some())
                && status.output_epoch.load(Ordering::Acquire) != epoch
                && status.windows_immersive() && status.windows_effects_clear()
                && status.playing.load(Ordering::Acquire)
        });
        epochs_changed += 1;
        check("return from AirPods", &selected_id, true);
        advance("muted playback after AirPods return", &selected_id, true);
    }
    assert!(epochs_changed >= 2, "expected changed output epochs");
    check("before stop", &selected_id, true);
    handle.send(AudioCmd::Stop);
    wait("stopped", &|| !status.playing.load(Ordering::Acquire) && stereo_route(status).is_none());
    check("stopped", &selected_id, true);
    println!(
        "WINDOWS MUTED TRANSPORT OK: endpoint={selected_id} airpods_switch={} epochs_changed={epochs_changed} position_ms={} master_muted=true native_eligible=true claimed=false takeover=false gain_applied=none route=none",
        airpods.is_some(), status.position_ms.load(Ordering::Relaxed)
    );
}
