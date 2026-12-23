//! Undo for what has no button to take it back: songs out of the queue, the queue
//! cleared, songs out of your playlist, a like taken away, a playlist deleted. The toast
//! saying so has the Undo (Ctrl+Z too, while it shows). YouTube Music is only told once
//! the toast goes, the next one comes or the app closes: until then it's all here, and
//! Undo just puts it back as it was.

use crate::backend::{Library, Req};
use crate::model::{Card, Target, Track};

use super::lists::{self, LIBRARY_SONGS, LIKED_MUSIC, Lists, Taken, Unliked};
use super::{App, LibTab, Page, queue, saved};

pub enum Undo {
    Queue(queue::Saved),
    /// Likes taken away: the effective likes and Liked Music membership can differ.
    Unlike { liked: Vec<String>, members: Vec<String>, was: Unliked, taste: Vec<(usize, Track)>, send: Req },
    /// Rows taken out of a playlist. `seq`: the removal intent's number.
    Removal { id: String, rows: Vec<Taken>, seq: u64 },
    /// A playlist deleted, and its card with its place in the library.
    Delete { id: String, card: Option<(usize, Card)> },
    /// An artist blocked out of recommendations, until the toast is done.
    Block { name: String },
    /// A song, album or playlist removed from the library.
    RemoveFromLibrary {
        target: Box<Target>,
        /// The album's browse id when removing an album (directly or via its `save_id` playlist).
        album_id: Option<String>,
        /// Its card and place in `library.albums` or `library.playlists` (or `sidebar_cache`).
        card: Option<(usize, Box<Card>)>,
        /// Rows taken out of `LIBRARY_SONGS` when removing a song.
        rows: Vec<Taken>,
        /// Removed again while an earlier removal was on its way (saved again meanwhile):
        /// should that one go through, Undo must save it again on YouTube Music too.
        after_removal: bool,
    },
}

impl Undo {
    /// What tells YouTube Music, now that it stands.
    fn into_req(self) -> Option<Req> {
        match self {
            Undo::Queue(_) => None,
            Undo::Unlike { send, .. } => Some(send),
            Undo::Removal { id, rows, seq } => Some(Req::RemoveFromPlaylist { items: items(&rows), playlist_id: id, seq }),
            Undo::Delete { id, .. } => Some(Req::DeletePlaylist(id)),
            // A block tells no one but the taste, and the taste lives here.
            Undo::Block { .. } => None,
            Undo::RemoveFromLibrary { target, .. } => Some(Req::SaveToLibrary { target: *target, save: false }),
        }
    }
}

/// Rows taken out, as YouTube Music is told of them.
pub(super) fn items(rows: &[Taken]) -> Vec<(String, String)> {
    rows.iter().map(|t| (t.track.id.clone(), t.set_id.clone().unwrap_or_default())).collect()
}

/// Whether two library items are the same one: a song by its video id, as the rows of
/// different pages carry it with different details.
fn same_library_item(a: &Target, b: &Target) -> bool {
    match (a, b) {
        (Target::Song(x), Target::Song(y)) => x.id == y.id,
        _ => a == b,
    }
}

/// What a removal from the library took out here, kept to put back.
#[derive(Default)]
pub struct LibraryTaken {
    album_id: Option<String>,
    card: Option<(usize, Box<Card>)>,
    rows: Vec<Taken>,
}

/// A removal from the library sent to YouTube Music, not answered yet.
struct InFlight {
    target: Target,
    album_id: Option<String>,
    /// What it took out here; taken back out when it's saved again meanwhile.
    taken: LibraryTaken,
    /// Saved again meanwhile, by this target: saved once the removal is answered, as sent
    /// now it could land first, and the song's toggle still says it's saved.
    resave: Option<Target>,
}

/// What to do once YouTube Music answered a removal from the library.
#[derive(Debug, PartialEq)]
pub enum Answered {
    /// Not one sent from here (signed out since, say).
    Unknown,
    /// It stands, or failed with what it took out already back.
    Done,
    /// Save it again, by this target: it was saved again while the removal was on its way.
    Save(Target),
    /// It failed: put back what it took out.
    PutBack(LibraryTaken),
}

impl std::fmt::Debug for LibraryTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryTaken").field("album_id", &self.album_id).field("card", &self.card.is_some()).field("rows", &self.rows.len()).finish()
    }
}

impl PartialEq for LibraryTaken {
    fn eq(&self, other: &Self) -> bool {
        self.album_id == other.album_id && self.card == other.card && items(&self.rows) == items(&other.rows)
    }
}

/// Removals from the library sent to YouTube Music and not answered yet. Which one a
/// target is goes by `same`: given the removal's target and album, whether it's that one.
#[derive(Default)]
pub struct LibraryRemovals(Vec<InFlight>);

impl LibraryRemovals {
    pub fn sent(&mut self, target: Target, taken: LibraryTaken) {
        self.0.push(InFlight { album_id: taken.album_id.clone(), target, taken, resave: None });
    }

    fn find(&mut self, same: impl Fn(&Target, Option<&str>) -> bool) -> Option<&mut InFlight> {
        self.0.iter_mut().find(|r| same(&r.target, r.album_id.as_deref()))
    }

