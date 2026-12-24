//! Settings › Storage › Keep played songs on disk: songs streamed in full, kept as YouTube
//! sent them, so playing one again doesn't download it again. Off unless turned on.
//!
//! One file per song in `audio_cache/` in the data folder, `<video id>.cache`: a short
//! tag, the length of a JSON header, the header (what the audio is), then the audio.
//!
//! - Read after Downloads and only inside the YouTube arm of `Backend::resolve` (`find_stream`
//!   comes through it): the kept copy is YouTube's own, so a source above YouTube with the
//!   song plays its own copy first, and YouTube switched off means the kept copy doesn't
//!   play either. A song read is marked as used, which is what the trim goes by.
//! - Written only for a stream that came whole: one file (not HLS segments or a podcast's
//!   feed), every byte there, no error, not stopped, not the windowed kind kept only in
//!   part (over 40 MB), and with an audio file's first bytes.
//! - Kept to the size picked, the least recently played going first: at startup, when
//!   it's turned on or the size changes, and every `TRIM_EVERY` songs written.
//! - Turned off, nothing is written or read, and the songs kept stay until Clear cache
//!   (it's one of the cache's folders) or until it's turned on at a smaller size.
//! - A Clear cache bumps `EPOCH`: a write for a stream that began before it is dropped,
//!   so a song finishing as the cache is cleared doesn't put it back.
//! - Downloads come first: a song that's downloaded is never written, and its copy here
//!   goes when it's downloaded.
//!
//! The fork's own sources (an addon's, JioSaavn's, a decoded Atmos rendition) are never
//! kept: their copy would stand in for their source's own serving, before the priority
//! that picks it. Only YouTube's own AAC-in-MP4 and Opus-in-WebM streams are, which a
//! file read back is.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::stream::{Format, Shared};

/// The folder in the data folder.
pub const DIR: &str = "audio_cache";
const EXT: &str = ".cache";
/// What a file starts with, and its version.
const TAG: &[u8; 8] = b"bcaud\x001\n";
/// The sizes it can be kept to, in GB.
pub const CAPS_GB: [u32; 4] = [1, 2, 5, 10];
pub const DEFAULT_GB: u32 = 2;
/// Trimmed again after this many songs written.
pub const TRIM_EVERY: usize = 10;
/// No header comes close.
const MAX_HEADER: usize = 64 * 1024;

/// A size picked, in bytes; one not offered is the default.
pub fn cap_bytes(gb: u32) -> u64 {
    let gb = if CAPS_GB.contains(&gb) { gb } else { DEFAULT_GB };
    u64::from(gb) << 30
}

/// What the audio in a file is.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
pub struct Header {
    pub video_id: String,
    /// "aac" or "opus".
    pub codec: String,
    pub duration_ms: u64,
    pub loudness_db: Option<f32>,
    /// The signed-in web player's stream (the fork's Premium path), not the one everyone
    /// gets.
    pub premium: bool,
    /// When it was written (Unix seconds).
    pub saved_at: u64,
}

/// The format a kept copy's codec names; `None` for one the player can't read back.
fn format_of(codec: &str) -> Option<Format> {
    match codec {
        "aac" => Some(Format::Aac),
        "opus" => Some(Format::Opus),
        _ => None,
    }
}

/// The cache folder in `data_dir`.
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

/// `video_id`'s file, for an id that's one: letters, digits, `-` and `_` only, so no name
/// reaches outside the folder.
fn path(data_dir: &Path, video_id: &str) -> Option<PathBuf> {
    let ok = !video_id.is_empty() && video_id.len() <= 64 && video_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| dir(data_dir).join(format!("{video_id}{EXT}")))
}

/// An audio file's first bytes: MP4 (`ftyp`), WebM (EBML) or Ogg.
pub fn audio_magic(data: &[u8]) -> bool {
    data.get(4..8) == Some(b"ftyp") || data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) || data.starts_with(b"OggS")
}

pub fn encode(header: &Header, audio: &[u8]) -> Vec<u8> {
    let json = serde_json::to_vec(header).unwrap_or_default();
    let mut out = Vec::with_capacity(TAG.len() + 4 + json.len() + audio.len());
    out.extend_from_slice(TAG);
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(audio);
    out
}

