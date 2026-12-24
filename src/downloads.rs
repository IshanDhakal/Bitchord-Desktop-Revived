//! Songs saved to disk: the audio as YouTube serves it (AAC in an .m4a, at the best
//! quality the account gets), or converted to an .mp3 (`mp3.rs`) when the File format
//! setting says so, tagged with title, artists, album and cover, in the downloads
//! folder. A downloaded song plays from its file, so it works offline.
//!
//! `downloads.json` in the data dir maps video ids to their files; a file that was
//! moved or deleted just stops counting as downloaded.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use serde::{Deserialize, Serialize};

use crate::model::Track;
use crate::stream::Shared;

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    duration_ms: u64,
    loudness_db: Option<f32>,
    /// A song version: the music video it was downloaded for, and the song, so that
    /// video plays it from this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stands_for: Option<String>,
    /// More music videos this file is the song version of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    videos: Vec<String>,
    /// The song as it was downloaded, for the Downloads page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    song: Option<Track>,
}

struct State {
    index: HashMap<String, Entry>,
    /// Where the index is saved (the data dir's downloads.json).
    file: PathBuf,
    folder: PathBuf,
    /// The format songs are downloaded in from now on.
    format: FileFormat,
    /// Songs whose file wasn't there when last looked for. They stay in the index: a
    /// folder on a drive that's away has them back when it's back.
    gone: HashSet<String>,
    /// The songs saved this session, in the order they were: the Downloads page takes
    /// on the new ones (`saved_since`) without looking at every file again.
    saved: Vec<String>,
    /// The music videos the files are song versions of, with the songs that stand in for
    /// them: rows look a music video up each frame without going through every download.
    by_video: HashMap<String, Vec<String>>,
}

impl State {
    /// Work out `by_video` again, after the index changed.
    fn relink(&mut self) {
        self.by_video.clear();
        for (id, e) in &self.index {
            for v in e.stands_for.iter().chain(&e.videos) {
                self.by_video.entry(v.clone()).or_default().push(id.clone());
            }
        }
    }
}

static STATE: LazyLock<RwLock<State>> =
    LazyLock::new(|| RwLock::new(State { index: HashMap::new(), file: PathBuf::new(), folder: default_folder(), format: FileFormat::Aac, gone: HashSet::new(), saved: Vec::new(), by_video: HashMap::new() }));

/// The format songs are downloaded in.
pub fn format() -> FileFormat {
    STATE.read().unwrap().format
}

/// For songs downloaded from now on; those downloaded already stay as they are.
pub fn set_format(f: FileFormat) {
    STATE.write().unwrap().format = f;
}

/// Music\BitChord.
pub fn default_folder() -> PathBuf {
    let base = directories::UserDirs::new()
        .and_then(|u| u.audio_dir().map(Path::to_path_buf).or_else(|| Some(u.home_dir().join("Music"))))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("BitChord")
}

/// The format songs are downloaded in: as YouTube sends it, or converted to MP3.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileFormat {
    /// AAC in an .m4a, which nearly every player plays.
    Aac,
    /// Converted to an .mp3 from the AAC stream downloads take: plays everywhere,
    /// a step down in quality.
    Mp3,
}

impl FileFormat {
    pub const ALL: [Self; 2] = [Self::Aac, Self::Mp3];

    pub fn key(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Mp3 => "mp3",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL.into_iter().find(|f| f.key() == key).unwrap_or(Self::Aac)
    }
}

/// Load the index; `folder` is the saved setting (empty for the default), `format` the
/// file format one.
pub fn init(data_dir: &Path, folder: &str, format: FileFormat) {
    let file = data_dir.join("downloads.json");
    let index = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut st = STATE.write().unwrap();
    st.index = index;
    st.relink();
    st.file = file;
    st.folder = if folder.is_empty() { default_folder() } else { PathBuf::from(folder) };
    st.format = format;
    drop(st);
    // Which files are gone: disk work, off the UI thread.
    std::thread::spawn(|| {
        let (entries, since) = {
            let st = STATE.read().unwrap();
            (st.index.iter().map(|(id, e)| (id.clone(), e.path.clone())).collect::<Vec<_>>(), st.saved.len())
        };
        set_gone(entries.into_iter().filter(|(_, p)| !p.is_file()).collect(), since);
    });
}

/// Remember these songs' files as gone, from a look begun when `since` songs had been
/// saved this session: not one saved again meanwhile. No disk work here, with the lock
/// held that every row's mark reads.
fn set_gone(missing: Vec<(String, PathBuf)>, since: usize) {
    let mut st = STATE.write().unwrap();
    let saved_since = st.saved.get(since..).unwrap_or_default();
    let gone = missing.into_iter().filter(|(id, p)| !saved_since.contains(id) && st.index.get(id).is_some_and(|e| &e.path == p)).map(|(id, _)| id).collect();
    st.gone = gone;
    LOOKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

static LOOKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times the files have been looked for: what was worked out from an earlier look
/// is worked out again.
pub fn looks() -> u64 {
    LOOKS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Save the index whole or not at all: a crash mid-write doesn't lose it. Called after
/// a change, with `STATE` let go, so the file is written without holding anyone up. One
/// write at a time, each of the index as it is then: the last write has the last change.
fn write_index() {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let (json, file) = {
        let st = STATE.read().unwrap();
        (serde_json::to_vec(&st.index), st.file.clone())
    };
    let Ok(json) = json else { return };
    let tmp = file.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &file)) {
        log::warn!("couldn't save the downloads index: {e}");
    }
}

