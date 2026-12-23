//! Undo for what has no button to take it back: songs out of the queue, the queue
//! cleared, songs out of your playlist, a like taken away, a playlist deleted. The toast
//! saying so has the Undo (Ctrl+Z too, while it shows). YouTube Music is only told once
//! the toast goes, the next one comes or the app closes: until then it's all here, and
//! Undo just puts it back as it was.

use crate::backend::Req;
use crate::model::{Card, Target, Track};

use super::lists::{LIKED_MUSIC, Taken, Unliked};
use super::{App, LibTab, Page, queue};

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
        }
    }
}

/// Rows taken out, as YouTube Music is told of them.
pub(super) fn items(rows: &[Taken]) -> Vec<(String, String)> {
    rows.iter().map(|t| (t.track.id.clone(), t.set_id.clone().unwrap_or_default())).collect()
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
        }
    }

    /// The playlists the sidebar and Library show: the library's, or last launch's.
    fn playlist_cards(&mut self) -> Option<&mut Vec<Card>> {
        self.library.as_mut().map(|l| &mut l.playlists).or(self.sidebar_cache.as_mut())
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

    /// YouTube Music refused to take these entries out of this playlist: what it lists
    /// stands. The Undo's own ask of them, still to go when it settles, stays hidden
    /// until its own answer comes.
    pub(super) fn removal_failed(&mut self, id: &str, set_ids: &[String]) {
        self.lists.edits.removal_failed(id, set_ids);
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