    /// Saved again (as `target`) while its removal is on its way: the removal's target and
    /// what it took out, to put back here now, and it's saved once the removal is answered.
    /// `None`: none on its way.
    pub fn save_again(&mut self, target: &Target, same: impl Fn(&Target, Option<&str>) -> bool) -> Option<(Target, LibraryTaken)> {
        let r = self.find(same)?;
        r.resave = Some(target.clone());
        Some((r.target.clone(), std::mem::take(&mut r.taken)))
    }

    /// Removed again before the first removal was answered: it's no longer saved after.
    /// `true`: one was on its way.
    pub fn remove_again(&mut self, same: impl Fn(&Target, Option<&str>) -> bool) -> bool {
        let Some(r) = self.find(same) else { return false };
        r.resave = None;
        true
    }

    /// The Undo of removing `target` again, made `after_removal` an earlier one was on its
    /// way: saved once that one is answered, if it still is; the target to save now if that
    /// one went through already, as YouTube Music took it out.
    pub fn undo_removal(&mut self, target: &Target, same: impl Fn(&Target, Option<&str>) -> bool, after_removal: bool) -> Option<Target> {
        match self.save_again(target, same) {
            Some(_) => None,
            None => after_removal.then(|| target.clone()),
        }
    }

    /// The Undo of removing `target` is gone: `true` when the removal is to be sent, and it's
    /// kept as on its way. Made `after_removal` an earlier one was on its way that has gone
    /// through since: YouTube Music took it out already, nothing to send.
    pub fn expired(&mut self, target: Target, taken: LibraryTaken, same: impl Fn(&Target, Option<&str>) -> bool, after_removal: bool) -> bool {
        if after_removal && self.find(same).is_none() {
            return false;
        }
        self.sent(target, taken);
        true
    }

    /// YouTube Music answered the removal of `target`: `ok`, it took it.
    pub fn answered(&mut self, target: &Target, ok: bool) -> Answered {
        let Some(i) = self.0.iter().position(|r| same_library_item(&r.target, target)) else {
            return Answered::Unknown;
        };
        let r = self.0.remove(i);
        match (ok, r.resave) {
            (true, Some(save)) => match self.0.iter().position(|r| same_library_item(&r.target, target)) {
                // Another removal of the same thing still on its way: the resave rides
                // it — sent now, the requests run as separate tasks, and the stale
                // removal could land after the save and take it out again.
                Some(rest) => {
                    self.0[rest].resave = self.0[rest].resave.clone().or(Some(save));
                    Answered::Done
                }
                None => Answered::Save(save),
            },
            (true, None) | (false, Some(_)) => Answered::Done,
            (false, None) => Answered::PutBack(r.taken),
        }
    }
}

/// What putting back a removal from the library leaves to do: Library › Songs got rows
/// back (`songs`), or it or the library must load again to show it.
#[derive(Debug, Default, PartialEq)]
struct PutBack {
    songs: bool,
    reload_songs: bool,
    reload_library: bool,
}

/// Put back here what removing `target` from the library took out: its rows in Library ›
/// Songs, or its card in the library (or the sidebar's), and the album shown saved again.
fn put_back_library(lists: &mut Lists, library: Option<&mut Library>, sidebar: Option<&mut Vec<Card>>, target: &Target, taken: LibraryTaken) -> PutBack {
    let mut done = PutBack::default();
    let LibraryTaken { album_id, card, rows } = taken;
    match target {
        Target::Song(t) => {
            saved::set_removing_song(&t.id, false);
            if !rows.is_empty() {
                lists.put_back(LIBRARY_SONGS, rows);
                done.songs = true;
            } else if lists.known(LIBRARY_SONGS) {
                // Loaded since and left out of it: it comes back with a reload.
                done.reload_songs = true;
            }
        }
        Target::Album(_) | Target::Playlist(_) => {
            let cards = if let Some(aid) = &album_id {
                saved::set_album(aid, true);
                library.map(|l| &mut l.albums)
            } else {
                library.map(|l| &mut l.playlists).or(sidebar)
            };
            match (cards, card) {
                // Listed again already (a library load meanwhile): not twice.
                (Some(cards), Some((_, card))) if cards.iter().any(|c| c.target == card.target) => {}
                (Some(cards), Some((i, card))) => cards.insert(i.min(cards.len()), *card),
                _ => done.reload_library = true,
            }
        }
        Target::Artist(_) => {}
    }
    done
}

/// The Undo standing, taken out with what it took out here, when it's of removing `target`
/// (the target of a removal YouTube Music just refused) from the library again.
fn removed_again(undo: &mut Option<Undo>, target: &Target) -> Option<(Target, LibraryTaken)> {
    let Some(Undo::RemoveFromLibrary { target: pending, album_id, .. }) = undo else { return None };
    let album = matches!(target, Target::Album(id) if album_id.as_deref() == Some(id));
    if !(same_library_item(pending, target) || album) {
        return None;
    }
    let Some(Undo::RemoveFromLibrary { target, album_id, card, rows, .. }) = undo.take() else { return None };
    Some((*target, LibraryTaken { album_id, card, rows }))
}

