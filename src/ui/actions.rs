//! What clicks and keys ask for: the actions pages queue up, and keyboard shortcuts.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::backend::{LinkUse, Req};
use crate::link::Link;
use crate::model::{Target, Track};

use super::steer::steer_spot;
use super::lists::{self, LIBRARY_SONGS, LIKED_MUSIC};
use super::queue::{QueueFill, QueueList};
use super::undo::Undo;
use super::{Action, App, Dialog, LibTab, NpTab, Page, jam, keybinds, pages, palette, transfer};

/// Whether playback is the whole loaded part of a playlist, and if it was reordered.
fn playlist_fill_order(opened: &[Track], played: &[Track]) -> Option<bool> {
    if opened.len() != played.len() {
        return None;
    }
    if opened.iter().zip(played).all(|(a, b)| a.id == b.id) {
        return Some(false);
    }

    // A shuffle may change the order, but must keep every entry, including duplicates.
    let mut counts = HashMap::new();
    for t in opened {
        *counts.entry(t.id.as_str()).or_insert(0usize) += 1;
    }
    for t in played {
        let count = counts.get_mut(t.id.as_str())?;
        if *count == 0 {
            return None;
        }
        *count -= 1;
    }
    Some(true)
}

impl App {
    pub(super) fn apply(&mut self, a: Action) {
        // In a party only the host drives, the relay turns these down for us: say so
        // instead of clicking into nothing. Playing the current song stays ours (a pause).
        if self.jam.locked() && jam::refused(self, &a) {
            self.toast("Only the host can change the party");
            return;
        }
        // The first result opened after a search is what Recently Searched remembers.
        self.remember_search_click(&a);
        match a {
            // Clicking the song that's already playing pauses/resumes it, not restart it —
            // unless it's clicked in another list than the queue's, which plays it again from there.
            Action::Play(tracks, i) if tracks.get(i).is_some_and(|t| self.playing_song().is(&t.id)) && self.resume_at.is_none() && (!self.click_replays() || self.jam.locked()) => {
                self.toggle()
            }
            Action::PlayFound(tracks) => {
                if self.steered().is_some() {
                    self.play_remote(tracks, 0, None);
                    return;
                }
                self.queue_source = None;
                self.queue_list = None;
                self.play_list(tracks, 0);
            }
            Action::PlayAll(tracks) => {
                self.queue_source = None;
                self.queue_list = None;
                // A radio still on its way was for the queue this replaces, even if its song is in it.
                self.radio_pending = false;
                self.play_list(tracks, 0);
            }
            // In a locked party the only permitted list play is the room's current song:
            // that's a pause/resume toggle, not a queue replacement.
            Action::PlayRows(entries, i, _) if self.jam.locked() && entries.get(i).is_some_and(|e| self.playing_song().is(&e.track.id)) => self.toggle(),
            Action::PlayRows(entries, i, unshuffle) => {
                let tracks: Vec<Track> = entries.iter().map(|e| e.track.clone()).collect();
                let fill = self.page_list().filter(|id| self.receiving(id)).and_then(|id| {
                    let o = self.opened(id)?;
                    let shuffled = playlist_fill_order(&o.c.tracks, &tracks)?;
                    Some(QueueFill { id: id.to_owned(), load: o.load, shuffled, ran_out: false })
                });
                if self.steered().is_some() {
                    self.play_remote(tracks, i, fill);
                    return;
                }
                self.queue_source = self.page_source();
                self.queue_list = self.page_queue_list();
                if let Some(original) = unshuffle {
                    self.play_list_shuffled(entries, i, fill, original);
                } else {
                    self.play_list_filling(entries, i, fill);
                }
            }
            Action::Play(tracks, i) => {
                // All of a playlist that's still coming in, in order or shuffled:
                // the rest follows — here, or onto the phone as it lands.
                let fill = self.page_list().filter(|id| self.receiving(id)).and_then(|id| {
                    let o = self.opened(id)?;
                    let shuffled = playlist_fill_order(&o.c.tracks, &tracks)?;
                    Some(QueueFill { id: id.to_owned(), load: o.load, shuffled, ran_out: false })
                });
                if self.steered().is_some() {
                    self.play_remote(tracks, i, fill);
                    return;
                }
                // Play buttons and rows live on the page they play from.
                self.queue_source = self.page_source();
                self.queue_list = self.page_queue_list();
                self.play_list_filling(self.listed(tracks), i, fill);
            }
            Action::TogglePlay => self.toggle(),
            Action::TransferPick(t) => transfer::use_pick(self, t),
            // Kept already: at once. A playlist that isn't starts with its first page.
            Action::PlayCollection(Target::Album(id) | Target::Playlist(id), shuffle) if self.opened(&id).is_some() => self.play_opened(id, shuffle),
            Action::PlayCollection(target, shuffle) => {
                self.toast(tr!("status-starting-playback"));
                self.drop_pending_play();
                let ask = self.alloc_collection_ask();
                self.play_pending = Some((target.clone(), shuffle, ask));
                match target {
                    Target::Playlist(id) => self.load_list(&id, false, false),
                    target => self.backend.request(Req::PlayCollection { target, ask }),
                }
            }
            // All of it here already: at once. Otherwise its songs are fetched in full first.
            Action::QueueCollection(Target::Album(id) | Target::Playlist(id), next) if self.opened(&id).is_some_and(|_| !self.receiving(&id)) => {
                let tracks = self.opened(&id).map(|o| o.c.tracks.clone()).unwrap_or_default();
                self.queue_tracks(tracks, next);
            }
            Action::QueueCollection(target, next) => {
                // Each ask is its own live request — Play next and Add to queue for the
                // same album each keep their intent — and its failure clears only it.
                let ask = self.alloc_collection_ask();
                self.queue_pending.push((target.clone(), next, ask));
                self.backend.request(Req::PlayCollection { target, ask });
            }
            Action::Open(Target::Song(t)) | Action::Radio(t) if self.explicit_hidden(&t) => {}
            // The player shows a phone: a picked song or a radio seed plays there,
            // and its own autoplay — a setting that follows — lines up behind it.
            Action::Open(Target::Song(t)) | Action::Radio(t) if self.steered().is_some() => {
                self.play_remote(vec![t], 0, None);
            }
            // A suggestion is independent of the page behind it.
            Action::Open(Target::Song(t)) if t.episode => {
                self.queue_source = None;
                self.queue_list = None;
                self.play_list(vec![t], 0);
            }
            // Autoplay off: a song clicked plays on its own, with no similar songs after
            // it. Its Radio button and Start radio still put a radio behind it.
            Action::Open(Target::Song(t)) if !self.autoplay => {
                if self.playing_song().is(&t.id) && (self.playing() || self.buffering) {
                    return;
                }
                self.queue_source = None;
                self.queue_list = None;
                self.play_for_radio(t);
            }
            Action::Open(Target::Song(t)) | Action::Radio(t) => {
                self.queue_source = None;
                self.queue_list = None;
                self.play_for_radio(t.clone());
                if !self.radio_pending {
                    self.radio_pending = true;
                    // the taste travels with the ask: the song itself plays whatever it
                    // is (the listener chose it), only what lines up around it is ruled on
                    let taste = crate::recommend::TasteLite::of(&self.listening, self.hide_explicit);
                    self.backend.request(Req::Radio { song_of: self.song_of(&t), seed: t.id, taste });
                }
            }
            Action::NotRecommended(t) => {
                self.listening.ban(&t.id);
                self.store_listening();
                self.toast(format!("\"{}\" won't be recommended", t.title));
            }
            Action::BlockArtist(name) => {
                self.listening.block_artist(&name);
                self.store_listening();
                // the block only has to be taken back from here — the skips of
                // theirs, if any, are theirs to keep — so the Undo is a plain one
                self.toast_undo(format!("Songs by {name} won't be recommended"), Undo::Block { name: name.clone() });
            }
            Action::Open(Target::Album(id)) => self.go(Page::Album(id)),
            // Library › Songs is a tab, not a playlist page.
            Action::Open(Target::Playlist(id)) if id == LIBRARY_SONGS => self.go(Page::Library(LibTab::Saved)),
            Action::Open(Target::Playlist(id)) => self.go(Page::Playlist(id)),
            Action::Open(Target::Artist(id)) => self.go(Page::Artist(id)),
            Action::OpenLink(link, queue) => self.open_link(link, queue),
            Action::PlayNext(t) | Action::Enqueue(t) | Action::QueueInsert { track: t, .. } if self.explicit_hidden(&t) => {}
            Action::PlayNext(t) => {
                if self.steered().is_some() {
                    if self.is_connect_remote() {
                        self.toast("Queue editing isn't supported while playing on your phone.");
                    } else {
                        self.connect.link.remote_play_async(vec![t], 0, 0.0, "next");
                    }
                    return;
                }
                let start = self.queue.play_next(t);
                self.toast(tr!("status-playing-next"));
                if start {
                    self.play_current();
                } else {
                    self.prefetch_next();
                }
            }
            Action::Enqueue(t) => {
                if self.steered().is_some() {
                    if self.is_connect_remote() {
                        self.toast("Queue editing isn't supported while playing on your phone.");
                    } else {
                        self.connect.link.remote_play_async(vec![t], 0, 0.0, "queue");
                    }
                    return;
                }
                let start = self.queue.enqueue(t);
                self.toast(tr!("status-added-queue"));
                if start {
                    self.play_current();
                }
            }
            Action::Go(p) => self.go(p),
            Action::QueueJump(i) => {
                if let Some(remote) = self.steered() {
                    if let Some(spot) = steer_spot(&remote, i) {
                        if let Some(peer) = self.connect.remote_peer_id().map(str::to_owned) {
                            let id = i
                                .checked_sub(1)
                                .and_then(|idx| remote.up_next.get(idx))
                                .map(|(_, t)| t.id.clone());
                            self.connect.manager.send(
                                &peer,
                                crate::connect::SessionMessage::Control(crate::connect::ConnectControl {
                                    action: "jump".to_owned(),
                                    id,
                                    index: Some(spot as i32),
                                    ..crate::connect::ConnectControl::default()
                                }),
                            );
                        } else {
                            self.connect.link.remote_queue("jump", spot);
                        }
                    }
                    return;
                }
                self.drop_pending_play();
                self.queue.index = Some(i);
                self.queue.drop_explicit();
                self.picked = true;
                self.play_current();
            }
            Action::QueueRemove(i) => {
                if let Some(spot) = self.steered().and_then(|r| steer_spot(&r, i)) {
                    if self.is_connect_remote() {
                        self.toast("Queue editing isn't supported while playing on your phone.");
                    } else {
                        self.connect.link.remote_queue("remove", spot);
                    }
                    return;
                }
                if let Some(saved) = self.queue.remove(i) {
                    self.toast_undo(tr!("status-removed-queue"), Undo::Queue(saved));
                    self.prefetch_next();
                }
            }
            Action::QueueRemoveMany(rows) => {
                // The steered phone's own queue, as one removal per row: the link protocol
                // can remove a row on it, but not many at once.
                if let Some(remote) = self.steered() {
                    if self.is_connect_remote() {
                        self.toast("Queue editing isn't supported while playing on your phone.");
                    } else {
                        for row in &rows {
                            if let Some(spot) = steer_spot(&remote, *row) {
                                self.connect.link.remote_queue("remove", spot);
                            }
                        }
                    }
                    return;
                }
                if let Some(saved) = self.queue.remove_many(&rows) {
                    self.toast_undo(tr!("status-removed-queue"), Undo::Queue(saved));
                    self.prefetch_next();
                }
            }
            Action::QueueNext(i) => {
                // A steered phone's up next is its own queue, mirrored here: the link
                // protocol can jump or remove a row on it, but not reorder one, so the
                // move has nowhere to go. (Jams refuse this action in jam::refused.)
                if self.steered().is_some() {
                    return;
                }
                if self.queue.move_track(i, self.queue.index.map_or(0, |c| c + 1)) {
                    self.prefetch_next();
                }
                self.toast(tr!("status-playing-next"));
            }
            Action::QueueClear => {
                if let Some(saved) = self.queue.clear() {
                    self.toast_undo(tr!("status-cleared-queue"), Undo::Queue(saved));
                }
            }
            Action::Undo => self.undo(),
            Action::QueueInsert { gap, track } => {
                self.queue.insert_at(gap, track);
                self.toast(tr!("status-added-queue"));
                self.prefetch_next();
            }
            Action::QueueMove { from, gap, id } => {
                if self.queue.tracks.get(from).is_some_and(|t| t.id == id) && self.queue.move_track(from, gap) {
                    self.prefetch_next();
                }
            }
            Action::ViewQueue => {
                if self.np_open {
                    self.np_tab = NpTab::UpNext;
                } else {
                    self.queue_open = true;
                }
            }
            // Settings › Music videos › Show music videos: the default for new plays, not
            // the switch's choice for this one.
            Action::ToggleVideo => {
                self.show_video = !self.show_video;
                // Its song is playing: a video only stays in time with its own audio. A
                // song's music video goes with Video off; Video on leaves a song be.
                if self.show_video == self.current().is_some_and(|t| t.has_video()) {
                    self.play_listed_upload();
                } else if !self.show_video && self.current().is_some_and(|t| t.music_video) && self.play_songs && !self.jam.active() {
                    self.play_song_version();
                }
                // Set here, it speaks for this play too; an earlier switch choice gives way.
                self.video_choice = None;
            }
            // The Song/Video switch, on a song's music video or a music video itself. The
            // choice is for this play only: the setting stays as it was.
            Action::SongVideo(video) => {
                if video == self.current().is_some_and(|t| t.has_video()) {
                    self.play_listed_upload();
                } else if video {
                    self.play_music_video();
                } else {
                    self.play_song_version();
                }
            }
            Action::Seek(secs) => {
                self.seek_to(Duration::from_secs_f32(secs.max(0.0)));
                self.lyric_view.resume();
            }
            Action::Like(t, like) => {
                if self.steered().is_some() && !self.is_connect_remote() && self.current_id() == Some(t.id.as_str()) {
                    self.connect.link.remote_command(serde_json::json!({ "action": "like", "value": like }));
                    return;
                }
                if !self.logged_in {
                    self.toast(tr!("status-sign-in-like"));
                    return;
                }
                // Let the current write answer before sending another for the same song.
                if self.ratings.writing(&t.id) || (!like && self.unliking_soon(&t.id)) {
                    return;
                }
                let restored = self.rating(|id| like && id == t.id);
                if !like && self.song_is_liked(&t.id) {
                    let send = Req::Unlike(t.id.clone());
                    return self.unlike_soon(vec![t], send);
                }
                // Keep the original taste order when a re-like undid the pending unlike.
                if !restored {
                    self.set_liked(std::slice::from_ref(&t), like);
                }
                self.send_rating_edit(Req::Like { video_id: t.id, like });
            }
            Action::LikeMany(tracks, like) => {
                if !self.logged_in {
                    self.toast(tr!("status-sign-in-like"));
                    return;
                }
                if like {
                    self.rating(|id| tracks.iter().any(|t| t.id == id));
                }
                let tracks: Vec<Track> = tracks.into_iter().filter(|t| !self.ratings.writing(&t.id) && self.song_is_liked(&t.id) != like).collect();
                if tracks.is_empty() { return; }
                if !like {
                    let send = Req::LikeMany { video_ids: tracks.iter().map(|t| t.id.clone()).collect(), like };
                    return self.unlike_soon(tracks, send);
                }
                self.set_liked(&tracks, true);
                if tracks.len() > 10 {
                    // One at a time, then checked: a few hundred take a few minutes.
                    self.toast(format!("Liking {} songs…", tracks.len()));
                }
                self.send_rating_edit(Req::LikeMany { video_ids: tracks.into_iter().map(|t| t.id).collect(), like });
            }
            Action::Hide(id, hide) => {
                // A hidden song staged to follow gapless is dropped (`sync_staged`).
                let hidden = std::sync::Arc::make_mut(&mut self.hidden_tracks);
                if hide {
                    hidden.insert(id);
                } else {
                    hidden.remove(&id);
                }
            }
            Action::Share(target) => {
                self.share_pending = Some(share_url(&target));
                self.toast(tr!("status-link-copied"));
            }
            Action::Pin(id, on) => {
                self.pinned.retain(|p| *p != id);
                if on {
                    self.pinned.insert(0, id);
                }
            }
            Action::Download(track) => {
                self.toast(format!("Downloading \u{201c}{}\u{201d}", track.title));
                // The song version playing for a music video: that video plays the file too.
                let for_video = if self.playing_as().is_some_and(|s| s.id == track.id && !s.has_video()) { self.current_id().map(str::to_owned) } else { None };
                self.backend.request(Req::Download { track, for_video });
            }
            Action::DownloadMany(target, title, tracks) => {
                self.backend.request(Req::DownloadMany { target, title, tracks, confirmed: false });
            }
            Action::ExportPlaylist { id, title, format } => self.backend.request(Req::ExportPlaylist { id, title, format }),
            Action::DeleteDownload(t) => self.backend.request(Req::Delete { track: t }),
            Action::CancelDownload(key) => self.backend.cancel_downloads(&key),
            Action::AddToPlaylist(tracks) => {
                if !self.logged_in { return self.toast(tr!("status-sign-in-edit")); }
                // One song: YouTube Music says which playlists have it, to tick them.
                let ticks = match &tracks[..] {
                    [t] => {
                        self.backend.request(Req::PlaylistsWith(t.id.clone()));
                        super::dialogs::Ticks::new(super::dialogs::Membership::Asking)
                    }
                    _ => super::dialogs::Ticks::new(super::dialogs::Membership::AddOnly),
                };
                self.dialog = Some(Dialog::PickPlaylist { tracks, query: String::new(), ticks });
            }
            Action::RemoveFromPlaylist(mut rows) => {
                let Some(c) = self.current_collection().filter(|c| c.owned && !c.is_album) else { return };
                rows.sort_unstable();
                rows.dedup();
                rows.retain(|&i| c.set_ids.get(i).is_some_and(Option::is_some));
                if rows.is_empty() {
                    self.toast("YouTube Music didn't say where these songs are in the playlist. Reload it and try again.");
                    return;
                }
                let playlist = c.id.clone();
                self.remove_playlist_rows(playlist, &rows);
            }
            // The row a queued song was played from; one gone meanwhile stays gone.
            Action::RemoveQueuedFromPlaylist(row) => {
                if let Some(i) = self.own_row(&row) {
                    self.remove_playlist_rows(row.playlist.clone(), &[i]);
                }
            }
            Action::NewPlaylist(tracks) => {
                if self.logged_in { self.dialog = Some(Dialog::NewPlaylist { title: String::new(), tracks }); }
                else { self.toast(tr!("status-sign-in-create")); }
            }
            Action::EditPlaylist => {
                if let Some(c) = self.current_collection().filter(|c| !c.is_album) {
                    self.dialog = Some(Dialog::EditPlaylist {
                        id: c.id.clone(), title: c.title.clone(), description: c.description.clone().unwrap_or_default(), privacy: None,
                        thumbs: c.thumbs.clone(), cover: None, pending_cover: None,
                    });
                }
            }
            Action::PreviewAlbumCover(thumbs) => self.dialog = Some(Dialog::AlbumCover(super::dialogs::AlbumCover::new(thumbs))),
            Action::SortPlaylist(id, actions) => {
                self.sorting.insert(id.clone(), super::lists::SortWait::new(actions.clone()));
                self.backend.request(Req::SortPlaylist { id, actions });
            }
            Action::Collaborate => {
                if let Some(id) = self.current_collection().filter(|c| !c.is_album && c.owned).map(|c| c.id.clone()) {
                    self.backend.request(Req::Collaboration(id.clone()));
                    self.dialog = Some(Dialog::Collaborate { id, info: None, busy: true, confirm_off: false });
                }
            }
            Action::DeletePlaylist => {
                if let Some(c) = self.current_collection().filter(|c| !c.is_album) {
                    self.dialog = Some(Dialog::ConfirmDelete { id: c.id.clone(), title: c.title.clone() });
                }
            }
            Action::SaveToLibrary(target, save) => {
                if !self.logged_in {
                    self.toast(tr!("status-sign-in-save"));
                } else if !save {
                    self.remove_from_library_soon(target);
                } else if self.removing_from_library(&target) {
                    self.undo();
                } else if self.save_again_after_removal(&target) {
                    // Its removal is on its way: shown saved now, and saved once that's answered.
                } else {
                    // Not shown as being removed any more (a removal this app no longer keeps).
                    if let Target::Song(t) = &target {
                        super::saved::set_removing_song(&t.id, false);
                    }
                    self.backend.request(Req::SaveToLibrary { target, save: true });
                }
            }
            Action::SpeedDial(target, pin) => self.backend.request(Req::SpeedDial { target, pin }),
            Action::Subscribe(on) => {
                if !self.logged_in {
                    self.toast(tr!("status-sign-in-subscribe"));
                } else if let Some(a) = self.artist.as_mut().filter(|a| a.subscribed != on)
                    && let Some(channel_id) = a.channel_id.clone()
                    // One at a time, and not queued: the pill is greyed out while one runs.
                    && self.subscriptions.start(&channel_id, on)
                {
                    // Shown at once; put back if YouTube Music refuses it.
                    a.subscribed = on;
                    self.backend.request(Req::Subscribe { channel_id, on });
                }
            }
            Action::OpenNowPlaying(open) => {
                if self.current().is_some() {
                    self.np_open = open;
                }
            }
            Action::Mini(on) => {
                self.focus_mini_active = false;
                self.focus_mini_interacted = false;
                self.focus_mini_switch_at = None;
                self.mini.request(on);
            }
            Action::RevertQuality => {
                // Mark the playing stream's id (a song version differs from the listed id)
                // so resolve skips hi-res for it, then replay at the same position.
                let listed = self.current_id().map(str::to_owned);
                let playing = self.playing_track().map(|t| t.id.clone()).or(listed.clone());
                let Some(id) = playing else { return };
                let at = self.audio.status.position();
                self.backend.revert_quality(&id);
                if let Some(listed) = listed.filter(|l| l != &id) {
                    self.backend.revert_quality(&listed);
                }
                self.play_current_at(at, false);
            }
            Action::UpgradeQuality => {
                let listed = self.current_id().map(str::to_owned);
                let playing = self.playing_track().map(|t| t.id.clone()).or(listed.clone());
                let Some(id) = playing else { return };
                self.backend.upgrade_quality(&id);
                if let Some(listed) = listed.filter(|l| l != &id) {
                    self.backend.upgrade_quality(&listed);
                }
                // An upgrade can come from any music source that's on, not just the
                // custom addon URLs: JioSaavn takes over in place the same way. The
                // Addons row counts only when it's on and has at least one enabled link.
                let addons_ready = self.addons_on && self.hires_sources.iter().enumerate().any(|(i, s)| {
                    !s.trim().is_empty() && self.hires_enabled.get(i).copied().unwrap_or(true)
                });
                let any_upgrade_source = addons_ready || self.jiosaavn;
                if !any_upgrade_source {
                    self.toast("No music source is set to upgrade from. Add one in Settings \u{203a} Music sources first.");
                } else if self.audio.status.wanted_gen.load(std::sync::atomic::Ordering::Relaxed) == self.generation {
                    // Ask for the stream that is playing, in place — whatever tier it
                    // holds: the backend swaps only for a strictly finer answer, so this
                    // is also how a Lossless copy chases a Hi-Res one. The backend
                    // reports the attempt either way, so nothing here claims success on
                    // its own; the ask keeps its identity, so only its own close may
                    // report a miss.
                    let ask = self.alloc_upgrade_ask();
                    self.upgrade_asked = Some(ask);
                    self.backend.try_upgrade_active(self.generation, self.playing_track().cloned(), ask);
                } else {
                    let at = self.audio.status.position();
                    self.play_current_at(at, false);
                }
            }
        }
    }

