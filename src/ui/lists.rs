//! Albums and playlists: the copies kept for going back to, the loads under way, and
//! the edits made here that YouTube Music doesn't list yet. Only the state: the app
//! sends the requests these ask for and shows the pages.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::backend::{Collection, PlaylistSort};
use crate::model::Track;

/// Liked Music's playlist id.
pub const LIKED_MUSIC: &str = "LM";
/// Library › Songs: every song saved to the library, kept as a list like Liked Music.
pub const LIBRARY_SONGS: &str = crate::ytm::LIBRARY_SONGS;

/// Going back to a kept album or playlist reloads it when it's older than this. Edits
/// made here show at once anyway, and a Spotify transfer reloads Liked Music when done.
const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);

/// How many albums and playlists stay kept. The page on screen, what's playing, one
/// still loading and Liked Music aren't the ones dropped.
const KEEP_OPENED: usize = 8;

/// A row taken out of a list here, to put back with an Undo: where it was, its song and
/// entry, and the nearest entry above it (`None`: none was).
pub struct Taken {
    at: usize,
    pub track: Track,
    pub set_id: Option<String>,
    below: Option<String>,
}

impl Taken {
    /// A song taken out of a list that isn't kept here, by the song: put back, it goes last.
    pub fn song(track: Track) -> Self {
        Taken { at: usize::MAX, track, set_id: None, below: None }
    }

    /// A row's own snapshot (from somewhere in a kept list), not the by-the-song
    /// fallback: the fallback stands for the song, a row for one row of it — a
    /// duplicate without an entry is a row of its own, not the song again.
    fn is_row(&self) -> bool {
        self.at != usize::MAX
    }
}

/// Rows `rows` (sorted) of `c`, about to be taken out.
pub fn taken(c: &Collection, rows: &[usize]) -> Vec<Taken> {
    rows.iter()
        .map(|&r| Taken {
            at: r,
            track: c.tracks[r].clone(),
            set_id: c.set_ids.get(r).cloned().flatten(),
            // Taken too or not: those are put back first.
            below: c.set_ids[..r.min(c.set_ids.len())].iter().rev().find_map(Clone::clone),
        })
        .collect()
}

/// Every row of song `video_id` taken out of `c` (and out of its count), to put back with
/// an Undo.
pub fn take_song(c: &mut Collection, video_id: &str) -> Vec<Taken> {
    let rows = rows_of(&c.tracks, |id| id == video_id);
    let gone = taken(c, &rows);
    c.remove_rows(&rows);
    gone
}

/// The rows (sorted) of the songs `gone` picks by video id.
pub fn rows_of(tracks: &[Track], gone: impl Fn(&str) -> bool) -> Vec<usize> {
    tracks.iter().enumerate().filter_map(|(i, t)| gone(&t.id).then_some(i)).collect()
}

/// Likes taken away here, to put back with an Undo: their rows in Liked Music, and
/// their edits from before.
pub struct Unliked {
    rows: Vec<Taken>,
    was: Vec<(String, Option<LikeEdit>)>,
}

/// An album or playlist page kept for going back to.
pub struct Opened {
    pub c: Collection,
    /// The load it came from; only that load's next pages are added.
    pub load: u64,
    /// When that load came in.
    at: Instant,
    /// The whole list is in — a page-by-page copy could just be missing its later rows,
    /// which would read a still-present copy as gone.
    pub(super) complete: bool,
}

/// An album or playlist load under way (one each at a time). A playlist not kept yet
/// comes in page by page; a kept one is swapped for the new copy once all of it is in.
struct ListLoad {
    load: u64,
    album: bool,
    /// It changed meanwhile, so it's loaded again afterwards.
    stale: bool,
}

/// A load to ask for. `stream`: a playlist with no kept copy comes page by page.
#[derive(Debug, PartialEq)]
pub struct Start {
    pub id: String,
    pub load: u64,
    pub album: bool,
    pub stream: bool,
}

/// How a load ended.
#[derive(Debug, PartialEq)]
pub enum Done {
    Kept,
    /// It changed while loading: load it again.
    Reload(Start),
    /// Nothing of it is kept: it failed before anything came (or was dropped for room
    /// as it ended).
    NotKept,
}

/// An album or playlist (or a playlist's first page) that came in.
#[derive(Debug, PartialEq)]
pub enum Arrival {
    /// More pages follow.
    More,
    Done(Done),
}

/// A playlist's next page, as taken.
pub struct Page {
    /// The songs left after the edits made here: they go to the queue too when it's
    /// filling from this load.
    pub tracks: Vec<Track>,
    /// Each one's playlist entry id (`setVideoId`), as `Collection::set_ids`.
    pub set_ids: Vec<Option<String>>,
    /// They were added to the kept copy (one being replaced takes them when complete).
    pub kept: bool,
    pub done: Option<Done>,
}

#[derive(Default)]
pub struct Lists {
    /// Most recent first.
    opened: Vec<Opened>,
    /// Numbers the loads. Never reset, so an answer from before `clear` can't pass for a new one.
    loads: u64,
    /// The loads under way: only their answers are taken.
    running: HashMap<String, ListLoad>,
    /// Likes and playlist removals made here lately. YouTube Music goes on listing the
    /// old state for a while after it takes an edit, so lists that arrive are corrected with these.
    pub edits: RecentEdits,
}

impl Lists {
    pub fn get(&self, id: &str) -> Option<&Opened> {
        self.opened.iter().find(|o| o.c.id == id)
    }

    pub fn collection_mut(&mut self, id: &str) -> Option<&mut Collection> {
        self.opened.iter_mut().find(|o| o.c.id == id).map(|o| &mut o.c)
    }

    /// A load of it is under way.
    pub fn loading(&self, id: &str) -> bool {
        self.running.contains_key(id)
    }

    /// More of the kept copy is still coming in, page by page.
    pub fn receiving(&self, id: &str) -> bool {
        self.running.get(id).is_some_and(|l| self.get(id).is_some_and(|o| o.load == l.load))
    }

    /// Opening its page: it's the most recent.
    pub fn move_to_front(&mut self, id: &str) {
        if let Some(i) = self.opened.iter().position(|o| o.c.id == id) {
            let o = self.opened.remove(i);
            self.opened.insert(0, o);
        }
    }

    /// Load an album or playlist, unless a load of it is under way. `changed`: if one is,
    /// it's loaded once more afterwards.
    pub fn load(&mut self, id: &str, album: bool, changed: bool) -> Option<Start> {
        if let Some(l) = self.running.get_mut(id) {
            l.stale |= changed;
            log::debug!("list {id}: load {} under way, stale={}", l.load, l.stale);
            return None;
        }
        self.loads += 1;
        let load = self.loads;
        log::debug!("list {id}: load {load} (kept copy: {}, changed: {changed})", self.get(id).is_some());
        self.running.insert(id.to_owned(), ListLoad { load, album, stale: false });
        Some(Start { id: id.to_owned(), load, album, stream: !album && self.get(id).is_none() })
    }

