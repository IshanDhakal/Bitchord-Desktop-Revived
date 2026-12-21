// AVFoundation needs a main run loop. Rust's normal test harness blocks it.
#![allow(warnings)]
#![allow(clippy::all)]
#![allow(deprecated)]
#[cfg(target_os = "macos")]
#[path = "../src/native_atmos.rs"]
mod native_atmos;

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    // The app may quit while the audio thread still owns a source. Dropping
    // a finished session in this process wouldn't exercise that exit path.
    if std::env::args().nth(1).as_deref() == Some("--quit-with-live-source") {
        let _live = native_atmos::Source::store(b"still playing").unwrap();
        std::process::exit(0);
    }
    let tmp = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--quit-with-live-source").env("TMPDIR", tmp.path()).status().unwrap();
    assert!(status.success());
    assert!(tmp.path().read_dir().unwrap().next().is_none(), "staged media survived exit");
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const std::ffi::c_void;
        fn CFRunLoopRunInMode(mode: *const std::ffi::c_void, seconds: f64, once: bool) -> i32;
    }
    let Some(path) = std::env::var_os("YTM_TEST_JOC") else { return };
    let source = native_atmos::Source::store(&std::fs::read(path).unwrap()).unwrap();
    let worker = std::thread::spawn(move || {
        let mut session = native_atmos::Session::default();
        // A stale CoreAudio sink can look open with the transport stuck at
        // zero. AVPlayer's own clock must not authorize a takeover by itself.
        for _ in 0..70 {
            assert!(!session.update(Some(&source), 0, false, 0.0, 1.0, 0), "took over a frozen transport");
            std::thread::sleep(Duration::from_millis(35));
        }
        assert_eq!(session.clock(), (-1, false), "native player ran ahead of a stopped mixer");
        for start in [0, 31_000] {
            let since = Instant::now();
            let mut synced = 0;
            while synced < 24 {
                let ms = start + since.elapsed().as_millis() as u64;
                if session.update(Some(&source), ms, false, 0.0, 1.0, 0) {
                    assert!(session.clock().0.abs_diff(ms as i64) < 200);
                    synced += 1;
                } else {
                    synced = 0;
                }
                assert!(since.elapsed() < Duration::from_secs(6), "native clock did not synchronize");
                std::thread::sleep(Duration::from_millis(35));
            }
            assert!(source.active.load(Ordering::Acquire));
            assert_eq!(source.visual_gain.load(Ordering::Relaxed), 0.0f32.to_bits());
            session.update(Some(&source), session.clock().0 as u64, true, 0.0, 1.0, 0);
            let paused = session.clock().0;
            std::thread::sleep(Duration::from_millis(180));
            assert!(session.clock().0.abs_diff(paused) < 40);
            println!("AVPlayer muted: started at {start} ms, paused at {paused} ms");
            if start == 0 {
                // A resume on a stale sink is transient, not a media error.
                // The same file must be allowed to reacquire at the next seek.
                for _ in 0..14 {
                    session.update(Some(&source), paused as u64, false, 0.0, 1.0, 0);
                    std::thread::sleep(Duration::from_millis(35));
                }
                assert!(!source.active.load(Ordering::Acquire));
                assert_eq!(session.clock(), (-1, false));
            }
        }
        session.update(None, 0, true, 0.0, 1.0, 0);
        assert!(!source.active.load(Ordering::Acquire));
        let bad = native_atmos::Source::store(b"invalid media").unwrap();
        for i in 0..30 {
            assert!(!session.update(Some(&bad), i * 35, false, 0.0, 1.0, 0));
            std::thread::sleep(Duration::from_millis(35));
        }
        assert!(!bad.active.load(Ordering::Acquire));
    });
    while !worker.is_finished() {
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, false); }
    }
    worker.join().unwrap();
}