/// The header, and where the audio starts. `None` for a file that isn't one of these.
pub fn decode(data: &[u8]) -> Option<(Header, usize)> {
    let rest = data.strip_prefix(TAG.as_slice())?;
    let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    if len > MAX_HEADER {
        return None;
    }
    let header = serde_json::from_slice(rest.get(4..4 + len)?).ok()?;
    let start = TAG.len() + 4 + len;
    audio_magic(&data[start..]).then_some((header, start))
}

/// `video_id`'s audio, as a complete stream buffer, if it's kept. `want_premium`: the
/// signed-in web player's stream is what playing it would get now, so a copy of the other
/// one isn't taken (it stays, should Premium go).
pub fn open(data_dir: &Path, video_id: &str, want_premium: bool) -> Option<Arc<Shared>> {
    let path = path(data_dir, video_id)?;
    let mut data = std::fs::read(&path).ok()?;
    let Some((h, start)) = decode(&data) else {
        log::warn!("{video_id}: the kept copy isn't readable; dropping it");
        let _ = std::fs::remove_file(&path);
        return None;
    };
    if h.video_id != video_id {
        return None;
    }
    if want_premium && !h.premium {
        log::info!("{video_id}: kept copy is the standard stream, and the web player's is due; not using it");
        return None;
    }
    let format = format_of(&h.codec)?;
    crate::cache::touch(&path);
    log::info!("{video_id}: playing the copy kept on disk");
    data.drain(..start);
    Some(Shared::from_bytes_with_format(data, h.duration_ms, h.loudness_db, format, None))
}

/// Why a finished stream isn't kept, for the log and tests.
#[derive(Debug, PartialEq, Eq)]
pub enum Skip {
    Failed,
    Stopped,
    Segments,
    Feed,
    /// Over 40 MB: kept in memory only in part while it plays.
    Windowed,
    Incomplete,
    WrongLength,
    NotAudio,
    /// One of the fork's own renditions (an addon's, JioSaavn's, decoded Atmos), not one
    /// of YouTube's own streams.
    Hires,
    Downloaded,
    /// A Clear cache came after the stream began.
    Cleared,
    /// Another write of this song is under way.
    Busy,
}

/// A finished stream's audio, whole, if it's worth keeping.
pub fn whole(shared: &Shared) -> Result<Vec<u8>, Skip> {
    if shared.error().is_some() {
        return Err(Skip::Failed);
    }
    if shared.cancelled() {
        return Err(Skip::Stopped);
    }
    if shared.segments.is_some() {
        return Err(Skip::Segments);
    }
    if shared.feed {
        return Err(Skip::Feed);
    }
    if shared.total > crate::stream::WINDOWED_FROM {
        return Err(Skip::Windowed);
    }
    let bytes = shared.bytes().ok_or(Skip::Incomplete)?;
    check(shared.total, &bytes)?;
    Ok(bytes)
}

/// Every byte there, and audio.
fn check(total: u64, bytes: &[u8]) -> Result<(), Skip> {
    if bytes.is_empty() || (total > 0 && bytes.len() as u64 != total) {
        return Err(Skip::WrongLength);
    }
    if !audio_magic(bytes) {
        return Err(Skip::NotAudio);
    }
    Ok(())
}

/// Clear caches so far, by data folder. Held while a file is written, so a clear waits
/// for a write under way (and then deletes its file) or the write sees it and doesn't happen.
/// `remove` holds it too: a download's removal and a write's last check go one at a time.
static EPOCHS: Mutex<Option<HashMap<PathBuf, u64>>> = Mutex::new(None);

fn epochs() -> std::sync::MutexGuard<'static, Option<HashMap<PathBuf, u64>>> {
    EPOCHS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The Clear cache count now: taken as a stream starts, and handed to `store`.
pub fn epoch(data_dir: &Path) -> u64 {
    epochs().as_ref().and_then(|m| m.get(data_dir).copied()).unwrap_or(0)
}

/// A Clear cache is starting: writes for streams begun before it are dropped.
pub fn bump_epoch(data_dir: &Path) {
    *epochs().get_or_insert_default().entry(data_dir.to_owned()).or_default() += 1;
}

/// Songs being written now.
static WRITING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Holds a song's place in `WRITING` while it's written.
struct Writing(String);