    /// Take `rows` (each with its `setVideoId`) out of kept playlist `playlist`.
    fn remove_playlist_rows(&mut self, playlist: String, rows: &[usize]) {
        let Some(c) = self.lists.collection_mut(&playlist) else { return };
        let items: Vec<(String, String)> = rows.iter().map(|&i| (c.tracks[i].id.clone(), c.set_ids[i].clone().unwrap_or_default())).collect();
        let taken = lists::taken(c, rows);
        // Optimistic: drop the rows now. YouTube Music is told once the Undo is gone,
        // and the playlist reloads when it confirms.
        c.remove_rows(rows);
        log::debug!("list {playlist}: removing {} entries", items.len());
        self.lists.edits.remove(&playlist, &items);
        // Picks are by row number, and only the open playlist's rows were picked.
        if self.page_list() == Some(playlist.as_str()) {
            self.selection.clear();
        }
        let seq = self.start_removal(&playlist, &taken);
        self.toast_undo("Removed from playlist", Undo::Removal { id: playlist, rows: taken, seq });
    }

    /// An album's or playlist's songs after the current one (`next`), in their order, or at
    /// the end of the queue. Nothing playing, they start. A phone steering takes them, as a
    /// song's Play next and Add to queue do.
    pub(super) fn queue_tracks(&mut self, tracks: Vec<Track>, next: bool) {
        let hidden = self.hide_explicit;
        let tracks: Vec<Track> = tracks.into_iter().filter(|t| !(hidden && t.explicit)).collect();
        if tracks.is_empty() {
            return;
        }
        if self.steered().is_some() {
            self.connect.link.remote_play_async(tracks, 0, 0.0, if next { "next" } else { "queue" });
            return;
        }
        let start = self.queue.add_many(tracks, next);
        self.toast(if next { tr!("status-playing-next") } else { tr!("status-added-queue") });
        if start {
            self.play_current();
        } else if next {
            self.prefetch_next();
        }
    }

