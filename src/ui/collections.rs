//! Albums, playlists and Liked Music for the pages and playback: loading them
//! (see `lists`), and what arrives.

use std::collections::HashSet;

use crate::backend::{Collection, Req};
use crate::model::{Card, ShelfKind, Target, Track};

use super::lists::{Arrival, Done, LIBRARY_SONGS, LIKED_MUSIC, Opened, Start, Taken};
use super::queue::{Entry, QueueFill, QueueList, Row};
use super::{App, Dialog, shuffle};

/// "Playing from" for a playlist: a podcast's id says it's one, so this holds after a
/// restart too, before its page is opened again.
fn playlist_label(id: &str, opened_show: bool) -> &'static str {
    if opened_show || crate::ytm::is_show(id) {
        "podcast"
    } else {
        "playlist"
    }
}

impl App {
    /// Take `track` out of local playlist `id` and mark it removed until YouTube Music
    /// lists it gone. Returns the removed rows (or a synthetic row if not loaded whole).
    fn take_track_from_playlist(&mut self, id: &str, track: &Track) -> Vec<Taken> {
        let whole = !self.receiving(id);
        let taken = match self.lists.collection_mut(id).filter(|_| whole) {
            Some(c) => {
                let rows: Vec<usize> = (0..c.tracks.len()).filter(|&i| c.tracks[i].id == track.id).collect();
                let taken = super::lists::taken(c, &rows);
                c.remove_rows(&rows);
                taken
            }
            None => Vec::new(),
        };
        let taken = if taken.is_empty() { vec![Taken::song(track.clone())] } else { taken };
        if self.page_list() == Some(id) {
            self.selection.clear();
        }
        // A song taken out by the song (no setVideoId) has no row to hide, but its
        // videoId still adjusts "which playlists have this song".
        self.lists.edits.remove(id, &super::undo::items(&taken));
        taken
    }

    /// A song unticked in the Add to playlist dialog: out of playlist `id` at once, and
    /// out of YouTube Music's once the Undo is gone, as rows taken out on its page are.
    /// The playlist not kept here whole, or the song not in what's kept, it goes by the song.
    pub(super) fn untick(&mut self, id: String, track: &Track) {
        let taken = self.take_track_from_playlist(&id, track);
        let seq = self.start_removal(&id, &taken);
        self.toast_undo(tr!("status-removed-playlist"), super::undo::Undo::Removal { id, rows: taken, seq });
    }

    /// Apply the Add to playlist dialog's changes once Done is clicked, with one summary toast.
    pub(super) fn commit_playlist_picks(&mut self, tracks: &[Track], added: Vec<String>, removed: Vec<String>) {
        if added.is_empty() && removed.is_empty() {
            return;
        }
        // Single removal with no additions keeps its Undo toast.
        if added.is_empty() && removed.len() == 1 {
            if let Some(id) = removed.into_iter().next() {
                self.untick(id, &tracks[0]);
            }
            return;
        }
        for id in &added {
            if tracks.len() == 1 && self.removal_pending(id, &tracks[0].id) {
                // Ticked again while its untick can be undone: that's the Undo (an add
                // would find it there and the removal would still go).
                self.undo();
            } else {
                self.done_adds.sent(id, tracks);
                self.backend.request(Req::AddToPlaylist { playlist_id: id.clone(), tracks: tracks.to_vec(), duplicates: crate::ytm::Duplicates::Ask, done: true });
            }
        }
        for id in &removed {
            let taken = self.take_track_from_playlist(id, &tracks[0]);
            let items = super::undo::items(&taken);
            let seq = self.start_removal(id, &taken);
            self.backend.request(Req::RemoveFromPlaylist { playlist_id: id.clone(), items, seq });
        }
        let msg = match (added.len(), removed.len()) {
            (a, 0) => tr!("status-added-playlists", count = a as u64),
            (0, r) => tr!("status-removed-playlists", count = r as u64),
            _ => tr!("status-playlists-updated").to_owned(),
        };
        self.toast(msg);
    }