impl Writing {
    fn take(video_id: &str) -> Option<Self> {
        let mut w = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        w.get_or_insert_default().insert(video_id.to_owned()).then(|| Self(video_id.to_owned()))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        if let Some(w) = WRITING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            w.remove(&self.0);
        }
    }
}

/// Keep `shared`, `video_id`'s finished stream, if it's worth it. `premium`: the signed-in
/// web player's stream. `epoch`: as the stream began. `downloaded`: whether the song is
/// downloaded now, asked again under the same lock as `remove`, so a download landing
/// meanwhile never leaves a kept copy beside its file. Blocking: run it off the async
/// threads.
pub fn store(data_dir: &Path, video_id: &str, shared: &Shared, epoch: u64, premium: bool, downloaded: impl Fn() -> bool) -> Result<(), Skip> {
    if downloaded() {
        return Err(Skip::Downloaded);
    }
    // Only YouTube's own containers, which a whole file read back is: the fork's hires
    // FLAC and decoded Atmos renditions need their pipeline, not a plain stream copy.
    let codec = match &shared.format {
        Format::Aac => "aac",
        Format::Opus => "opus",
        _ => return Err(Skip::Hires),
    };
    let path = path(data_dir, video_id).ok_or(Skip::NotAudio)?;
    let audio = whole(shared)?;
    let _writing = Writing::take(video_id).ok_or(Skip::Busy)?;
    let header = Header {
        video_id: video_id.to_owned(),
        codec: codec.to_owned(),
        duration_ms: shared.duration_ms,
        loudness_db: shared.loudness_db,
        premium,
        saved_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
    };
    let file = encode(&header, &audio);
    let now = epochs();
    if now.as_ref().and_then(|m| m.get(data_dir).copied()).unwrap_or(0) != epoch {
        return Err(Skip::Cleared);
    }
    if downloaded() {
        return Err(Skip::Downloaded);
    }
    if let Err(e) = crate::cache::write_atomic(&path, &file) {
        log::warn!("{video_id}: couldn't keep the stream on disk: {e}");
        return Err(Skip::NotAudio);
    }
    drop(now);
    log::info!("{video_id}: kept on disk ({} bytes)", audio.len());
    Ok(())
}

/// The kept copy of `video_id` goes (it's been downloaded).
pub fn remove(data_dir: &Path, video_id: &str) {
    // A write under way finishes first, or sees the download and doesn't happen.
    let _writes = epochs();
    if let Some(p) = path(data_dir, video_id)
        && std::fs::remove_file(&p).is_ok()
    {
        log::info!("{video_id}: downloaded; its kept copy is gone");
    }
}