    /// Opening an album or playlist page: loaded unless a copy from the last few minutes is kept.
    pub fn visit(&mut self, id: &str, album: bool, now: Instant) -> Option<Start> {
        match self.get(id).map(|o| now.saturating_duration_since(o.at)) {
            Some(age) if age <= REFRESH_EVERY => {
                log::debug!("list {id}: kept copy is {age:?} old, not reloading");
                None
            }
            _ => self.load(id, album, false),
        }
    }

    /// An album or playlist (or a playlist's first page) came in; `keep`: the lists not to
    /// drop for room (the page on screen, what's playing). Only the load under way counts:
    /// one from before a sign-in change or a deletion is dropped (`None`).
    pub fn arrived(&mut self, load: u64, mut c: Collection, more: bool, keep: &[&str]) -> Option<Arrival> {
        if self.running.get(&c.id).is_none_or(|l| l.load != load) {
            return None;
        }
        let sent = c.tracks.len();
        self.edits.correct_collection(&mut c);
        let id = c.id.clone();
        log::debug!("list {id}: load {load} in, {sent} songs sent, {} after local edits, more={more}", c.tracks.len());
        let at = Instant::now();
        match self.opened.iter_mut().find(|o| o.c.id == id) {
            Some(o) => *o = Opened { c, load, at, complete: !more },
            None => self.opened.insert(0, Opened { c, load, at, complete: !more }),
        }
        self.trim(keep);
        if more {
            return Some(Arrival::More);
        }
        self.done(&id, keep).map(Arrival::Done)
    }

    /// A playlist's next page: onto the kept copy when it's from that load. An empty last
    /// one also ends a load that failed. `None` when it isn't from the load under way.
    pub fn page(&mut self, id: &str, load: u64, tracks: Vec<Track>, set_ids: Vec<Option<String>>, more: bool, keep: &[&str]) -> Option<Page> {
        if self.running.get(id).is_none_or(|l| l.load != load) {
            return None;
        }
        self.edits.prune();
        let sent = tracks.len();
        let edits = &self.edits;
        let (mut tracks, mut set_ids): (Vec<Track>, Vec<Option<String>>) = tracks.into_iter().zip(set_ids).filter(|(t, set)| edits.keeps(id, t, set.as_deref())).unzip();
        let kept = match self.opened.iter_mut().find(|o| o.c.id == id && o.load == load) {
            Some(o) => {
                // Liked Music has each song once; one liked here meanwhile is at its top already.
                if id == LIKED_MUSIC {
                    (tracks, set_ids) = tracks.into_iter().zip(set_ids).filter(|(t, _)| !o.c.tracks.iter().any(|x| x.id == t.id)).unzip();
                }
                o.c.tracks.extend(tracks.iter().cloned());
                o.c.set_ids.extend(set_ids.iter().cloned());
                o.complete = !more;
                log::debug!("list {id}: load {load} page, {sent} sent, {} added, {} total, more={more}", tracks.len(), o.c.tracks.len());
                true
            }
            None => {
                log::debug!("list {id}: load {load} page of {sent} for no kept copy (replaced when complete)");
                false
            }
        };
        let done = if more { None } else { self.done(id, keep) };
        Some(Page { tracks, set_ids, kept, done })
    }

    /// A load ended: load it again if it changed meanwhile.
    fn done(&mut self, id: &str, keep: &[&str]) -> Option<Done> {
        let l = self.running.remove(id)?;
        self.trim(keep);
        Some(match (self.get(id).is_some(), l.stale) {
            (false, _) => Done::NotKept,
            (true, true) => Done::Reload(self.load(id, l.album, false)?),
            (true, false) => Done::Kept,
        })
    }

    /// Drop the oldest kept albums and playlists beyond `KEEP_OPENED`, but not those in
    /// `keep`, one loading or Liked Music.
    fn trim(&mut self, keep: &[&str]) {
        let mut i = self.opened.len();
        while self.opened.len() > KEEP_OPENED && i > 0 {
            i -= 1;
            let id = self.opened[i].c.id.as_str();
            if !keep.contains(&id) && id != LIKED_MUSIC && !self.running.contains_key(id) {
                self.opened.remove(i);
            }
        }
    }

    /// Rows taken out of `list` here that stay after all (an Undo, before YouTube Music
    /// was told): loads list them again, and the kept copy has them back below the entry
    /// each was below, or failing that where it was.
    pub fn put_back(&mut self, list: &str, rows: Vec<Taken>) {
        if let Some(gone) = self.edits.removals.get_mut(list) {
            for t in &rows {
                if let Some(s) = &t.set_id {
                    gone.set_ids.remove(s);
                    gone.videos_of.remove(s);
                }
                gone.video_ids.remove(&t.track.id);
            }
            if gone.set_ids.is_empty() && gone.video_ids.is_empty() {
                self.edits.removals.remove(list);
            }
        }
        let Some(c) = self.collection_mut(list) else { return };
        // How many rows of each song the undo brings back (entries and none both): a
        // row without its entry can't be told from a load's copy of the same row, so
        // the count is what says the song is fully back.
        let mut back: HashMap<String, usize> = HashMap::new();
        for t in &rows {
            *back.entry(t.track.id.clone()).or_default() += 1;
        }
        // Entries first: an entry-backed row comes back by its entry, then the
        // entry-less copies fill only the count still missing. A load can list an
        // entry-less row while its entry-backed twin is still hidden; without this
        // order that row would be added again, then the entry restored later, giving
        // three copies of a song taken out twice.
        let mut rows = rows;
        rows.sort_by_key(|t| match (t.is_row(), t.set_id.is_some()) {
            (true, true) => 0,
            (true, false) => 1,
            _ => 2,
        });
        for t in rows {
            if t.is_row() {
                if t.set_id.is_some() {
                    // Already back, from a load since: by its entry.
                    if c.tracks.iter().zip(&c.set_ids).any(|(_, s)| *s == t.set_id) {
                        continue;
                    }
                } else {
                    // A row without its entry is back once as many rows of its song are
                    // in as were taken out — so a song listed twice comes back twice,
                    // and once a load has listed it twice again, neither again.
                    let want = back.get(&t.track.id).copied().unwrap_or(0);
                    if c.tracks.iter().filter(|x| x.id == t.track.id).count() >= want {
                        continue;
                    }
                }
            } else if c.tracks.iter().any(|x| x.id == t.track.id) {
                // The song-only fallback is back when the song is.
                continue;
            }
            let i = t.below.as_ref().and_then(|b| c.set_ids.iter().position(|s| s.as_ref() == Some(b))).map_or(t.at, |i| i + 1).min(c.tracks.len());
            c.tracks.insert(i, t.track);
            c.set_ids.insert(i.min(c.set_ids.len()), t.set_id);
            c.count = c.count.map(|n| n + 1);
        }
    }

    /// Likes about to be taken away here: their rows in Liked Music as kept, and their
    /// edits, to put back with an Undo.
    pub fn unliking(&self, tracks: &[Track]) -> Unliked {
        let rows = self.get(LIKED_MUSIC).map_or_else(Vec::new, |o| {
            let mut at: Vec<usize> = tracks.iter().filter_map(|t| o.c.tracks.iter().position(|x| x.id == t.id)).collect();
            at.sort_unstable();
            taken(&o.c, &at)
        });
        Unliked { rows, was: tracks.iter().map(|t| (t.id.clone(), self.edits.likes.get(&t.id).cloned())).collect() }
    }