    /// YouTube Music added none of `tracks`, as some are in the playlist already: the
    /// listener chooses — add them anyway, skip those, or not. `from_done`: the Add to
    /// playlist dialog's Done sent it, maybe with adds to other playlists, whose
    /// questions come one by one.
    pub(super) fn already_in_playlist(&mut self, playlist_id: String, tracks: Vec<Track>, from_done: bool) {
        // Which ones: one song is that song; of more, the ones the copy kept here lists
        // (it may be out of date, so none found names none).
        let duplicates: Vec<String> = match &tracks[..] {
            [t] => vec![t.title.clone()],
            _ => self.lists.get(&playlist_id).map(|o| tracks.iter().filter(|t| o.c.tracks.iter().any(|s| s.id == t.id)).map(|t| t.title.clone()).collect()).unwrap_or_default(),
        };
        let cards = self.library.as_ref().map(|l| l.playlists.as_slice()).or(self.sidebar_cache.as_deref()).unwrap_or_default();
        let playlist_title = cards
            .iter()
            .find(|c| matches!(&c.target, Target::Playlist(p) if *p == playlist_id))
            .map(|c| c.title.clone())
            .or_else(|| self.lists.get(&playlist_id).map(|o| o.c.title.clone()))
            .unwrap_or_default();
        // Another dialog opened meanwhile stays, and the mini player shows none: Done's
        // question waits for it to close (even the Add to playlist dialog opened again, with
        // picks not made yet), and any other answer is a toast. Otherwise the Add to playlist
        // dialog gives way to the question for several songs, which ones are there being the
        // question; for one, it's ticked, and that says it's there.
        match &self.dialog {
            None if !self.mini.busy() => self.dialog = Some(Dialog::ConfirmAddDuplicates { playlist_id, playlist_title, tracks, duplicates }),
            _ if from_done => {
                self.done_adds.ask_later(Dialog::ConfirmAddDuplicates { playlist_id, playlist_title, tracks, duplicates });
            }
            Some(Dialog::PickPlaylist { tracks: picked, .. })
                if picked.len() > 1 && picked.len() == tracks.len() && picked.iter().all(|p| tracks.iter().any(|t| t.id == p.id)) =>
            {
                self.dialog = Some(Dialog::ConfirmAddDuplicates { playlist_id, playlist_title, tracks, duplicates });
            }
            _ => self.toast(if tracks.len() == 1 {
                format!("Not added: it's already in “{playlist_title}”")
            } else {
                "Nothing added: some of these songs are already in the playlist".to_owned()
            }),
        }
    }

    /// The listener's playlists songs can be added to, pinned ones first, that `query` matches.
    pub(super) fn playlists_to_add_to(&self, query: &str) -> Vec<Card> {
        let cards = self.library.as_ref().map_or(&[][..], |l| &l.playlists[..]);
        pinned_first(&self.pinned, cards, 0..cards.len())
            .into_iter()
            .map(|i| &cards[i])
            .filter(|c| matches!(&c.target, Target::Playlist(id) if id.starts_with("PL")))
            .filter(|c| query.trim().is_empty() || super::sorts::has_words(&c.title, query))
            .cloned()
            .collect()
    }

    /// What the queue was started from, while the song playing is one of it: what kind
    /// of thing it is ("playlist", "album", "artist"), its name, and where it opens.
    pub(super) fn playing_from(&self) -> Option<(&'static str, String, Target)> {
        let source = self.queue_source.as_ref().filter(|_| !self.queue.plays_elsewhere())?;
        let (kind, name) = self.source_label_and_name(source)?;
        Some((kind, name, source.clone()))
    }