impl App {
    pub(super) fn toast_undo(&mut self, msg: impl Into<String>, undo: Undo) {
        self.toast(msg);
        self.undo = Some(undo);
    }

    /// The Undo stands: what it would take back here goes with it, and what tells
    /// YouTube Music.
    fn take_undo_request(&mut self) -> Option<Req> {
        let undo = self.undo.take()?;
        // A playlist deleted here leaves the made list too (#974).
        if let Undo::Delete { id, .. } = &undo {
            self.made_playlists.retain(|(c, _)| !matches!(&c.target, Target::Playlist(p) if p == id));
        }
        // A song removed from the library stays shown as removed until YouTube Music answers,
        // and what it took out is kept to put back if it refuses.
        if let Undo::RemoveFromLibrary { target, album_id, card, rows, after_removal } = undo {
            let req = Req::SaveToLibrary { target: (*target).clone(), save: false };
            let same = self.same_removal(&target);
            if !self.library_removals.expired(*target, LibraryTaken { album_id, card, rows }, same, after_removal) {
                // Removed on YouTube Music already: no answer comes to show it removed.
                if let Req::SaveToLibrary { target: Target::Song(t), .. } = &req {
                    saved::set_removing_song(&t.id, false);
                }
                return None;
            }
            return Some(req);
        }
        undo.into_req()
    }

    /// The toast's Undo is gone (or about to be): what it could take back stands, and
    /// YouTube Music is told.
    pub(super) fn settle(&mut self) {
        let Some(req) = self.take_undo_request() else { return };
        // Hidden through loads until YouTube Music lists them gone: it's only told now.
        // The removal intent stays until its answer comes, so the dialog's tick and
        // membership answer keep honouring the untick while the request is in flight.
        if let Req::RemoveFromPlaylist { playlist_id, items, .. } = &req {
            self.lists.edits.remove(playlist_id, items);
        }
        self.send_rating_edit(req);
    }

    /// The same, waited for: the app closing, or signing out or switching channel,
    /// can't leave it to go after.
    pub(super) fn settle_now(&mut self) {
        if let Some(req) = self.take_undo_request() {
            self.backend.request_now(req);
        }
    }

    /// The playlists the sidebar and Library show: the library's, or last launch's.
    pub(super) fn playlist_cards(&mut self) -> Option<&mut Vec<Card>> {
        self.library.as_mut().map(|l| &mut l.playlists).or(self.sidebar_cache.as_mut())
    }

    /// Likes of `tracks` taken away here at once, and from YouTube Music (by `send`) once
    /// the Undo is gone.
    pub(super) fn unlike_soon(&mut self, tracks: Vec<Track>, send: Req) {
        // Save the actual taste entries and their positions; undo isn't a new like.
        let taste = self.listening.liked.iter().enumerate()
            .filter(|(_, t)| !crate::local::is_local(&t.id) && tracks.iter().any(|removed| removed.id == t.id))
            .map(|(i, t)| (i, t.clone()))
            .collect();
        let liked = tracks.iter().filter(|t| self.song_is_liked(&t.id)).map(|t| t.id.clone()).collect();
        let members = tracks.iter().filter(|t| self.liked.contains(&t.id)).map(|t| t.id.clone()).collect();
        let was = self.lists.unliking(&tracks);
        self.set_liked(&tracks, false);
        // Without the notice there's nothing to wait for: it goes now.
        if !self.rating_settings.unlike_notices || self.mini.busy() {
            self.send_rating_edit(send);
            return;
        }
        self.toast_undo(tr!("status-removed-liked"), Undo::Unlike { liked, members, was, taste, send });
    }

    /// Songs the last of which is still waiting for its Undo to go to YouTube Music.
    pub(super) fn pending_unlikes(&self) -> &[String] {
        match &self.undo {
            Some(Undo::Unlike { liked, .. }) => liked,
            _ => &[],
        }
    }

    /// Keep edits visible between dispatch (including when Undo expires) and the reply.
    pub(super) fn send_rating_edit(&mut self, req: Req) {
        match &req {
            Req::Like { video_id, like } => self.ratings.start_write(video_id, *like),
            Req::Unlike(id) => self.ratings.start_write(id, false),
            Req::LikeMany { video_ids, like } => {
                for id in video_ids {
                    self.ratings.start_write(id, *like);
                }
            }
            _ => {}
        }
        self.backend.request(req);
    }

    /// The like of `id` waits for its Undo to be taken away.
    pub(super) fn unliking_soon(&self, id: &str) -> bool {
        self.pending_unlikes().iter().any(|l| l == id)
    }

    /// A re-like cancels the pending unlike (the whole selection for a bulk unlike).
    /// An unlike of other songs is sent before the new rating.
    pub(super) fn rating(&mut self, reliked: impl Fn(&str) -> bool) -> bool {
        let restore = match &self.undo {
            Some(Undo::Unlike { send: Req::Unlike(id), .. }) => reliked(id),
            Some(Undo::Unlike { send: Req::LikeMany { video_ids, .. }, .. }) => video_ids.iter().any(|id| reliked(id)),
            _ => false,
        };
        if restore {
            self.undo();
        } else if matches!(&self.undo, Some(Undo::Unlike { .. })) {
            self.settle();
        }
        restore
    }

