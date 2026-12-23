//! The play queue: its songs, the one playing, repeat, and the songs of a playlist
//! still coming in. Only the state: the app starts the songs these pick, prefetches,
//! and asks for radio.

use std::sync::Arc;

use crate::model::{Link, Track};

#[derive(Clone, Copy, PartialEq)]
pub enum Repeat {
    Off,
    All,
    One,
}

/// A playlist's load whose next pages also go to the queue, and whether that queue
/// is shuffled (they're then mixed into what's still to come). `ran_out`: playback
/// reached the end of what had come, and carries on when more does (or the load ends).
#[derive(Clone)]
pub struct QueueFill {
    pub id: String,
    pub load: u64,
    pub shuffled: bool,
    pub ran_out: bool,
}

/// More of a playlist joined the queue.
pub struct Filled {
    /// Playback was waiting for it: go on to the next song.
    pub ran_out: bool,
    /// The song playing was the last one before.
    pub was_at_end: bool,
}

/// A song about to play, with the playlist row it was played from when it has one.
#[derive(Clone)]
pub struct Entry {
    pub track: Track,
    /// The playlist row it was played from, when that's known: Remove from playlist takes
    /// out that row and no other copy of the song.
    pub row: Option<Arc<Row>>,
}

/// One row of a playlist: the playlist, the row's own id (its `setVideoId`), and the song
/// it holds — what keeps a queue place and its row together.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub playlist: String,
    pub set_id: String,
    pub video: String,
}

/// The song list a queue was started from, so a click on the song playing in another
/// list plays it again from there rather than pausing it.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum QueueList {
    Album(String),
    Playlist(String),
    Artist(String),
    History,
    Uploads,
    Downloads,
}

impl QueueList {
    pub fn of(target: &crate::model::Target) -> Option<Self> {
        use crate::model::Target;
        match target {
            Target::Album(id) => Some(Self::Album(id.clone())),
            Target::Playlist(id) => Some(Self::Playlist(id.clone())),
            Target::Artist(id) => Some(Self::Artist(id.clone())),
            Target::Song(_) => None,
        }
    }

    /// The collection source this queue list plays from, if it is one.
    pub fn target(&self) -> Option<crate::model::Target> {
        use crate::model::Target;
        match self {
            Self::Album(id) => Some(Target::Album(id.clone())),
            Self::Playlist(id) => Some(Target::Playlist(id.clone())),
            Self::Artist(id) => Some(Target::Artist(id.clone())),
            _ => None,
        }
    }
}

/// Whether a click on the song playing, in the list `page` shows (`None`: not a list),
/// pauses or resumes it: the queue plays from that list, and the song playing is one of
/// it rather than one that joined after (`elsewhere`). Otherwise it plays again from there.
pub fn pauses_in(page: Option<&QueueList>, queue: Option<&QueueList>, elsewhere: bool) -> bool {
    page.is_none_or(|p| !elsewhere && queue == Some(p))
}

impl From<Track> for Entry {
    fn from(track: Track) -> Self {
        Self { track, row: None }
    }
}

/// The rows picked while selecting songs out of the queue: checkboxes lead them and clicks
/// pick, until Done. Rows are indices, and the queue keeps them on the songs they name as
/// songs join, go and move around them (see [`Queue`]), so a pick never lands on another song.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Picked {
    /// Picking, even with nothing picked yet (the picks can be picked off again).
    pub on: bool,
    /// Picking from the Pick button: every click picks, Double-click to play's too.
    pub mode: bool,
    /// The picked rows.
    pub rows: std::collections::BTreeSet<usize>,
    /// The row the last pick by hand was on: with Shift, a run of rows picks from it.
    pub anchor: Option<usize>,
    /// The row Shift+arrows extend the pick to, from `anchor`.
    pub cursor: Option<usize>,
}

impl Picked {
    /// Start picking, with nothing picked yet.
    pub fn start(&mut self) {
        *self = Self { on: true, mode: true, ..Self::default() };
    }

    /// Pick row `i` alone, as a click does with Double-click to play on.
    pub fn only(&mut self, i: usize) {
        *self = Self { on: true, rows: [i].into(), anchor: Some(i), cursor: Some(i), mode: false };
    }