pub fn folder() -> PathBuf {
    STATE.read().unwrap().folder.clone()
}

pub fn set_folder(folder: PathBuf) {
    STATE.write().unwrap().folder = folder;
}

/// Ask for a new folder (the system picker, on its own thread).
pub fn pick_folder(ctx: &egui::Context) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        if let Some(dir) = crate::ui::picking(|| rfd::FileDialog::new().set_title(tr!("settings-download-folder")).set_directory(folder()).pick_folder()) {
            set_folder(dir);
            ctx.request_repaint();
        }
    });
}

pub fn open_folder() {
    let dir = folder();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(dir).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(dir).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = crate::open::url(dir);
}

/// Open the song's folder in Explorer with the file selected.
pub fn show_file(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    // macOS: Finder reveals it.
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    // Linux: the file manager's ShowItems selects it (Nautilus, Dolphin, Nemo, …);
    // without one, just open the folder.
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let uri = url::Url::from_file_path(path).map(|u| u.to_string()).unwrap_or_default();
        let shown = std::process::Command::new("dbus-send")
            .args(["--session", "--print-reply", "--dest=org.freedesktop.FileManager1", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"])
            .arg(format!("array:string:{uri}"))
            .arg("string:")
            .output()
            .is_ok_and(|o| o.status.success());
        if !shown && let Some(dir) = path.parent() {
            let _ = crate::open::url(dir);
        }
    }
}

/// The song's file, if it's downloaded and still there.
pub fn path(video_id: &str) -> Option<PathBuf> {
    STATE.read().unwrap().index.get(video_id).map(|e| e.path.clone()).filter(|p| p.is_file())
}

/// The file of a downloaded song, or of a music video's song version: what its menu
/// shows in the folder. Disk work.
pub fn file_for(t: &Track) -> Option<PathBuf> {
    path(&t.id).or_else(|| {
        let p = entry_for(&STATE.read().unwrap(), t).map(|e| e.path.clone());
        p.filter(|p| p.is_file())
    })
}

/// Whether this song is downloaded (or, a music video, its song version), as last looked
/// (see `all_listed`): for the mark on its row.
pub fn is_listed(t: &Track) -> bool {
    entry_for(&STATE.read().unwrap(), t).is_some()
}

/// The entry of a song's file, or of a music video's song version, unless it was gone
/// when last looked.
fn entry_for<'a>(st: &'a State, t: &Track) -> Option<&'a Entry> {
    let here = |(id, e): (&String, &'a Entry)| (!st.gone.contains(id)).then_some(e);
    st.index.get_key_value(&t.id).and_then(here).or_else(|| match t.music_video {
        true => st.by_video.get(&t.id).into_iter().flatten().filter_map(|id| st.index.get_key_value(id)).find_map(here),
        false => None,
    })
}

/// Whether all these songs are downloaded, as last looked (no look at the files now, so
/// it's quick enough for the UI thread; startup and the Downloads page look).
/// A music video counts when its song version is.
pub fn all_listed(tracks: &[Track]) -> bool {
    let st = STATE.read().unwrap();
    let videos: HashSet<&str> = match tracks.iter().any(|t| t.music_video) {
        true => st.index.iter().filter(|(id, _)| !st.gone.contains(*id)).flat_map(|(_, e)| e.stands_for.iter().chain(&e.videos)).map(String::as_str).collect(),
        false => Default::default(),
    };
    tracks.iter().all(|t| (st.index.contains_key(&t.id) && !st.gone.contains(&t.id)) || (t.music_video && videos.contains(t.id.as_str())))
}

/// The downloaded songs still on disk, newest first: the Downloads page. A song
/// version is listed as the song (its file plays for the music video too).
pub fn list() -> Vec<Track> {
    let (entries, since) = {
        let st = STATE.read().unwrap();
        (st.index.iter().map(|(id, e)| (id.clone(), e.clone())).collect::<Vec<_>>(), st.saved.len())
    };
    let mut missing = Vec::new();
    let mut found: Vec<(std::time::SystemTime, Track)> = entries
        .into_iter()
        .filter_map(|(id, e)| {
            let Some(meta) = std::fs::metadata(&e.path).ok().filter(|m| m.is_file()) else {
                missing.push((id, e.path));
                return None;
            };
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, listed(id, e)))
        })
        .collect();
    set_gone(missing, since);
    found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    found.into_iter().map(|(_, t)| t).collect()
}

/// How many songs are downloaded, as last looked: no look at the files now, so it's
/// quick enough for Settings › Storage. `list` looks, and corrects this.
pub fn count() -> usize {
    let st = STATE.read().unwrap();
    st.index.len() - st.gone.len()
}