    /// The source's kind word and name, from what's open, was played, or is in the
    /// sidebar: what the queue's header shows, and what a restart keeps.
    pub(super) fn source_label_and_name(&self, source: &Target) -> Option<(&'static str, String)> {
        let current = self.current();
        // Played straight from its card: the name came with its songs.
        let played = || self.played_title.as_ref().filter(|(t, _)| t == source).map(|(_, n)| n.clone());
        let (kind, name) = match source {
            Target::Playlist(id) if id == LIKED_MUSIC => ("playlist", "Liked Music".to_owned()),
            Target::Playlist(id) if id == LIBRARY_SONGS => ("playlist", "Songs".to_owned()),
            Target::Playlist(id) => {
                // Kept while it plays; the sidebar's list has the name if it went anyway.
                let sidebar = || {
                    let list = self.library.as_ref().map(|l| l.playlists.as_slice()).or(self.sidebar_cache.as_deref()).unwrap_or_default();
                    list.iter().find(|c| matches!(&c.target, Target::Playlist(p) if p == id)).map(|c| c.title.clone())
                };
                let opened = self.opened(id);
                (playlist_label(id, opened.is_some_and(|o| o.c.is_show())), opened.map(|o| o.c.title.clone()).or_else(played).or_else(sidebar)?)
            }
            Target::Album(id) => {
                let from_song = || current?.album.as_ref().filter(|a| a.id.as_deref() == Some(id.as_str())).map(|a| a.name.clone());
                ("album", self.opened(id).map(|o| o.c.title.clone()).or_else(played).or_else(from_song)?)
            }
            Target::Artist(id) => {
                let from_song = || current?.artists.iter().find(|a| a.id.as_deref() == Some(id.as_str())).map(|a| a.name.clone());
                ("artist", self.artist.as_ref().filter(|a| &a.id == id).map(|a| a.name.clone()).or_else(played).or_else(from_song)?)
            }
            Target::Song(_) => return None,
        };
        (!name.trim().is_empty()).then_some((kind, name))
    }

    /// Load an album or playlist, unless a load of it is under way. `changed`: if one is,
    /// it's loaded once more afterwards.
    pub(super) fn load_list(&mut self, id: &str, album: bool, changed: bool) {
        if let Some(s) = self.lists.load(id, album, changed) {
            self.start_load(s);
        }
    }

    /// Opening an album or playlist page: loaded unless a copy from the last few minutes is kept.
    pub(super) fn visit_list(&mut self, id: &str, album: bool) {
        if let Some(s) = self.lists.visit(id, album, std::time::Instant::now()) {
            self.start_load(s);
        }
    }

    fn start_load(&self, s: Start) {
        self.backend.request(match s.album {
            true => Req::Album { id: s.id, load: s.load },
            false => Req::Playlist { id: s.id, load: s.load, stream: s.stream },
        });
    }

    pub(super) fn opened(&self, id: &str) -> Option<&Opened> {
        self.lists.get(id)
    }

    /// More of the kept copy is still coming in, page by page.
    pub(super) fn receiving(&self, id: &str) -> bool {
        self.lists.receiving(id)
    }

    /// Liked Music: kept like any playlist, and also the Library's liked songs and the
    /// hearts everywhere. `changed`: load it again even if a load is under way.
    pub(super) fn request_liked(&mut self, changed: bool) {
        if self.logged_in {
            self.load_list(LIKED_MUSIC, false, changed);
        }
    }

    /// Likes made here show at once, in the hearts and in Liked Music as kept. (A whole
    /// reload asked for just before can still come back without them.)
    pub(super) fn set_liked(&mut self, tracks: &[Track], like: bool) {
        log::debug!("like={like}: {} songs, e.g. {:?}", tracks.len(), tracks.iter().take(3).map(|t| &t.id).collect::<Vec<_>>());
        let store = !tracks.is_empty();
        for t in tracks {
            if like {
                self.liked.insert(t.id.clone());
                if !crate::local::is_local(&t.id) {
                    // a like says more than a play; the taste keeps the newest fifty
                    self.listening.liked(t.clone());
                }
            } else {
                self.liked.remove(&t.id);
                self.listening.unliked(&t.id);
            }
        }
        if store {
            self.store_listening();
        }
        self.lists.set_liked(tracks, like);
    }