    fn open_link(&mut self, link: Link, queue: bool) {
        let known = self.link_preview.take().filter(|(l, _)| *l == link).and_then(|(_, song)| song.ok());
        if crate::link::parse(&self.search_text).is_some() {
            self.reset_search();
        }
        // Songs for the queue each go there; otherwise the newest link is the one that's wanted.
        let queue = queue && matches!(link, Link::Song { .. });
        if !queue {
            self.link_pending = None;
        }
        match (&link, known) {
            (Link::Page(target), _) => return self.apply(Action::Open(target.clone())),
            (Link::Jam(code, server), _) => return jam::open_link(self, code.clone(), server.clone()),
            (Link::Song { .. }, Some(t)) if queue => return self.apply(Action::Enqueue(t)),
            (Link::Song { list: None, .. }, Some(t)) => return self.play_from_link(&link, |app| app.play_linked(t)),
            (Link::Song { .. }, _) if queue => return self.backend.request(Req::Link { link, to: LinkUse::Queue }),
            (Link::Song { list, .. }, _) => {
                // A whole playlist takes a moment.
                if list.is_some() {
                    self.toast(tr!("status-starting-playback"));
                }
                self.drop_pending_play();
            }
            (Link::Resolve(_), _) => {}
        }
        self.link_pending = Some(link.clone());
        self.backend.request(Req::Link { link, to: LinkUse::Open });
    }