/// Delete every downloaded song's file and empty the index (Settings › Storage). The
/// songs stay in the library and stream again when played. A file that can't be
/// deleted — the song playing, on Windows — keeps its place until it can. Returns how
/// many went and the bytes they took.
pub fn remove_all_files() -> (usize, u64) {
    let mut st = STATE.write().unwrap();
    let mut keep = HashMap::new();
    let (mut songs, mut bytes) = (0, 0);
    for (id, e) in st.index.drain() {
        let len = std::fs::metadata(&e.path).map_or(0, |m| m.len());
        let gone = match std::fs::remove_file(&e.path) {
            Ok(()) => true,
            // Already deleted by hand: nothing to keep.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
            Err(err) => {
                log::warn!("couldn't remove {}: {err}", e.path.display());
                false
            }
        };
        if gone {
            songs += 1;
            bytes += len;
        } else {
            keep.insert(id, e);
        }
    }
    st.index = keep;
    st.gone.clear();
    st.saved.clear();
    drop(st);
    write_index();
    (songs, bytes)
}

/// How many songs have been saved this session. Read before `list`: `saved_since` from
/// it gives the ones saved after.
pub fn saves() -> usize {
    STATE.read().unwrap().saved.len()
}

/// The songs saved this session after the first `from`, newest first (each once), and
/// where to ask from next time. From the index alone, no look at the disk: quick enough
/// for the UI thread as each song of a run lands.
pub fn saved_since(from: usize) -> (usize, Vec<Track>) {
    let st = STATE.read().unwrap();
    let mut seen = HashSet::new();
    let tracks = st
        .saved
        .get(from..)
        .unwrap_or_default()
        .iter()
        .rev()
        .filter(|id| seen.insert(id.as_str()))
        .filter_map(|id| Some(listed(id.clone(), st.index.get(id)?.clone())))
        .collect();
    (st.saved.len(), tracks)
}

/// A downloaded song as the Downloads page lists it: as the song (its file plays for the
/// music video too).
fn listed(id: String, e: Entry) -> Track {
    let mut t = e.song.unwrap_or_else(|| Track { id: id.clone(), ..Default::default() });
    t.id = id;
    (t.music_video, t.video) = (false, false);
    if e.duration_ms > 0 {
        t.duration = Some((e.duration_ms / 1000) as u32);
    }
    t
}

/// The downloaded song version of the music video `video_id`, if its file is still there.
pub fn song_for(video_id: &str) -> Option<Track> {
    let st = STATE.read().unwrap();
    st.index
        .values()
        .find(|e| (e.stands_for.as_deref() == Some(video_id) || e.videos.iter().any(|v| v == video_id)) && e.path.is_file())
        .and_then(|e| e.song.clone())
}

/// The file `id` plays from: its own, or its song version's when it's a music video.
fn file_of(id: &str) -> Option<PathBuf> {
    let st = STATE.read().unwrap();
    // A file that's gone isn't played from, so it isn't read either. Only the song
    // versions' files are looked at, not every download's.
    let there = |e: &&Entry| e.path.is_file();
    let stands_for = |e: &Entry| e.stands_for.as_deref() == Some(id) || e.videos.iter().any(|v| v == id);
    st.index.get(id).filter(there).or_else(|| st.index.values().find(|e| stands_for(e) && e.path.is_file())).map(|e| e.path.clone())
}

/// The cover tagged in `id`'s downloaded file (see `file_of`), for the background's
/// colours when the art can't be fetched, as offline. Reads the file: disk work.
pub fn cover(id: &str) -> Option<Vec<u8>> {
    let path = file_of(id)?;
    // An .mp3's ID3 tag first: the MP4 reader below reads only .m4a files, and MP3
    // downloads carry their art in an APIC frame (see `tag_mp3`).
    if let Some(img) = id3_cover(&path) {
        return Some(img);
    }
    let tag = mp4ameta::Tag::read_from_path(&path).inspect_err(|e| log::debug!("no cover from {}: {e}", path.display())).ok()?;
    tag.artwork().map(|img| img.data.to_vec())
}

/// Four bytes of a size the way ID3 writes them: seven bits each, most significant
/// first.
fn syncsafe(bytes: &[u8]) -> usize {
    (0..4).fold(0usize, |n, i| (n << 7) | usize::from(bytes[i] & 0x7f))
}

/// The front cover out of the ID3v2 tag at the head of an .mp3 download: the frame
/// `tag_mp3` writes and other taggers' — v2.3 and v2.4, either description encoding.
/// Not v2.2 (another frame grammar) or an unsynchronized tag: neither is written here.
/// The ten-byte header is read first — an .m4a or .webm answers here without its whole
/// audio being read — and then only the tag's own bytes.
fn id3_cover(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 10];
    file.read_exact(&mut header).ok()?;
    let tag = header.strip_prefix(b"ID3")?;
    let (version, flags) = (tag[0], tag[2]);
    if !matches!(version, 3 | 4) || flags & 0x80 != 0 {
        return None;
    }
    // An extended header before the frames is rare enough that reading one isn't worth
    // its two versioned size fields; a tag that has one gives no cover.
    if flags & 0x40 != 0 {
        return None;
    }
    let size = syncsafe(&tag[3..7]);
    // A size past the file is a corrupt header, not a tag to read.
    if size as u64 > file.metadata().ok()?.len().saturating_sub(10) {
        return None;
    }
    let mut rest = vec![0u8; size];
    file.read_exact(&mut rest).ok()?;
    let mut at = 0;
    while rest.len() - at > 10 {
        // The padding after the frames starts with a zero.
        if rest[at] == 0 {
            return None;
        }
        let (id, frame_flags) = (&rest[at..at + 4], &rest[at + 8..at + 10]);
        let size = if version == 4 { syncsafe(&rest[at + 4..at + 8]) } else { u32::from_be_bytes(rest[at + 4..at + 8].try_into().ok()?) as usize };
        let Some(body) = rest.get(at + 10..at + 10 + size) else {
            return None;
        };
        // A frame needing treatment we don't undo — v2.3's compression, encryption or
        // group byte in front; v2.4's per-frame unsync or data length there — is
        // skipped, not misread.
        let readable = if version == 3 { frame_flags[1] & 0xE0 == 0 } else { frame_flags[1] & 0x43 == 0 };
        if readable && id == b"APIC" && let Some(img) = apic_cover(body) {
            return Some(img);
        }
        at += 10 + size;
    }
    None
}