    /// Likes taken away here that stay after all (an Undo, before YouTube Music was told):
    /// their edits as they were (a like made here a moment before stays one), and their
    /// rows back in Liked Music as kept.
    pub fn unlike_undone(&mut self, u: Unliked) {
        for (id, was) in u.was {
            match was {
                Some(e) => self.edits.likes.insert(id, e),
                None => self.edits.likes.remove(&id),
            };
        }
        self.put_back(LIKED_MUSIC, u.rows);
    }

    /// Likes made here show at once in Liked Music as kept. (A whole reload asked for just
    /// before can still come back without them.)
    pub fn set_liked(&mut self, tracks: &[Track], like: bool) {
        for t in tracks {
            self.edits.like(&t.id, like, Some(t.clone()));
        }
        let Some(c) = self.collection_mut(LIKED_MUSIC) else { return };
        for t in tracks.iter().rev() {
            match (like, c.tracks.iter().position(|x| x.id == t.id)) {
                (true, None) => {
                    c.tracks.insert(0, t.clone());
                    c.set_ids.insert(0, None);
                    c.count = c.count.map(|n| n + 1);
                }
                (false, Some(i)) => c.remove_rows(&[i]),
                _ => {}
            }
        }
    }

    /// Kept, or loading.
    pub fn known(&self, id: &str) -> bool {
        self.get(id).is_some() || self.loading(id)
    }

    /// A deleted playlist: its copy and its load go.
    pub fn forget(&mut self, id: &str) {
        self.opened.retain(|o| o.c.id != id);
        self.running.remove(id);
    }

    /// Another account: everything goes but the edits.
    pub fn clear(&mut self) {
        self.opened.clear();
        self.running.clear();
    }

    /// Adjust YouTube Music's "which playlists have this song" answer with removals
    /// made here lately, so reopening Add to playlist reflects them right away.
    pub fn correct_playlists_with(&mut self, video_id: &str, ids: &mut HashSet<String>) {
        self.edits.prune();
        for (playlist, r) in &self.edits.removals {
            if r.video_ids.contains(video_id) {
                // If the playlist is loaded whole and still holds another copy, keep it ticked.
                let still_present = self.get(playlist).is_some_and(|o| o.complete && o.c.tracks.iter().any(|t| t.id == video_id));
                if !still_present {
                    ids.remove(playlist);
                }
            }
        }
    }
}

/// How long YouTube Music may go on listing the old state after taking an edit.
const EDIT_LAG: Duration = Duration::from_secs(180);
/// How long a removal counts while YouTube Music hasn't answered (one it refused shows only
/// as an error), and likes, which a few hundred at a time take a while.
const REMOVAL_UNANSWERED: Duration = Duration::from_secs(60);
const LIKE_UNANSWERED: Duration = Duration::from_secs(600);

#[derive(Default)]
pub struct RecentEdits {
    /// Song: liked or not, the song when known (to put back a like the list lacks yet), and when.
    likes: HashMap<String, LikeEdit>,
    /// Playlist: the entries (`setVideoId`s) and songs (`videoId`s) taken out of it, and when.
    removals: HashMap<String, RemovalEdits>,
}

struct RemovalEdits {
    set_ids: HashSet<String>,
    video_ids: HashSet<String>,
    /// Each entry's video, so a refused entry can give up its song's membership
    /// suppression without one still pending for another copy of the song.
    videos_of: HashMap<String, String>,
    age: EditAge,
}

type LikeEdit = (bool, Option<Track>, EditAge);

#[derive(Clone, Copy)]
struct EditAge {
    made: Instant,
    confirmed: Option<Instant>,
}

impl EditAge {
    fn new() -> Self {
        Self { made: Instant::now(), confirmed: None }
    }

    fn live(&self, unanswered: Duration) -> bool {
        match self.confirmed {
            Some(t) => t.elapsed() < EDIT_LAG,
            None => self.made.elapsed() < unanswered,
        }
    }
}

impl RecentEdits {
    fn like(&mut self, id: &str, like: bool, track: Option<Track>) {
        self.likes.insert(id.to_owned(), (like, track, EditAge::new()));
    }

    pub fn confirm_likes(&mut self, done: &[String], refused: &[String]) {
        for id in done {
            if let Some((_, _, age)) = self.likes.get_mut(id) {
                age.confirmed = Some(Instant::now());
            }
        }
        for id in refused {
            self.likes.remove(id);
        }
    }

    /// YouTube Music refused to take this batch out of this playlist (`set_ids`: its
    /// entries, `video_ids`: its songs, entries and entry-less both): what it lists of
    /// them stands, and their "which playlists have this song" suppression goes too — a
    /// playlist not kept as a complete copy would otherwise stay unticked, though the
    /// song is still in it. A song another pending entry of ours still names (another
    /// copy of it, removed apart from this batch) keeps that suppression. Removals
    /// pending or taken keep their hiding here.
    pub fn removal_failed(&mut self, playlist: &str, set_ids: &[String], video_ids: &[String]) {
        if let Some(r) = self.removals.get_mut(playlist) {
            r.set_ids.retain(|s| !set_ids.contains(s));
            for s in set_ids {
                if let Some(v) = r.videos_of.remove(s)
                    && !r.videos_of.values().any(|other| *other == v)
                {
                    r.video_ids.remove(&v);
                }
            }
            for v in video_ids {
                if !r.videos_of.values().any(|other| *other == *v) {
                    r.video_ids.remove(v);
                }
            }
            if r.set_ids.is_empty() && r.video_ids.is_empty() {
                self.removals.remove(playlist);
            }
        }
    }

    /// `(videoId, setVideoId)` entries taken out of a playlist. A song taken out by the
    /// song (no setVideoId) has no row to hide, but its videoId still adjusts "which
    /// playlists have this song".
    pub fn remove(&mut self, playlist: &str, items: &[(String, String)]) {
        let r = self.removals.entry(playlist.to_owned()).or_insert_with(|| RemovalEdits {
            set_ids: HashSet::new(),
            video_ids: HashSet::new(),
            videos_of: HashMap::new(),
            age: EditAge::new(),
        });
        for (v, s) in items {
            if !s.is_empty() {
                r.set_ids.insert(s.clone());
                r.videos_of.insert(s.clone(), v.clone());
            }
            r.video_ids.insert(v.clone());
        }
        r.age = EditAge::new();
    }

    pub fn confirm_removal(&mut self, playlist: &str) {
        if let Some(r) = self.removals.get_mut(playlist) {
            r.age.confirmed = Some(Instant::now());
        }
    }

    fn prune(&mut self) {
        self.likes.retain(|_, (_, _, age)| age.live(LIKE_UNANSWERED));
        self.removals.retain(|_, r| r.age.live(REMOVAL_UNANSWERED));
    }