    /// Play a kept album or playlist from the start; one still coming in fills the queue
    /// as the rest arrives.
    pub(super) fn play_opened(&mut self, id: String, shuffled: bool) {
        let Some(o) = self.opened(&id).filter(|o| !o.c.tracks.is_empty()) else { return };
        let tracks = o.c.tracks.clone();
        // A playlist still coming in keeps its other songs following — onto the
        // queue here, or over to the phone playing it as the pages land.
        let fill = self.receiving(&id).then(|| QueueFill { id: id.clone(), load: o.load, shuffled, ran_out: false });
        let is_album = o.c.is_album;
        // A collection started while a phone shows plays there — the order it
        // was asked for (shuffled or not) goes over as picked, and the phone's
        // own rules govern what it hides.
        if self.steered().is_some() {
            let mut remote = tracks;
            if shuffled {
                shuffle(&mut remote);
            }
            self.play_remote(remote, 0, fill);
            return;
        }
        let target = if is_album { Target::Album(id) } else { Target::Playlist(id) };
        self.queue_list = QueueList::of(&target);
        self.queue_source = Some(target);
        // Each song its row first, then the shuffle: the rows travel with their songs.
        let mut entries = self.listed(tracks);
        if shuffled {
            let original: Vec<_> = entries.iter().map(|e| e.track.clone()).collect();
            shuffle(&mut entries);
            self.play_list_shuffled(entries, 0, fill, original);
        } else {
            self.play_list_filling(entries, 0, fill);
        }
    }

    /// `tracks` to play, from the playlist the queue now plays from: each knows its row
    /// when they're all of that playlist as kept here, in its order. Only for songs taken
    /// from the kept copy itself: a fresh fetch can have a song's copies in another order.
    pub(super) fn listed(&self, tracks: Vec<Track>) -> Vec<Entry> {
        let kept = match &self.queue_source {
            Some(Target::Playlist(id)) => self.opened(id).map(|o| &o.c).filter(|c| same_rows(c, &tracks)),
            _ => None,
        };
        match kept {
            Some(c) => tracks.into_iter().zip(&c.set_ids).map(|(t, s)| Entry::listed(t, &c.id, s.clone())).collect(),
            None => tracks.into_iter().map(Entry::from).collect(),
        }
    }

    /// Where `row` is in your own playlist, when Remove from playlist can take it out
    /// there: as on the playlist's page, and not in someone else's room.
    pub(super) fn own_row(&self, row: &Row) -> Option<usize> {
        self.editing().then(|| own_row_in(&self.lists, self.deleting(), row))?
    }

    /// Signed in, and not in someone else's room: your own playlists can be changed.
    pub(super) fn editing(&self) -> bool {
        self.logged_in && !self.jam.follows()
    }

    /// The album or playlist on screen.
    pub(super) fn current_collection(&mut self) -> Option<&mut Collection> {
        let id = self.page_list()?.to_owned();
        self.lists.collection_mut(&id)
    }

    /// An album or playlist (or a playlist's first page) came in. Only the load under way
    /// counts: one from before a sign-in change or a deletion is dropped.
    pub(super) fn collection_in(&mut self, load: u64, c: Collection, more: bool) {
        let id = c.id.clone();
        let keep = self.keep_lists();
        let keep: Vec<&str> = keep.iter().map(String::as_str).collect();
        let Some(arrival) = self.lists.arrived(load, c, more, &keep) else { return };
        if id == LIBRARY_SONGS {
            self.hide_removing_songs();
        }
        if self.page_list() == Some(id.as_str()) {
            self.loading = false;
        }
        if id == LIKED_MUSIC
            && let Some(o) = self.lists.get(LIKED_MUSIC)
        {
            self.liked = o.c.tracks.iter().map(|t| t.id.clone()).collect();
            log::debug!("hearts: {} liked (from Liked Music's first page or whole copy)", self.liked.len());
        }
        if let Arrival::Done(done) = arrival {
            self.load_done(&id, done);
        }
        // Its card's play button was pressed before it was here.
        if let Some((Target::Playlist(p), shuffled, _)) = &self.play_pending
            && *p == id
        {
            let shuffled = *shuffled;
            self.play_pending = None;
            self.play_opened(id, shuffled);
        }
    }

    /// A playlist's next page: onto the kept copy, and onto the queue when that was played
    /// before all of it was in. An empty last one also ends a load that failed.
    pub(super) fn collection_more(&mut self, id: String, load: u64, tracks: Vec<Track>, set_ids: Vec<Option<String>>, more: bool) {
        let keep = self.keep_lists();
        let keep: Vec<&str> = keep.iter().map(String::as_str).collect();
        let Some(page) = self.lists.page(&id, load, tracks, set_ids, more, &keep) else { return };
        if id == LIBRARY_SONGS {
            self.hide_removing_songs();
        }
        if id == LIKED_MUSIC {
            if page.kept {
                self.liked.extend(page.tracks.iter().map(|t| t.id.clone()));
            }
            log::debug!("hearts: {} liked", self.liked.len());
        }
        self.fill_queue(&id, load, page.tracks, page.set_ids, more);
        if let Some(done) = page.done {
            self.load_done(&id, done);
        }
    }