    /// Play what `link` led to with `play`, its song starting where the link says.
    /// A phone steering takes the play, so its start is the phone's to place.
    pub(super) fn play_from_link(&mut self, link: &Link, play: impl FnOnce(&mut Self)) {
        // Someone else's party plays at the host's position.
        if let Link::Song { id, start: Some(s), .. } = link
            && !self.jam.follows()
        {
            self.link_start = Some((id.clone(), Duration::from_secs((*s).into())));
            // Last session's song, not loaded yet: it starts there, not where it was left
            // (a seek once it starts would come before there's anything to seek).
            if self.resume_at.is_some() {
                self.seek_to_link_start();
            }
        }
        play(self);
        // Not started over, as it was on already: it goes there instead.
        self.seek_to_link_start();
        self.link_start = None;
    }

    fn seek_to_link_start(&mut self) {
        if let Some((id, _)) = &self.link_start
            && self.playing_song().is(id)
        {
            let (id, length) = (id.clone(), self.playing_track().and_then(|t| t.duration));
            if let Some(at) = self.link_start(&id, length) {
                self.seek_to(at);
            }
        }
    }

    /// Where song `id` starts, if a link playing it says and that's within its `length`:
    /// past its end, or with no length known, it plays as it would have anyway.
    pub(super) fn link_start(&mut self, id: &str, length: Option<u32>) -> Option<Duration> {
        let (_, at) = self.link_start.take_if(|(linked, _)| linked == id)?;
        length.is_some_and(|d| at < Duration::from_secs(d.into())).then_some(at)
    }

    /// The song of a link: as from its card, but one that's on and paused goes on too.
    pub(super) fn play_linked(&mut self, t: Track) {
        let hidden = self.hide_explicit && t.explicit;
        // An ended or failed track can still be selected, but has no stream to resume.
        let held = self.resume_at.is_some()
            || (self.left_from.as_deref().is_some_and(|id| self.current_id() == Some(id)) && self.finished_generation != Some(self.generation));
        self.drop_pending_play();
        if !hidden && held && !self.buffering && !self.playing() && !self.jam.follows()
            && self.playing_song().is(&t.id)
        {
            self.toggle();
            return;
        }
        self.apply(Action::Open(Target::Song(t)));
    }