/// An APIC frame's picture when it's the front cover: the frame says a picture type
/// and the parse says the bytes, and only the front cover is the cover.
fn apic_cover(body: &[u8]) -> Option<Vec<u8>> {
    let encoding = *body.first()?;
    let mime_end = 1 + body[1..].iter().position(|&b| b == 0)?;
    // 3 is the front cover; a back cover or a leaflet isn't what's looked for.
    if *body.get(mime_end + 1)? != 3 {
        return None;
    }
    let after_kind = body.get(mime_end + 2..)?;
    // The description ends the way its encoding writes it: one zero, or a doubled one
    // inside UTF-16 — where the pair must be the alignment's, not any two zero bytes
    // (the high byte of a letter is one too).
    let start = if encoding == 1 || encoding == 2 {
        after_kind.chunks_exact(2).position(|c| c == [0, 0])? * 2 + 2
    } else {
        after_kind.iter().position(|&b| b == 0)? + 1
    };
    let img = after_kind.get(start..)?;
    // JPEG or PNG by its first bytes — the check the parse landed right, not the
    // frame's word for it. These are the two `tag` embeds too.
    (img.starts_with(&[0xff, 0xd8]) || img.starts_with(&[0x89, b'P', b'N', b'G'])).then(|| img.to_vec())
}

/// The downloaded song `song_id` is the song version of the music video `video_id` too.
/// Writes the index: disk work.
pub fn link_video(song_id: &str, video_id: &str) {
    {
        let mut st = STATE.write().unwrap();
        let Some(e) = st.index.get_mut(song_id) else { return };
        if !add_video(&mut e.stands_for, &mut e.videos, video_id) {
            return;
        }
        st.relink();
    }
    write_index();
}

/// The song's file if it's downloaded and still there; then, given `for_video`, it's
/// that music video's song version too. Disk work.
pub fn reuse(song_id: &str, for_video: Option<&str>) -> Option<PathBuf> {
    let path = path(song_id)?;
    if let Some(v) = for_video {
        link_video(song_id, v);
    }
    Some(path)
}

/// Make a song version stand for the music video `video_id` too: the first one it's
/// for, else one more. False when it did already.
fn add_video(first: &mut Option<String>, videos: &mut Vec<String>, video_id: &str) -> bool {
    if first.as_deref() == Some(video_id) || videos.iter().any(|v| v == video_id) {
        return false;
    }
    match first {
        None => *first = Some(video_id.to_owned()),
        Some(_) => videos.push(video_id.to_owned()),
    }
    true
}

/// A downloaded song's audio, as a complete stream buffer for playback.
pub fn open(video_id: &str) -> Option<Arc<Shared>> {
    let entry = STATE.read().unwrap().index.get(video_id).cloned()?;
    let data = std::fs::read(&entry.path).ok()?;
    log::info!("{video_id}: playing the downloaded file");
    Some(Shared::from_bytes(data, entry.duration_ms, entry.loudness_db))
}