    /// An album or playlist load ended. One that changed meanwhile loads again; one that
    /// failed before anything came leaves its page with the retry.
    fn load_done(&mut self, id: &str, done: Done) {
        match done {
            Done::Kept => {}
            Done::Reload(s) => self.start_load(s),
            Done::NotKept => {
                if matches!(&self.play_pending, Some((Target::Playlist(p), ..)) if p == id) {
                    self.play_pending = None;
                }
                if self.page_list() == Some(id) {
                    self.loading = false;
                    self.load_failed = true;
                }
            }
        }
    }

    /// The kept albums and playlists not to drop for room: the page on screen and what's playing.
    fn keep_lists(&self) -> Vec<String> {
        let playing = match &self.queue_source {
            Some(Target::Album(id) | Target::Playlist(id)) => Some(id.clone()),
            _ => None,
        };
        self.page_list().map(str::to_owned).into_iter().chain(playing).collect()
    }

    /// The next songs of a playlist played before all of it was in join the queue.
    fn fill_queue(&mut self, id: &str, load: u64, tracks: Vec<Track>, set_ids: Vec<Option<String>>, more: bool) {
        // While the player shows a phone, the queue on screen is its mirror: a
        // page goes where the fill it belongs to lives — the desktop queue set
        // aside with steering, or over to the phone taking its playlist from
        // this screen — and never into the mirror, which the next frame would
        // only throw away.
        if self.steered().is_some() {
            match self.steer_fill_page(id, load, &tracks, &set_ids, more) {
                super::steer::SteerPage::Saved => return,
                super::steer::SteerPage::Remote => {
                    self.connect.link.remote_play_async(tracks, 0, 0.0, "queue");
                    return;
                }
                // The page waits with the list it belongs to, sent once the
                // phone has taken it.
                super::steer::SteerPage::Held => return,
                super::steer::SteerPage::None => {}
            }
        }
        let tracks: Vec<Entry> = tracks.into_iter().zip(set_ids.into_iter().chain(std::iter::repeat(None))).map(|(t, s)| Entry::listed(t, id, s)).collect();
        let playing_it = self.queue_source == Some(Target::Playlist(id.to_owned()));
        let saved = match &mut self.undo {
            Some(super::undo::Undo::Queue(saved)) => Some(saved),
            _ => None,
        };
        let Some(filled) = self.queue.fill_saved(saved, id, load, tracks, more, playing_it) else { return };
        if filled.ran_out {
            self.next();
        } else if filled.was_at_end && !self.buffering {
            self.prefetch_next();
        }
        self.top_up();
    }

    pub(super) fn request_library(&mut self) {
        self.library_requested = std::time::Instant::now();
        self.backend.request(Req::Library);
    }

    pub(super) fn preferred_artist_ids(&self) -> Vec<String> {
        let mut ids = HashSet::new();
        if let Some(home) = &self.home {
            for shelf in &home.shelves {
                if shelf.title != "Listen again" && shelf.title != "Quick picks" { continue; }
                match &shelf.kind {
                    ShelfKind::Cards(cards) => {
                        for card in cards {
                            ids.extend(card.links.iter().filter_map(|link| link.id.clone()));
                            if let Target::Song(track) = &card.target {
                                ids.extend(track.artists.iter().filter_map(|artist| artist.id.clone()));
                            }
                        }
                    }
                    ShelfKind::Songs { tracks, .. } => {
                        for track in tracks {
                            ids.extend(track.artists.iter().filter_map(|artist| artist.id.clone()));
                        }
                    }
                }
            }
        }
        ids.into_iter().collect()
    }
}