    /// Do what a click on row `i` picked (`widgets::row_click`).
    pub fn click(&mut self, i: usize, pick: super::widgets::RowPick) {
        match pick {
            super::widgets::RowPick::Only => self.only(i),
            p => self.pick(i, p == super::widgets::RowPick::Range),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Toggle row `i`, or with `range` pick every row from the last one picked by hand to it.
    pub fn pick(&mut self, i: usize, range: bool) {
        self.on = true;
        match self.anchor.filter(|_| range) {
            Some(a) => self.rows.extend(a.min(i)..=a.max(i)),
            None => {
                if !self.rows.remove(&i) {
                    self.rows.insert(i);
                }
                self.anchor = Some(i);
            }
        }
        self.cursor = Some(i);
        // Outside the Select button's mode, unpicking the last row leaves selection mode,
        // matching playlist selection.
        if !self.mode && self.rows.is_empty() {
            self.clear();
        }
    }

    /// Pick every row, or with some picked (all of them), none: outside the Select button's
    /// mode, that's the end of picking, as in a playlist.
    pub fn pick_all(&mut self, n: usize) {
        if self.rows.len() == n {
            self.rows.clear();
        } else {
            self.rows = (0..n).collect();
        }
        self.on = true;
        if !self.mode && self.rows.is_empty() {
            self.clear();
        }
    }
}

impl Entry {
    /// `track` played from row `set_id` of `playlist`, if it has one.
    pub fn listed(track: Track, playlist: &str, set_id: Option<String>) -> Self {
        // An empty one would remove the song by its video id: every copy.
        let row = set_id.filter(|s| !s.is_empty()).map(|set_id| Arc::new(Row { playlist: playlist.to_owned(), set_id, video: track.id.clone() }));
        Self { track, row }
    }
}

pub struct Queue {
    pub tracks: Vec<Track>,
    /// The song playing (or paused, or loading).
    pub index: Option<usize>,
    pub repeat: Repeat,
    /// The queue is a playlist played while its songs were still coming in: the rest
    /// join the queue as they arrive.
    pub fill: Option<QueueFill>,
    /// Explicit songs are hidden: none join, and a queue started with some leaves them out.
    pub hide_explicit: bool,
    /// Shuffle is a toggle: what played up next, in order, before the tail was shuffled.
    /// Set on the first shuffle, and taken back to restore the original order (see
    /// [`Queue::shuffle_toggle`]). Songs queued by hand while it's on stay at the end.
    pub shuffle_original: Option<Vec<Track>>,
    /// Songs added to the queue by hand (play next, add to queue, a radio's picks) rather
    /// than played from the list the queue was started from.
    elsewhere: std::collections::HashSet<String>,
    /// The rows picked while selecting songs out of the queue ([`Picked`]): kept on the songs
    /// they name as songs join, go and move around them, and gone when the order does.
    pub sel: Picked,
    /// Each song's playlist row, one per song, when it was played from one of your own
    /// playlists: Remove from playlist takes out that row and no other copy of the song
    /// (see [`Self::row`]). Songs from elsewhere — the radio, a jam room, a steered
    /// phone — have none.
    rows: Vec<Option<Arc<Row>>>,
}

/// The queue as it was before a removal or a clear, for Undo: it comes back only onto
/// the queue that change left, untouched since.
pub struct Saved {
    tracks: Vec<Track>,
    /// The songs' playlist rows, beside `tracks` as in the queue.
    rows: Vec<Option<Arc<Row>>>,
    elsewhere: std::collections::HashSet<String>,
    index: Option<usize>,
    fill: Option<QueueFill>,
    /// Shuffle as it was: the order the tail goes back to.
    shuffle_original: Option<Vec<Track>>,
    /// What the change left: its songs and the one playing.
    left: (Vec<String>, Option<usize>),
    /// Pages of the playlist it was filling from that came in since (and whether more
    /// were to come): they join it as it comes back.
    pages: Vec<(Vec<Entry>, bool)>,
}

/// How many songs before and after the current one a saved session keeps: liked-songs
/// queues can run to 1000+ songs.
const SAVED_BEFORE: usize = 50;
const SAVED_AFTER: usize = 150;

impl Queue {
    pub fn new(repeat: Repeat) -> Self {
        Self { tracks: Vec::new(), elsewhere: Default::default(), rows: Vec::new(), sel: Default::default(), index: None, repeat, fill: None, hide_explicit: false, shuffle_original: None }
    }

    /// The picks from row `from` on move down one: a song joining at or above them.
    fn picks_inserted(&mut self, from: usize) {
        let shift = |r: usize| if r >= from { r + 1 } else { r };
        self.sel.rows = self.sel.rows.iter().map(|&r| shift(r)).collect();
        self.sel.anchor = self.sel.anchor.map(shift);
        self.sel.cursor = self.sel.cursor.map(shift);
    }

    /// Row `i` goes: it isn't picked any more, and the songs after it move up a row.
    fn picks_removed(&mut self, i: usize) {
        self.sel.rows.remove(&i);
        let shift = |r: usize| if r > i { r - 1 } else { r };
        self.sel.rows = self.sel.rows.iter().map(|&r| shift(r)).collect();
        self.sel.anchor = self.sel.anchor.filter(|&r| r != i).map(shift);
        self.sel.cursor = self.sel.cursor.filter(|&r| r != i).map(shift);
    }

    /// The songs in another order (`move_track`): each pick follows its song, as the one
    /// playing keeps playing wherever it ends up.
    fn picks_moved(&mut self, from: usize, to: usize) {
        let follow = |r: usize| match r {
            _ if r == from => to,
            _ if from < r && to >= r => r - 1,
            _ if from > r && to <= r => r + 1,
            _ => r,
        };
        self.sel.rows = self.sel.rows.iter().map(|&r| follow(r)).collect();
        self.sel.anchor = self.sel.anchor.map(follow);
        self.sel.cursor = self.sel.cursor.map(follow);
    }

    /// The song playing was added by hand, not played from the list the queue was
    /// started from.
    pub fn plays_elsewhere(&self) -> bool {
        self.current().is_some_and(|t| self.elsewhere.contains(&t.id))
    }

    fn note_added(&mut self, id: &str) {
        if !self.tracks.iter().any(|t| t.id == id) {
            self.elsewhere.insert(id.to_owned());
        }
    }

    pub fn current(&self) -> Option<&Track> {
        self.index.and_then(|i| self.tracks.get(i))
    }

    /// `album` for every copy of song `id` that has none (a song played from a card, whose
    /// text doesn't name its album). Whether any took it.
    pub fn name_album(&mut self, id: &str, album: &Link) -> bool {
        let mut named = false;
        for t in self.tracks.iter_mut().filter(|t| t.id == id && t.album.is_none()) {
            t.album = Some(album.clone());
            named = true;
        }
        named
    }

    /// The song playing is the last one.
    pub fn at_end(&self) -> bool {
        self.index.is_some_and(|i| i + 1 >= self.tracks.len())
    }

    /// Play `tracks` from `start`; `fill`: a playlist still coming in, whose other songs
    /// follow. False (and nothing changes) when there are none. With explicit songs hidden
    /// they're left out, and an explicit `start` plays the next song that isn't.
    pub fn replace(&mut self, tracks: Vec<impl Into<Entry>>, mut start: usize, fill: Option<QueueFill>) -> bool {
        let mut entries: Vec<Entry> = tracks.into_iter().map(Into::into).collect();
        if self.hide_explicit {
            start = entries.iter().take(start).filter(|e| !e.track.explicit).count();
            entries.retain(|e| !e.track.explicit);
        }
        if entries.is_empty() {
            return false;
        }
        self.fill = fill;
        self.index = Some(start.min(entries.len() - 1));
        let (tracks, rows): (Vec<Track>, Vec<Option<Arc<Row>>>) = entries.into_iter().map(|e| (e.track, e.row)).unzip();
        self.tracks = tracks;
        self.rows = rows;
        self.shuffle_original = None;
        self.elsewhere.clear();
        self.sel.clear();
        true
    }

    /// `replace`, with shuffle carrying over as repeat does: on, what follows the song
    /// picked is shuffled, as the Shuffle button would (#376).
    pub fn replace_keeping_shuffle(&mut self, tracks: Vec<impl Into<Entry>>, start: usize, fill: Option<QueueFill>) -> bool {
        let shuffled = self.shuffled();
        let played = self.replace(tracks, start, fill);
        if played && shuffled {
            self.shuffle_tail(self.index.unwrap() + 1);
        }
        played
    }

    /// Take up a queue from elsewhere (last session, another device), at `index`, which
    /// the caller has checked is one of `tracks`. `unshuffled`: shuffled, the order to
    /// go back to (see [`Queue::saved_order`]).
    pub fn adopt(&mut self, tracks: Vec<Track>, index: usize, unshuffled: Option<Vec<Track>>) {
        self.rows.clear();
        self.tracks = tracks;
        self.index = Some(index);
        self.fill = None;
        self.shuffle_original = unshuffled;
        self.elsewhere.clear();
        self.sel.clear();
        self.drop_explicit();
    }

    /// The queue becomes `tracks`, songs from elsewhere (a jam room's window, a steered
    /// phone's mirror): none of them was played from a playlist row here.
    pub fn becomes(&mut self, tracks: Vec<Track>) {
        self.rows.clear();
        self.tracks = tracks;
        self.sel.clear();
    }

    /// The queue becomes `tracks` with `rows` (a stashed queue coming back after a jam):
    /// one row per song, or fewer — the rest have none.
    pub fn resumes(&mut self, tracks: Vec<Track>, rows: Vec<Option<Arc<Row>>>) {
        self.tracks = tracks;
        self.rows = rows;
        self.sel.clear();
        self.pad_rows();
    }

    /// Songs from elsewhere (the jam room's) take over from `at`: their rows are none.
    pub fn take_over(&mut self, at: usize, songs: Vec<Track>) {
        self.rows.truncate(at);
        self.tracks.splice(at.., songs);
        // The songs from `at` on are the room's now, in its order: nothing below stays picked.
        self.sel.clear();
        self.pad_rows();
    }

    /// The songs' rows as they stand, to follow them through a change made straight to
    /// `tracks` (a steered phone's Up next edit).
    pub fn rows_snapshot(&self) -> Vec<Option<Arc<Row>>> {
        self.rows.clone()
    }

    /// After a change made straight to `tracks`, put each row of `before` back on its
    /// song, by the video id every row carries; a song that left takes its row with it.
    pub fn rows_followed(&mut self, before: Vec<Option<Arc<Row>>>) {
        // Match each song to the next unused row for its video id, in order: an
        // unchanged edit keeps every row where it was, and duplicate copies never swap.
        let mut left: std::collections::HashMap<String, std::collections::VecDeque<Arc<Row>>> = std::collections::HashMap::new();
        for r in before.into_iter().flatten() {
            left.entry(r.video.clone()).or_default().push_back(r);
        }
        self.rows = self.tracks.iter().map(|t| left.get_mut(&t.id).and_then(|q| q.pop_front())).collect();
    }

    /// The playlist row song `i` was played from, when it's still that song there: Remove
    /// from playlist takes out that row and no other copy of the song.
    pub fn row(&self, i: usize) -> Option<Arc<Row>> {
        let row = self.rows.get(i)?.as_ref()?;
        (self.tracks.get(i).is_some_and(|t| t.id == row.video)).then(|| Arc::clone(row))
    }

    /// The playlist row the song playing was played from, when it's still that song.
    pub fn current_row(&self) -> Option<Arc<Row>> {
        self.row(self.index?)
    }

    /// `rows` stands one per song, songs without one carrying `None` (a queue taken up
    /// from elsewhere starts with none at all).
    fn pad_rows(&mut self) {
        match self.rows.len().cmp(&self.tracks.len()) {
            std::cmp::Ordering::Less => self.rows.resize(self.tracks.len(), None),
            std::cmp::Ordering::Greater => self.rows.truncate(self.tracks.len()),
            std::cmp::Ordering::Equal => {}
        }
    }

    /// With explicit songs hidden, take them out, all but the one playing.
    pub fn drop_explicit(&mut self) {
        if !self.hide_explicit {
            return;
        }
        self.pad_rows();
        let mut i = 0;
        let (cur, mut index) = (self.index, self.index);
        let mut kept: Vec<Option<Arc<Row>>> = Vec::with_capacity(self.rows.len());
        let rows = std::mem::take(&mut self.rows);
        let mut dropped = Vec::new();
        self.tracks.retain(|t| {
            let keep = !t.explicit || Some(i) == cur;
            if keep {
                kept.push(rows.get(i).cloned().flatten());
            } else if cur.is_some_and(|c| i < c) {
                index = index.map(|c| c - 1);
            }
            if !keep {
                dropped.push(i);
            }
            i += 1;
            keep
        });
        self.rows = kept;
        self.index = index;
        // A picked song taken out isn't picked any more, and the picks after it move up.
        // The anchor and cursor move with the dropped rows whether anything is picked or
        // not: an unpicked selection still leaves them pointing somewhere, and a row
        // dropped above that place would otherwise leave them naming the song after it.
        let moves = |r: usize| r - dropped.iter().filter(|&&d| d < r).count();
        self.sel.rows = self.sel.rows.iter().filter(|r| dropped.binary_search(r).is_err()).map(|&r| moves(r)).collect();
        self.sel.anchor = self.sel.anchor.filter(|r| dropped.binary_search(r).is_err()).map(moves);
        self.sel.cursor = self.sel.cursor.filter(|r| dropped.binary_search(r).is_err()).map(moves);
    }

    /// Next, or the end of a song: true when there's a song to play. At the end of a
    /// playlist still coming in, playback waits for its next songs. (Repeating one song
    /// is the caller's: a song's end replays it rather than coming here.)
    pub fn advance(&mut self) -> bool {
        let Some(i) = self.index else { return false };
        if i + 1 < self.tracks.len() {
            self.index = Some(i + 1);
        } else if let Some(fill) = &mut self.fill {
            fill.ran_out = true;
            return false;
        } else if self.repeat == Repeat::All && !self.tracks.is_empty() {
            self.index = Some(0);
        } else {
            return false;
        }
        // An explicit song left to finish when those were hidden goes once it has.
        self.drop_explicit();
        !self.current().is_some_and(|t| self.hide_explicit && t.explicit)
    }

    pub fn hold_at_end(&mut self, repeat_one: bool) {
        if !repeat_one {
            self.advance();
        }
        self.started();
    }

    /// Back to the song before: false at the first.
    pub fn back(&mut self) -> bool {
        match self.index.filter(|&i| i > 0) {
            Some(i) => {
                self.index = Some(i - 1);
                self.drop_explicit();
                true
            }
            None => false,
        }
    }

    /// `advance`, past the songs in `hidden` (a song's Hide song). False when none is left
    /// to play, and then the queue stays on the song it was on.
    pub fn advance_past(&mut self, hidden: &std::collections::HashSet<String>) -> bool {
        self.step_past(hidden, Self::advance)
    }

    /// `back`, past the songs in `hidden`, as `advance_past`.
    pub fn back_past(&mut self, hidden: &std::collections::HashSet<String>) -> bool {
        self.step_past(hidden, Self::back)
    }

    fn step_past(&mut self, hidden: &std::collections::HashSet<String>, step: fn(&mut Self) -> bool) -> bool {
        let from = self.index;
        // An explicit song left to finish goes once the queue steps off it (`drop_explicit`):
        // kept here, it comes back if no song is found to step to. Its rows come back with
        // it — restored beside fewer of them, a playlist's remaining songs would line up
        // against the wrong rows and the first of two copies take the other's entry.
        let leaving = self.current().is_some_and(|t| self.hide_explicit && t.explicit).then(|| (self.tracks.clone(), self.rows.clone(), self.sel.clone()));
        for _ in 0..self.tracks.len().max(1) {
            if !step(self) {
                break;
            }
            if !self.current().is_some_and(|t| hidden.contains(&t.id)) {
                return true;
            }
        }
        if let Some((tracks, rows, sel)) = leaving {
            (self.tracks, self.rows, self.sel) = (tracks, rows, sel);
        }
        self.index = from;
        false
    }

    /// Repeat One replays the song, unless it's hidden, or an explicit one left to finish when
    /// those were hidden.
    pub fn repeats_one(&self, hidden: &std::collections::HashSet<String>) -> bool {
        self.repeat == Repeat::One && !self.current().is_some_and(|t| (self.hide_explicit && t.explicit) || hidden.contains(&t.id))
    }

    /// What gapless handoff stages after the current song: none at the end of a playlist still
    /// loading (`advance` waits for more there instead of wrapping on Repeat All), when what
    /// comes is an episode (episodes never gapless) or explicit while those are hidden, or
    /// hidden itself (the song's end skips it).
    pub fn gapless_next(&self, repeat_one: bool, hidden: &std::collections::HashSet<String>) -> Option<&Track> {
        let track = if repeat_one {
            self.current()
        } else if self.fill.is_some() && self.at_end() {
            None
        } else {
            self.upcoming()
        }?;
        (!self.current().is_some_and(|t| t.episode) && !track.episode && !(self.hide_explicit && track.explicit) && !hidden.contains(&track.id)).then_some(track)
    }

    /// What plays after the current song, to fetch ahead.
    pub fn upcoming(&self) -> Option<&Track> {
        let i = self.index?;
        match self.repeat {
            Repeat::One => None,
            Repeat::All => self.tracks.get(i + 1).or(self.tracks.first()),
            Repeat::Off => self.tracks.get(i + 1),
        }
    }

    /// A song started: it no longer waits for a playlist's next songs.
    pub fn started(&mut self) {
        if let Some(fill) = &mut self.fill {
            fill.ran_out = false;
        }
    }

    /// Shuffle what's still to come, or put it back in order: a toggle, so a playlist or
    /// album can return to its original sequence. True when the tail is now shuffled,
    /// false when the original order was restored, and `None` when there's nothing to
    /// shuffle. Songs queued by hand while it was on keep their place, at the end.
    pub fn shuffle_toggle(&mut self) -> Option<bool> {
        // The songs to come come back in another order: nothing stays picked.
        self.sel.clear();
        if self.shuffle_original.is_some() {
            self.unshuffle();
            return Some(false);
        }
        let start = self.index.map_or(0, |i| i + 1);
        if start >= self.tracks.len() {
            return None;
        }
        self.shuffle_tail(start);
        Some(true)
    }

    fn shuffle_tail(&mut self, start: usize) {
        self.shuffle_original = Some(self.tracks[start..].to_vec());
        self.pad_rows();
        shuffle_paired(&mut self.tracks[start..], &mut self.rows[start..]);
        if let Some(fill) = &mut self.fill {
            fill.shuffled = true;
        }
    }

    /// Notes that this queue started shuffled from `original` (the unshuffled order):
    /// the shuffle toggle shows on and can restore that order.
    pub fn set_shuffled_order(&mut self, original: Vec<Track>) {
        self.shuffle_original = Some(original);
        if let Some(fill) = &mut self.fill {
            fill.shuffled = true;
        }
    }

    /// Shuffle off without restoring the original order — the tail keeps the order it
    /// has now, which a phone's Up next edit has just defined. A playlist still filling
    /// must not shuffle its next pages in behind that order, so its flag goes too.
    pub fn shuffle_off(&mut self) {
        self.shuffle_original = None;
        if let Some(fill) = &mut self.fill {
            fill.shuffled = false;
        }
    }

    /// Restore the tail's original order: the songs still there from it, in it, then any
    /// that joined while it was shuffled (queued by hand, or a radio that went on) in
    /// their order now. The song playing never moves.
    fn unshuffle(&mut self) {
        let Some(original) = self.shuffle_original.take() else { return };
        let start = self.index.map_or(0, |i| i + 1).min(self.tracks.len());
        self.pad_rows();
        // Matches are taken out of the tail as they're claimed, so a song that's in the
        // queue twice matches once each, and what's left is what was added meanwhile.
        // Each song's row goes with it.
        let mut pool: Vec<(Track, Option<Arc<Row>>)> = self.tracks[start..].iter().cloned().zip(self.rows[start..].iter().cloned()).collect();
        let mut tail: Vec<(Track, Option<Arc<Row>>)> = Vec::with_capacity(pool.len());
        for want in &original {
            if let Some(at) = pool.iter().position(|(t, _)| t.id == want.id) {
                tail.push(pool.remove(at));
            }
        }
        tail.extend(pool);
        self.tracks.truncate(start);
        self.rows.truncate(start);
        for (t, r) in tail {
            self.tracks.push(t);
            self.rows.push(r);
        }
        if let Some(fill) = &mut self.fill {
            fill.shuffled = false;
        }
    }

    /// Whether the tail is shuffled now (and clicking the button would restore the order).
    pub fn shuffled(&self) -> bool {
        self.shuffle_original.is_some()
    }

    /// Sets the shuffle flag without reordering `tracks` (used when mirroring a remote phone's
    /// shuffle state whose reordered queue arrives separately as a `Queue` frame).
    pub fn set_shuffle_flag(&mut self, on: bool) {
        if on {
            if self.shuffle_original.is_none() {
                let start = self.index.map_or(0, |i| i + 1).min(self.tracks.len());
                self.shuffle_original = Some(self.tracks[start..].to_vec());
            }
        } else {
            self.shuffle_off();
        }
    }

    /// Play `t` after the current song: true when nothing was playing, so it starts now.
    pub fn play_next(&mut self, t: Track) -> bool {
        let at = self.index.map_or(0, |i| i + 1).min(self.tracks.len());
        self.note_added(&t.id);
        self.picks_inserted(at);
        self.pad_rows();
        self.tracks.insert(at, t);
        self.rows.insert(at, None);
        if self.index.is_some() {
            return false;
        }
        self.index = Some(0);
        true
    }

    /// Add `t` at the end: true when nothing was playing, so it starts now.
    pub fn enqueue(&mut self, t: Track) -> bool {
        self.note_added(&t.id);
        self.pad_rows();
        self.tracks.push(t);
        self.rows.push(None);
        if self.index.is_some() {
            return false;
        }
        self.index = Some(self.tracks.len() - 1);
        true
    }

    /// Songs after the current one (`next`), in their order, or at the end: true when
    /// nothing was playing, so the first starts now.
    pub fn add_many(&mut self, songs: Vec<Track>, next: bool) -> bool {
        if next && self.index.is_some() {
            // Each goes in right after the current song, so the last first.
            for t in songs.into_iter().rev() {
                self.play_next(t);
            }
            return false;
        }
        let mut start = false;
        for t in songs {
            start |= self.enqueue(t);
        }
        start
    }

    /// Take song `i` out, unless it's the one playing: the queue before, for Undo.
    pub fn remove(&mut self, i: usize) -> Option<Saved> {
        if i >= self.tracks.len() || Some(i) == self.index {
            return None;
        }
        let before = self.save();
        self.picks_removed(i);
        self.tracks.remove(i);
        if i < self.rows.len() {
            self.rows.remove(i);
        }
        if let Some(cur) = self.index.filter(|&c| c > i) {
            self.index = Some(cur - 1);
        }
        Some(self.left(before))
    }

    /// Take the songs `rows` name out, the one playing staying (and unpicked): the queue
    /// before, for Undo. `None` when none of them goes.
    pub fn remove_many(&mut self, rows: &[usize]) -> Option<Saved> {
        let mut gone: Vec<usize> = rows.iter().copied().filter(|&i| i < self.tracks.len() && Some(i) != self.index).collect();
        if gone.is_empty() {
            return None;
        }
        gone.sort_unstable();
        gone.dedup();
        let before = self.save();
        // Lowest first: each one out already shifts the songs after it up a row.
        for (k, &i) in gone.iter().enumerate() {
            let at = i - k;
            self.picks_removed(at);
            self.tracks.remove(at);
            if at < self.rows.len() {
                self.rows.remove(at);
            }
        }
        if let Some(cur) = self.index {
            self.index = Some(cur - gone.iter().filter(|&&i| i < cur).count());
            self.sel.rows.remove(&self.index.unwrap());
        }
        Some(self.left(before))
    }

    /// Everything but the song playing goes, the songs played before it too, and a
    /// playlist still coming in stops joining: the queue before, for Undo. `None` when
    /// there's nothing to take out.
    pub fn clear(&mut self) -> Option<Saved> {
        let keep = self.current().cloned();
        if self.tracks.len() <= usize::from(keep.is_some()) && self.fill.is_none() {
            return None;
        }
        let keep_row = self.index.and_then(|i| self.rows.get(i).cloned());
        let before = self.save();
        self.tracks = keep.into_iter().collect();
        self.rows = keep_row.into_iter().collect();
        self.index = self.index.map(|_| 0);
        self.fill = None;
        self.sel.clear();
        Some(self.left(before))
    }

    /// The queue as it was before a change, if nothing has changed it since: `None`
    /// (and nothing changes) otherwise. True when playback was waiting at the end for more
    /// and now has a next song to go on to.
    /// `playing_it`: what's playing is the playlist it was filling from.
    pub fn restore(&mut self, s: Saved, playing_it: impl Fn(&str) -> bool) -> Option<bool> {
        if self.fingerprint() != s.left {
            return None;
        }
        let waiting = self.fill.as_ref().is_some_and(|f| f.ran_out) || s.fill.as_ref().is_some_and(|f| f.ran_out);
        // A shuffle say changed since the snapshot — a phone's Up next edit turns it
        // off behind the same songs — is the newer one; restoring the saved flags would
        // shuffle later playlist pages in behind the order that edit defined. A fill
        // the snapshot's own change took out (a clear) is an absence, not a say, so
        // its flag comes back with it.
        let was_tail_on = s.shuffle_original.is_some();
        let (shuffle_now, fill_flag_now, fill_stands) =
            (self.shuffle_original.take(), self.fill.as_ref().is_some_and(|f| f.shuffled), self.fill.is_some());
        let Saved { tracks, elsewhere, index, fill, shuffle_original, rows, pages, .. } = s;
        (self.tracks, self.elsewhere, self.index, self.fill, self.shuffle_original) =
            (tracks, elsewhere, index, fill, shuffle_original);
        self.sel.clear();
        self.rows = rows;
        self.pad_rows();
        // The tail's say: the current flag wins when it and the snapshot's disagree.
        if shuffle_now.is_some() != was_tail_on {
            self.shuffle_original = shuffle_now;
        }
        // The fill's say: while a fill still stands its flag is the current one; only
        // a change that took the fill out falls back to the snapshot's.
        if fill_stands
            && let Some(f) = &mut self.fill
        {
            f.shuffled = fill_flag_now;
        }
        for (tracks, more) in pages {
            let Some(f) = &self.fill else { break };
            let (id, load) = (f.id.clone(), f.load);
            self.fill_from(&id, load, tracks, more, playing_it(&id));
        }
        if !waiting {
            return Some(false);
        }
        if self.at_end() && let Some(f) = &mut self.fill {
            f.ran_out = true;
        }
        Some(!self.at_end())
    }

    /// [`Self::fill_from`], with `saved` (the queue before a change, for Undo) getting
    /// the page too when it was filling from that load. Joining this queue then isn't a
    /// change that keeps it from coming back.
    pub fn fill_saved(&mut self, saved: Option<&mut Saved>, id: &str, load: u64, tracks: Vec<impl Into<Entry>>, more: bool, playing_it: bool) -> Option<Filled> {
        let entries: Vec<Entry> = tracks.into_iter().map(Into::into).collect();
        let Some(s) = saved.filter(|s| s.fill.as_ref().is_some_and(|f| f.id == id && f.load == load)) else {
            return self.fill_from(id, load, entries, more, playing_it);
        };
        let untouched = self.fingerprint() == s.left;
        s.pages.push((entries.clone(), more));
        let filled = self.fill_from(id, load, entries, more, playing_it);
        if untouched {
            s.left = self.fingerprint();
        }
        filled
    }

    fn save(&self) -> Saved {
        Saved {
            tracks: self.tracks.clone(),
            rows: self.rows.clone(),
            elsewhere: self.elsewhere.clone(),
            index: self.index,
            fill: self.fill.clone(),
            shuffle_original: self.shuffle_original.clone(),
            left: Default::default(),
            pages: Vec::new(),
        }
    }

    fn left(&self, mut before: Saved) -> Saved {
        before.left = self.fingerprint();
        before
    }

    fn fingerprint(&self) -> (Vec<String>, Option<usize>) {
        (self.tracks.iter().map(|t| t.id.clone()).collect(), self.index)
    }

    /// Move song `from` to the gap `gap` between songs (0 is above the first), both counted
    /// before the move, as YouTube Music's own queue does: a song already played can come
    /// back after the one playing, and one to come can go before it. The song playing goes
    /// on playing wherever it ends up. False when it wouldn't change anything.
    pub fn move_track(&mut self, from: usize, gap: usize) -> bool {
        if from >= self.tracks.len() || gap > self.tracks.len() || gap == from || gap == from + 1 {
            return false;
        }
        let t = self.tracks.remove(from);
        let r = if from < self.rows.len() { self.rows.remove(from) } else { None };
        let to = if gap > from { gap - 1 } else { gap };
        self.tracks.insert(to, t);
        self.rows.insert(to.min(self.rows.len()), r);
        self.picks_moved(from, to);
        self.index = self.index.map(|i| match i {
            _ if i == from => to,
            _ if from < i && to >= i => i - 1,
            _ if from > i && to <= i => i + 1,
            _ => i,
        });
        true
    }

    /// Put `t`, dragged in from another list, at the gap `gap` between songs (0 is above the
    /// first). The song playing goes on playing.
    pub fn insert_at(&mut self, gap: usize, t: Track) {
        let gap = gap.min(self.tracks.len());
        self.note_added(&t.id);
        self.picks_inserted(gap);
        self.pad_rows();
        self.tracks.insert(gap, t);
        self.rows.insert(gap, None);
        if let Some(i) = &mut self.index
            && gap <= *i
        {
            *i += 1;
        }
    }

    /// A radio reply can fill a sleeping or paused queue. Advance only for a stream
    /// whose finish event already ran out of tracks; a pending finish handles itself.
    pub fn extend_radio(&mut self, seed: &str, tracks: Vec<Track>, exhausted: bool) -> bool {
        self.add_radio(seed, tracks) && exhausted && self.index.is_some() && !self.at_end()
    }

    /// Radio songs for `seed` join the end, without the seed or songs already queued.
    /// Returns whether the song playing was the last one.
    pub fn add_radio(&mut self, seed: &str, tracks: Vec<Track>) -> bool {
        // A reply for the song that was playing can arrive after switching to episodes.
        if !self.tracks.is_empty() && self.tracks.iter().all(|t| t.episode) {
            return false;
        }
        let have: std::collections::HashSet<String> = self.tracks.iter().map(|t| t.id.clone()).collect();
        let was_at_end = self.at_end();
        let added: Vec<Track> = tracks.into_iter().filter(|t| t.id != seed && !have.contains(&t.id) && !(self.hide_explicit && t.explicit)).collect();
        self.elsewhere.extend(added.iter().map(|t| t.id.clone()));
        self.pad_rows();
        let n = added.len();
        self.tracks.extend(added);
        self.rows.extend(std::iter::repeat(None).take(n));
        was_at_end
    }

    /// The next page of the playlist the queue fills from (`id`, `load`) joins it; `more`:
    /// pages still follow. `playing_it`: the queue still plays that playlist. `None` when
    /// the page doesn't apply (though the last one still ends the fill); an empty last
    /// page that does still says whether playback was waiting for it.
    pub fn fill_from(&mut self, id: &str, load: u64, tracks: Vec<impl Into<Entry>>, more: bool, playing_it: bool) -> Option<Filled> {
        let fill = self.fill.as_mut().filter(|f| f.id == id && f.load == load)?;
        let (shuffled, ran_out) = (fill.shuffled, std::mem::take(&mut fill.ran_out));
        if !more {
            self.fill = None;
        }
        if !playing_it {
            return None;
        }
        let was_at_end = self.at_end();
        let hide = self.hide_explicit;
        let entries: Vec<Entry> = tracks.into_iter().map(Into::into).collect();
        let (added, added_rows): (Vec<Track>, Vec<Option<Arc<Row>>>) = entries.into_iter().filter(|e| !(hide && e.track.explicit)).map(|e| (e.track, e.row)).unzip();
        self.pad_rows();
        self.tracks.extend(added);
        self.rows.extend(added_rows);
        if shuffled {
            // Shuffled, the songs to come come in another order: nothing stays picked.
            self.sel.clear();
            // Mixed into what's still to come, past the next song (it may be loading already).
            let from = self.index.map_or(0, |i| i + if was_at_end { 1 } else { 2 }).min(self.tracks.len());
            shuffle_paired(&mut self.tracks[from..], &mut self.rows[from..]);
        }
        Some(Filled { ran_out, was_at_end })
    }

    /// Every song in the queue, in its order and each once: what Save queue puts in a
    /// playlist. Play next and Add to queue can queue a song again, and it'd go in twice.
    pub fn songs_once(&self) -> Vec<Track> {
        let mut seen = std::collections::HashSet::new();
        self.tracks.iter().filter(|t| seen.insert(t.id.as_str())).cloned().collect()
    }

    /// The part of the queue a saved session keeps, and the current song's place in it.
    pub fn saved(&self) -> Option<(&[Track], usize)> {
        let i = self.index?;
        let from = i.saturating_sub(SAVED_BEFORE);
        let to = (i + SAVED_AFTER).min(self.tracks.len());
        Some((&self.tracks[from..to], i - from))
    }

    /// Shuffled, the order to go back to of the songs a saved session keeps (`saved`),
    /// so the queue comes back shuffled and turning shuffle off puts it back in order.
    pub fn saved_order(&self) -> Option<Vec<Track>> {
        let (kept, _) = self.saved()?;
        let ids: std::collections::HashSet<&str> = kept.iter().map(|t| t.id.as_str()).collect();
        Some(self.shuffle_original.as_ref()?.iter().filter(|t| ids.contains(t.id.as_str())).cloned().collect())
    }
}

/// Shuffle `tracks` and `rows` together, each row keeping its song: shuffling the songs
/// alone would leave every row on the song that was there before it.
fn shuffle_paired(tracks: &mut [Track], rows: &mut [Option<Arc<Row>>]) {
    let mut both: Vec<(Track, Option<Arc<Row>>)> = tracks.iter().cloned().zip(rows.iter().cloned()).collect();
    super::shuffle(&mut both);
    for (i, (t, r)) in both.into_iter().enumerate() {
        tracks[i] = t;
        rows[i] = r;
    }
}

#[cfg(test)]
mod tests {
    use super::{Queue, QueueFill, QueueList, Repeat, Track, pauses_in};

    #[test]
    fn pauses_in_matches_list_and_elsewhere() {
        let a = QueueList::Playlist("A".into());
        let b = QueueList::Playlist("B".into());
        assert!(pauses_in(None, None, false));
        assert!(pauses_in(Some(&a), Some(&a), false));
        assert!(!pauses_in(Some(&a), Some(&a), true));
        assert!(!pauses_in(Some(&b), Some(&a), false));
        assert!(!pauses_in(Some(&a), None, false));
    }

    #[test]
    fn queue_list_serde_round_trip() {
        for item in [QueueList::Playlist("PL1".into()), QueueList::History] {
            let json = serde_json::to_string(&item).unwrap();
            let back: QueueList = serde_json::from_str(&json).unwrap();
            assert_eq!(back, item);
        }
    }

    #[test]
    fn queue_list_target_round_trip() {
        use crate::model::Target;
        for target in [Target::Album("AL1".into()), Target::Playlist("PL1".into()), Target::Artist("AR1".into())] {
            let list = QueueList::of(&target).unwrap();
            assert_eq!(list.target(), Some(target));
        }
        for list in [QueueList::History, QueueList::Uploads, QueueList::Downloads] {
            assert_eq!(list.target(), None);
        }
    }

    #[test]
    fn save_queue_takes_every_song_once_in_queue_order() {
        let mut q = queue(&["a", "b", "c"], 1, Repeat::Off);
        q.play_next(track("c"));
        q.enqueue(track("a"));
        q.enqueue(track("d"));
        assert_eq!(ids(&q), ["a", "b", "c", "c", "a", "d"]);
        let saved: Vec<String> = q.songs_once().into_iter().map(|t| t.id).collect();
        assert_eq!(saved, ["a", "b", "c", "d"]);
        assert!(Queue::new(Repeat::Off).songs_once().is_empty());
    }

    /// An album's songs go next in their order, or at the end; into an empty queue, the
    /// first plays.
    #[test]
    fn a_collection_goes_next_or_last_in_its_order() {
        let album = || ["x", "y", "z"].iter().map(|id| track(id)).collect();
        let mut q = queue(&["a", "b", "c"], 1, Repeat::Off);
        assert!(!q.add_many(album(), true));
        assert_eq!((ids(&q), q.index), (vec!["a", "b", "x", "y", "z", "c"], Some(1)));
        let mut q = queue(&["a", "b", "c"], 1, Repeat::Off);
        assert!(!q.add_many(album(), false));
        assert_eq!((ids(&q), q.index), (vec!["a", "b", "c", "x", "y", "z"], Some(1)));
        for next in [true, false] {
            let mut q = Queue::new(Repeat::Off);
            assert!(q.add_many(album(), next));
            assert_eq!((ids(&q), q.index), (vec!["x", "y", "z"], Some(0)));
        }
    }

    fn track(id: &str) -> Track {
        Track { id: id.into(), title: id.into(), artists: vec![], album: None, duration: None, thumbs: vec![], track_nr: None, plays: None, ..Default::default() }
    }

    #[test]
    fn a_song_without_an_album_takes_the_one_looked_up() {
        let album = |name: &str| crate::model::Link { name: name.into(), id: Some(format!("MPREb_{name}")) };
        let mut q = queue(&["a", "b", "a"], 0, Repeat::Off);
        q.tracks[1].album = Some(album("Own"));
        assert!(q.name_album("a", &album("Found")));
        let albums: Vec<_> = q.tracks.iter().map(|t| t.album.as_ref().map(|a| a.name.as_str())).collect();
        assert_eq!(albums, [Some("Found"), Some("Own"), Some("Found")]);
        // The album a song came with stays, and so does one already found.
        assert!(!q.name_album("b", &album("Found")));
        assert!(!q.name_album("a", &album("Other")));
        assert!(!q.name_album("gone", &album("Found")));
        assert_eq!(q.current().and_then(|t| t.album.as_ref()).map(|a| a.name.as_str()), Some("Found"));
    }

    fn queue(songs: &[&str], index: usize, repeat: Repeat) -> Queue {
        let mut q = Queue::new(repeat);
        assert!(q.replace(songs.iter().map(|s| track(s)).collect(), index, None));
        q
    }

    fn ids(q: &Queue) -> Vec<&str> {
        q.tracks.iter().map(|t| t.id.as_str()).collect()
    }

    fn filling(id: &str, load: u64, shuffled: bool) -> Option<QueueFill> {
        Some(QueueFill { id: id.into(), load, shuffled, ran_out: false })
    }

    #[test]
    fn next_and_back_follow_repeat() {
        let mut q = queue(&["a", "b"], 0, Repeat::Off);
        assert!(q.advance());
        assert_eq!(q.index, Some(1));
        // At the end: stays there, unless repeating all.
        assert!(!q.advance());
        assert_eq!(q.index, Some(1));
        q.repeat = Repeat::All;
        assert!(q.advance());
        assert_eq!(q.index, Some(0));
        // Next moves on even when repeating one song (the song's own end replays it).
        q.repeat = Repeat::One;
        assert!(q.advance());
        assert_eq!(q.index, Some(1));
        assert!(q.back());
        assert!(!q.back());
        assert_eq!(q.index, Some(0));
        // Nothing queued: nothing to do.
        assert!(!Queue::new(Repeat::All).advance());
    }

    #[test]
    fn what_plays_next_is_fetched_ahead() {
        let q = queue(&["a", "b"], 1, Repeat::Off);
        assert!(q.upcoming().is_none());
        let q = queue(&["a", "b"], 1, Repeat::All);
        assert_eq!(q.upcoming().unwrap().id, "a");
        let q = queue(&["a", "b"], 0, Repeat::One);
        assert!(q.upcoming().is_none());
        let q = queue(&["a", "b"], 0, Repeat::Off);
        assert_eq!(q.upcoming().unwrap().id, "b");
    }

    #[test]
    fn playing_nothing_leaves_the_queue_as_it_was() {
        let mut q = Queue::new(Repeat::Off);
        q.replace(vec![track("a")], 0, filling("PL1", 1, false));
        assert!(!q.replace(Vec::<Track>::new(), 0, None));
        assert_eq!(ids(&q), ["a"]);
        assert_eq!(q.fill.as_ref().unwrap().id, "PL1");
        // A start past the end plays the last song.
        assert!(q.replace(vec![track("x"), track("y")], 9, None));
        assert_eq!(q.current().unwrap().id, "y");
    }

    #[test]
    fn songs_added_by_hand() {
        let mut q = Queue::new(Repeat::Off);
        // Into an empty queue: it starts.
        assert!(q.enqueue(track("a")));
        assert_eq!(q.index, Some(0));
        assert!(!q.enqueue(track("c")));
        assert!(!q.play_next(track("b")));
        assert_eq!(ids(&q), ["a", "b", "c"]);
        let mut empty = Queue::new(Repeat::Off);
        assert!(empty.play_next(track("x")));
        assert_eq!(empty.current().unwrap().id, "x");

        // Taking one out keeps the song playing where it is; the one playing stays.
        q.index = Some(2);
        assert!(q.remove(0).is_some());
        assert_eq!(ids(&q), ["b", "c"]);
        assert_eq!(q.current().unwrap().id, "c");
        assert!(q.remove(1).is_none());
        assert!(q.remove(5).is_none());
        assert_eq!(ids(&q), ["b", "c"]);
    }

    #[test]
    fn undoing_a_removal_brings_back_the_queue_as_it_was() {
        // A song played before the current one: the current one moves up a place.
        let mut q = queue(&["a", "b", "c", "d"], 2, Repeat::Off);
        q.enqueue(track("e"));
        let saved = q.remove(0).unwrap();
        assert_eq!((ids(&q), q.index), (vec!["b", "c", "d", "e"], Some(1)));
        assert!(q.restore(saved, |_| true).is_some());
        assert_eq!((ids(&q), q.index), (vec!["a", "b", "c", "d", "e"], Some(2)));
        // "e" still counts as added, not as what the queue was started from.
        q.index = Some(4);
        assert!(q.plays_elsewhere());
    }

    #[test]
    fn a_shuffle_turned_off_since_a_snapshot_beats_undos_restore() {
        // A phone's Up next edit turns shuffle off behind the same songs: Undo brings
        // the song back, without restoring the shuffle that edit said off — or a
        // playlist still loading behind would shuffle its next pages in again.
        let mut q = queue(&["a", "b", "c", "d"], 0, Repeat::Off);
        q.shuffle_toggle();
        q.fill = filling("PL1", 7, true);
        let saved = q.remove(3).unwrap();
        q.shuffle_off();
        assert!(q.restore(saved, |_| true).is_some());
        let mut tail = ids(&q)[1..].to_vec();
        tail.sort_unstable();
        assert_eq!(tail, ["b", "c", "d"], "the removed song came back");
        assert_eq!(q.current().map(|t| t.id.as_str()), Some("a"));
        assert!(!q.shuffled());
        assert!(!q.fill.as_ref().unwrap().shuffled);
        // Nothing said shuffle in between: the snapshot's own say comes back.
        let mut q = queue(&["a", "b", "c", "d"], 0, Repeat::Off);
        q.shuffle_toggle();
        q.fill = filling("PL1", 7, true);
        let saved = q.remove(3).unwrap();
        assert!(q.restore(saved, |_| true).is_some());
        assert!(q.shuffled());
        assert!(q.fill.as_ref().unwrap().shuffled);
    }

    #[test]
    fn undoing_a_clear_brings_back_what_played_and_whats_to_come() {
        let mut q = queue(&["a", "b", "c", "d"], 1, Repeat::Off);
        q.fill = filling("PL1", 7, true);
        let saved = q.clear().unwrap();
        assert_eq!((ids(&q), q.index, q.fill.is_none()), (vec!["b"], Some(0), true));
        assert!(q.clear().is_none(), "only the song playing is left");
        assert!(q.restore(saved, |_| true).is_some());
        assert_eq!((ids(&q), q.index), (vec!["a", "b", "c", "d"], Some(1)));
        let fill = q.fill.as_ref().unwrap();
        assert_eq!((fill.id.as_str(), fill.load, fill.shuffled), ("PL1", 7, true));
        // With nothing playing, all of it goes.
        q.index = None;
        q.clear().unwrap();
        assert!(q.tracks.is_empty() && q.index.is_none());
        assert!(Queue::new(Repeat::Off).clear().is_none());
    }

    #[test]
    fn pages_that_come_in_while_an_undo_waits_join_the_queue_it_brings_back() {
        // Cleared: the page goes nowhere now, and joins the queue back from Undo.
        let mut q = queue(&["a", "b"], 0, Repeat::Off);
        q.fill = filling("PL1", 7, false);
        let mut saved = q.clear().unwrap();
        assert!(q.fill_saved(Some(&mut saved), "PL2", 7, vec![track("x")], true, true).is_none());
        assert!(q.fill_saved(Some(&mut saved), "PL1", 7, vec![track("c")], true, true).is_none());
        assert!(q.restore(saved, |_| true).is_some());
        assert_eq!(ids(&q), ["a", "b", "c"]);
        assert!(q.fill.is_some(), "more is to come");
        // Taken out of: the page joins now, and isn't a change that stops the Undo.
        let mut saved = q.remove(1).unwrap();
        q.fill_saved(Some(&mut saved), "PL1", 7, vec![track("d")], false, true).unwrap();
        assert_eq!(ids(&q), ["a", "c", "d"]);
        assert!(q.restore(saved, |_| true).is_some());
        assert_eq!(ids(&q), ["a", "b", "c", "d"]);
        assert!(q.fill.is_none(), "that was the last page");
    }

    #[test]
    fn playback_waiting_at_the_end_still_waits_or_goes_on_after_an_undo() {
        // The song after it taken out, then playback reached the end and waits: Undo brings
        // that song back to go on to.
        let mut q = queue(&["a", "b", "c"], 1, Repeat::Off);
        q.fill = filling("PL1", 7, false);
        let saved = q.remove(2).unwrap();
        assert!(!q.advance());
        assert_eq!(q.restore(saved, |_| true), Some(true));
        assert_eq!(ids(&q), ["a", "b", "c"]);
        // An earlier song taken out: still at the end, so it waits on for the next page.
        let mut q = queue(&["a", "b", "c"], 2, Repeat::Off);
        q.fill = filling("PL1", 7, false);
        let saved = q.remove(0).unwrap();
        assert!(!q.advance());
        assert_eq!(q.restore(saved, |_| true), Some(false));
        let f = q.fill_from("PL1", 7, vec![track("d")], false, true).unwrap();
        assert!(f.ran_out);
    }

    #[test]
    fn undoing_a_clear_resumes_playback_that_was_waiting_for_the_playlist() {
        for page_during_undo in [false, true] {
            let mut q = queue(&["a"], 0, Repeat::Off);
            q.fill = filling("PL1", 7, false);
            assert!(!q.advance());
            let mut saved = q.clear().unwrap();
            if page_during_undo {
                assert!(q.fill_saved(Some(&mut saved), "PL1", 7, vec![track("b")], false, true).is_none());
            }
            assert_eq!(q.restore(saved, |_| true), Some(page_during_undo));
            if !page_during_undo {
                let f = q.fill_from("PL1", 7, vec![track("b")], false, true).unwrap();
                assert!(f.ran_out);
            }
            assert!(q.advance());
            assert_eq!(q.current().unwrap().id, "b");
        }
    }

    #[test]
    fn a_queue_changed_since_isnt_undone() {
        let mut q = queue(&["a", "b", "c"], 0, Repeat::Off);
        let saved = q.remove(2).unwrap();
        q.enqueue(track("x"));
        assert!(q.restore(saved, |_| true).is_none());
        assert_eq!(ids(&q), ["a", "b", "x"]);
        // Playback moving on counts too: the song playing would be another.
        let saved = q.clear().unwrap();
        q.enqueue(track("y"));
        q.advance();
        assert!(q.restore(saved, |_| true).is_none());
        assert_eq!((ids(&q), q.index), (vec!["a", "y"], Some(1)));
    }

    #[test]
    fn sleeping_at_an_outro_never_requests_playback_from_the_next_page() {
        let mut q = queue(&["a", "b"], 0, Repeat::All);
        q.hold_at_end(true);
        assert_eq!(q.index, Some(0));
        q.hold_at_end(false);
        assert_eq!(q.index, Some(1));
        q.fill = filling("PL", 1, false);
        q.hold_at_end(false);
        assert_eq!(q.index, Some(1));
        let fill = q.fill_from("PL", 1, vec![track("c")], false, true).unwrap();
        assert!(!fill.ran_out);
        assert_eq!(q.index, Some(1));
    }

    #[test]
    fn late_radio_fills_a_held_queue_without_starting_it() {
        for exhausted in [true, false] {
            let mut q = queue(&["seed"], 0, Repeat::Off);
            assert_eq!(q.extend_radio("seed", vec![track("b")], exhausted), exhausted);
            assert_eq!(q.index, Some(0));
            assert!(q.advance()); // Next is still available after waking.
            assert_eq!(q.current().unwrap().id, "b");
        }
    }

    #[test]
    fn radio_adds_only_new_songs() {
        let mut q = queue(&["seed", "a"], 1, Repeat::Off);
        assert!(q.add_radio("seed", vec![track("seed"), track("a"), track("b"), track("c")]));
        assert_eq!(ids(&q), ["seed", "a", "b", "c"]);
        assert!(!q.add_radio("seed", vec![track("d")]));
    }

    #[test]
    fn late_radio_does_not_extend_an_episode_only_queue() {
        let mut q = queue(&["episode"], 0, Repeat::Off);
        q.tracks[0].episode = true;
        assert!(!q.add_radio("previous song", vec![track("recommendation")]));
        assert_eq!(ids(&q), ["episode"]);

        q.enqueue(Track { episode: true, ..track("next episode") });
        assert!(!q.add_radio("previous song", vec![track("recommendation")]));
        assert_eq!(ids(&q), ["episode", "next episode"]);

        q.enqueue(track("song"));
        q.add_radio("song", vec![track("recommendation")]);
        assert_eq!(ids(&q), ["episode", "next episode", "song", "recommendation"]);
    }

    /// Picked rows stay on the songs they name as songs join, go and move around them.
    #[test]
    fn picks_follow_their_songs() {
        let mut q = queue(&["a", "b", "c", "d"], 1, Repeat::Off);
        q.sel.pick(2, false);
        q.sel.pick(3, true);
        assert_eq!(picked(&q), [2, 3]);
        // A song before them goes: the picks move up with their songs.
        q.remove(0).unwrap();
        assert_eq!(picked(&q), [1, 2]);
        // One of them goes: it isn't picked any more, the other stays on its song.
        q.remove(1).unwrap();
        assert_eq!(picked(&q), [1]);
        // A song joining ahead of them shifts them down; one joining at the end, as
        // autoplay's do, leaves them where they are.
        q.play_next(track("x"));
        assert_eq!(picked(&q), [2]);
        q.add_radio("x", vec![track("r1"), track("r2")]);
        assert_eq!(picked(&q), [2]);
        // The picked song moves: the pick follows it.
        assert!(q.move_track(2, 0));
        assert_eq!(picked(&q), [0]);
        // A new queue leaves nothing picked.
        assert!(q.replace(vec![track("p")], 0, None));
        assert_eq!(q.sel, Default::default());
    }

    #[test]
    fn picks_go_when_the_order_does() {
        let mut q = queue(&["a", "b", "c", "d", "e"], 2, Repeat::Off);
        q.sel.pick(0, false);
        // Shuffled, the songs come back in another order: nothing stays picked.
        q.shuffle_toggle();
        assert_eq!(q.sel, Default::default());
        // Off again, and picking, then shuffle once more: the same.
        assert!(q.replace(vec![track("a"), track("b")], 0, None));
        q.sel.pick(1, false);
        q.shuffle_toggle();
        q.shuffle_toggle();
        assert_eq!(q.sel, Default::default());
    }

    #[test]
    fn picking_songs_out_skips_the_one_playing() {
        let mut q = queue(&["a", "b", "c", "d"], 2, Repeat::Off);
        q.sel.pick(0, false);
        q.sel.pick(2, false);
        // The one playing can't go, the picked one before it does.
        let saved = q.remove_many(&[0, 2]).unwrap();
        assert_eq!((ids(&q), q.index), (vec!["b", "c", "d"], Some(1)));
        assert!(q.sel.rows.is_empty());
        // Undo brings the songs back; the picks don't come back with them.
        assert!(q.restore(saved, |_| true).is_some());
        assert_eq!(ids(&q), ["a", "b", "c", "d"]);
        // Nothing of the picks can go: nothing does.
        let mut q = queue(&["a", "b"], 0, Repeat::Off);
        q.sel.pick(0, false);
        assert!(q.remove_many(&[0, 7]).is_none());
        assert_eq!(ids(&q), ["a", "b"]);
    }

    #[test]
    fn picks_move_up_when_hidden_explicit_songs_go() {
        let mut q = queue(&["a", "b", "e1", "c", "e2", "d"], 1, Repeat::Off);
        // The queue helper's songs are all clean: the two "e" ones are the explicit ones.
        q.tracks[2].explicit = true;
        q.tracks[4].explicit = true;
        q.sel.pick(3, false);
        q.hide_explicit = true;
        q.drop_explicit();
        assert_eq!(ids(&q), ["a", "b", "c", "d"]);
        assert_eq!(picked(&q), [2]);
        // The picked one itself goes when it's explicit (all but the one playing do).
        q.sel.pick(0, false);
        q.tracks[2].explicit = true;
        q.drop_explicit();
        assert_eq!(ids(&q), ["a", "b", "d"]);
        assert_eq!(picked(&q), [0]);
    }

    #[test]
    fn unpicking_the_last_queue_row_exits_selection_unless_select_mode_is_on() {
        let mut sel = super::Picked::default();
        sel.only(1);
        assert!(sel.on && !sel.mode);
        sel.pick(1, false);
        assert!(!sel.on && sel.rows.is_empty() && sel.anchor.is_none());

        // From the Select button: unpicking the last row stays in Select mode.
        sel.start();
        sel.pick(1, false);
        sel.pick(1, false);
        assert!(sel.on && sel.mode && sel.rows.is_empty());
    }

    #[test]
    fn select_none_in_the_queue_exits_selection_unless_select_mode_is_on() {
        let mut sel = super::Picked::default();
        sel.only(1);
        sel.pick_all(3);
        assert_eq!(sel.rows, [0, 1, 2].into());
        sel.pick_all(3);
        assert_eq!(sel, super::Picked::default(), "Select none after a click's pick ends picking");

        sel.start();
        sel.pick_all(3);
        sel.pick_all(3);
        assert!(sel.on && sel.mode && sel.rows.is_empty(), "from the Select button, picking goes on");
    }

    fn picked(q: &Queue) -> Vec<usize> {
        q.sel.rows.iter().copied().collect()
    }

    #[test]
    fn songs_played_and_to_come_move_round_the_song_playing() {
        // A song already played comes back right after the one playing.
        let mut q = queue(&["a", "b", "c", "d"], 2, Repeat::Off);
        assert!(q.move_track(0, 3));
        assert_eq!(ids(&q), ["b", "c", "a", "d"]);
        assert_eq!(q.current().unwrap().id, "c");
        // One to come goes before it, among those played.
        assert!(q.move_track(3, 0));
        assert_eq!(ids(&q), ["d", "b", "c", "a"]);
        assert_eq!(q.current().unwrap().id, "c");
        // The song playing itself, down and back up: it goes on playing.
        assert!(q.move_track(2, 4));
        assert_eq!(ids(&q), ["d", "b", "a", "c"]);
        assert_eq!(q.current().unwrap().id, "c");
        assert!(q.move_track(3, 0));
        assert_eq!(ids(&q), ["c", "d", "b", "a"]);
        assert_eq!(q.index, Some(0));
        // Where it already is, and out of range.
        let before = ids(&q).join("");
        assert!(!q.move_track(2, 2));
        assert!(!q.move_track(2, 3));
        assert!(!q.move_track(4, 2));
        assert!(!q.move_track(2, 5));
        assert_eq!(ids(&q).join(""), before);
    }

    #[test]
    fn a_song_dragged_in_goes_where_it_was_let_go() {
        let mut q = queue(&["a", "b", "c"], 1, Repeat::Off);
        // Above the song playing, which goes on playing.
        q.insert_at(0, track("x"));
        assert_eq!(ids(&q), ["x", "a", "b", "c"]);
        assert_eq!(q.current().unwrap().id, "b");
        // Right after it: it plays next.
        q.insert_at(3, track("y"));
        assert_eq!(ids(&q), ["x", "a", "b", "y", "c"]);
        assert_eq!(q.upcoming().unwrap().id, "y");
        // Past the end goes at the end.
        q.insert_at(99, track("z"));
        assert_eq!(ids(&q).last(), Some(&"z"));
        assert_eq!(q.current().unwrap().id, "b");
    }

    #[test]
    fn a_playlist_still_coming_in_fills_the_queue() {
        let mut q = Queue::new(Repeat::Off);
        q.replace(vec![track("a"), track("b")], 0, filling("PL1", 3, false));
        // Another playlist's page, or another load's, doesn't join.
        assert!(q.fill_from("PL2", 3, vec![track("x")], true, true).is_none());
        assert!(q.fill_from("PL1", 2, vec![track("x")], true, true).is_none());
        let f = q.fill_from("PL1", 3, vec![track("c")], true, true).unwrap();
        assert!(!f.ran_out && !f.was_at_end);
        assert_eq!(ids(&q), ["a", "b", "c"]);

        // Playback reached the end before the next page: it waits, then carries on.
        q.index = Some(2);
        assert!(!q.advance());
        assert!(q.fill.as_ref().unwrap().ran_out);
        let f = q.fill_from("PL1", 3, vec![track("d")], false, true).unwrap();
        assert!(f.ran_out && f.was_at_end);
        assert!(q.fill.is_none());
        assert!(q.advance());
        assert_eq!(q.current().unwrap().id, "d");
    }

    #[test]
    fn waiting_for_a_playlist_comes_before_repeating_it() {
        let mut q = Queue::new(Repeat::All);
        q.replace(vec![track("a"), track("b")], 1, filling("PL1", 1, false));
        // At the end of what came: it waits rather than starting over.
        assert!(!q.advance());
        assert_eq!(q.index, Some(1));
        // The load ends with nothing more: playback goes on, and now starts over.
        let f = q.fill_from("PL1", 1, Vec::<Track>::new(), false, true).unwrap();
        assert!(f.ran_out && f.was_at_end);
        assert!(q.fill.is_none());
        assert!(q.advance());
        assert_eq!(q.index, Some(0));
    }

    #[test]
    fn filling_stops_when_something_else_plays() {
        let mut q = Queue::new(Repeat::Off);
        q.replace(vec![track("a")], 0, filling("PL1", 1, false));
        // The queue plays something else now: the page doesn't join, and the last one ends the fill.
        assert!(q.fill_from("PL1", 1, vec![track("b")], true, false).is_none());
        assert!(q.fill.is_some());
        assert!(q.fill_from("PL1", 1, vec![track("c")], false, false).is_none());
        assert!(q.fill.is_none());
        assert_eq!(ids(&q), ["a"]);
        // A song starting means it no longer waits.
        q.replace(vec![track("a")], 0, filling("PL1", 2, false));
        q.advance();
        q.started();
        assert!(!q.fill.as_ref().unwrap().ran_out);
    }

    #[test]
    fn shuffling_up_next_leaves_what_played() {
        let songs: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        let mut q = queue(&refs, 5, Repeat::Off);
        q.fill = filling("PL1", 1, false);
        assert_eq!(q.shuffle_toggle(), Some(true));
        assert!(q.fill.as_ref().unwrap().shuffled);
        assert_eq!(ids(&q)[..6], refs[..6]);
        let mut rest: Vec<&str> = ids(&q)[6..].to_vec();
        // 34 songs coming back in their order by chance is too unlikely to happen.
        assert_ne!(rest, refs[6..]);
        rest.sort_by_key(|s| s.parse::<u32>().unwrap());
        assert_eq!(rest, refs[6..]);
        // At the last song there's nothing to shuffle.
        let mut q = queue(&["a", "b"], 1, Repeat::Off);
        assert_eq!(q.shuffle_toggle(), None);
    }

    #[test]
    fn shuffling_twice_restores_the_original_order() {
        let songs: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        let mut q = queue(&refs, 5, Repeat::Off);
        assert_eq!(q.shuffle_toggle(), Some(true));
        assert!(q.shuffled());
        assert_eq!(q.shuffle_toggle(), Some(false));
        assert!(!q.shuffled());
        assert_eq!(ids(&q), refs);
        assert_eq!(q.index, Some(5));
        // The third click shuffles again, with a fresh order to come back to.
        assert_eq!(q.shuffle_toggle(), Some(true));
        assert!(q.shuffle_toggle().is_some());
        assert_eq!(ids(&q), refs);
        // Nothing playing: the whole list shuffles, and comes back.
        let mut q = queue(&["a", "b", "c"], 0, Repeat::Off);
        q.index = None;
        assert_eq!(q.shuffle_toggle(), Some(true));
        assert_eq!(q.shuffle_toggle(), Some(false));
        assert_eq!(ids(&q), ["a", "b", "c"]);
        // A new queue forgets the toggle.
        let mut q = queue(&refs[..10], 2, Repeat::Off);
        assert_eq!(q.shuffle_toggle(), Some(true));
        assert!(q.replace(vec![track("x")], 0, None));
        assert!(!q.shuffled());
    }

    #[test]
    fn shuffle_carries_over_to_a_song_picked_from_a_list() {
        let list: Vec<Track> = ["a", "b", "c", "d", "e", "f"].map(track).into();
        let mut q = Queue::new(Repeat::Off);
        // Off: the list in its order, from the song picked.
        assert!(q.replace_keeping_shuffle(list.clone(), 3, None));
        assert!(!q.shuffled());
        assert_eq!((ids(&q), q.index), (vec!["a", "b", "c", "d", "e", "f"], Some(3)));
        // On: still on; what follows the song picked is shuffled, as the Shuffle button does.
        q.shuffle_toggle();
        assert!(q.replace_keeping_shuffle(list.clone(), 3, None));
        assert!(q.shuffled());
        assert_eq!((q.index, q.current().unwrap().id.as_str()), (Some(3), "d"));
        let mut tail = ids(&q)[4..].to_vec();
        tail.sort();
        assert_eq!(tail, ["e", "f"]);
        // Turning it off puts the list back in order, going on from the song playing.
        q.shuffle_toggle();
        assert_eq!((ids(&q), q.index), (vec!["a", "b", "c", "d", "e", "f"], Some(3)));
        // A plain replace (a radio) still turns it off.
        q.shuffle_toggle();
        q.replace(vec![track("r")], 0, None);
        assert!(!q.shuffled());
    }

    #[test]
    fn shuffle_carries_over_when_the_replacement_tail_is_empty() {
        let mut q = queue(&["a", "b", "c"], 0, Repeat::Off);
        q.shuffle_toggle();
        assert!(q.replace_keeping_shuffle(vec![track("x")], 0, None));
        assert_eq!(q.shuffle_original, Some(Vec::new()));

        assert!(q.replace_keeping_shuffle(vec![track("y"), track("z")], 1, filling("PL1", 7, false)));
        assert_eq!(q.shuffle_original, Some(Vec::new()));
        assert!(q.fill.as_ref().unwrap().shuffled);
        assert_eq!(q.shuffle_toggle(), Some(false));
        assert!(!q.fill.as_ref().unwrap().shuffled);
    }

    #[test]
    fn unshuffling_keeps_songs_queued_while_shuffled() {
        let mut q = queue(&["a", "b", "c", "d"], 0, Repeat::Off);
        assert_eq!(q.shuffle_toggle(), Some(true));
        // Songs queued by hand land in the shuffled tail; they stay at the end, in order.
        q.play_next(track("x"));
        q.enqueue(track("y"));
        // A song taken out while shuffled doesn't come back.
        let at = q.tracks.iter().position(|t| t.id == "c").unwrap();
        q.remove(at);
        assert_eq!(q.shuffle_toggle(), Some(false));
        assert_eq!(ids(&q), ["a", "b", "d", "x", "y"]);
        assert!(!q.tracks.iter().any(|t| t.id == "c"), "removed song stays out");
        // A song in the queue twice matches once each (play next of the playing song);
        // the hand-queued copy is an extra, so it moves to the end of the restored tail.
        let mut q = queue(&["a", "b"], 0, Repeat::Off);
        assert_eq!(q.shuffle_toggle(), Some(true));
        q.play_next(track("a"));
        assert_eq!(q.shuffle_toggle(), Some(false));
        assert_eq!(ids(&q), ["a", "b", "a"]);
        // The song playing never moves, even at the tail's start.
        let mut q = queue(&["a", "b", "c", "d", "e"], 3, Repeat::Off);
        assert_eq!(q.shuffle_toggle(), Some(true));
        assert_eq!(q.current().unwrap().id, "d");
        assert_eq!(q.shuffle_toggle(), Some(false));
        assert_eq!(q.index, Some(3));
        assert_eq!(ids(&q), ["a", "b", "c", "d", "e"]);
        // A playlist still coming in stops shuffling its next pages.
        let mut q = queue(&["a", "b"], 0, Repeat::Off);
        q.fill = filling("PL1", 1, false);
        assert_eq!(q.shuffle_toggle(), Some(true));
        assert!(q.fill.as_ref().unwrap().shuffled);
        assert_eq!(q.shuffle_toggle(), Some(false));
        assert!(!q.fill.as_ref().unwrap().shuffled);
    }

    #[test]
    fn a_shuffled_playlists_next_pages_mix_in_after_the_next_song() {
        let songs: Vec<String> = (0..40).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        // The song after the current one stays: it may be loading already.
        let mut q = queue(&refs[..10], 2, Repeat::Off);
        q.fill = filling("PL1", 1, true);
        let more: Vec<Track> = (10..40).map(|i| track(&i.to_string())).collect();
        q.fill_from("PL1", 1, more, true, true).unwrap();
        assert_eq!(ids(&q)[..4], refs[..4]);
        let mut rest: Vec<&str> = ids(&q)[4..].to_vec();
        assert_ne!(rest, refs[4..]);
        rest.sort_by_key(|s| s.parse::<u32>().unwrap());
        assert_eq!(rest, refs[4..]);
    }

    #[test]
    fn a_saved_session_keeps_the_songs_around_the_current_one() {
        let songs: Vec<String> = (0..300).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        let q = queue(&refs, 120, Repeat::Off);
        let (saved, i) = q.saved().unwrap();
        assert_eq!((saved.len(), i), (200, 50));
        assert_eq!(saved[i].id, "120");
        let q = queue(&refs[..10], 3, Repeat::Off);
        let (saved, i) = q.saved().unwrap();
        assert_eq!((saved.len(), i), (10, 3));
        assert!(Queue::new(Repeat::Off).saved().is_none());
    }

    #[test]
    fn a_saved_session_stays_shuffled() {
        let songs: Vec<String> = (0..300).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = songs.iter().map(String::as_str).collect();
        let mut q = queue(&refs, 0, Repeat::Off);
        q.shuffle_toggle();
        let (saved, i) = q.saved().unwrap();
        let order = q.saved_order().unwrap();
        // Only the songs it keeps, in the order they had: the tail the shuffle took, from
        // after the current song on.
        let mut kept: Vec<&str> = saved.iter().map(|t| t.id.as_str()).collect();
        kept.sort_by_key(|s| s.parse::<u32>().unwrap());
        assert_eq!(order.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), kept[1..]);

        let mut back = Queue::new(Repeat::Off);
        back.adopt(saved.to_vec(), i, Some(order));
        assert!(back.shuffled());
        back.shuffle_toggle();
        assert_eq!(ids(&back), kept);
        assert!(queue(&refs, 0, Repeat::Off).saved_order().is_none());
    }

    #[test]
    fn each_song_keeps_its_own_playlist_row() {
        use super::Entry;
        // [X, Y, X] played from Y: each song knows the row it was played from, its own
        // copy of X included.
        let listed = |vid: &str, set: &str| Entry::listed(track(vid), "PL1", Some(set.into()));
        let row = |q: &Queue, i: usize| q.row(i).map(|r| r.set_id.clone());
        let mut q = Queue::new(Repeat::Off);
        assert!(q.replace(vec![listed("x", "s1"), listed("y", "s2"), listed("x", "s3")], 1, None));
        assert_eq!((row(&q, 0), row(&q, 1), row(&q, 2)), (Some("s1".into()), Some("s2".into()), Some("s3".into())));
        // The first X taken out of the queue only: the X left is the playlist's last row.
        assert!(q.remove(0).is_some());
        assert_eq!(q.current().unwrap().id, "y");
        assert_eq!(row(&q, 1), Some("s3".into()));
        // Dragged around, each song still knows its row.
        assert!(q.move_track(1, 0));
        assert_eq!((row(&q, 0), row(&q, 1)), (Some("s3".into()), Some("s2".into())));
        // A song added by hand has no row.
        q.enqueue(track("z"));
        assert_eq!(row(&q, 2), None);
        assert_eq!(q.current_row().map(|r| r.set_id.clone()), Some("s2".into()));

        // Shuffled and back in order, the rows are where they were.
        let mut q = Queue::new(Repeat::Off);
        assert!(q.replace(vec![listed("x", "s1"), listed("y", "s2"), listed("z", "s3"), listed("w", "s4")], 0, None));
        q.shuffle_toggle();
        q.shuffle_toggle();
        assert_eq!(ids(&q), ["x", "y", "z", "w"]);
        assert_eq!((row(&q, 0), row(&q, 1), row(&q, 2), row(&q, 3)), (Some("s1".into()), Some("s2".into()), Some("s3".into()), Some("s4".into())));
        // A queue taken up from elsewhere (a jam room's window) has no rows.
        q.becomes(vec![track("x"), track("y")]);
        assert_eq!((row(&q, 0), row(&q, 1), row(&q, 2)), (None, None, None));
        // An empty row id would remove every copy of the song: it's no row.
        assert!(Entry::listed(track("x"), "PL1", Some(String::new())).row.is_none());
        assert!(Entry::listed(track("x"), "PL1", None).row.is_none());
        assert_eq!(Entry::listed(track("x"), "PL1", Some("s1".into())).row.unwrap().set_id, "s1");
    }

    fn hidden(ids: &[&str]) -> std::collections::HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn next_and_previous_step_past_hidden_songs() {
        let mut q = queue(&["a", "b", "c", "d"], 0, Repeat::Off);
        let h = hidden(&["b", "c"]);
        assert!(q.advance_past(&h));
        assert_eq!(q.index, Some(3));
        assert!(q.back_past(&h));
        assert_eq!(q.index, Some(0));
    }

    #[test]
    fn with_only_hidden_songs_left_the_queue_stays_on_the_song_playing() {
        let mut q = queue(&["a", "b", "c"], 0, Repeat::Off);
        assert!(!q.advance_past(&hidden(&["b", "c"])));
        assert_eq!(q.index, Some(0));
        q.index = Some(2);
        assert!(!q.back_past(&hidden(&["a", "b"])));
        assert_eq!(q.index, Some(2));
        // Repeat All comes round to the song playing, and with every song hidden it stops.
        let mut q = queue(&["a", "b", "c"], 0, Repeat::All);
        assert!(q.advance_past(&hidden(&["b", "c"])));
        assert_eq!(q.index, Some(0));
        assert!(!q.advance_past(&hidden(&["a", "b", "c"])));
        assert_eq!(q.index, Some(0));
    }

    #[test]
    fn an_explicit_song_left_to_finish_stays_when_only_hidden_songs_follow() {
        for repeat in [Repeat::Off, Repeat::All] {
            let mut q = queue(&["a", "b", "c", "d"], 1, repeat);
            q.tracks[1].explicit = true;
            q.hide_explicit = true;
            q.sel.rows = [2].into();
            assert!(!q.advance_past(&hidden(&["a", "c", "d"])));
            assert_eq!((ids(&q), q.index), (vec!["a", "b", "c", "d"], Some(1)));
            assert_eq!(q.current().map(|t| t.id.as_str()), Some("b"));
            assert_eq!(q.sel.rows, [2].into());
            assert!(!q.back_past(&hidden(&["a", "c", "d"])));
            assert_eq!((ids(&q), q.index), (vec!["a", "b", "c", "d"], Some(1)));
            // With a song to go to, it goes as it always did.
            assert!(q.advance_past(&hidden(&["c"])));
            assert_eq!((ids(&q), q.current().map(|t| t.id.as_str())), (vec!["a", "c", "d"], Some("d")));
        }
    }

    #[test]
    fn repeat_one_doesnt_replay_a_hidden_song() {
        let q = queue(&["a", "b"], 0, Repeat::One);
        assert!(q.repeats_one(&hidden(&[])));
        assert!(q.repeats_one(&hidden(&["b"])));
        assert!(!q.repeats_one(&hidden(&["a"])));
    }

    #[test]
    fn gapless_doesnt_stage_a_hidden_song() {
        let q = queue(&["a", "b", "c"], 0, Repeat::Off);
        assert_eq!(q.gapless_next(false, &hidden(&[])).map(|t| t.id.as_str()), Some("b"));
        // The song's end skips it instead, onto what plays.
        assert!(q.gapless_next(false, &hidden(&["b"])).is_none());
        let q = queue(&["a", "b"], 1, Repeat::All);
        assert_eq!(q.gapless_next(false, &hidden(&[])).map(|t| t.id.as_str()), Some("a"));
        assert!(q.gapless_next(false, &hidden(&["a"])).is_none());
    }
}