    /// Gone from here at once, and from YouTube Music once the Undo is: it can't bring
    /// a deleted playlist back.
    pub(super) fn delete_soon(&mut self, id: String) {
        let card = self.playlist_cards().and_then(|cards| {
            let i = cards.iter().position(|c| matches!(&c.target, Target::Playlist(p) if *p == id))?;
            Some((i, cards.remove(i)))
        });
        self.leave_playlist(&id);
        self.toast_undo("Playlist deleted", Undo::Delete { id, card });
    }

    /// Off a deleted playlist's page, and Back and Forward skip it.
    pub(super) fn leave_playlist(&mut self, id: &str) {
        let gone = Page::Playlist(id.to_owned());
        if self.page == gone {
            self.go(Page::Library(LibTab::Playlists));
        }
        self.back.retain(|p| *p != gone);
        self.back.dedup();
        self.forward.retain(|p| *p != gone);
        self.forward.dedup();
    }

    /// Playlist `id` waits to be deleted: a library load still listing it leaves it out.
    pub(super) fn deleting_soon(&self, id: &str) -> bool {
        self.deleting() == Some(id)
    }

    /// The playlist waiting to be deleted, if one is.
    pub(super) fn deleting(&self) -> Option<&str> {
        match &self.undo {
            Some(Undo::Delete { id, .. }) => Some(id),
            _ => None,
        }
    }

    /// Taken out of the library here at once, and from YouTube Music once the Undo is gone.
    pub(super) fn remove_from_library_soon(&mut self, target: Target) {
        if self.removing_from_library(&target) {
            return;
        }
        // Saved again while its first removal is on its way, and now removed again.
        let same = self.same_removal(&target);
        let after_removal = self.library_removals.remove_again(same);
        let song_id = match &target {
            Target::Song(track) => Some(track.id.clone()),
            _ => None,
        };
        let mut album_id = None;
        let mut card = None;
        let mut rows = Vec::new();
        match &target {
            Target::Song(track) => {
                if let Some(c) = self.lists.collection_mut(LIBRARY_SONGS) {
                    rows = lists::take_song(c, &track.id);
                }
                if !rows.is_empty() {
                    self.after_put_back(LIBRARY_SONGS);
                }
            }
            Target::Album(id) => {
                album_id = Some(id.clone());
                saved::set_album(id, false);
                card = self.take_album_card(id);
            }
            Target::Playlist(id) => {
                if let Some(aid) = self.album_id_for_save(id) {
                    saved::set_album(&aid, false);
                    card = self.take_album_card(&aid);
                    album_id = Some(aid);
                } else {
                    card = self.playlist_cards().and_then(|cards| {
                        let i = cards.iter().position(|c| matches!(&c.target, Target::Playlist(p) if p == id))?;
                        Some((i, Box::new(cards.remove(i))))
                    });
                }
            }
            Target::Artist(_) => return,
        }
        self.toast_undo(
            tr!("status-library-removed"),
            Undo::RemoveFromLibrary { target: Box::new(target), album_id, card, rows, after_removal },
        );
        if let Some(id) = song_id {
            saved::set_removing_song(&id, true);
        }
    }

    /// Library › Songs as kept, without the songs being removed from the library here: a
    /// load from before YouTube Music took the removal still lists them.
    pub(super) fn hide_removing_songs(&mut self) {
        let Some(c) = self.lists.collection_mut(LIBRARY_SONGS) else { return };
        let rows = lists::rows_of(&c.tracks, saved::removing_song);
        if !rows.is_empty() {
            c.remove_rows(&rows);
            self.after_put_back(LIBRARY_SONGS);
        }
    }

    /// YouTube Music didn't take a removal from the library, though it's gone from here
    /// already: what it took out comes back here at once, offline too, and the library
    /// loads again to be sure.
    pub(super) fn library_removal_failed(&mut self, target: &Target, error: String) {
        // Removed again meanwhile: YouTube Music still has it, so that removal's Undo goes too
        // and it's put back here, rather than the error toast settling it into another removal.
        let removed_again = removed_again(&mut self.undo, target);
        match self.library_removals.answered(target, false) {
            Answered::PutBack(taken) => self.put_back_library(target, taken),
            // Saved again meanwhile: put back then.
            Answered::Done | Answered::Save(_) => {}
            // Not kept (signed out since): it comes back with a reload.
            Answered::Unknown => match target {
                Target::Song(t) => {
                    saved::set_removing_song(&t.id, false);
                    if self.lists.known(LIBRARY_SONGS) {
                        self.load_list(LIBRARY_SONGS, false, true);
                    }
                }
                Target::Album(id) => saved::set_album(id, true),
                Target::Playlist(_) | Target::Artist(_) => {}
            },
        }
        if let Some((pending, taken)) = removed_again {
            self.toast = None;
            self.put_back_library(&pending, taken);
        }
        // Its card, and which albums are saved.
        self.request_library();
        self.toast(error);
    }

    /// YouTube Music took a removal from the library: the save to send now, if it was
    /// saved again meanwhile.
    pub(super) fn library_removal_done(&mut self, target: &Target) -> Option<Req> {
        match self.library_removals.answered(target, true) {
            Answered::Save(target) => Some(Req::SaveToLibrary { target, save: true }),
            _ => None,
        }
    }