/// The playlist cards `order`ed (indices into `cards`), the `pinned` ones first in the
/// order they're pinned in.
pub(super) fn pinned_first(pinned: &[String], cards: &[Card], order: impl IntoIterator<Item = usize>) -> Vec<usize> {
    let rank = |i: usize| match &cards[i].target {
        Target::Playlist(id) => pinned.iter().position(|p| p == id),
        _ => None,
    };
    let mut order: Vec<usize> = order.into_iter().collect();
    // Stable: the rest keep their order.
    order.sort_by_key(|&i| rank(i).unwrap_or(usize::MAX));
    order
}

/// Where `row` is in your own playlist as kept in `lists`, unless that one waits to be
/// deleted (`deleting`).
pub(super) fn own_row_in(lists: &super::lists::Lists, deleting: Option<&str>, row: &Row) -> Option<usize> {
    let c = &lists.get(&row.playlist).filter(|_| deleting != Some(row.playlist.as_str()))?.c;
    if !c.owned || c.is_album {
        return None;
    }
    c.set_ids.iter().position(|s| s.as_deref() == Some(row.set_id.as_str()))
}

/// `tracks` are `c`'s songs, all of them in its order, and each row of it has its id.
fn same_rows(c: &Collection, tracks: &[Track]) -> bool {
    c.tracks.len() == tracks.len() && c.set_ids.len() == tracks.len() && c.tracks.iter().zip(tracks).all(|(a, b)| a.id == b.id)
}

/// How long a playlist made here is kept in the library's list when YouTube Music's own
/// list doesn't have it.
const MADE_FOR: std::time::Duration = std::time::Duration::from_secs(120);

/// `listed` (the library's playlists) with the ones made here lately (`made`) that it
/// lacks, newest first, ahead of the listener's other playlists and after Liked Music
/// and the like. `made` forgets the ones `listed` has by itself, and the old ones.
/// `listed` is the server's own list: one it lists has its card from the server for
/// good, so its marker retires here. A copy this app filled in itself (the library's
/// while a reload is on its way, last launch's sidebar) goes through [`add_made`]
/// instead — what it holds was put there, not said.
pub(super) fn keep_made(listed: &mut Vec<Card>, made: &mut Vec<(Card, std::time::Instant)>) {
    let has = |cards: &[Card], card: &Card| cards.iter().any(|c| c.target == card.target);
    made.retain(|(card, at)| at.elapsed() < MADE_FOR && !has(listed, card));
    add_made(listed, made);
}