    /// Whether a song row YouTube Music sent still stands: not taken out of that
    /// playlist, nor unliked when it's Liked Music.
    fn keeps(&self, list: &str, t: &Track, set_id: Option<&str>) -> bool {
        let unliked = list == LIKED_MUSIC && self.likes.get(&t.id).is_some_and(|(like, _, _)| !*like);
        let taken = set_id.is_some_and(|s| self.removals.get(list).is_some_and(|r| r.set_ids.contains(s)));
        !unliked && !taken
    }

    /// A list as YouTube Music sent it, with the edits made here since; Liked Music also
    /// gets the songs liked here that it doesn't list yet, at the top.
    fn correct_collection(&mut self, c: &mut Collection) {
        self.prune();
        log::debug!(
            "edits: {} likes, {} unlikes, {} removals for {} pending",
            self.likes.values().filter(|(l, _, _)| *l).count(),
            self.likes.values().filter(|(l, _, _)| !*l).count(),
            self.removals.get(&c.id).map_or(0, |r| r.set_ids.len()),
            c.id
        );
        let keep: Vec<bool> = c.tracks.iter().enumerate().map(|(i, t)| self.keeps(&c.id, t, c.set_ids.get(i).and_then(Option::as_deref))).collect();
        let dropped: Vec<usize> = keep.iter().enumerate().filter(|(_, k)| !**k).map(|(i, _)| i).collect();
        c.remove_rows(&dropped);
        if c.id == LIKED_MUSIC {
            for (id, (like, track, _)) in &self.likes {
                if let (true, Some(t)) = (*like, track)
                    && !c.tracks.iter().any(|x| &x.id == id)
                {
                    c.tracks.insert(0, t.clone());
                    c.set_ids.insert(0, None);
                    c.count = c.count.map(|n| n + 1);
                }
            }
        }
    }
}

/// How many times a sorted playlist loads again for its new order, after the load right
/// after YouTube Music took it; each waits [`SORT_WAIT`] longer than the last.
const SORT_TRIES: u32 = 4;
const SORT_WAIT: f64 = 2.0;

/// One of YouTube Music's sorts asked of your own playlist, until the playlist loads in
/// that order. Its answer comes before its reads have caught up: a load right after it
/// can still bring the old order (with the old one ticked), so it loads again a little
/// later, a few times at most.
pub struct SortWait {
    /// What was sent: the order that's ticked once it's in.
    actions: serde_json::Value,
    /// YouTube Music took it; the loads from then on are looked at.
    taken: bool,
    /// Loads asked for since, after the first.
    tries: u32,
    /// When to load it again; `None` while a load is awaited.
    due: Option<f64>,
}

impl SortWait {
    pub fn new(actions: serde_json::Value) -> Self {
        Self { actions, taken: false, tries: 0, due: None }
    }

    /// YouTube Music took the sort; the playlist is loading again.
    pub fn taken(&mut self) {
        self.taken = true;
    }

    /// The playlist's first page came in, with its sorts: true when it's in the order
    /// asked for, or when it's been tried enough (it stays as YouTube Music lists it).
    /// Otherwise it's to load again at [`Self::due`].
    pub fn arrived(&mut self, sorts: &[PlaylistSort], now: f64) -> bool {
        if !self.taken {
            return false;
        }
        if sorts.iter().any(|s| s.on && s.actions == self.actions) {
            return true;
        }
        // Another load meanwhile (going back to it) leaves the one waiting as it was.
        if self.due.is_some() {
            return false;
        }
        if self.tries >= SORT_TRIES {
            return true;
        }
        self.tries += 1;
        self.due = Some(now + SORT_WAIT * self.tries as f64);
        false
    }

    /// Taken, and a load of it is awaited, not waiting to load again.
    pub fn awaiting(&self) -> bool {
        self.taken && self.due.is_none()
    }

    /// When it's to load again, if it's waiting to.
    pub fn due(&self) -> Option<f64> {
        self.due
    }