/// Down to `cap` bytes, the least recently played first; leftovers of writes cut short go
/// too. Returns how many went for room, and the bytes left.
pub fn trim(data_dir: &Path, cap: u64) -> (usize, u64) {
    crate::cache::trim(&dir(data_dir), EXT, cap, |_, _| false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::Shared;

    /// A test's own data folder.
    fn data_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitchord-audio-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// An MP4's start, then `len` bytes in all.
    fn mp4(len: usize) -> Vec<u8> {
        let mut v = vec![0u8; len];
        v[4..8].copy_from_slice(b"ftyp");
        v
    }

    fn finished(data: Vec<u8>, premium: bool) -> Arc<Shared> {
        Shared::from_bytes_with_format(data, 180_000, Some(-3.5), if premium { Format::Opus } else { Format::Aac }, None)
    }

    #[test]
    fn a_file_reads_back_as_written() {
        let h = Header { video_id: "abc".into(), codec: "opus".into(), duration_ms: 1000, loudness_db: Some(-1.0), premium: true, saved_at: 5 };
        let audio = b"OggS and the rest".to_vec();
        let file = encode(&h, &audio);
        let (back, start) = decode(&file).unwrap();
        assert_eq!(back, h);
        assert_eq!(&file[start..], audio.as_slice());
        // Not one of these, or cut short: nothing.
        assert!(decode(b"OggS plain").is_none());
        assert!(decode(&file[..20]).is_none());
        // Not audio after the header.
        assert!(decode(&encode(&h, b"<html>")).is_none());
    }

    #[test]
    fn only_a_whole_single_file_stream_is_kept() {
        assert!(whole(&finished(mp4(1000), false)).is_ok());
        let webm = [vec![0x1a, 0x45, 0xdf, 0xa3], vec![0; 100]].concat();
        assert!(whole(&Shared::from_bytes_with_format(webm, 1000, None, Format::Opus, None)).is_ok());

        // Failed (a 403 past its refreshes, say).
        let failed = finished(mp4(1000), false);
        failed.fail_for_test("HTTP 403", true);
        assert_eq!(whole(&failed), Err(Skip::Failed));
        // Stopped: skipped before it was all there.
        let stopped = finished(mp4(1000), false);
        stopped.cancel();
        assert_eq!(whole(&stopped), Err(Skip::Stopped));
        // Not all of it came.
        assert_eq!(whole(&Shared::new(300_000, 1000, None, Format::Aac, None, false)), Err(Skip::Incomplete));
        // A prefetch's start only.
        assert_eq!(whole(&Shared::new(3_000_000, 1000, None, Format::Aac, None, true)), Err(Skip::Incomplete));
        // HLS segments, and a podcast feed's file.
        assert_eq!(whole(&Shared::segmented(vec![0.0, 7.0], 14_000, None, false)), Err(Skip::Segments));
        assert_eq!(whole(&Shared::feed(1000, 1000, false)), Err(Skip::Feed));
        // Over 40 MB: windowed while it plays.
        let big = finished(mp4(crate::stream::WINDOWED_FROM as usize + 1), false);
        assert_eq!(whole(&big), Err(Skip::Windowed));
        // Not audio: an error page, say.
        assert_eq!(whole(&Shared::from_bytes_with_format(b"<html>nope</html>".to_vec(), 1000, None, Format::Aac, None)), Err(Skip::NotAudio));
        // Fewer bytes than the stream said.
        assert_eq!(check(2000, &mp4(1000)), Err(Skip::WrongLength));
        assert_eq!(check(0, &[]), Err(Skip::WrongLength));
        assert_eq!(check(1000, &mp4(1000)), Ok(()));
    }

    #[test]
    fn the_forks_own_renditions_arent_kept() {
        // A hires FLAC file and decoded PCM: their copy would need their pipeline.
        let flac = Shared::from_bytes_with_format(b"fLaC and the rest".to_vec(), 1000, None, Format::File { hint: "flac", mime: None }, None);
        assert_eq!(store(&data_dir("hires"), "song", &flac, 0, false, || false), Err(Skip::Hires));
        let pcm = Shared::from_bytes_with_format(vec![0; 100], 1000, None, Format::PcmF32 { rate: 48_000, channels: 2 }, None);
        assert_eq!(store(&data_dir("pcm"), "song", &pcm, 0, false, || false), Err(Skip::Hires));
    }

    #[test]
    fn kept_and_played_back_with_what_it_is() {
        let d = data_dir("roundtrip");
        let s = finished(mp4(5000), false);
        assert_eq!(store(&d, "song1", &s, epoch(&d), false, || false), Ok(()));
        let back = open(&d, "song1", false).unwrap();
        assert_eq!(back.bytes().unwrap(), mp4(5000));
        assert_eq!(back.duration_ms, 180_000);
        assert_eq!(back.loudness_db, Some(-3.5));
        assert_eq!(back.format, Format::Aac);
        assert!(open(&d, "other", false).is_none());
        // No name that reaches out of the folder.
        assert_eq!(store(&d, "../escape", &s, epoch(&d), false, || false), Err(Skip::NotAudio));
        assert!(open(&d, "../song1", false).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn premium_skips_a_standard_copy() {
        let d = data_dir("premium");
        store(&d, "std", &finished(mp4(1000), false), epoch(&d), false, || false).unwrap();
        store(&d, "prem", &finished(mp4(1000), true), epoch(&d), true, || false).unwrap();
        assert!(open(&d, "std", true).is_none(), "the web player's stream is due: the standard copy isn't taken");
        assert!(dir(&d).join("std.cache").exists(), "but it stays, should Premium go");
        assert!(open(&d, "std", false).is_some());
        // The premium copy plays back as one.
        assert_eq!(open(&d, "prem", true).unwrap().format, Format::Opus);
        assert!(open(&d, "prem", false).is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_downloaded_song_isnt_kept_and_its_copy_goes() {
        let d = data_dir("downloads");
        let s = finished(mp4(1000), false);
        assert_eq!(store(&d, "dl", &s, epoch(&d), false, || true), Err(Skip::Downloaded));
        assert!(!dir(&d).join("dl.cache").exists());
        store(&d, "dl", &s, epoch(&d), false, || false).unwrap();
        remove(&d, "dl");
        assert!(open(&d, "dl", false).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A download that lands while the stream is written: either the write sees it and
    /// stops, or its removal waits for the write and then takes the file. Never both kept.
    #[test]
    fn a_download_landing_mid_write_leaves_no_copy() {
        let d = data_dir("dl-race");
        let s = finished(mp4(1000), false);
        // Downloaded between the first look and the last: not written.
        let looks = std::sync::atomic::AtomicUsize::new(0);
        let late = || looks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0;
        assert_eq!(store(&d, "late-dl", &s, epoch(&d), false, late), Err(Skip::Downloaded));
        assert!(!dir(&d).join("late-dl.cache").exists());
        // The download's removal starts while the write is at its last check (the second
        // look, under the lock): it waits for the file, then takes it.
        let (looks, remover) = (std::sync::atomic::AtomicUsize::new(0), Mutex::new(None));
        let downloaded = || {
            if looks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1 {
                let d = d.clone();
                *remover.lock().unwrap() = Some(std::thread::spawn(move || remove(&d, "race")));
                // Room for an unsynchronized removal to run before the file is there.
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            false
        };
        assert_eq!(store(&d, "race", &s, epoch(&d), false, downloaded), Ok(()));
        remover.lock().unwrap().take().unwrap().join().unwrap();
        assert!(!dir(&d).join("race.cache").exists(), "the removal ran after the write");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_clear_cache_isnt_undone_by_a_write_under_way() {
        let d = data_dir("clear");
        let s = finished(mp4(1000), false);
        // The stream began, then the cache was cleared.
        let began = epoch(&d);
        let freed = crate::cache::clear(&d, false);
        assert_eq!(freed, 0);
        assert_eq!(store(&d, "late", &s, began, false, || false), Err(Skip::Cleared));
        assert!(!dir(&d).join("late.cache").exists());
        // A stream begun after it is kept.
        assert_eq!(store(&d, "late", &s, epoch(&d), false, || false), Ok(()));
        // And Clear cache takes it, counted in the cache's size.
        assert!(crate::cache::size(&d) > 1000);
        assert!(crate::cache::clear(&d, false) > 1000);
        assert!(open(&d, "late", false).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn one_write_of_a_song_at_a_time() {
        let d = data_dir("busy");
        let held = Writing::take("dup").unwrap();
        assert_eq!(store(&d, "dup", &finished(mp4(1000), false), epoch(&d), false, || false), Err(Skip::Busy));
        drop(held);
        assert_eq!(store(&d, "dup", &finished(mp4(1000), false), epoch(&d), false, || false), Ok(()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn trimmed_least_recently_played_first() {
        let d = data_dir("trim");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            store(&d, id, &finished(mp4(10_000), false), epoch(&d), false, || false).unwrap();
            let f = std::fs::File::options().write(true).open(dir(&d).join(format!("{id}.cache"))).unwrap();
            f.set_modified(old + std::time::Duration::from_secs(i as u64 * 60)).unwrap();
        }
        // "a" is played again: it's the newest now.
        assert!(open(&d, "a", false).is_some());
        // A write cut short long ago leaves its spare behind.
        let spare = dir(&d).join("x.1.2.tmp");
        std::fs::write(&spare, b"half").unwrap();
        std::fs::File::options().write(true).open(&spare).unwrap().set_modified(old).unwrap();
        let one = std::fs::metadata(dir(&d).join("a.cache")).unwrap().len();
        // The cap lowered to two songs' room: the oldest, "b", goes.
        let (evicted, left) = trim(&d, one * 2);
        assert_eq!((evicted, left), (1, one * 2));
        assert!(!dir(&d).join("b.cache").exists());
        assert!(dir(&d).join("a.cache").exists() && dir(&d).join("c.cache").exists());
        assert!(!dir(&d).join("x.1.2.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sizes_offered() {
        assert_eq!(cap_bytes(1), 1 << 30);
        assert_eq!(cap_bytes(10), 10 << 30);
        assert_eq!(cap_bytes(3), 2 << 30, "one not offered is the default");
    }
}