    /// Saved again: `true` when its removal is on its way, and then it's put back here
    /// now and saved once YouTube Music answered the removal.
    pub(super) fn save_again_after_removal(&mut self, target: &Target) -> bool {
        let same = self.same_removal(target);
        let Some((removed, taken)) = self.library_removals.save_again(target, same) else { return false };
        self.put_back_library(&removed, taken);
        true
    }

    /// Put back here what removing `target` from the library took out.
    fn put_back_library(&mut self, target: &Target, taken: LibraryTaken) {
        let done = put_back_library(&mut self.lists, self.library.as_mut(), self.sidebar_cache.as_mut(), target, taken);
        if done.songs {
            self.after_put_back(LIBRARY_SONGS);
        }
        if done.reload_songs {
            self.load_list(LIBRARY_SONGS, false, true);
        }
        if done.reload_library {
            self.request_library();
        }
    }

    fn take_album_card(&mut self, id: &str) -> Option<(usize, Box<Card>)> {
        let albums = &mut self.library.as_mut()?.albums;
        let i = albums.iter().position(|c| matches!(&c.target, Target::Album(a) if a == id))?;
        Some((i, Box::new(albums.remove(i))))
    }

    /// Album page Save/Remove passes `c.save_id` as `Target::Playlist(save_id)`.
    fn album_id_for_save(&self, save_id: &str) -> Option<String> {
        let id = self.page_list()?;
        let c = &self.lists.get(id)?.c;
        (c.is_album && c.save_id.as_deref() == Some(save_id)).then(|| c.id.clone())
    }

    /// Whether `target` is waiting on its Remove-from-library Undo.
    pub(super) fn removing_from_library(&self, target: &Target) -> bool {
        let Some(Undo::RemoveFromLibrary { target: pending, album_id, .. }) = &self.undo else {
            return false;
        };
        self.same_removal(target)(pending, album_id.as_deref())
    }

    /// Whether a removal from the library (of its target, and album) is of `target`: an
    /// album page saves its album by the album's own playlist.
    fn same_removal(&self, target: &Target) -> impl Fn(&Target, Option<&str>) -> bool + use<> {
        let target = target.clone();
        let save_album = match &target {
            Target::Playlist(save_id) => self.album_id_for_save(save_id),
            _ => None,
        };
        move |pending, album_id| {
            same_library_item(pending, &target)
                || match (&target, album_id) {
                    (Target::Album(id), Some(aid)) => id == aid,
                    (Target::Playlist(_), Some(aid)) => save_album.as_deref() == Some(aid),
                    _ => false,
                }
        }
    }

    /// Playlist `id` waits to be removed from the library: a library load still listing it leaves it out.
    pub(super) fn removing_playlist_from_library(&self, id: &str) -> bool {
        matches!(&self.undo, Some(Undo::RemoveFromLibrary { target, album_id: None, .. }) if matches!(target.as_ref(), Target::Playlist(p) if p == id))
    }

    /// Album `id` waits to be removed from the library: a library load still listing it leaves it out.
    pub(super) fn removing_album_from_library(&self, id: &str) -> bool {
        matches!(&self.undo, Some(Undo::RemoveFromLibrary { album_id: Some(aid), .. }) if aid == id)
    }

    pub(super) fn undo(&mut self) {
        let Some(undo) = self.undo.take() else { return };
        match undo {
            Undo::Queue(_) if self.jam.locked() => self.toast("Only the host can change the party"),
            Undo::Queue(saved) => {
                let source = &self.queue_source;
                let Some(go_on) = self.queue.restore(saved, |id| matches!(source, Some(Target::Playlist(p)) if p == id)) else {
                    return self.toast(tr!("status-queue-changed"));
                };
                // Its load ended or gave way to another meanwhile: nothing more comes.
                let live = self.queue.fill.as_ref().is_some_and(|f| self.receiving(&f.id) && self.opened(&f.id).is_some_and(|o| o.load == f.load));
                if !live {
                    self.queue.fill = None;
                }
                self.toast = None;
                if go_on {
                    self.next();
                } else {
                    self.prefetch_next();
                }
            }
            Undo::Unlike { liked, members, was, taste, .. } => {
                self.toast = None;
                self.liked.extend(members);
                // A rating refresh can clear a cached like while the toast is up.
                for id in liked {
                    if !self.liked.contains(&id) && self.ratings.get(&id).is_none() {
                        self.ratings.confirm(&id, crate::ytm::SongRating::Like);
                    }
                }
                self.lists.unlike_undone(was);
                if !taste.is_empty() {
                    // First-run seeding may have already put some of these back.
                    for (i, t) in taste {
                        let liked = &mut self.listening.liked;
                        if !liked.iter().any(|old| old.id == t.id) {
                            liked.insert(i.min(liked.len()), t);
                        }
                    }
                    self.store_listening();
                }
                self.after_put_back(LIKED_MUSIC);
            }
            Undo::Removal { id, rows, seq } => {
                self.toast = None;
                self.removal_reverted(&id, &rows, seq);
                // Unticked in the Add to playlist dialog, still open: ticked again.
                if let Some(super::Dialog::PickPlaylist { tracks, ticks, .. }) = &mut self.dialog
                    && tracks.first().is_some_and(|x| rows.iter().any(|t| t.track.id == x.id))
                {
                    ticks.put_back(&id);
                }
                self.lists.put_back(&id, rows);
                self.after_put_back(&id);
            }
            Undo::Delete { card, .. } => {
                self.toast = None;
                match (self.playlist_cards(), card) {
                    (Some(cards), Some((i, card))) => cards.insert(i.min(cards.len()), card),
                    // Not among the cards shown: it comes back with the library.
                    _ => self.request_library(),
                }
            }
            Undo::Block { name } => {
                self.toast = None;
                self.listening.unblock_artist(&name);
                self.store_listening();
            }
            Undo::RemoveFromLibrary { target, album_id, card, rows, after_removal } => {
                self.toast = None;
                // Removed again while an earlier removal is on its way: saved after that one,
                // or now if YouTube Music took that one already.
                let same = self.same_removal(&target);
                if let Some(save) = self.library_removals.undo_removal(&target, same, after_removal) {
                    self.backend.request(Req::SaveToLibrary { target: save, save: true });
                }
                self.put_back_library(&target, LibraryTaken { album_id, card, rows });
            }
        }
    }