    pub(super) fn shortcuts(&mut self, ctx: &egui::Context) {
        // Picking a combination in Settings: the dialog takes every key, and the
        // player's own leave it alone until it's done.
        if self.keybinds.capture.is_some() {
            keybinds::capture_dialog(self, ctx);
            return;
        }
        // Open Settings goes ahead of the palette and the player's keys, but only when
        // nothing stands in front of it: a dialog, a prompt, a menu or the palette owns
        // the window while it's up.
        let dialog_open = self.dialog.is_some() || self.notes_dialog.is_some();
        let backup_prompt_open = self.backup_prompt == super::BackupPrompt::Open && !dialog_open;
        let modal_open = dialog_open || egui::Popup::is_any_open(ctx) || ctx.memory(|m| m.top_modal_layer()).is_some();
        if !modal_open && !backup_prompt_open && !self.palette.is_open() && self.keybinds.bindings.take_once(keybinds::Cmd::OpenSettings, ctx) {
            if self.mini.target() {
                self.mini.request(false);
            }
            if !self.settings_open || self.np_open {
                self.go(Page::Settings);
            }
            return;
        }
        palette::shortcut(self, ctx);
        let keys = &self.keybinds.bindings;
        use keybinds::Cmd;
        // Whether something is in front of the player: the palette, a menu, a dialog,
        // or the backup-stream prompt (counted from the frame it opens, before egui
        // has its modal layer).
        let covered = player_covered(self.palette.is_open(), modal_open, backup_prompt_open);
        // N, and 0 to 9, pressed on their own (#1059): now playing open or shut, and
        // a jump to that tenth of the song — with the same guards ← and → have, so
        // not while typing and not with something in front of the player.
        let bare = ctx.input(|i| bare_keys(&i.events, ctx.egui_wants_keyboard_input(), covered));
        // A combination set to the bare key itself (TogglePlay=N, Mute=5) owns the
        // press — saved bindings too — so its alias stands down, or one press would do
        // both of them.
        let bare = BareKeys {
            now_playing: bare.now_playing && !keys.owns_bare(egui::Key::N),
            tenth: bare.tenth.filter(|t| !keys.owns_bare(DIGITS[usize::from(*t)])),
        };
        // Shift+N / Shift+P join the rebindable pair as extra triggers (#834): once
        // per press, and never while a text box or other widget has the focus.
        let shift_key = |key: egui::Key| {
            !ctx.text_edit_focused()
                && ctx.input(|i| {
                    i.events.iter().any(|e| {
                        matches!(e, egui::Event::Key { key: k, pressed: true, repeat: false, modifiers: m, .. }
                            if *k == key && m.shift && !m.ctrl && !m.alt && !m.command)
                    })
                })
        };
        let (space, back, fwd, next, prev, seek_bwd, seek_fwd, lyr, queue, np, full, search, vol_up, vol_down, mute, mini, switch_device) = (
            keys.matches(Cmd::TogglePlay, ctx),
            keys.matches(Cmd::Back, ctx) || ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra1)),
            keys.matches(Cmd::Forward, ctx) || ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Extra2)),
            keys.matches(Cmd::Next, ctx) || shift_key(egui::Key::N),
            keys.matches(Cmd::Prev, ctx) || shift_key(egui::Key::P),
            keys.matches(Cmd::SeekBackward, ctx),
            keys.matches(Cmd::SeekForward, ctx),
            // Once per press, like the toggles below: L and Q flip their panel, and
            // holding the key doesn't flip back and forth.
            keys.matches_once(Cmd::Lyrics, ctx),
            keys.matches_once(Cmd::Queue, ctx),
            // The rebindable Now playing key, and N on its own beside it: N opens or
            // shuts it on the panel it was last on. Shift+N stays the next song.
            keys.matches(Cmd::NowPlaying, ctx) || bare.now_playing,
            keys.matches(Cmd::FullScreen, ctx) || ctx.input(|i| i.key_pressed(egui::Key::F11)),
            keys.matches(Cmd::Search, ctx),
            keys.matches(Cmd::VolumeUp, ctx),
            keys.matches(Cmd::VolumeDown, ctx),
            // Once per press: holding it doesn't flip back and forth.
            keys.matches_once(Cmd::Mute, ctx),
            keys.matches_once(Cmd::MiniPlayer, ctx),
            keys.matches_once(Cmd::SwitchDevice, ctx),
        );
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        // Quits for real, with Close to tray on too: GNOME has no tray to quit from (#143).
        let quit = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Q));
        if quit {
            self.quit(ctx);
        }
        // The toast's Undo. With Shift it would be redo, which there isn't.
        let undo = !ctx.text_edit_focused() && ctx.input(|i| i.modifiers.command && !i.modifiers.shift && i.key_pressed(egui::Key::Z));
        if undo && self.undo.is_some() {
            self.actions.push(Action::Undo);
        }
        if mini {
            self.actions.push(Action::Mini(!self.mini.target()));
        }
        if switch_device {
            self.toggle_pinned_device();
        }
        // The mini player has no pages or now playing to go to, nor does a window on
        // its way back until it's there.
        let (back, fwd, lyr, queue, np, full, search, esc) = if self.mini.busy() { (false, false, false, false, false, false, false, false) } else { (back, fwd, lyr, queue, np, full, search, esc) };
        if space {
            self.toggle();
        }
        if back {
            self.nav_back(ctx);
        }
        if fwd {
            self.nav_forward();
        }
        if next {
            self.next();
        }
        if prev {
            self.prev();
        }
        // L and Q toggle, the trip the comments menu item makes: with their panel
        // already up they fold it back to the artwork instead of reopening it.
        if lyr && self.current().is_some() {
            self.toggle_lyrics();
        }
        // Q makes the trip the player bar's queue button makes: in now playing the
        // Up next panel, elsewhere the sidebar's queue — outside the view it used to
        // drag the whole now playing up for the queue alone.
        if queue {
            self.toggle_queue();
        }
        // F (or N on its own) opens and closes the now playing view, on the panel it
        // was last on; Shift+F is the player full screen (opening now playing first
        // when it isn't up, since the full screen is its view).
        if np && self.current().is_some() {
            self.toggle_now_playing(ctx);
        }
        if full && self.current().is_some() {
            self.toggle_fullscreen(ctx);
        }
        if search {
            if self.settings_open {
                // The settings sheet's own box takes "/" while it's open, as its hint says.
                // A narrow window's category page has no box on it: its search view has
                // one, so that comes up before the focus goes looking for the box.
                if ctx.content_rect().width() < pages::SETTINGS_NARROW && self.settings_page && self.settings_search.trim().is_empty() {
                    self.settings_page = false;
                }
                ctx.memory_mut(|m| m.request_focus(egui::Id::unique("settings-search")));
            } else {
                // From any page: the Search page opens, and its box takes the typing. (On
                // the search page itself this just refocuses the box.)
                if !matches!(self.page, Page::Search(_)) {
                    let q = self.search_text.trim().to_owned();
                    self.go(Page::Search(q));
                }
                self.search_refocus = true;
            }
        }
        if esc {
            // A drag being let go with Esc is just that: the drag ends, nothing closes.
            if self.row_drag.take().is_some() {
            } else if self.fullscreen {
                self.set_fullscreen(ctx, false);
            } else if self.settings_open {
                // A search's text goes first: Esc with the box held clears it there, and
                // the sheet closes once nothing is being typed into. The box's own Esc
                // clears it only while it holds the focus, so a search left standing —
                // after a click somewhere else, say — clears before the sheet does.
                // Whichever way the sheet takes the press, it's taken: the bar over the
                // page would otherwise read the same Esc and drop the selection too.
                if !ctx.text_edit_focused() {
                    if self.settings_search.trim().is_empty() {
                        self.settings_open = false;
                    } else {
                        self.settings_search.clear();
                    }
                    ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
                }
            } else if self.queue.sel.on && self.queue_shown() {
                // Picking in the queue: its Esc, not the panel behind the picks.
                self.queue.sel.clear();
            } else {
                self.np_open = false;
            }
        }
        // Seek steps five seconds either way, and holding the key keeps stepping, a
        // key's repeats counting as presses. Keys a text box or slider wants stay with
        // it (`matches` leaves those alone), and without a song there's nothing to seek.
        // 0 to 9: straight to that tenth of the song, as a click on the seek bar would.
        if let Some(tenth) = bare.tenth {
            self.seek_to_tenth(ctx, tenth);
        }
        if self.current().is_some() && (seek_bwd || seek_fwd) {
            let at = self.audio.status.position().as_secs_f32() + if seek_fwd { 5.0 } else { -5.0 };
            self.seek_to(Duration::from_secs_f32(at.max(0.0)));
        }
        if vol_up || vol_down {
            let step = self.volume_step as f32 / 100.0;
            let v = (self.audio.volume() + if vol_up { step } else { -step }).clamp(0.0, 1.0);
            self.audio.set_volume(v);
        }
        // M, like the player bar's speaker: the volume it was at comes back on unmute.
        if mute {
            super::shell::toggle_mute(self, ctx);
        }
    }

    /// Plays on `to` from now on, `name` saying which it is while it isn't found.
    pub(super) fn set_destination(&mut self, to: crate::destination::Destination, name: String) {
        self.audio.send(crate::audio::AudioCmd::SetDestination(to.clone()));
        self.destination = to;
        self.destination_name = name;
    }

    /// The keyboard shortcut for it (Settings > Keyboard shortcuts): jump between the two
    /// pinned devices. The pin the app isn't playing through wins. A pinned card that isn't
    /// connected is still picked, as in Play on, and the system's default plays until it's
    /// back: the toast says so rather than that it's playing there.
    pub(super) fn toggle_pinned_device(&mut self) {
        use crate::destination::Destination;
        let Some((to, name)) = next_pin(&self.destination, self.pinned_a.clone(), self.pinned_b.clone()) else {
            return;
        };
        let said = match &to {
            Destination::Local(Some(id)) => {
                // Listed as Play on lists them, around the device playing, so its label
                // finds this one too.
                self.output_devices = crate::audio::output_devices(Some(id));
                super::pages::card_label(id, &name, &self.output_devices)
            }
            _ => Ok(name.clone()),
        };
        self.set_destination(to, name);
        self.toast(match said {
            Ok(name) => crate::tr!("settings-playing-on", name = name.as_str()),
            Err(missing) => missing,
        });
    }

    /// Now playing on its lyrics, or, on them already, on its art (L and the lyrics button).
    /// It stays open, as for Q, so full screen stays too.
    pub(super) fn toggle_lyrics(&mut self) {
        if self.current().is_none() {
            return;
        }
        // Not on for a song without lyrics: now playing shows its artwork instead.
        if self.np_open && self.np_tab == NpTab::Lyrics && !self.no_lyrics() {
            self.np_tab = NpTab::Art;
        } else {
            (self.np_open, self.np_tab) = (true, NpTab::Lyrics);
        }
    }

    /// Full screen in now playing, or out of it (Shift+F): opening now playing first
    /// when it isn't up, since the full screen is its view. With a video on show, full
    /// screen is the video's, as F is on YouTube.
    pub(super) fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        if !self.np_open {
            self.np_open = true;
            self.set_fullscreen(ctx, true);
        } else if self.fullscreen {
            self.set_fullscreen(ctx, false);
        } else if self.shown_video().is_some() {
            self.set_video_fullscreen(ctx, true);
        } else {
            self.set_fullscreen(ctx, true);
        }
    }

    /// In now playing the queue is its Up next panel; elsewhere, the side panel.
    pub(super) fn queue_shown(&self) -> bool {
        if self.np_open { self.np_tab == NpTab::UpNext } else { self.queue_open }
    }

    /// The player bar's queue button: in now playing its Up next panel, elsewhere the
    /// side drawer.
    pub(super) fn toggle_queue(&mut self) {
        if self.np_open {
            self.np_tab = if self.queue_shown() { NpTab::Art } else { NpTab::UpNext };
        } else {
            self.queue_open = !self.queue_open;
        }
    }

    /// Into the mini player or back. Full screen ends first, a frame ahead.
    pub(super) fn set_mini(&mut self, ctx: &egui::Context, on: bool, now: f64) {
        if on == self.mini.active() {
            return;
        }
        if on && self.fullscreen {
            self.set_fullscreen(ctx, false);
            self.mini.request(true);
            return;
        }
        // With a video on show, the mini player is that video (picture in picture).
        let video = on && self.np_open && self.current().is_some_and(|t| self.video_mode(t));
        self.mini.toggle(ctx, now, video);
    }

    /// Full screen with just the video, as on YouTube. Leaving it is leaving full screen.
    pub(super) fn set_video_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.set_fullscreen(ctx, on);
        self.video_full = on;
        super::nowplaying::wake_video_controls(ctx);
    }

    pub(super) fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        self.fullscreen = on;
        self.video_full = false;
        // Windows: in one step, without winit's unthemed-frame flash.
        if !crate::fullscreen::set(on) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
        ctx.request_repaint();
    }

    /// The collection the page shows, when it's one the queue can be said to play from.
    fn page_source(&self) -> Option<Target> {
        match &self.page {
            Page::Album(id) => Some(Target::Album(id.clone())),
            Page::Playlist(id) => Some(Target::Playlist(id.clone())),
            Page::Library(LibTab::Songs) => Some(Target::Playlist(LIKED_MUSIC.into())),
            Page::Library(LibTab::Saved) => Some(Target::Playlist(LIBRARY_SONGS.into())),
            Page::Artist(id) => Some(Target::Artist(id.clone())),
            _ => None,
        }
    }

    /// The song list this page shows, for a click on the song playing to pause it or play it
    /// again from here (see `queue::pauses_in`). `None`: not a list.
    pub(super) fn page_queue_list(&self) -> Option<QueueList> {
        match &self.page {
            Page::Downloads => Some(QueueList::Downloads),
            Page::Library(LibTab::History) => Some(QueueList::History),
            Page::Library(LibTab::Uploads) => Some(QueueList::Uploads),
            _ => self.page_source().as_ref().and_then(QueueList::of),
        }
    }

    /// A click on the song playing, in this page's list, plays it again from here and the
    /// queue becomes this list, rather than pausing it: the queue plays from somewhere else.
    pub(super) fn click_replays(&self) -> bool {
        !super::queue::pauses_in(self.page_queue_list().as_ref(), self.queue_list.as_ref(), self.queue.plays_elsewhere())
    }

    /// Now playing open or shut (N), on the panel it was last on. Full screen goes with it.
    pub(super) fn toggle_now_playing(&mut self, ctx: &egui::Context) {
        (self.np_open, self.np_tab) = now_playing_toggled(self.np_open, self.np_tab, self.current().is_some());
        if self.fullscreen && !self.np_open {
            self.set_fullscreen(ctx, false);
        }
    }
}