/// Write a downloaded song into the folder and remember it. Returns the file.
/// `stands_for`: the music video `t` is the song version of.
pub fn save(t: &Track, audio: &[u8], duration_ms: u64, loudness_db: Option<f32>, cover: Option<Vec<u8>>, stands_for: Option<String>) -> anyhow::Result<PathBuf> {
    let folder = folder();
    std::fs::create_dir_all(&folder)?;
    // MP3 arrives converted (the File format setting); the rest as YouTube sends it.
    let ext = if audio.get(4..8) == Some(b"ftyp") { "m4a" } else if crate::mp3::is_mp3(audio) { "mp3" } else { "webm" };
    // A file already there for this song is replaced; another song's isn't.
    let mine = STATE.read().unwrap().index.get(&t.id).map(|e| e.path.clone());
    let stem = file_stem(t);
    let mut path = folder.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while path.exists() && Some(&path) != mine.as_ref() {
        path = folder.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    let part = path.with_extension(format!("{ext}.part"));
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    // YouTube's files say they're DASH segments ("dash" brand); as a file of its own,
    // call it audio, which some players and Explorer go by.
    let mut audio = audio.to_vec();
    if audio.get(8..12) == Some(b"dash") {
        audio[8..12].copy_from_slice(b"M4A ");
    }
    std::fs::write(&part, &audio)?;
    let tagged = match ext {
        "m4a" => tag(&part, t, cover),
        "mp3" => tag_mp3(&part, t, cover),
        _ => Ok(()),
    };
    if let Err(e) = tagged {
        // Untagged audio still plays; keep it.
        log::warn!("couldn't tag {}: {e:#}", path.display());
    }
    std::fs::rename(&part, &path)?;
    {
        let mut st = STATE.write().unwrap();
        // Saved again, it stays the song version of the videos it was already.
        let (mut first, mut videos) = st.index.get(&t.id).map(|e| (e.stands_for.clone(), e.videos.clone())).unwrap_or_default();
        if let Some(v) = &stands_for {
            add_video(&mut first, &mut videos, v);
        }
        // Every entry keeps its song, so the Downloads page can list it later.
        let song = Some(t.clone());
        st.gone.remove(&t.id);
        st.index.insert(t.id.clone(), Entry { path: path.clone(), duration_ms, loudness_db, stands_for: first, videos, song });
        st.saved.push(t.id.clone());
        st.relink();
    }
    // Still holding the write lock: a delete can't take the file away before its entry is in.
    drop(_writing);
    write_index();
    Ok(path)
}

/// One write to a downloaded file at a time: a save replacing it, or its delete — so
/// neither leaves a file without its entry or an entry without its file.
static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take a downloaded song off disk: its file and its place in the index.
/// `None`: it wasn't downloaded (or was already deleted), so there was nothing to do.
pub fn delete(video_id: &str) -> anyhow::Result<Option<PathBuf>> {
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let (path, shared) = {
        let st = STATE.read().unwrap();
        let Some(path) = st.index.get(video_id).map(|e| e.path.clone()) else {
            return Ok(None);
        };
        let shared = st.index.iter().any(|(id, e)| id != video_id && e.path == path);
        (path, shared)
    };
    // Another song's file now has this name (this one's was moved away, and that one saved
    // in its place): only the entry goes.
    if !shared {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    // Still holding the write lock: a save of this song can't land between the file going
    // and its entry going, and be left out of the index.
    {
        let mut st = STATE.write().unwrap();
        st.index.remove(video_id);
        st.gone.remove(video_id);
        st.relink();
    }
    drop(_writing);
    write_index();
    Ok(Some(path))
}

/// "Artists - Title", safe as a Windows file name.
fn file_stem(t: &Track) -> String {
    let artists = t.artist_line();
    let name = if artists.is_empty() { t.title.clone() } else { format!("{artists} - {}", t.title) };
    let clean: String = name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let clean = clean.trim().trim_end_matches('.').trim();
    let clean: String = clean.chars().take(150).collect();
    if clean.is_empty() { t.id.clone() } else { clean }
}

/// `name` safe as a Windows file or folder name, of at most `max` characters (and 200
/// bytes, for Linux's 255 with room for " (2).webm.part"): none that Windows refuses, no dot or space at the end, and not a name it keeps for devices
/// (`CON`, `NUL`, `COM1`, …). Empty when nothing's left.
pub(crate) fn safe_name(name: &str, max: usize) -> String {
    let clean: String = name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let mut bytes = 0;
    let clean: String = clean.trim().chars().take(max).take_while(|c| {
        bytes += c.len_utf8();
        bytes <= 200
    }).collect();
    let clean = clean.trim_end_matches(['.', ' ']);
    // Windows goes by the part before the first dot ("nul.m4a" is NUL too).
    let base = clean.split('.').next().unwrap_or_default();
    let device = base.trim_end().to_ascii_uppercase();
    let numbered = |p: &str| {
        device.strip_prefix(p).is_some_and(|n| {
            let mut c = n.chars();
            matches!((c.next(), c.next()), (Some('1'..='9' | '¹' | '²' | '³'), None))
        })
    };
    match matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
        // The limits hold for the finished name, and the escape's underscore grows it:
        // a title already at the limit would come out one over (and past 200 bytes the
        // same way), so both are taken on the escaped form — whose cut-off end may be a
        // dot or space, trimmed again here.
        true => {
            let escaped = format!("{base}_{}", &clean[base.len()..]);
            let mut bytes = 0;
            escaped
                .chars()
                .take(max)
                .take_while(|c| {
                    bytes += c.len_utf8();
                    bytes <= 200
                })
                .collect::<String>()
                .trim_end_matches(['.', ' '])
                .to_owned()
        }
        false => clean.to_owned(),
    }
}

/// Open a folder, quoted so a comma in it isn't read as the end of it (explorer).
pub fn open_dir(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let dir: PathBuf = dir.components().collect();
        let _ = std::process::Command::new("explorer").raw_arg(format!("\"{}\"", dir.display())).spawn();
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(dir).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = crate::open::url(dir);
}

fn tag(path: &Path, t: &Track, cover: Option<Vec<u8>>) -> anyhow::Result<()> {
    let mut tag = mp4ameta::Tag::read_from_path(path)?;
    tag.set_title(&t.title);
    for (i, a) in t.artists.iter().enumerate() {
        if i == 0 {
            tag.set_artist(&a.name);
        } else {
            tag.add_artist(&a.name);
        }
    }
    if let Some(a) = t.artists.first() {
        tag.set_album_artist(&a.name);
    }
    if let Some(album) = &t.album {
        tag.set_album(&album.name);
    }
    if let Some(n) = t.track_nr {
        tag.set_track_number(n);
    }
    // The "E" other players show too.
    if t.explicit {
        tag.set_advisory_rating(mp4ameta::AdvisoryRating::Explicit);
    }
    let img = cover.and_then(|c| match c.get(..4) {
        Some([0xff, 0xd8, ..]) => Some(mp4ameta::Img::jpeg(c)),
        Some([0x89, b'P', b'N', b'G']) => Some(mp4ameta::Img::png(c)),
        _ => None,
    });
    if let Some(img) = img {
        tag.set_artwork(img);
    }
    tag.write_to_path(path)?;
    Ok(())
}

/// `tag`, for an .mp3 file: an ID3v2.3 tag — the one Windows' Explorer and its players
/// read — written ahead of the encoded audio, its text frames in UTF-16, the artists
/// joined in one TPE1 as Windows writes and reads them, and the cover as a front-cover
/// picture.
fn tag_mp3(path: &Path, t: &Track, cover: Option<Vec<u8>>) -> anyhow::Result<()> {
    let mut frames = Vec::new();
    frames.extend(text_frame(b"TIT2", &t.title));
    if !t.artists.is_empty() {
        frames.extend(text_frame(b"TPE1", &t.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join("; ")));
    }
    if let Some(a) = t.artists.first() {
        frames.extend(text_frame(b"TPE2", &a.name));
    }
    if let Some(album) = &t.album {
        frames.extend(text_frame(b"TALB", &album.name));
    }
    if let Some(n) = t.track_nr {
        frames.extend(text_frame(b"TRCK", &n.to_string()));
    }
    // The "E" other players show, as an .opus's tag carries it.
    if t.explicit {
        frames.extend(user_text("ITUNESADVISORY", "1"));
    }
    let mime = cover.as_ref().and_then(|c| match c.get(..4) {
        Some([0xff, 0xd8, ..]) => Some(("image/jpeg", c)),
        Some([0x89, b'P', b'N', b'G']) => Some(("image/png", c)),
        _ => None,
    });
    if let Some((mime, c)) = mime {
        frames.extend(picture_frame(c, mime));
    }
    // The audio the encoder wrote carries no tag of its own, so this one is all that
    // stands in front of it.
    let audio = std::fs::read(path)?;
    let mut file = Vec::with_capacity(10 + frames.len() + audio.len());
    file.extend_from_slice(b"ID3");
    // Version 2.3, no flags.
    file.extend_from_slice(&[3, 0, 0]);
    let size = frames.len();
    // The tag's size is syncsafe — 7 bits a byte, most significant first.
    file.extend_from_slice(&[(size >> 21) as u8 & 0x7f, (size >> 14) as u8 & 0x7f, (size >> 7) as u8 & 0x7f, size as u8 & 0x7f]);
    file.extend_from_slice(&frames);
    file.extend_from_slice(&audio);
    // Through a temp file: a plain write truncates the audio first, and a rewrite cut
    // short by disk space would leave nothing for `save` to keep as the untagged file.
    crate::cache::write_atomic(path, &file)?;
    Ok(())
}

/// A v2.3 text frame: the value in UTF-16 with a BOM after the encoding byte, ended by
/// a null; its size is a plain 32-bit one.
fn text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
    let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut frame = Vec::with_capacity(10 + 5 + utf16.len());
    frame.extend_from_slice(id);
    frame.extend_from_slice(&((5 + utf16.len()) as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.push(1);
    frame.extend_from_slice(&[0xff, 0xfe]);
    frame.extend_from_slice(&utf16);
    frame.extend_from_slice(&[0, 0]);
    frame
}

/// A TXXX frame: a description and its value, each in UTF-16 with a BOM.
fn user_text(desc: &str, value: &str) -> Vec<u8> {
    let d: Vec<u8> = desc.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let v: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut frame = Vec::new();
    frame.extend_from_slice(b"TXXX");
    frame.extend_from_slice(&((9 + d.len() + v.len()) as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.push(1);
    frame.extend_from_slice(&[0xff, 0xfe]);
    frame.extend_from_slice(&d);
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(&[0xff, 0xfe]);
    frame.extend_from_slice(&v);
    frame.extend_from_slice(&[0, 0]);
    frame
}

/// An APIC frame: the cover as a front-cover picture, its MIME type naming the format
/// the bytes are.
fn picture_frame(data: &[u8], mime: &str) -> Vec<u8> {
    let mut frame = Vec::with_capacity(10 + 16 + data.len());
    frame.extend_from_slice(b"APIC");
    frame.extend_from_slice(&((4 + mime.len() + data.len()) as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    // The encoding is ISO-8859-1: the frame's own strings are the MIME type and an
    // empty description, and the picture bytes follow as they are.
    frame.push(0);
    frame.extend_from_slice(mime.as_bytes());
    frame.push(0);
    // A front cover.
    frame.push(3);
    frame.push(0);
    frame.extend_from_slice(data);
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Link;

    #[test]
    fn file_names_are_safe_on_windows() {
        let track = |title: &str, artists: Vec<Link>| Track {
            id: "abc".into(),
            title: title.into(),
            artists,
            ..Default::default()
        };
        let t = track("What? / Why: \"Now\"...", vec![Link { name: "AC/DC".into(), id: None }]);
        assert_eq!(file_stem(&t), "AC_DC - What_ _ Why_ _Now_");
        assert_eq!(file_stem(&track("...", Vec::new())), "abc");
    }

    #[test]
    fn a_device_name_at_the_limit_stays_within_it() {
        // The escape's underscore goes in the budget: a title already at the character
        // limit (and the byte one the same way) must not come out one over.
        let long = format!("CON.{}", "x".repeat(96));
        let out = safe_name(&long, 100);
        assert_eq!(out.chars().count(), 100);
        assert_eq!(out.len(), 100);
        assert!(out.starts_with("CON_."), "still the device name's file");
        assert_eq!(safe_name("CON", 100), "CON_");
    }

    #[test]
    fn a_song_version_stands_for_each_video_once() {
        let (mut first, mut videos) = (None, Vec::new());
        assert!(add_video(&mut first, &mut videos, "v1"));
        assert!(add_video(&mut first, &mut videos, "v2"));
        assert!(!add_video(&mut first, &mut videos, "v1"));
        assert!(!add_video(&mut first, &mut videos, "v2"));
        assert_eq!((first.as_deref(), videos), (Some("v1"), vec!["v2".to_owned()]));
    }

    /// The only test that sets up `STATE`: saving, linking videos and what the Downloads
    /// page takes on, in a folder of its own.
    #[test]
    fn saves_link_videos_and_are_taken_on() {
        let dir = std::env::temp_dir().join(format!("bitchord-downloads-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        init(&dir, &dir.join("music").display().to_string(), FileFormat::Aac);
        let song = |id: &str, title: &str| Track { id: id.into(), title: title.into(), ..Default::default() };
        let from = saves();

        let a = save(&song("a", "Same"), b"not mp4", 61_000, None, None, Some("va".into())).unwrap();
        let b = save(&song("b", "Same"), b"not mp4", 0, None, None, None).unwrap();
        assert_ne!(a, b, "two songs of one name get a file each");
        assert!(a.is_file() && b.is_file());

        // Saved again, a song keeps its file and the videos it stood for.
        assert_eq!(save(&song("a", "Same"), b"not mp4", 61_000, None, None, Some("vb".into())).unwrap(), a);
        link_video("a", "vc");
        link_video("a", "va");
        assert_eq!(reuse("a", Some("vd")), Some(a.clone()));
        assert_eq!(reuse("missing", Some("ve")), None);
        {
            let st = STATE.read().unwrap();
            let e = &st.index["a"];
            assert_eq!(e.stands_for.as_deref(), Some("va"));
            assert_eq!(e.videos, ["vb", "vc", "vd"]);
            assert!(e.song.is_some());
        }
        assert_eq!(song_for("vc").map(|t| t.id), Some("a".to_owned()));

        // The file a music video plays from: its own when it has one, else its song
        // version's — and none, once that file is gone.
        assert_eq!(file_of("vc"), Some(a.clone()));
        assert_eq!(file_of("a"), Some(a.clone()));
        std::fs::remove_file(&a).unwrap();
        assert_eq!(file_of("vc"), None, "a file that's gone isn't played from");
        std::fs::write(&a, b"not mp4").unwrap();

        // A row's mark: the song itself, or a music video whose song version is downloaded.
        let video = |id: &str| Track { music_video: true, ..song(id, "V") };
        assert!(is_listed(&song("a", "Same")) && is_listed(&video("vc")));
        assert!(!is_listed(&song("x", "X")) && !is_listed(&video("vx")));

        // Written to disk with every change, read back whole.
        let written: HashMap<String, Entry> = serde_json::from_slice(&std::fs::read(dir.join("downloads.json")).unwrap()).unwrap();
        assert_eq!(written["a"].videos, ["vb", "vc", "vd"]);
        assert!(written.contains_key("b"));

        // Newest first, each once, without the music video flags; then nothing new.
        let (seen, new) = saved_since(from);
        assert_eq!(new.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(new[0].duration, Some(61));
        assert_eq!(saved_since(seen), (seen, Vec::new()));

        // Deleted, a song goes off disk, out of the index and out of the lists.
        assert_eq!(delete("b").unwrap(), Some(b.clone()));
        assert!(!b.exists());
        assert_eq!(path("b"), None);
        assert!(!is_listed(&song("b", "Same")));
        let written: HashMap<String, Entry> = serde_json::from_slice(&std::fs::read(dir.join("downloads.json")).unwrap()).unwrap();
        assert!(!written.contains_key("b") && written.contains_key("a"));
        // Nothing left to delete the second time.
        assert_eq!(delete("b").unwrap(), None);
        // An entry whose file name another song's file now has: the entry goes, the file stays.
        let entry = STATE.read().unwrap().index["a"].clone();
        STATE.write().unwrap().index.insert("moved".into(), entry.clone());
        assert_eq!(delete("moved").unwrap(), Some(entry.path.clone()));
        assert!(entry.path.exists() && path("a").is_some() && path("moved").is_none());

        // Removal takes the files and the index with it, and says what went.
        let were = a.metadata().unwrap().len();
        let (songs, bytes) = remove_all_files();
        assert_eq!((songs, bytes), (1, were));
        assert!(list().is_empty() && count() == 0);
        assert!(!a.is_file() && !b.is_file());

        // A converted download: an MP3's frame header stands in for the encoder's
        // file, saved as a tagged .mp3 (the File format setting's other choice).
        let link = |name: &str| Link { name: name.into(), id: None };
        let t = Track { id: "m".into(), title: "M".into(), artists: vec![link("A"), link("B")], album: Some(link("Album")), track_nr: Some(2), explicit: true, ..Default::default() };
        let mp3: Vec<u8> = [0xff, 0xfb, 0x90, 0x64].into_iter().chain([0; 64].into_iter()).collect();
        let png = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4];
        let file = save(&t, &mp3, 1_010, None, Some(png.clone()), None).unwrap();
        assert_eq!(file, dir.join("music").join("A, B - M.mp3"));
        let written = std::fs::read(&file).unwrap();
        // ID3v2.3, and the tag in front of the audio as it was encoded.
        assert_eq!(&written[..6], b"ID3\x03\x00\x00");
        let size = syncsafe(&written[6..10]);
        assert_eq!(&written[10 + size..], &mp3[..]);
        assert_eq!(utf16(id3_frame(&written, b"TIT2").unwrap()), "M");
        assert_eq!(utf16(id3_frame(&written, b"TPE1").unwrap()), "A; B");
        assert_eq!(utf16(id3_frame(&written, b"TPE2").unwrap()), "A");
        assert_eq!(utf16(id3_frame(&written, b"TALB").unwrap()), "Album");
        assert_eq!(utf16(id3_frame(&written, b"TRCK").unwrap()), "2");
        // The explicit rating, a TXXX: its description, then its value.
        let advisory = id3_frame(&written, b"TXXX").unwrap();
        assert_eq!(utf16(advisory), "ITUNESADVISORY");
        assert!(advisory.ends_with(&[0xff, 0xfe, 0x31, 0x00, 0x00, 0x00]), "the rating is 1");
        // The cover: a front-cover picture, the bytes as they were.
        let picture = id3_frame(&written, b"APIC").unwrap();
        assert!(picture.starts_with(&[0, b'i', b'm', b'a', b'g', b'e', b'/', b'p', b'n', b'g', 0, 3, 0]) && picture.ends_with(&png));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_mp3s_tagged_cover_reads_back() {
        let dir = std::env::temp_dir().join(format!("bitchord-id3-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jpeg = [vec![0xff, 0xd8, 0xff, 0xe0], vec![0; 12]].concat();
        let write = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let tag = |version: u8, frames: &[u8]| {
            let mut out = b"ID3".to_vec();
            out.extend_from_slice(&[version, 0, 0, (frames.len() >> 21) as u8 & 0x7f, (frames.len() >> 14) as u8 & 0x7f, (frames.len() >> 7) as u8 & 0x7f, frames.len() as u8 & 0x7f]);
            out.extend_from_slice(frames);
            out
        };

        // The tag `tag_mp3` writes: v2.3, an APIC front cover in front of the audio.
        let ours = [picture_frame(&jpeg, "image/jpeg"), vec![0xff, 0xfb, 0, 0]].concat();
        assert_eq!(id3_cover(&write("ours.mp3", &tag(3, &ours))), Some(jpeg.clone()));

        // Another tagger's: v2.4, the frame size syncsafe too, and a UTF-16
        // description ended by a doubled null.
        let mut body = vec![1u8];
        body.extend_from_slice(b"image/jpeg\0");
        body.push(3);
        body.extend_from_slice(&[0xff, 0xfe]);
        body.extend("front".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(&jpeg);
        let mut theirs = b"APIC".to_vec();
        theirs.extend_from_slice(&[(body.len() >> 21) as u8 & 0x7f, (body.len() >> 14) as u8 & 0x7f, (body.len() >> 7) as u8 & 0x7f, body.len() as u8 & 0x7f]);
        theirs.extend_from_slice(&[0, 0]);
        theirs.extend_from_slice(&body);
        assert_eq!(id3_cover(&write("theirs.mp3", &tag(4, &theirs))), Some(jpeg));

        // A back cover isn't the cover, and neither is padding where a frame should be.
        let mut back = vec![0u8];
        back.extend_from_slice(b"image/jpeg\0");
        back.extend_from_slice(&[4, 0]);
        back.extend_from_slice(&[0xff, 0xd8, 0xff, 0xe0]);
        let mut frame = b"APIC".to_vec();
        frame.extend_from_slice(&(back.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(&back);
        assert_eq!(id3_cover(&write("back.mp3", &tag(3, &frame))), None);
        assert_eq!(id3_cover(&write("pad.mp3", &tag(3, &[0; 4]))), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first frame with this id in a saved .mp3's ID3v2.3 tag.
    fn id3_frame<'a>(file: &'a [u8], id: &[u8; 4]) -> Option<&'a [u8]> {
        let end = 10 + syncsafe(&file[6..10]);
        let mut at = 10;
        while at + 10 <= end {
            let Some(len) = file.get(at + 4..at + 8).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) else { break };
            if file.get(at..at + 4).is_some_and(|f| f == id.as_slice()) {
                return file.get(at + 10..at + 10 + len as usize);
            }
            at += 10 + len as usize;
        }
        None
    }

    /// A frame's text: the encoding byte and BOM off, up to its terminating null.
    fn utf16(body: &[u8]) -> String {
        let words: Vec<u16> = body[3..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
        String::from_utf16(&words).unwrap()
    }
}