    /// Whether the Undo standing is for song `video_id` taken out of playlist `id`.
    pub(super) fn removal_pending(&self, id: &str, video_id: &str) -> bool {
        matches!(&self.undo, Some(Undo::Removal { id: p, rows, .. }) if p == id && rows.iter().any(|r| r.track.id == video_id))
    }

    /// Every playlist whose removal of song `video_id` is pending here — its Undo
    /// standing or its request in flight: YouTube Music would still say it has the
    /// song, but here it's on its way out. Returned by id, for the picker's answer.
    pub(super) fn removal_pending_playlists(&self, video_id: &str) -> std::collections::HashSet<String> {
        self.removal_intents
            .iter()
            .filter(|((_, song), _)| song == video_id)
            .map(|((playlist, _), _)| playlist.clone())
            .collect()
    }

    /// Starts a removal intent for `rows` out of playlist `id`, and returns its number.
    pub(super) fn start_removal(&mut self, id: &str, rows: &[Taken]) -> u64 {
        self.playlist_edit_counter += 1;
        let seq = self.playlist_edit_counter;
        for row in rows {
            self.removal_intents.insert((id.to_owned(), row.track.id.clone()), seq);
        }
        seq
    }

    /// The Undo of removal `seq` put its rows back: its intent is gone.
    pub(super) fn removal_reverted(&mut self, id: &str, rows: &[Taken], seq: u64) {
        for row in rows {
            let key = (id.to_owned(), row.track.id.clone());
            if self.removal_intents.get(&key) == Some(&seq) {
                self.removal_intents.remove(&key);
            }
        }
    }

    /// Whether removal `seq` of song `video_id` is still the latest intent for that
    /// playlist and song: an older answer can't clear or re-tick a newer one.
    pub(super) fn removal_owned(&self, id: &str, video_id: &str, seq: u64) -> bool {
        self.removal_intents.get(&(id.to_owned(), video_id.to_owned())) == Some(&seq)
    }

    /// YouTube Music refused removal `seq`: only intents still owned by it are gone.
    pub(super) fn removal_failed_result(&mut self, id: &str, video_ids: &[String], seq: u64) {
        for video_id in video_ids {
            let key = (id.to_owned(), video_id.clone());
            if self.removal_intents.get(&key) == Some(&seq) {
                self.removal_intents.remove(&key);
            }
        }
    }

    /// YouTube Music took removal `seq`: its intent is done. A newer removal for
    /// another entry keeps its own.
    pub(super) fn removal_succeeded(&mut self, id: &str, seq: u64) {
        self.removal_intents.retain(|(playlist, _), intent| !(*playlist == id && *intent == seq));
    }

    /// YouTube Music refused to take this batch out of this playlist: what it lists
    /// stands, and the batch's own membership suppression goes with it (see
    /// [`RecentEdits::removal_failed`]). The Undo's own ask of them, still to go when it
    /// settles, stays hidden until its own answer comes — its `remove` below puts that
    /// suppression back for the rows it still holds.
    pub(super) fn removal_failed(&mut self, id: &str, set_ids: &[String], video_ids: &[String]) {
        self.lists.edits.removal_failed(id, set_ids, video_ids);
        if let Some(Undo::Removal { id: p, rows, .. }) = &self.undo
            && p == id
        {
            self.lists.edits.remove(id, &items(rows));
        }
    }