/// The song a song row's click would play, for choosing a transfer match with it instead
/// (`Rows::play`). Only rows ask: a page's Play, Resume and Radio pills, a menu's Start
/// radio and the like still play while a match is being chosen.
pub(super) fn picked_track(a: &Action) -> Option<Track> {
    match a {
        Action::Play(tracks, i) => tracks.get(*i).cloned(),
        _ => None,
    }
}

fn share_url(target: &Target) -> String {
    match target {
        Target::Song(t) => format!("https://music.youtube.com/watch?v={}", t.id),
        Target::Playlist(id) => format!("https://music.youtube.com/playlist?list={}", crate::ytm::list_id(id)),
        Target::Album(id) => format!("https://music.youtube.com/browse/{id}"),
        Target::Artist(id) => format!("https://music.youtube.com/channel/{id}"),
    }
}

/// N, and 0 to 9, pressed on their own: now playing open or shut, and a jump to that
/// tenth of the song.
#[derive(Debug, Default, PartialEq)]
pub(super) struct BareKeys {
    pub now_playing: bool,
    pub tenth: Option<u8>,
}

/// The digit keys, by the tenth each jumps to.
const DIGITS: [egui::Key; 10] = [egui::Key::Num0, egui::Key::Num1, egui::Key::Num2, egui::Key::Num3, egui::Key::Num4, egui::Key::Num5, egui::Key::Num6, egui::Key::Num7, egui::Key::Num8, egui::Key::Num9];