/// `listed` with the ones made here lately that it lacks, newest first, ahead of the
/// listener's other playlists and after Liked Music and the like — only put in, never
/// a marker retired: the server's list is what acknowledges a playlist, a local copy
/// of it isn't (one made after the copy filled in would be lost from the interface
/// when the next server list still lacked it).
pub(super) fn add_made(listed: &mut Vec<Card>, made: &mut [(Card, std::time::Instant)]) {
    let has = |cards: &[Card], card: &Card| cards.iter().any(|c| c.target == card.target);
    let at = listed.iter().position(|c| matches!(&c.target, Target::Playlist(id) if id.starts_with("PL"))).unwrap_or(listed.len());
    for (card, made_at) in made.iter() {
        if made_at.elapsed() < MADE_FOR && !has(listed, card) {
            listed.insert(at, card.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::lists::Lists;
    use super::super::queue::{Entry, Queue, Repeat, Row};
    use super::{own_row_in, pinned_first, playlist_label, same_rows};
    use crate::backend::Collection;
    use crate::model::{Card, Target, Track};

    #[test]
    fn pinned_playlists_come_first() {
        let card = |id: &str| Card { title: String::new(), subtitle: String::new(), thumbs: Vec::new(), target: Target::Playlist(id.into()), round: false, links: Vec::new(), album: None };
        let cards = [card("a"), card("b"), card("c"), card("d")];
        let pinned = ["d".to_owned(), "b".to_owned(), "gone".to_owned()];
        assert_eq!(pinned_first(&pinned, &cards, 0..4), [3, 1, 0, 2]);
        // Sorted some other way, the rest keep that order.
        assert_eq!(pinned_first(&pinned, &cards, [2, 1, 0, 3]), [3, 1, 2, 0]);
        assert_eq!(pinned_first(&[], &cards, 0..4), [0, 1, 2, 3]);
    }

    #[test]
    fn a_podcast_plays_from_a_podcast_before_its_page_opens() {
        // After a restart nothing is open: the saved id alone says it's a show.
        assert_eq!(playlist_label("MPSPPL123", false), "podcast");
        assert_eq!(playlist_label("PL123", false), "playlist");
        assert_eq!(playlist_label("PL123", true), "podcast");
    }

    fn track(id: &str) -> Track {
        Track { id: id.into(), title: id.into(), ..Default::default() }
    }

    fn playlist(id: &str, rows: &[(&str, Option<&str>)], owned: bool) -> Collection {
        Collection {
            id: id.into(),
            is_album: false,
            save_id: None,
            title: String::new(),
            subtitle: String::new(),
            artists: vec![],
            description: None,
            thumbs: vec![],
            tracks: rows.iter().map(|(v, _)| track(v)).collect(),
            set_ids: rows.iter().map(|(_, s)| s.map(str::to_owned)).collect(),
            count: Some(rows.len() as u64),
            owned,
            sorts: Vec::new(),
            suggestions_token: None,
        }
    }

    fn kept(c: Collection) -> Lists {
        let mut lists = Lists::default();
        let load = lists.load(&c.id.clone(), false, false).unwrap().load;
        lists.arrived(load, c, false, &[]);
        lists
    }

    /// The queue playing `c` from row `start`, each entry knowing its row.
    fn playing(c: &Collection, start: usize) -> Queue {
        let mut q = Queue::new(Repeat::Off);
        assert!(q.replace(c.tracks.iter().zip(&c.set_ids).map(|(t, s)| Entry::listed(t.clone(), &c.id, s.clone())).collect(), start, None));
        q
    }

    /// The playlist row the queue's song at `i` would take out.
    fn row_of(lists: &Lists, q: &Queue, i: usize) -> Option<usize> {
        own_row_in(lists, None, q.row(i)?.as_ref())
    }

    #[test]
    fn a_queued_song_takes_out_its_own_row_after_the_queue_changes() {
        // [X, Y, X] played from Y.
        let pl = playlist("PL1", &[("x", Some("s1")), ("y", Some("s2")), ("x", Some("s3"))], true);
        let lists = kept(pl);
        let mut q = playing(&lists.get("PL1").unwrap().c, 1);
        // The first X taken out of the queue only: the X left is the playlist's last row.
        assert!(q.remove(0).is_some());
        assert_eq!(q.tracks[1].id, "x");
        assert_eq!(row_of(&lists, &q, 1), Some(2));

        // Dragged around and shuffled, each X still knows its row.
        let mut q = playing(&lists.get("PL1").unwrap().c, 1);
        assert!(q.move_track(2, 0));
        assert!(q.move_track(1, 3));
        q.shuffle_toggle();
        q.shuffle_toggle();
        let mut rows: Vec<(String, Option<usize>)> = (0..q.tracks.len()).map(|i| (q.tracks[i].id.clone(), row_of(&lists, &q, i))).collect();
        rows.sort();
        assert_eq!(rows, [("x".into(), Some(0)), ("x".into(), Some(2)), ("y".into(), Some(1))]);
    }

    #[test]
    fn only_a_row_of_your_own_playlist_still_there_can_come_out() {
        let rows = [("x", Some("s1")), ("y", None), ("x", Some("s3"))];
        let row = |set: &str| Row { playlist: "PL1".into(), set_id: set.into(), video: "x".into() };
        let lists = kept(playlist("PL1", &rows, true));
        assert_eq!(own_row_in(&lists, None, &row("s3")), Some(2));
        assert_eq!(own_row_in(&lists, None, &row("s9")), None);
        // Waiting to be deleted.
        assert_eq!(own_row_in(&lists, Some("PL1"), &row("s3")), None);
        // Someone else's playlist, an album, one not kept here.
        assert_eq!(own_row_in(&kept(playlist("PL1", &rows, false)), None, &row("s3")), None);
        let mut album = playlist("PL1", &rows, true);
        album.is_album = true;
        assert_eq!(own_row_in(&kept(album), None, &row("s3")), None);
        assert_eq!(own_row_in(&Lists::default(), None, &row("s3")), None);
        // Taken out on its page meanwhile: the other X stays where it is.
        let mut lists = kept(playlist("PL1", &rows, true));
        lists.collection_mut("PL1").unwrap().remove_rows(&[0]);
        assert_eq!(own_row_in(&lists, None, &row("s1")), None);
        assert_eq!(own_row_in(&lists, None, &row("s3")), Some(1));
    }

    #[test]
    fn rows_are_known_only_for_all_of_the_playlist_in_its_order() {
        let c = playlist("PL1", &[("x", Some("s1")), ("y", Some("s2")), ("x", Some("s3"))], true);
        assert!(same_rows(&c, &c.tracks));
        assert!(!same_rows(&c, &c.tracks[1..]));
        assert!(!same_rows(&c, &[track("y"), track("x"), track("x")]));
    }

    #[test]
    fn a_playlist_made_here_stays_listed_until_the_library_has_it() {
        use super::{MADE_FOR, add_made, keep_made};
        use std::time::{Duration, Instant};
        let card = |id: &str| Card { title: id.into(), subtitle: String::new(), thumbs: Vec::new(), target: Target::Playlist(id.into()), round: false, links: Vec::new(), album: None };
        let ids = |cards: &[Card]| cards.iter().map(|c| c.title.clone()).collect::<Vec<_>>();
        // A library loaded before YouTube Music lists them: both are put in, the newer
        // first, after Liked Music.
        let mut made = vec![(card("PLa"), Instant::now()), (card("PLb"), Instant::now())];
        let mut listed = vec![card("LM"), card("PLold")];
        keep_made(&mut listed, &mut made);
        assert_eq!(ids(&listed), ["LM", "PLb", "PLa", "PLold"]);
        assert_eq!(made.len(), 2);
        // Putting them in again doesn't double them (a copy filled in here takes the
        // insertions only — the server's list is what retires a marker).
        add_made(&mut listed, &mut made);
        assert_eq!(ids(&listed), ["LM", "PLb", "PLa", "PLold"]);
        assert_eq!(made.len(), 2, "a local copy retires no marker");
        // Once the library lists one itself, its own card is the one shown.
        let mut made = vec![(card("PLa"), Instant::now())];
        let mut listed = vec![card("LM"), card("PLa"), card("PLold")];
        keep_made(&mut listed, &mut made);
        assert_eq!(ids(&listed), ["LM", "PLa", "PLold"]);
        assert!(made.is_empty());
        // One it never lists (deleted elsewhere, say) is let go after a while.
        let Some(long_ago) = Instant::now().checked_sub(MADE_FOR + Duration::from_secs(1)) else { return };
        let mut made = vec![(card("PLa"), long_ago)];
        let mut listed = vec![card("LM")];
        keep_made(&mut listed, &mut made);
        assert_eq!(ids(&listed), ["LM"]);
        assert!(made.is_empty());
    }

    #[test]
    fn a_copy_this_app_filled_in_never_retires_a_marker() {
        use super::add_made;
        use std::time::Instant;
        let card = |id: &str| Card { title: id.into(), subtitle: String::new(), thumbs: Vec::new(), target: Target::Playlist(id.into()), round: false, links: Vec::new(), album: None };
        let ids = |cards: &[Card]| cards.iter().map(|c| c.title.clone()).collect::<Vec<_>>();
        // Create A, then B before the server lists either: B's insertion must not take
        // A's marker — the server's next list still lacking A would drop it otherwise.
        let mut made = vec![(card("PLa"), Instant::now())];
        let mut listed = vec![card("LM")];
        add_made(&mut listed, &mut made);
        assert_eq!(ids(&listed), ["LM", "PLa"]);
        made.push((card("PLb"), Instant::now()));
        add_made(&mut listed, &mut made);
        assert_eq!(ids(&listed), ["LM", "PLb", "PLa"]);
        assert_eq!(made.len(), 2, "the copy's own insertions retire nothing");
        // The server's list still lacking both: both stay in, A's marker included.
        let mut server = vec![card("LM")];
        super::keep_made(&mut server, &mut made);
        assert_eq!(ids(&server), ["LM", "PLb", "PLa"]);
        assert_eq!(made.len(), 2);
    }
}