    /// Rows came back into `list`: picks (by row number) on its page.
    fn after_put_back(&mut self, list: &str) {
        if self.page_list() == Some(list) {
            self.selection.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::lists::tests::{ids, library_songs};

    #[test]
    fn a_song_waiting_on_its_library_removal_is_the_same_song_from_any_page() {
        let song = |id: &str, title: &str, album: Option<&str>| {
            Target::Song(Track {
                id: id.into(),
                title: title.into(),
                album: album.map(|a| crate::model::Link { name: a.into(), id: Some(format!("MPRE{a}")) }),
                ..Default::default()
            })
        };
        // Removed from Library › Songs, saved again from an album page that lists it with more.
        assert!(same_library_item(&song("v1", "Song", None), &song("v1", "Song (Remastered)", Some("Album"))));
        assert!(!same_library_item(&song("v1", "Song", None), &song("v2", "Song", None)));
        let playlist = |id: &str| Target::Playlist(id.into());
        assert!(same_library_item(&playlist("PL1"), &playlist("PL1")));
        assert!(!same_library_item(&playlist("PL1"), &Target::Album("PL1".into())));
    }

    #[test]
    fn settling_library_removal_sends_save_false() {
        let target = Target::Playlist("PL123".to_owned());
        let undo = Undo::RemoveFromLibrary { target: Box::new(target.clone()), album_id: None, card: None, rows: Vec::new(), after_removal: false };
        assert!(matches!(undo.into_req(), Some(Req::SaveToLibrary { target: t, save: false }) if t == target));
    }

    fn song(id: &str) -> Target {
        Target::Song(Track { id: id.into(), title: id.into(), ..Default::default() })
    }

    fn card(id: &str) -> Card {
        Card { title: id.into(), subtitle: String::new(), thumbs: vec![], target: Target::Playlist(id.into()), round: false, links: vec![], album: None }
    }

    #[test]
    fn saved_again_while_its_removal_is_on_its_way_it_is_saved_once_the_removal_is_answered() {
        let removed = song("resave01");
        let same = |t: &Target| {
            let t = t.clone();
            move |pending: &Target, _: Option<&str>| same_library_item(pending, &t)
        };
        let mut removals = LibraryRemovals::default();
        removals.sent(removed.clone(), LibraryTaken::default());
        // Saved again from another page, which carries more of the song.
        let again = Target::Song(Track { id: "resave01".into(), title: "Song (Remastered)".into(), ..Default::default() });
        assert!(removals.save_again(&again, same(&again)).is_some(), "its removal is on its way");
        assert!(removals.save_again(&song("other"), same(&song("other"))).is_none());
        // Not sent now: only once the removal is answered, so it can't land first.
        assert_eq!(removals.answered(&removed, true), Answered::Save(again.clone()));
        assert_eq!(removals.answered(&removed, true), Answered::Unknown, "answered once");

        // The removal failed: it's still saved, and was put back when saved again.
        removals.sent(removed.clone(), LibraryTaken::default());
        removals.save_again(&again, same(&again));
        assert_eq!(removals.answered(&removed, false), Answered::Done);

        // Removed again before the first removal was answered: no save after it.
        removals.sent(removed.clone(), LibraryTaken::default());
        removals.save_again(&again, same(&again));
        assert!(removals.remove_again(same(&removed)));
        assert_eq!(removals.answered(&removed, true), Answered::Done);
        assert!(!removals.remove_again(same(&removed)), "none on its way");
    }

    #[test]
    fn undoing_a_removal_made_again_after_the_first_went_through_saves_it_again() {
        let removed = song("reundo01");
        let same = |t: &Target| {
            let t = t.clone();
            move |pending: &Target, _: Option<&str>| same_library_item(pending, &t)
        };
        let mut removals = LibraryRemovals::default();
        // Removed, saved again while that's on its way, and removed again (a new Undo).
        removals.sent(removed.clone(), LibraryTaken::default());
        removals.save_again(&removed, same(&removed));
        let after_removal = removals.remove_again(same(&removed));
        assert!(after_removal);
        // The first removal went through before Undo: YouTube Music doesn't have it now.
        assert_eq!(removals.answered(&removed, true), Answered::Done);
        assert_eq!(removals.undo_removal(&removed, same(&removed), after_removal), Some(removed.clone()), "saved again now");

        // Undo before the first removal is answered: saved once it is, not now.
        removals.sent(removed.clone(), LibraryTaken::default());
        removals.save_again(&removed, same(&removed));
        let after_removal = removals.remove_again(same(&removed));
        assert_eq!(removals.undo_removal(&removed, same(&removed), after_removal), None);
        assert_eq!(removals.answered(&removed, true), Answered::Save(removed.clone()));

        // A plain removal's Undo sends nothing: it never left.
        assert_eq!(removals.undo_removal(&removed, same(&removed), false), None);
    }

    #[test]
    fn a_removal_made_again_after_the_first_went_through_sends_nothing_when_its_undo_goes() {
        let removed = song("reexpire01");
        let same = |t: &Target| {
            let t = t.clone();
            move |pending: &Target, _: Option<&str>| same_library_item(pending, &t)
        };
        let mut removals = LibraryRemovals::default();
        removals.sent(removed.clone(), LibraryTaken::default());
        removals.save_again(&removed, same(&removed));
        let after_removal = removals.remove_again(same(&removed));
        // The first removal went through, then the second Undo goes: YouTube Music has it out.
        assert_eq!(removals.answered(&removed, true), Answered::Done);
        assert!(!removals.expired(removed.clone(), LibraryTaken::default(), same(&removed), after_removal), "no second save: false");
        assert_eq!(removals.answered(&removed, true), Answered::Unknown, "nothing kept as on its way");

        // The first still on its way when the second Undo goes: this one is sent too.
        removals.sent(removed.clone(), LibraryTaken::default());
        removals.save_again(&removed, same(&removed));
        let after_removal = removals.remove_again(same(&removed));
        assert!(removals.expired(removed.clone(), LibraryTaken::default(), same(&removed), after_removal));

        // A plain removal is always sent.
        let mut removals = LibraryRemovals::default();
        assert!(removals.expired(removed.clone(), LibraryTaken::default(), same(&removed), false));
    }

    #[test]
    fn a_resave_waits_for_every_removal_of_the_same_thing_to_be_answered() {
        let removed = song("re2flight01");
        let same = |t: &Target| {
            let t = t.clone();
            move |pending: &Target, _: Option<&str>| same_library_item(pending, &t)
        };
        // Saved again while the first removal is on its way, then a second removal sent
        // before any answer: whichever answer lands first, the save is held until the
        // other removal is answered too — the requests run as separate tasks, so the
        // stale removal could otherwise land after the save and take it out again.
        let mut removals = LibraryRemovals::default();
        removals.sent(removed.clone(), LibraryTaken::default());
        removals.save_again(&removed, same(&removed));
        removals.sent(removed.clone(), LibraryTaken::default());
        assert_eq!(removals.answered(&removed, true), Answered::Done);
        assert_eq!(removals.answered(&removed, true), Answered::Save(removed.clone()));
        assert_eq!(removals.answered(&removed, true), Answered::Unknown);
    }

    #[test]
    fn a_first_removal_failing_while_the_second_undo_is_open_takes_that_undo_back() {
        let removed = song("refail01");
        let mut undo = Some(Undo::RemoveFromLibrary {
            target: Box::new(removed.clone()),
            album_id: None,
            card: None,
            rows: Vec::new(),
            after_removal: true,
        });
        // Another item's failure leaves it standing.
        assert!(removed_again(&mut undo, &song("other")).is_none());
        assert!(undo.is_some());
        // Its own: the Undo is gone, so the error toast settles nothing into a second removal.
        let (target, _) = removed_again(&mut undo, &removed).expect("its Undo is taken back");
        assert_eq!(target, removed);
        assert!(undo.is_none(), "nothing left to send");

        // An album removed again by its album page's playlist.
        let mut undo = Some(Undo::RemoveFromLibrary {
            target: Box::new(Target::Playlist("OLAK1".into())),
            album_id: Some("MPRE1".into()),
            card: None,
            rows: Vec::new(),
            after_removal: true,
        });
        assert!(removed_again(&mut undo, &Target::Album("MPRE1".into())).is_some());
        assert!(undo.is_none());
    }

    #[test]
    fn a_card_listed_again_meanwhile_is_not_put_back_twice() {
        let lists = &mut Lists::default();
        let playlist = Target::Playlist("PLtwice".into());
        // A library load meanwhile lists it again, where YouTube Music has it.
        let mut sidebar = vec![card("PL0"), card("PLtwice"), card("PL2")];
        let taken = LibraryTaken { album_id: None, card: Some((0, Box::new(card("PLtwice")))), rows: vec![] };
        let done = put_back_library(lists, None, Some(&mut sidebar), &playlist, taken);
        assert_eq!(done, PutBack::default());
        assert_eq!(sidebar.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["PL0", "PLtwice", "PL2"]);
    }

    #[test]
    fn a_failed_library_removal_puts_back_what_it_took_out_without_a_reload() {
        // A song: its row in Library › Songs, where it was.
        let mut lists = library_songs(&["a", "libundo01", "b"]);
        let removed = song("libundo01");
        let rows = lists::take_song(lists.collection_mut(LIBRARY_SONGS).unwrap(), "libundo01");
        saved::set_removing_song("libundo01", true);
        let mut removals = LibraryRemovals::default();
        removals.sent(removed.clone(), LibraryTaken { album_id: None, card: None, rows });
        assert_eq!(ids(&lists, LIBRARY_SONGS), ["a", "b"]);
        let Answered::PutBack(taken) = removals.answered(&removed, false) else { panic!("its rows are kept") };
        let done = put_back_library(&mut lists, None, None, &removed, taken);
        assert_eq!(done, PutBack { songs: true, ..PutBack::default() }, "no reload");
        assert_eq!(ids(&lists, LIBRARY_SONGS), ["a", "libundo01", "b"]);
        assert!(!saved::removing_song("libundo01"));

        // A playlist: its card in the sidebar, where it was.
        let playlist = Target::Playlist("PLundo".into());
        let mut sidebar = vec![card("PL0"), card("PL2")];
        removals.sent(playlist.clone(), LibraryTaken { album_id: None, card: Some((1, Box::new(card("PLundo")))), rows: vec![] });
        let Answered::PutBack(taken) = removals.answered(&playlist, false) else { panic!("its card is kept") };
        let done = put_back_library(&mut lists, None, Some(&mut sidebar), &playlist, taken);
        assert_eq!(done, PutBack::default(), "no reload");
        assert_eq!(sidebar.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["PL0", "PLundo", "PL2"]);

        // It went through: nothing to put back.
        removals.sent(playlist.clone(), LibraryTaken::default());
        assert_eq!(removals.answered(&playlist, true), Answered::Done);
    }
}