/// Whether something is in front of the player: the palette, a menu or dialog, or the
/// backup-stream prompt (counted from its first frame, before egui has its modal layer).
pub(super) fn player_covered(palette_open: bool, modal_open: bool, backup_prompt_open: bool) -> bool {
    palette_open || modal_open || backup_prompt_open
}

/// The bare N and digit presses in `events`: none with Ctrl, Alt, Shift or Cmd (Shift+N is
/// the next song, Ctrl+0 the zoom), none repeating from a key held down. None while
/// `typing` (a text box, or any widget with the keyboard focus, as for Space, L and Q) or
/// while something `covered` the player (a menu, a dialog or the palette, as for ← and →).
/// The top row and the number pad both come as `Num0` to `Num9`.
pub(super) fn bare_keys(events: &[egui::Event], typing: bool, covered: bool) -> BareKeys {
    use egui::Key;
    let mut keys = BareKeys::default();
    if typing || covered {
        return keys;
    }
    for e in events {
        let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = e else { continue };
        if !modifiers.is_none() {
            continue;
        }
        let tenth = match key {
            Key::N => {
                keys.now_playing = true;
                continue;
            }
            Key::Num0 => 0,
            Key::Num1 => 1,
            Key::Num2 => 2,
            Key::Num3 => 3,
            Key::Num4 => 4,
            Key::Num5 => 5,
            Key::Num6 => 6,
            Key::Num7 => 7,
            Key::Num8 => 8,
            Key::Num9 => 9,
            _ => continue,
        };
        // The last one pressed this frame.
        keys.tenth = Some(tenth);
    }
    keys
}

/// Where a jump to `tenth` (0 to 9) of a `total` seconds long song lands: none for a song
/// whose length isn't known.
pub(super) fn tenth_of(tenth: u8, total: f32) -> Option<f32> {
    (tenth <= 9 && total.is_finite() && total > 0.0).then(|| total * f32::from(tenth) / 10.0)
}

/// Now playing after N: shut if open, open if a song is on, on the same panel either way.
fn now_playing_toggled(open: bool, tab: NpTab, song: bool) -> (bool, NpTab) {
    (!open && song, tab)
}


/// Subscribing and unsubscribing from artist pages: one at a time, and what each settled,
/// so an artist page asked for before a change can't undo it.
#[derive(Default)]
pub(super) struct Subscriptions {
    /// The one under way: its channel, and whether it subscribes.
    running: Option<(String, bool)>,
    /// Each channel's last change: where it stands, and when YouTube Music answered.
    settled: HashMap<String, (bool, Instant)>,
}

impl Subscriptions {
    pub(super) fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// Starts one, unless another is under way.
    pub(super) fn start(&mut self, channel: &str, on: bool) -> bool {
        if self.busy() {
            return false;
        }
        self.running = Some((channel.to_owned(), on));
        true
    }

    /// Its answer, which lets the next one go: where the channel now stands.
    pub(super) fn finish(&mut self, channel: &str, on: bool, ok: bool) -> bool {
        self.running = None;
        let now = on == ok;
        self.settled.insert(channel.to_owned(), (now, Instant::now()));
        now
    }

    /// Whether an artist page asked for at `asked` shows the channel subscribed: as the
    /// page says, unless a change under way, or answered since, says otherwise.
    pub(super) fn shown(&self, channel: &str, says: bool, asked: Instant) -> bool {
        match (&self.running, self.settled.get(channel)) {
            (Some((c, on)), _) if c == channel => *on,
            (_, Some(&(on, at))) if asked < at => on,
            _ => says,
        }
    }
}

#[cfg(test)]
mod bare_key_tests {
    use super::*;
    use egui::{Event, Key, Modifiers};

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn bare(key: Key) -> Event {
        press(key, Modifiers::NONE)
    }

    #[test]
    fn n_on_its_own_toggles_now_playing() {
        assert_eq!(bare_keys(&[bare(Key::N)], false, false), BareKeys { now_playing: true, tenth: None });
        // Released, or held down: nothing more.
        let release = Event::Key { key: Key::N, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE };
        let held = Event::Key { key: Key::N, physical_key: None, pressed: true, repeat: true, modifiers: Modifiers::NONE };
        assert_eq!(bare_keys(&[release, held], false, false), BareKeys::default());
    }

    #[test]
    fn shift_n_stays_the_next_song() {
        for m in [Modifiers::SHIFT, Modifiers::CTRL, Modifiers::ALT, Modifiers::COMMAND, Modifiers::MAC_CMD] {
            assert_eq!(bare_keys(&[press(Key::N, m)], false, false), BareKeys::default(), "{m:?}");
        }
    }

    #[test]
    fn now_playing_keeps_its_panel() {
        for tab in [NpTab::Lyrics, NpTab::UpNext, NpTab::Comments, NpTab::Art] {
            let (open, kept) = now_playing_toggled(false, tab, true);
            assert!(open);
            assert!(kept == tab);
            let (open, kept) = now_playing_toggled(true, tab, true);
            assert!(!open);
            assert!(kept == tab);
        }
        // Nothing to show: it doesn't open, and shuts if it was left open.
        assert!(!now_playing_toggled(false, NpTab::Art, false).0);
        assert!(!now_playing_toggled(true, NpTab::Art, false).0);
    }

    #[test]
    fn digits_jump_to_their_tenth() {
        let keys = [Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        for (n, key) in keys.into_iter().enumerate() {
            let tenth = bare_keys(&[bare(key)], false, false).tenth;
            assert_eq!(tenth, Some(n as u8));
            assert_eq!(tenth_of(n as u8, 200.0), Some(20.0 * n as f32));
        }
        assert_eq!(tenth_of(0, 200.0), Some(0.0));
        assert_eq!(tenth_of(5, 245.0), Some(122.5));
        assert_eq!(tenth_of(9, 245.0), Some(220.5));
        // The last pressed this frame wins.
        assert_eq!(bare_keys(&[bare(Key::Num3), bare(Key::Num7)], false, false).tenth, Some(7));
    }

    #[test]
    fn digits_with_a_modifier_do_nothing() {
        // Ctrl+0 is the zoom's; Shift+1 is "!" on many layouts.
        for m in [Modifiers::SHIFT, Modifiers::CTRL, Modifiers::ALT, Modifiers::COMMAND] {
            assert_eq!(bare_keys(&[press(Key::Num0, m), press(Key::Num5, m)], false, false), BareKeys::default(), "{m:?}");
        }
    }

    #[test]
    fn no_jump_without_a_length() {
        assert_eq!(tenth_of(5, 0.0), None);
        assert_eq!(tenth_of(5, -1.0), None);
        assert_eq!(tenth_of(5, f32::NAN), None);
        assert_eq!(tenth_of(5, f32::INFINITY), None);
        assert_eq!(tenth_of(10, 200.0), None);
    }

    #[test]
    fn nothing_while_typing_or_covered() {
        let events = [bare(Key::N), bare(Key::Num5)];
        assert_eq!(bare_keys(&events, true, false), BareKeys::default());
        assert_eq!(bare_keys(&events, false, true), BareKeys::default());
        assert_eq!(bare_keys(&events, true, true), BareKeys::default());
    }

    /// The backup-stream prompt covers the player on its own, before egui has a modal layer.
    #[test]
    fn backup_prompt_covers_the_player() {
        let events = [bare(Key::N), bare(Key::Num0), bare(Key::Num9)];
        assert!(!player_covered(false, false, false));
        assert_ne!(bare_keys(&events, false, player_covered(false, false, false)), BareKeys::default());
        assert!(player_covered(false, false, true));
        assert_eq!(bare_keys(&events, false, player_covered(false, false, true)), BareKeys::default());
        assert!(player_covered(true, false, false));
        assert!(player_covered(false, true, false));
    }

    /// The guards as `shortcuts` takes them from egui: a focused text box is typing, and
    /// an open modal covers the player.
    #[test]
    fn egui_reports_the_guards() {
        let ctx = egui::Context::default();
        let typing = |ctx: &egui::Context| ctx.egui_wants_keyboard_input();
        let covered = |ctx: &egui::Context| egui::Popup::is_any_open(ctx) || ctx.memory(|m| m.top_modal_layer()).is_some();
        let mut text = String::new();
        let mut frame = |modal: bool| {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let r = ui.text_edit_singleline(&mut text);
                if !modal {
                    r.request_focus();
                } else {
                    r.surrender_focus();
                    egui::Modal::new(egui::Id::unique("test-modal")).show(ui.ctx(), |ui| ui.label("modal"));
                }
            });
            out.textures_delta.clear();
        };
        frame(false);
        frame(false);
        assert!(typing(&ctx), "a focused text box");
        assert_eq!(bare_keys(&[bare(Key::N), bare(Key::Num1)], typing(&ctx), covered(&ctx)), BareKeys::default());
        frame(true);
        frame(true);
        assert!(covered(&ctx), "an open modal");
        assert_eq!(bare_keys(&[bare(Key::N), bare(Key::Num1)], typing(&ctx), covered(&ctx)), BareKeys::default());
    }
}