    /// It's time (`now`) to load it again: true once, and it awaits that load.
    pub fn take_due(&mut self, now: f64) -> bool {
        let ready = self.due.is_some_and(|d| now >= d);
        if ready {
            self.due = None;
        }
        ready
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use super::{Arrival, Collection, Done, LIBRARY_SONGS, LIKED_MUSIC, Lists, PlaylistSort, RecentEdits, SORT_TRIES, SortWait, Start, Taken, Track, rows_of, take_song, taken};

    fn track(id: &str) -> Track {
        Track { id: id.into(), title: id.into(), artists: vec![], album: None, duration: None, thumbs: vec![], track_nr: None, plays: None, ..Default::default() }
    }

    fn collection(id: &str, songs: &[&str]) -> Collection {
        Collection {
            id: id.into(),
            is_album: false,
            save_id: None,
            title: String::new(),
            subtitle: String::new(),
            artists: vec![],
            description: None,
            thumbs: vec![],
            tracks: songs.iter().map(|s| track(s)).collect(),
            set_ids: songs.iter().map(|s| Some(format!("set-{s}"))).collect(),
            count: Some(songs.len() as u64),
            owned: true,
            sorts: Vec::new(),
            suggestions_token: None,
        }
    }

    fn songs(lists: &Lists, id: &str) -> Vec<String> {
        lists.get(id).map(|o| o.c.tracks.iter().map(|t| t.id.clone()).collect()).unwrap_or_default()
    }

    fn start(lists: &mut Lists, id: &str) -> u64 {
        lists.load(id, false, false).unwrap().load
    }

    pub(crate) fn ids(lists: &Lists, id: &str) -> Vec<String> {
        lists.get(id).unwrap().c.tracks.iter().map(|t| t.id.clone()).collect()
    }

    /// Library › Songs as kept, with what YouTube Music lists in it: songs, no entry ids.
    pub(crate) fn library_songs(songs: &[&str]) -> Lists {
        let mut c = collection(LIBRARY_SONGS, songs);
        c.set_ids = vec![None; songs.len()];
        let mut lists = Lists::default();
        let load = start(&mut lists, LIBRARY_SONGS);
        lists.arrived(load, c, false, &[]);
        lists
    }

    /// A load of Library › Songs coming in, with the songs being removed left out as the
    /// app leaves them out (`App::hide_removing_songs`).
    fn library_reload(lists: &mut Lists, songs: &[&str]) {
        let mut c = collection(LIBRARY_SONGS, songs);
        c.set_ids = vec![None; songs.len()];
        let load = start(lists, LIBRARY_SONGS);
        lists.arrived(load, c, false, &[]);
        let c = lists.collection_mut(LIBRARY_SONGS).unwrap();
        let rows = rows_of(&c.tracks, crate::ui::saved::removing_song);
        c.remove_rows(&rows);
    }

    #[test]
    fn a_song_removed_from_the_library_leaves_at_once_and_its_undo_puts_it_back_once() {
        let mut lists = library_songs(&["a", "libgone01", "b"]);
        let gone = take_song(lists.collection_mut(LIBRARY_SONGS).unwrap(), "libgone01");
        assert_eq!(gone.len(), 1);
        assert_eq!(ids(&lists, LIBRARY_SONGS), ["a", "b"]);
        assert_eq!(lists.get(LIBRARY_SONGS).unwrap().c.count, Some(2));
        // Undo: back where it was, once, and counted again.
        lists.put_back(LIBRARY_SONGS, gone);
        assert_eq!(ids(&lists, LIBRARY_SONGS), ["a", "libgone01", "b"]);
        assert_eq!(lists.get(LIBRARY_SONGS).unwrap().c.count, Some(3));
        // A song not in the list takes nothing out.
        assert!(take_song(lists.collection_mut(LIBRARY_SONGS).unwrap(), "elsewhere").is_empty());
        assert_eq!(ids(&lists, LIBRARY_SONGS).len(), 3);
    }

    #[test]
    fn a_library_reload_leaves_out_a_song_being_removed_until_its_removal_is_answered() {
        let mut lists = library_songs(&["a", "libreload01", "b"]);
        let gone = take_song(lists.collection_mut(LIBRARY_SONGS).unwrap(), "libreload01");
        crate::ui::saved::set_removing_song("libreload01", true);
        // A load from before YouTube Music took it, while the Undo shows (or after).
        library_reload(&mut lists, &["a", "libreload01", "b"]);
        assert_eq!(ids(&lists, LIBRARY_SONGS), ["a", "b"]);
        // Undo: it's back once, where it was.
        crate::ui::saved::set_removing_song("libreload01", false);
        lists.put_back(LIBRARY_SONGS, gone);
        assert_eq!(ids(&lists, LIBRARY_SONGS), ["a", "libreload01", "b"]);
    }

    #[test]
    fn a_failed_library_removal_brings_the_song_back_with_the_reload() {
        let mut lists = library_songs(&["a", "libfail01"]);
        take_song(lists.collection_mut(LIBRARY_SONGS).unwrap(), "libfail01");
        crate::ui::saved::set_removing_song("libfail01", true);
        assert_eq!(crate::ui::saved::song("libfail01"), Some(false));
        // YouTube Music refused it: no longer being removed, and the reload lists it.
        crate::ui::saved::set_removing_song("libfail01", false);
        assert_eq!(crate::ui::saved::song("libfail01"), crate::ytm::in_library("libfail01"));
        library_reload(&mut lists, &["a", "libfail01"]);
        assert_eq!(ids(&lists, LIBRARY_SONGS), ["a", "libfail01"]);
    }

    /// A playlist loaded whole.
    fn load_whole(lists: &mut Lists, id: &str, songs: &[&str], keep: &[&str]) {
        let s = lists.load(id, false, false).unwrap();
        assert_eq!(lists.arrived(s.load, collection(id, songs), false, keep), Some(Arrival::Done(Done::Kept)));
    }

    fn page_of(songs: &[&str]) -> (Vec<Track>, Vec<Option<String>>) {
        (songs.iter().map(|s| track(s)).collect(), songs.iter().map(|s| Some(format!("set-{s}"))).collect())
    }

    /// Rows taken out of a kept playlist the way a removal does, kept to put back.
    fn take(lists: &mut Lists, id: &str, rows: &[usize]) -> Vec<super::Taken> {
        let c = lists.collection_mut(id).unwrap();
        let gone = taken(c, rows);
        c.remove_rows(rows);
        lists.edits.remove(id, &pairs(&gone));
        gone
    }

    /// Rows taken out, as the removal request states them (`videoId`, `setVideoId`).
    fn pairs(gone: &[super::Taken]) -> Vec<(String, String)> {
        gone.iter().map(|t| (t.track.id.clone(), t.set_id.clone().unwrap_or_default())).collect()
    }

    #[test]
    fn rows_put_back_go_where_they_were_and_loads_list_them_again() {
        let mut lists = Lists::default();
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, collection("PL1", &["a", "b", "c", "d", "e"]), false, &[]).unwrap();
        // Next to each other, and the last.
        let gone = take(&mut lists, "PL1", &[1, 2, 4]);
        assert_eq!(songs(&lists, "PL1"), ["a", "d"]);
        // A reload meanwhile, with a song added elsewhere at the top: the taken stay out.
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, collection("PL1", &["x", "a", "b", "c", "d", "e"]), false, &[]).unwrap();
        assert_eq!(songs(&lists, "PL1"), ["x", "a", "d"]);
        lists.put_back("PL1", gone);
        assert_eq!(songs(&lists, "PL1"), ["x", "a", "b", "c", "d", "e"]);
        assert_eq!(lists.get("PL1").unwrap().c.count, Some(6));
        // And loads no longer leave them out.
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, collection("PL1", &["a", "b", "c", "d", "e"]), false, &[]).unwrap();
        assert_eq!(songs(&lists, "PL1"), ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn rows_already_back_arent_put_back_twice() {
        let mut lists = Lists::default();
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, collection("PL1", &["a", "b"]), false, &[]).unwrap();
        let gone = take(&mut lists, "PL1", &[0]);
        lists.collection_mut("PL1").unwrap().tracks.insert(0, track("a"));
        lists.collection_mut("PL1").unwrap().set_ids.insert(0, Some("set-a".into()));
        lists.put_back("PL1", gone);
        assert_eq!(songs(&lists, "PL1"), ["a", "b"]);
    }

    #[test]
    fn duplicate_rows_without_entries_each_come_back() {
        let mut lists = Lists::default();
        let load = lists.load("PL1", false, false).unwrap().load;
        let mut c = collection("PL1", &["a", "b", "a"]);
        // The rows carry no entry ids, as a streaming copy's do even once it's in.
        c.set_ids = vec![None, Some("set-b".into()), None];
        lists.arrived(load, c, false, &[]).unwrap();
        // The way an untick takes the song: every row of it.
        let c = lists.collection_mut("PL1").unwrap();
        let rows: Vec<usize> = (0..c.tracks.len()).filter(|&i| c.tracks[i].id == "a").collect();
        let gone = taken(c, &rows);
        c.remove_rows(&rows);
        lists.edits.remove("PL1", &pairs(&gone));
        assert_eq!(songs(&lists, "PL1"), ["b"]);
        lists.put_back("PL1", gone);
        assert_eq!(songs(&lists, "PL1"), ["a", "b", "a"]);
        assert_eq!(lists.get("PL1").unwrap().c.count, Some(3));
    }

    #[test]
    fn rows_a_load_brought_back_arent_put_back_again() {
        let mut lists = Lists::default();
        let load = lists.load("PL1", false, false).unwrap().load;
        let twice = |ids: &[&str]| {
            let mut c = collection("PL1", ids);
            // The twice-listed song's rows have no entries, as a streaming copy's do.
            c.set_ids = ids.iter().map(|s| (s != &"a").then(|| format!("set-{s}"))).collect();
            c
        };
        lists.arrived(load, twice(&["a", "b", "a"]), false, &[]).unwrap();
        let c = lists.collection_mut("PL1").unwrap();
        let rows: Vec<usize> = (0..c.tracks.len()).filter(|&i| c.tracks[i].id == "a").collect();
        let gone = taken(c, &rows);
        c.remove_rows(&rows);
        lists.edits.remove("PL1", &pairs(&gone));
        // A load within the Undo's window lists the song's rows again.
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, twice(&["a", "b", "a"]), false, &[]).unwrap();
        lists.put_back("PL1", gone);
        assert_eq!(songs(&lists, "PL1"), ["a", "b", "a"]);
        assert_eq!(lists.get("PL1").unwrap().c.count, Some(3));
    }

    #[test]
    fn a_row_without_an_entry_back_from_a_load_leaves_the_missing_one() {
        let mut lists = Lists::default();
        let load = lists.load("PL1", false, false).unwrap().load;
        let mut c = collection("PL1", &["a", "b", "a"]);
        c.set_ids = vec![None, Some("set-b".into()), None];
        lists.arrived(load, c, false, &[]).unwrap();
        let c = lists.collection_mut("PL1").unwrap();
        let rows: Vec<usize> = (0..c.tracks.len()).filter(|&i| c.tracks[i].id == "a").collect();
        let gone = taken(c, &rows);
        c.remove_rows(&rows);
        // A load within the Undo's window listed only one of the two rows again.
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, collection("PL1", &["a", "b"]), false, &[]).unwrap();
        lists.put_back("PL1", gone);
        // The song's second row comes back: two again, not three.
        assert_eq!(songs(&lists, "PL1"), ["a", "a", "b"]);
        assert_eq!(lists.get("PL1").unwrap().c.count, Some(3));
    }

    #[test]
    fn entry_backed_rows_return_before_entryless_duplicates() {
        let mut lists = Lists::default();
        let load = lists.load("PL1", false, false).unwrap().load;
        // Two copies of a: one with its entry, one without.
        let mut c = collection("PL1", &["a", "a", "b"]);
        c.set_ids = vec![None, Some("set-a".into()), Some("set-b".into())];
        lists.arrived(load, c, false, &[]).unwrap();
        let c = lists.collection_mut("PL1").unwrap();
        let rows: Vec<usize> = (0..c.tracks.len()).filter(|&i| c.tracks[i].id == "a").collect();
        let gone = taken(c, &rows);
        c.remove_rows(&rows);
        lists.edits.remove("PL1", &pairs(&gone));
        // A reload lists the entry-less row while set-a is still hidden.
        let mut from_server = collection("PL1", &["a", "a", "b"]);
        from_server.set_ids = vec![None, Some("set-a".into()), Some("set-b".into())];
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, from_server, false, &[]).unwrap();
        assert_eq!(songs(&lists, "PL1"), ["a", "b"]);
        lists.put_back("PL1", gone);
        // Two copies again, not three: the entry-backed row is restored and the
        // entry-less one is not added again.
        assert_eq!(songs(&lists, "PL1"), ["a", "a", "b"]);
        assert_eq!(lists.get("PL1").unwrap().c.set_ids.iter().filter(|s| s.as_deref() == Some("set-a")).count(), 1);
        assert_eq!(lists.get("PL1").unwrap().c.count, Some(3));
    }

    #[test]
    fn a_refused_removal_gives_up_only_its_own_hiding() {
        let mut lists = Lists::default();
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, collection("PL1", &["a", "b", "c"]), false, &[]).unwrap();
        // Two removals asked: b's still out when a's is refused.
        lists.edits.remove("PL1", &[("a".to_owned(), "set-a".to_owned()), ("b".to_owned(), "set-b".to_owned())]);
        lists.edits.removal_failed("PL1", &["set-a".to_owned()], &["a".to_owned()]);
        // A load lists a again, and keeps b hidden.
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, collection("PL1", &["a", "b", "c"]), false, &[]).unwrap();
        assert_eq!(songs(&lists, "PL1"), ["a", "c"]);
        // The refused removal no longer unticks the song — a playlist not kept as a
        // complete copy would stay unticked otherwise, though the song is still in it.
        // A removal still out (PL2's, asked by the song) unticks as before.
        lists.edits.remove("PL2", &[("a".to_owned(), String::new())]);
        let mut ids = HashSet::from(["PL1".to_owned(), "PL2".to_owned()]);
        lists.correct_playlists_with("a", &mut ids);
        assert_eq!(ids, HashSet::from(["PL1".to_owned()]));
    }

    #[test]
    fn an_unlike_undone_leaves_liked_music_as_it_was() {
        let mut lists = Lists::default();
        let load = lists.load(LIKED_MUSIC, false, false).unwrap().load;
        lists.arrived(load, collection(LIKED_MUSIC, &["x", "y", "z"]), false, &[]).unwrap();
        let was = lists.unliking(&[track("y")]);
        lists.set_liked(&[track("y")], false);
        assert_eq!(songs(&lists, LIKED_MUSIC), ["x", "z"]);
        lists.unlike_undone(was);
        assert_eq!(songs(&lists, LIKED_MUSIC), ["x", "y", "z"]);
        // A first page without it doesn't get it at the top: it was never liked here.
        let load = lists.load(LIKED_MUSIC, false, false).unwrap().load;
        lists.arrived(load, collection(LIKED_MUSIC, &["x"]), true, &[]).unwrap();
        assert_eq!(songs(&lists, LIKED_MUSIC), ["x"]);
        // One liked here a moment before stays liked here: a load not listing it yet has it.
        let mut lists = Lists::default();
        let load = lists.load(LIKED_MUSIC, false, false).unwrap().load;
        lists.arrived(load, collection(LIKED_MUSIC, &["x", "y", "z"]), false, &[]).unwrap();
        lists.set_liked(&[track("n")], true);
        let was = lists.unliking(&[track("n")]);
        lists.set_liked(&[track("n")], false);
        lists.unlike_undone(was);
        let load = lists.load(LIKED_MUSIC, false, false).unwrap().load;
        lists.arrived(load, collection(LIKED_MUSIC, &["x", "y", "z"]), false, &[]).unwrap();
        assert_eq!(songs(&lists, LIKED_MUSIC), ["n", "x", "y", "z"]);
    }

    #[test]
    fn only_the_load_under_way_is_taken() {
        let mut lists = Lists::default();
        let s = lists.load("PL1", false, false).unwrap();
        assert_eq!(s, Start { id: "PL1".into(), load: 1, album: false, stream: true });
        // One load at a time.
        assert_eq!(lists.load("PL1", false, false), None);
        // An answer from another load is dropped.
        assert_eq!(lists.arrived(7, collection("PL1", &["a"]), true, &[]), None);
        assert!(lists.get("PL1").is_none());

        assert_eq!(lists.arrived(1, collection("PL1", &["a"]), true, &[]), Some(Arrival::More));
        assert!(lists.receiving("PL1"));
        let (t, set) = page_of(&["b"]);
        assert!(lists.page("PL1", 7, t.clone(), set.clone(), false, &[]).is_none());
        let page = lists.page("PL1", 1, t, set, false, &[]).unwrap();
        assert!(page.kept);
        assert_eq!(page.done, Some(Done::Kept));
        assert_eq!(songs(&lists, "PL1"), ["a", "b"]);
        assert!(!lists.receiving("PL1") && !lists.loading("PL1"));
        // Its last page came: a late one is dropped.
        let (t, set) = page_of(&["c"]);
        assert!(lists.page("PL1", 1, t, set, false, &[]).is_none());
    }

    #[test]
    fn a_change_during_a_load_loads_it_again() {
        let mut lists = Lists::default();
        let s = lists.load("PL1", false, false).unwrap();
        assert_eq!(lists.load("PL1", false, true), None);
        let again = lists.arrived(s.load, collection("PL1", &["a"]), false, &[]).unwrap();
        // Kept now, so the next one comes whole.
        assert_eq!(again, Arrival::Done(Done::Reload(Start { id: "PL1".into(), load: 2, album: false, stream: false })));
        assert!(lists.loading("PL1"));

        // A playlist streaming in that changes, and whose load then fails: what came is
        // kept, and it's loaded again.
        let s = lists.load("PL2", false, false).unwrap();
        lists.arrived(s.load, collection("PL2", &["a"]), true, &[]).unwrap();
        assert_eq!(lists.load("PL2", false, true), None);
        let page = lists.page("PL2", s.load, vec![], vec![], false, &[]).unwrap();
        assert!(matches!(page.done, Some(Done::Reload(Start { stream: false, .. }))));
        assert_eq!(songs(&lists, "PL2"), ["a"]);
    }

    #[test]
    fn a_load_that_fails_before_anything_came() {
        let mut lists = Lists::default();
        let s = lists.load("PL1", false, false).unwrap();
        // The backend ends a failed load with an empty last page.
        let page = lists.page("PL1", s.load, vec![], vec![], false, &[]).unwrap();
        assert!(!page.kept);
        assert_eq!(page.done, Some(Done::NotKept));
        assert!(!lists.known("PL1"));

        // One that fails after its first page keeps that page.
        let s = lists.load("PL3", false, false).unwrap();
        lists.arrived(s.load, collection("PL3", &["a"]), true, &[]).unwrap();
        assert_eq!(lists.page("PL3", s.load, vec![], vec![], false, &[]).unwrap().done, Some(Done::Kept));
        assert_eq!(songs(&lists, "PL3"), ["a"]);
        assert!(!lists.receiving("PL3"));

        // A reload that fails keeps the copy there was.
        load_whole(&mut lists, "PL2", &["a"], &[]);
        let s = lists.load("PL2", false, false).unwrap();
        assert_eq!(lists.page("PL2", s.load, vec![], vec![], false, &[]).unwrap().done, Some(Done::Kept));
        assert_eq!(songs(&lists, "PL2"), ["a"]);
    }

    #[test]
    fn a_kept_copy_is_swapped_when_the_new_one_is_in() {
        let mut lists = Lists::default();
        load_whole(&mut lists, "PL1", &["a", "b"], &[]);
        // A kept playlist reloads whole, not page by page.
        let s = lists.load("PL1", false, false).unwrap();
        assert!(!s.stream);
        assert_eq!(lists.arrived(s.load, collection("PL1", &["x", "a"]), false, &[]), Some(Arrival::Done(Done::Kept)));
        assert_eq!(songs(&lists, "PL1"), ["x", "a"]);

        // Should a page of the new load come anyway, it doesn't go onto the old copy (it's
        // still handed on for the queue).
        let s = lists.load("PL1", false, false).unwrap();
        let (t, set) = page_of(&["y"]);
        let page = lists.page("PL1", s.load, t, set, true, &[]).unwrap();
        assert!(!page.kept);
        assert_eq!(page.tracks.len(), 1);
        assert_eq!(songs(&lists, "PL1"), ["x", "a"]);
        assert!(!lists.receiving("PL1"));
        lists.arrived(s.load, collection("PL1", &["y", "x", "a"]), false, &[]).unwrap();
        assert_eq!(songs(&lists, "PL1"), ["y", "x", "a"]);
    }

    #[test]
    fn pages_leave_out_edits_made_here() {
        let mut lists = Lists::default();
        let s = lists.load(LIKED_MUSIC, false, false).unwrap();
        lists.arrived(s.load, collection(LIKED_MUSIC, &["a"]), true, &[]).unwrap();
        // Liked here while it loads: at the top at once, and not twice when its page comes.
        lists.set_liked(&[track("z")], true);
        lists.set_liked(&[track("u")], false);
        assert_eq!(songs(&lists, LIKED_MUSIC), ["z", "a"]);
        let (t, set) = page_of(&["b", "z", "u"]);
        let page = lists.page(LIKED_MUSIC, s.load, t, set, false, &[]).unwrap();
        assert_eq!(page.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!(songs(&lists, LIKED_MUSIC), ["z", "a", "b"]);

        // An entry taken out of a playlist here stays out of a page still listing it.
        let s = lists.load("PL1", false, false).unwrap();
        lists.edits.remove("PL1", &[("c".to_owned(), "set-c".to_owned())]);
        lists.arrived(s.load, collection("PL1", &["c", "d"]), true, &[]).unwrap();
        let (t, set) = page_of(&["c", "e"]);
        lists.page("PL1", s.load, t, set, false, &[]).unwrap();
        assert_eq!(songs(&lists, "PL1"), ["d", "e"]);
    }

    #[test]
    fn room_is_made_from_the_oldest_but_not_what_is_in_use() {
        let mut lists = Lists::default();
        load_whole(&mut lists, LIKED_MUSIC, &["a"], &[]);
        load_whole(&mut lists, "PL0", &["a"], &[]);
        let loading = lists.load("PL1", false, false).unwrap();
        lists.arrived(loading.load, collection("PL1", &["a"]), true, &[]).unwrap();
        for i in 2..10 {
            load_whole(&mut lists, &format!("PL{i}"), &["a"], &["PL0"]);
        }
        // Kept: Liked Music, the page or song in use (PL0), the one still loading (PL1)
        // and the newest others, eight in all.
        let kept: Vec<&str> = lists.opened.iter().map(|o| o.c.id.as_str()).collect();
        assert_eq!(kept, ["PL9", "PL8", "PL7", "PL6", "PL5", "PL1", "PL0", LIKED_MUSIC]);

    }

    #[test]
    fn a_load_ending_with_no_room_left_is_dropped() {
        let mut lists = Lists::default();
        load_whole(&mut lists, LIKED_MUSIC, &["a"], &[]);
        // Nine playlists streaming in at once: all held while they load, past the limit.
        let keep = ["PL9", "PL8"];
        let starts: Vec<_> = (1..=9).map(|i| lists.load(&format!("PL{i}"), false, false).unwrap()).collect();
        for s in &starts {
            lists.arrived(s.load, collection(&s.id, &["a"]), true, &keep).unwrap();
        }
        assert_eq!(lists.opened.len(), 10);
        // The oldest ends: no longer held, it makes the room, even though it changed meanwhile.
        assert_eq!(lists.load("PL1", false, true), None);
        let page = lists.page("PL1", starts[0].load, vec![], vec![], false, &keep).unwrap();
        assert_eq!(page.done, Some(Done::NotKept));
        assert!(!lists.known("PL1"));
        // What's on screen or playing stays when its load ends, however full it is.
        let page = lists.page("PL8", starts[7].load, vec![], vec![], false, &keep).unwrap();
        assert_eq!(page.done, Some(Done::Kept));
        assert_eq!(lists.opened.len(), 9);
    }

    #[test]
    fn going_back_reloads_only_an_old_copy() {
        let mut lists = Lists::default();
        let now = Instant::now();
        assert!(lists.visit("PL1", false, now).is_some());
        assert_eq!(lists.visit("PL1", false, now), None);
        lists.arrived(1, collection("PL1", &["a"]), false, &[]).unwrap();
        assert_eq!(lists.visit("PL1", false, Instant::now()), None);
        assert!(lists.visit("PL1", false, Instant::now() + Duration::from_secs(6 * 60)).is_some());
    }

    #[test]
    fn another_account_starts_over() {
        let mut lists = Lists::default();
        load_whole(&mut lists, "PL1", &["a"], &[]);
        let s = lists.load("PL2", false, false).unwrap();
        lists.clear();
        assert!(!lists.known("PL1") && !lists.known("PL2"));
        // The old account's answer is dropped, also once the same list loads again.
        let again = lists.load("PL2", false, false).unwrap();
        assert_ne!(again.load, s.load);
        assert_eq!(lists.arrived(s.load, collection("PL2", &["a"]), false, &[]), None);
        // A deleted playlist: its load's answer is dropped too.
        lists.forget("PL2");
        assert_eq!(lists.arrived(again.load, collection("PL2", &["a"]), false, &[]), None);
    }

    #[test]
    fn stale_lists_drop_recent_removals_and_unlikes() {
        let mut edits = RecentEdits::default();
        edits.remove("PL1", &[("b".to_owned(), "set-b".to_owned()), ("c".to_owned(), "set-c".to_owned())]);
        edits.confirm_removal("PL1");
        let mut c = collection("PL1", &["a", "b", "c", "d"]);
        edits.correct_collection(&mut c);
        assert_eq!(c.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a", "d"]);
        assert_eq!(c.set_ids, [Some("set-a".to_owned()), Some("set-d".to_owned())]);
        assert_eq!(c.count, Some(2));
        // Another playlist is left alone.
        let mut other = collection("PL2", &["b"]);
        edits.correct_collection(&mut other);
        assert_eq!(other.tracks.len(), 1);

        edits.like("x", false, None);
        edits.like("y", true, Some(track("y")));
        edits.like("z", false, None);
        edits.confirm_likes(&["x".to_owned(), "y".to_owned()], &["z".to_owned()]);
        let mut lm = collection("LM", &["x", "z", "w"]);
        edits.correct_collection(&mut lm);
        // x unliked; y liked but not listed yet; z's unlike was refused, so it stays.
        assert_eq!(lm.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["y", "z", "w"]);
        assert_eq!(lm.set_ids.len(), 3);
        assert_eq!(lm.count, Some(3));
        assert_eq!(lm.byline(), "3 songs");
        // A later page drops an unliked song too.
        assert!(!edits.keeps("LM", &track("x"), Some("set-x")));
        assert!(edits.keeps("PL9", &track("x"), Some("set-x")));
    }

    fn sorts(on: u64) -> Vec<PlaylistSort> {
        [(0, "Manual"), (3, "Title")]
            .into_iter()
            .map(|(order, name)| PlaylistSort {
                name: name.into(),
                on: order == on,
                manual: order == 0,
                actions: serde_json::json!([{"action": "ACTION_SET_PLAYLIST_VIDEO_ORDER", "playlistVideoOrder": order}]),
            })
            .collect()
    }

    #[test]
    fn a_sorted_playlist_loads_again_until_it_comes_in_that_order() {
        let mut wait = SortWait::new(sorts(3)[1].actions.clone());
        // A load from before YouTube Music took it doesn't count.
        assert!(!wait.arrived(&sorts(0), 0.0));
        assert_eq!(wait.due(), None);
        wait.taken();
        // Right after: still the old order. It loads again in a while, once.
        assert!(!wait.arrived(&sorts(0), 10.0));
        let due = wait.due().unwrap();
        assert!(due > 10.0);
        assert!(!wait.take_due(due - 0.1));
        assert!(wait.take_due(due));
        assert!(!wait.take_due(due + 1.0));
        // Then it's in.
        assert!(wait.arrived(&sorts(3), due + 1.0));
    }

    #[test]
    fn a_sorted_playlist_stops_loading_again_after_a_few_tries() {
        let mut wait = SortWait::new(sorts(3)[1].actions.clone());
        wait.taken();
        let mut now = 0.0;
        let mut waits = Vec::new();
        for _ in 0..SORT_TRIES {
            assert!(!wait.arrived(&sorts(0), now));
            let due = wait.due().unwrap();
            waits.push(due - now);
            assert!(wait.take_due(due));
            now = due;
        }
        assert!(wait.arrived(&sorts(0), now));
        // Each wait is longer than the last.
        assert!(waits.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn manual_order_counts_as_in_once_it_is_ticked() {
        let mut wait = SortWait::new(sorts(0)[0].actions.clone());
        wait.taken();
        assert!(!wait.arrived(&sorts(3), 0.0));
        assert!(wait.take_due(wait.due().unwrap()));
        assert!(wait.arrived(&sorts(0), 5.0));
    }

    #[test]
    fn playlists_with_reflects_recent_removals() {
        let mut lists = Lists::default();
        // A song taken out by the song (no setVideoId) adjusts "which playlists have this
        // song" as surely as an entry does.
        lists.edits.remove("PL2", &[("s1".to_owned(), String::new())]);
        lists.edits.remove("PL3", &[("s1".to_owned(), "set-3".to_owned())]);
        lists.put_back("PL3", vec![Taken { track: track("s1"), set_id: Some("set-3".to_owned()), at: 0, below: None }]);

        let mut ids = HashSet::from(["PL2".to_owned(), "PL3".to_owned()]);
        lists.correct_playlists_with("s1", &mut ids);
        assert_eq!(ids, HashSet::from(["PL3".to_owned()]));
    }

    #[test]
    fn playlists_with_stays_ticked_when_another_copy_remains_in_loaded_playlist() {
        let mut lists = Lists::default();
        let mut c = collection("PL1", &["s1", "s1"]);
        c.set_ids = vec![Some("set-a".to_owned()), Some("set-b".to_owned())];
        let load = lists.load("PL1", false, false).unwrap().load;
        lists.arrived(load, c, false, &[]).unwrap();

        // Remove only the first copy; the second stays in the loaded playlist.
        take(&mut lists, "PL1", &[0]);

        let mut ids = HashSet::from(["PL1".to_owned()]);
        lists.correct_playlists_with("s1", &mut ids);
        assert!(ids.contains("PL1"));

        // Remove the second copy too: now it's unticked.
        take(&mut lists, "PL1", &[0]);
        lists.correct_playlists_with("s1", &mut ids);
        assert!(!ids.contains("PL1"));
    }
}