#[cfg(test)]
mod subscription_tests {
    use super::*;

    #[test]
    fn one_at_a_time() {
        let mut s = Subscriptions::default();
        assert!(s.start("UCa", true));
        assert!(s.busy());
        assert!(!s.start("UCa", false), "a click while one runs does nothing");
        assert!(!s.start("UCb", true));
        assert!(s.finish("UCa", true, true));
        assert!(!s.busy());
        assert!(s.start("UCb", true));
        // A failure lets the next one go too, and puts the old state back.
        assert!(!s.finish("UCb", true, false));
        assert!(!s.busy());
    }

    #[test]
    fn earlier_pages_dont_undo_a_change() {
        let mut s = Subscriptions::default();
        let before = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        assert!(s.shown("UCa", true, before), "nothing changed here: the page says");
        s.start("UCa", true);
        // Under way: what was asked, whenever the page was fetched.
        assert!(s.shown("UCa", false, before));
        assert!(s.shown("UCa", false, Instant::now()));
        assert!(!s.shown("UCb", false, before), "another channel: the page says");
        s.finish("UCa", true, true);
        assert!(s.shown("UCa", false, before), "asked before the answer: the answer stands");
        let after = Instant::now() + Duration::from_secs(1);
        assert!(!s.shown("UCa", false, after), "asked after it: the page says");
        // A refused unsubscribe leaves it subscribed, over a page from before it.
        s.start("UCa", false);
        s.finish("UCa", false, false);
        assert!(s.shown("UCa", false, before));
    }
}

#[cfg(test)]
mod playlist_fill_tests {
    use super::*;

    #[test]
    fn only_the_whole_loaded_playlist_can_fill_the_queue() {
        let tracks = |ids: &[&str]| -> Vec<Track> {
            ids.iter().map(|&id| Track { id: id.into(), ..Default::default() }).collect()
        };
        let opened = tracks(&["song", "other", "song"]);
        assert_eq!(playlist_fill_order(&opened, &opened), Some(false));
        assert_eq!(playlist_fill_order(&opened, &tracks(&["other", "song", "song"])), Some(true));
        assert_eq!(playlist_fill_order(&opened, &tracks(&["other", "song"])), None);
        assert_eq!(playlist_fill_order(&opened, &tracks(&["other", "song", "other"])), None);
        assert_eq!(playlist_fill_order(&tracks(&["song"]), &tracks(&["episode"])), None);
    }
}

#[cfg(test)]
mod share_tests {
    use super::*;

    #[test]
    fn shares_youtube_music_urls() {
        let song = Track { id: "abc123".into(), title: String::new(), artists: vec![], album: None, duration: None, thumbs: vec![], track_nr: None, plays: None, ..Default::default() };
        assert_eq!(share_url(&Target::Song(song)), "https://music.youtube.com/watch?v=abc123");
        assert_eq!(share_url(&Target::Playlist("PL123".into())), "https://music.youtube.com/playlist?list=PL123");
        // A podcast show is shared as its playlist.
        assert_eq!(share_url(&Target::Playlist("MPSPPL123".into())), "https://music.youtube.com/playlist?list=PL123");
        assert_eq!(share_url(&Target::Album("MPRE123".into())), "https://music.youtube.com/browse/MPRE123");
        assert_eq!(share_url(&Target::Artist("UC123".into())), "https://music.youtube.com/channel/UC123");
    }
}

#[cfg(test)]
mod transfer_pick_tests {
    use super::*;

    #[test]
    fn a_click_that_plays_a_song_names_it_for_the_match() {
        let track = |id: &str| Track { id: id.into(), ..Track::default() };
        let t = track("abc123");
        assert_eq!(picked_track(&Action::Play(vec![track("x"), t.clone()], 1)).unwrap().id, "abc123");
        // No one song: a radio, an empty list, a whole album, a card opened, a page, no song.
        assert_eq!(picked_track(&Action::Radio(t.clone())), None);
        assert_eq!(picked_track(&Action::Play(vec![], 0)), None);
        assert_eq!(picked_track(&Action::PlayCollection(Target::Album("MPRE123".into()), false)), None);
        assert_eq!(picked_track(&Action::Open(Target::Song(t))), None);
        assert_eq!(picked_track(&Action::Go(Page::Transfer)), None);
    }
}

/// The pinned device a switch goes to: the one the app isn't playing through. With one
/// pin or none, or the same device pinned twice, there is nowhere to go.
fn next_pin(current: &crate::destination::Destination, a: Option<super::Pin>, b: Option<super::Pin>) -> Option<super::Pin> {
    let (Some(a), Some(b)) = (a, b) else { return None };
    if a.0 == b.0 {
        return None;
    }
    if *current == a.0 { Some(b) } else { Some(a) }
}

#[cfg(test)]
mod pinned_device_tests {
    use super::*;

    #[test]
    fn the_switch_lands_on_the_pin_not_playing() {
        use crate::destination::Destination;
        let card = |id: &str| (Destination::Local(Some(id.to_owned())), id.to_owned());
        let (a, b) = (card("a"), card("b"));
        // Playing through A: to B. Playing through B, or the system's default: to A.
        assert_eq!(next_pin(&Destination::Local(Some("a".into())), Some(a.clone()), Some(b.clone())).map(|(d, _)| d), Some(Destination::Local(Some("b".into()))));
        assert_eq!(next_pin(&Destination::Local(Some("b".into())), Some(a.clone()), Some(b.clone())).map(|(d, _)| d), Some(Destination::Local(Some("a".into()))));
        assert_eq!(next_pin(&Destination::Local(None), Some(a.clone()), Some(b.clone())).map(|(d, _)| d), Some(Destination::Local(Some("a".into()))));
        // One pin or none: nowhere to go.
        assert_eq!(next_pin(&Destination::Local(None), Some(a.clone()), None), None);
        assert_eq!(next_pin(&Destination::Local(None), None, None), None);
        // The same card pinned twice, as saved by hand: nowhere to go either.
        assert_eq!(next_pin(&Destination::Local(Some("a".into())), Some(a.clone()), Some(a.clone())), None);
        assert_eq!(next_pin(&Destination::Local(None), Some(a.clone()), Some((a.0.clone(), "other name".into()))), None);
    }
}
