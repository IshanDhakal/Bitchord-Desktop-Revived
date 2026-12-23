//! Dialogs: new and edited playlists, collaborators, confirmations, and their parts.

use std::collections::{HashSet, VecDeque};

use egui::{Color32, Rect, Ui};

use crate::backend::{CoverChange, Req};
use crate::model::{Target, Track};
use crate::theme;

use super::{Action, App, BackupPrompt, Dialog, NewCover, Page, glass, notes, pages, widgets};

/// State for the manual lyrics search and local file import dialog.
pub(super) struct ManualLyrics {
    pub(super) video_id: String,
    pub(super) title: String,
    pub(super) artist: String,
    pub(super) album: String,
    pub(super) duration: String,
    pub(super) track_duration_ms: i32,
    pub(super) searching: bool,
    pub(super) generation: u64,
    pub(super) results: Option<Result<crate::lyrics::LyricsSet, String>>,
    pub(super) import_error: Option<String>,
    /// The import picker, reading the file and parsing it run on their own thread; this is
    /// where it hands back the lyrics, or why it couldn't.
    pub(super) picked_import: std::sync::Arc<std::sync::Mutex<Option<Result<crate::lyrics::Lyrics, String>>>>,
}

/// The most a lyrics file may be: a `.lrc` is a few KiB, and the picker shouldn't read
/// something huge into memory because it was pointed at the wrong file.
const IMPORT_LIMIT: u64 = 2 * 1024 * 1024;

/// Read a picked lyrics file off the UI thread: its size, its encoding (UTF-8 with or
/// without a BOM, or UTF-16 by its BOM), and a message that says which part went wrong.
fn read_import_file(path: &std::path::Path) -> Result<String, String> {
    use std::io::Read;
    let io = |e: std::io::Error| crate::tr!("dialog-lyrics-import-failed", error = e.to_string());
    // Read no more than one byte past the limit, whatever size the file says it is (it can
    // grow while it's read, or be something that has no size).
    let mut bytes = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(IMPORT_LIMIT + 1).read_to_end(&mut bytes)).map_err(io)?;
    if bytes.len() as u64 > IMPORT_LIMIT {
        return Err(crate::tr!("dialog-lyrics-import-too-large", limit = (IMPORT_LIMIT / 1024 / 1024).to_string()));
    }
    let not_text = || crate::tr!("dialog-lyrics-import-not-utf8").to_owned();
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true).ok_or_else(not_text);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false).ok_or_else(not_text);
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| not_text())
}

/// A UTF-16 file's text, little or big endian, by its BOM. None when it isn't whole
/// UTF-16: an odd byte left over, or a half of a pair on its own.
fn utf16(bytes: &[u8], le: bool) -> Option<String> {
    let (units, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let units: Vec<u16> = units.iter().map(|c| if le { u16::from_le_bytes(*c) } else { u16::from_be_bytes(*c) }).collect();
    String::from_utf16(&units).ok()
}

/// A picked lyrics file read and parsed (off the UI thread), for a song `song_ms` long.
fn import_lyrics(path: &std::path::Path, song_ms: i32) -> Result<crate::lyrics::Lyrics, String> {
    let text = read_import_file(path)?;
    crate::lyrics::from_local_file(&text, song_ms).ok_or_else(|| crate::tr!("dialog-lyrics-import-empty").to_owned())
}

impl App {
    pub(super) fn draw_dialog(&mut self, ctx: &egui::Context) {
        // Done added to playlists that had some of the songs: their questions, one by one,
        // once nothing else is open.
        if self.dialog.is_none() && !self.mini.busy() {
            self.dialog = self.done_adds.next_question();
        }
        // The backup-stream prompt, below every dialog: a dialog over it would be its own.
        if self.dialog.is_none() && self.draw_backup_prompt(ctx, false) {
            return;
        }
        if let Some(Dialog::ConfirmClearCache) = &self.dialog {
            let mut body = "Saved covers, translated lyrics and the lyrics check's browser data are deleted. They come back as you play and browse. Your library and your downloads stay as they are.".to_owned();
            if let Some(n) = self.storage.known().map(|u| u.cache).filter(|n| *n > 0) {
                body.push_str(&format!(" This frees up {}.", crate::cache::format_size(n)));
            }
            match confirm(ctx, "Clear the cache?", &body, tr!("settings-clear-cache"), tr!("settings-clear-cache")) {
                Some(true) => {
                    self.clear_cache(ctx);
                    self.dialog = None;
                }
                Some(false) => self.dialog = None,
                None => {}
            }
            return;
        }
        if let Some(Dialog::ConfirmRemoveDownloads) = &self.dialog {
            let mut body = "Every downloaded song is deleted. They stay in your library and stream again when you play them, so they'll need a connection.".to_owned();
            if let Some(n) = self.storage.known().map(|u| u.downloads).filter(|n| *n > 0) {
                body.push_str(&format!(" This frees up {}.", crate::cache::format_size(n)));
            }
            match confirm(ctx, "Remove all downloads?", &body, "Remove all", "Remove all downloads") {
                Some(true) => {
                    self.remove_downloads(ctx);
                    self.dialog = None;
                }
                Some(false) => self.dialog = None,
                None => {}
            }
            return;
        }
        if let Some(Dialog::ArtistAbout { name, description, avatar, subscribers }) = &self.dialog {
            let (name, description, avatar, subscribers) = (name.clone(), description.clone(), avatar.clone(), *subscribers);
            if artist_about(ctx, &name, &description, avatar.as_deref(), subscribers) {
                self.dialog = None;
            }
            return;
        }
        if let Some(Dialog::AlbumCover(cover)) = &mut self.dialog {
            if cover.show(ctx) {
                self.dialog = None;
            }
            return;
        }
        if let Some(Dialog::ConfirmDelete { id, title }) = &self.dialog {
            let (id, title) = (id.clone(), title.clone());
            let body = format!("\u{201c}{title}\u{201d} will be removed from your YouTube Music library. This can't be undone.");
            match confirm(ctx, tr!("dialog-delete-playlist-title"), &body, tr!("ui-delete"), tr!("dialog-delete-playlist")) {
                Some(true) => {
                    self.dialog = None;
                    self.delete_soon(id);
                }
                Some(false) => self.dialog = None,
                None => {}
            }
            return;
        }
        let Some(mut dialog) = self.dialog.take() else { return };
        let accent = self.accent_color();
        // The lyrics search is a fixed-size window rather than a modal: its body changes
        // height as results arrive, and a modal sized from its content once clips whatever
        // grows past that. A window keeps the room the same, so the list can fill it.
        if let Dialog::ManualLyrics(d) = &mut dialog {
            // It's for the song that was playing when it opened: another song playing now
            // closes it, so nothing found or imported lands on the wrong song.
            let song_changed = self.playing_id() != Some(d.video_id.as_str());
            let (mut body_done, mut closed) = (false, false);
            // Not drawn once another song plays, so nothing is searched or saved for it.
            if !song_changed {
                let id = egui::Id::unique(("lyrics-search-window", d.video_id.as_str()));
                let mut open = true;
                let size = egui::vec2(440.0_f32.min(ctx.content_rect().width() - 48.0), (ctx.content_rect().height() - 120.0).clamp(360.0, 620.0));
                let window = egui::Window::new(crate::tr!("dialog-lyrics-title"))
                    .id(id)
                    .fixed_size(size)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .open(&mut open)
                    .show(ctx, |ui| {
                        egui::Frame::new().inner_margin(egui::Margin { left: 22, right: 22, top: 6, bottom: 18 }).show(ui, |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                            // The window sizes to what it holds: a set height, so the
                            // results list below the buttons has the rest of it.
                            ui.set_height(size.y - 24.0);
                            body_done = self.manual_lyrics_dialog(ui, d, accent);
                        });
                    });
                closed = window.is_none() || !open || ctx.input(|i| i.key_pressed(egui::Key::Escape));
            }
            if lyrics_search_stays(song_changed, body_done, closed) {
                self.dialog = Some(dialog);
            }
            return;
        }
        let mut done = false;
        let heading = match &dialog {
            Dialog::PickPlaylist { .. } => tr!("ui-add-playlist"),
            Dialog::NewPlaylist { .. } => tr!("ui-new-playlist"),
            Dialog::EditPlaylist { .. } => tr!("dialog-edit-playlist"),
            Dialog::ConfirmDelete { .. } => tr!("dialog-delete-playlist"),
            Dialog::ConfirmClearCache => tr!("settings-clear-cache"),
            Dialog::ConfirmRemoveDownloads => "Remove all downloads",
            Dialog::ConfirmDownload { .. } => tr!("settings-download"),
            Dialog::ConfirmAddDuplicates { .. } => tr!("dialog-add-duplicates-title"),
            Dialog::Collaborate { .. } => tr!("ui-collaborate"),
            Dialog::ArtistAbout { .. } => "About",
            Dialog::ManualLyrics(_) => crate::tr!("dialog-lyrics-title"),
            Dialog::AlbumCover(_) => tr!("ui-preview-album-cover"),
        };
        // A distinct area id per dialog kind. egui keeps an area's previous size when its
        // content shrinks, so a small dialog opened after a big one (the duplicates
        // question after "Add to playlist") would otherwise get the stale, taller rect
        // and draw with a large empty gap below its buttons.
        let modal_id = egui::Id::unique((
            "playlist-dialog",
            match &dialog {
                Dialog::PickPlaylist { .. } => 0,
                Dialog::NewPlaylist { .. } => 1,
                Dialog::EditPlaylist { .. } => 2,
                Dialog::ConfirmAddDuplicates { .. } => 3,
                Dialog::ConfirmDownload { .. } => 4,
                Dialog::Collaborate { .. } => 5,
                Dialog::ConfirmDelete { .. } | Dialog::ConfirmClearCache | Dialog::ConfirmRemoveDownloads | Dialog::ArtistAbout { .. } | Dialog::ManualLyrics(_) | Dialog::AlbumCover(_) => 6,
            },
        ));
        // The same modal card as "Delete playlist?" and the update dialog.
        let modal = egui::Modal::new(modal_id).frame(notes::surface()).backdrop_color(theme::shade(0.55)).show(ctx, |ui| {
            glass::framed(ui, egui::Margin { left: 26, right: 26, top: 24, bottom: 22 }, &glass::Material::dialog(glass::ambient(ctx)), |ui| {
                ui.set_width(440.0_f32.min(ctx.content_rect().width() - 48.0));
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                ui.label(egui::RichText::new(heading).font(theme::bold(22.0)).color(theme::text()));
                ui.add_space(18.0);
                match &mut dialog {
                    Dialog::PickPlaylist { tracks, query, ticks } => {
                        if dialog_row(ui, None, Some(theme::icon::LIST_PLUS), tr!("ui-new-playlist"), None) {
                            self.actions.push(Action::NewPlaylist(tracks.clone()));
                            done = true;
                        }
                        ui.add_space(6.0);
                        pages::divider(ui);
                        ui.add_space(6.0);
                        let changed = search_field(ui, query, 38.0);
                        let cards = self.playlists_to_add_to(query);
                        ui.add_space(6.0);
                        // A press that started before YouTube said which have the song was
                        // on a box that wasn't ticked yet: its release doesn't untick.
                        let down = ui.input(|i| i.pointer.any_down());
                        if ticks.known == Membership::Asking {
                            ticks.held = down;
                        }
                        // As tall as the list, up to 340 and leaving room for the rest of the
                        // dialog in a short window: the modal's last size caps the room the
                        // list gets, so without a floor it stays one row high after a search.
                        let tall = (ctx.content_rect().height() - 300.0).clamp(120.0, 340.0);
                        let mut list = egui::ScrollArea::vertical().max_height(tall).min_scrolled_height(tall).auto_shrink([false, true]);
                        if changed { list = list.vertical_scroll_offset(0.0); }
                        list.show(ui, |ui| {
                            for card in &cards {
                                if let Target::Playlist(id) = &card.target {
                                    // Keyed by playlist, so a row the list shifts under a press
                                    // isn't clicked in its place.
                                    let tick = ticks.tick(id);
                                    if ui.push_id(id, |ui| dialog_row(ui, Some(&card.thumbs), None, &card.title, Some(tick))).inner {
                                        ticks.toggle(id);
                                    }
                                }
                            }
                        });
                        ticks.held &= down;
                        if cards.is_empty() && !query.trim().is_empty() {
                            ui.add_space(10.0);
                            ui.label(egui::RichText::new(tr!("nav-no-results")).font(theme::regular(14.0)).color(theme::text_dim()));
                        }
                        ui.add_space(18.0);
                        let (ok, _, cancel) = dialog_buttons(ui, tr!("ui-done"), None, true, accent);
                        if ok {
                            let (added, removed) = ticks.diff();
                            self.commit_playlist_picks(tracks, added, removed);
                            done = true;
                        }
                        done |= cancel;
                    }
                    Dialog::NewPlaylist { title, tracks } => {
                        let name = text_field(ui, tr!("dialog-name"), title, false, tr!("dialog-my-playlist"));
                        if ui.memory(|m| m.focused().is_none()) { name.request_focus(); }
                        ui.add_space(8.0);
                        ui.label(egui::RichText::new(tr!("dialog-private-desc")).font(theme::regular(12.5)).color(theme::text_faint()));
                        ui.add_space(24.0);
                        let enter = name.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let (ok, _, cancel) = dialog_buttons(ui, tr!("ui-create"), None, !title.trim().is_empty(), accent);
                        if (ok || enter) && !title.trim().is_empty() {
                            self.backend.request(Req::CreatePlaylist { title: title.trim().to_owned(), video_ids: tracks.iter().map(|t| t.id.clone()).collect() });
                            done = true;
                        }
                        done |= cancel;
                    }
                    Dialog::EditPlaylist { id, title, description, privacy, thumbs, cover, pending_cover } => {
                        use crossbeam_channel::{Receiver, TryRecvError};
                        match pending_cover.as_ref().map(Receiver::try_recv) {
                            Some(Ok(Ok(jpeg))) => {
                                *pending_cover = None;
                                let uri = format!("bytes://playlist-cover-{}.jpg", PICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
                                if let Some(NewCover::Picked(old, _)) = cover.replace(NewCover::Picked(uri, jpeg.into())) { ui.ctx().forget_image(&old); }
                            }
                            Some(Ok(Err(e))) => {
                                *pending_cover = None;
                                log::warn!("playlist picture: {e:#}");
                                self.toast(tr!("status-picture-unreadable"));
                            }
                            Some(Err(TryRecvError::Disconnected)) => *pending_cover = None,
                            Some(Err(TryRecvError::Empty)) | None => {}
                        }
                        // The picture controls grew this dialog past what a 760×480 window
                        // shows: the body scrolls in the height left above the buttons,
                        // so Save and Cancel stay reachable in a short window.
                        let room = (ui.ctx().content_rect().height() - 160.0).max(180.0);
                        let pick = egui::ScrollArea::vertical().max_height(room).auto_shrink([false, true])
                            .show(ui, |ui| {
                                let pick = cover_picker(ui, thumbs, cover.as_ref(), pending_cover.is_some());
                                ui.add_space(16.0);
                                text_field(ui, tr!("dialog-name"), title, false, tr!("dialog-playlist-name"));
                                ui.add_space(16.0);
                                text_field(ui, tr!("dialog-description"), description, true, tr!("dialog-optional-description"));
                                ui.add_space(16.0);
                                field_label(ui, tr!("dialog-visibility"));
                                privacy_picker(ui, privacy);
                                pick
                            })
                            .inner;
                        match pick {
                            Some(CoverPick::Change) => *pending_cover = Some(Self::pick_cover(ui.ctx())),
                            Some(CoverPick::Remove) => {
                                *pending_cover = None;
                                if let Some(NewCover::Picked(old, _)) = cover.replace(NewCover::Removed) { ui.ctx().forget_image(&old); }
                            }
                            None => {}
                        }
                        ui.add_space(26.0);
                        let can_save = pending_cover.is_none() && !title.trim().is_empty();
                        let (ok, _, cancel) = dialog_buttons(ui, tr!("settings-save"), None, can_save, accent);
                        if ok && can_save {
                            let cover = cover.as_ref().map(|c| match c {
                                NewCover::Picked(_, jpeg) => CoverChange::Set(jpeg.to_vec()),
                                NewCover::Removed => CoverChange::Remove,
                            });
                            self.backend.request(Req::EditPlaylist { id: id.clone(), title: title.trim().to_owned(), description: description.clone(), privacy: privacy.clone(), cover });
                            done = true;
                        }
                        done |= cancel;
                    }
                    Dialog::ConfirmDownload { target, title, tracks, count } => {
                        let what = if target.is_some() { format!("\u{201c}{title}\u{201d} has {count} songs") } else { format!("{count} songs are") };
                        let body = format!("{what} not downloaded yet. They download in the background, and the song that's playing goes first.");
                        ui.add(egui::Label::new(egui::RichText::new(body).font(theme::regular(14.0)).color(theme::text_dim())).wrap().selectable(true));
                        ui.add_space(22.0);
                        let (ok, _, cancel) = dialog_buttons(ui, &format!("Download {count} songs"), None, true, accent);
                        if ok {
                            let (target, title, tracks) = (target.clone(), title.clone(), Some(std::mem::take(tracks)));
                            self.backend.request(Req::DownloadMany { target, title, tracks, confirmed: true });
                        }
                        done = ok || cancel;
                    }
                    Dialog::ConfirmAddDuplicates { playlist_id, playlist_title, tracks, duplicates } => {
                        let body = duplicates_body(playlist_title, duplicates);
                        ui.add(egui::Label::new(egui::RichText::new(body).font(theme::regular(14.0)).color(theme::text_dim())).wrap().selectable(true));
                        ui.add_space(22.0);
                        // Of several songs, adding just the new ones is the likely answer.
                        let (add, skip, cancel) = if tracks.len() > 1 {
                            let (skip, add, cancel) = dialog_buttons(ui, tr!("dialog-skip-duplicates"), Some(tr!("dialog-add-anyway")), true, accent);
                            (add, skip, cancel)
                        } else {
                            dialog_buttons(ui, tr!("dialog-add-anyway"), None, true, accent)
                        };
                        if add || skip {
                            let how = if add { crate::ytm::Duplicates::Add } else { crate::ytm::Duplicates::Skip };
                            self.backend.request(Req::AddToPlaylist { playlist_id: playlist_id.clone(), tracks: tracks.clone(), duplicates: how, done: false });
                        }
                        done = add || skip || cancel;
                    }
                    Dialog::Collaborate { info, busy, confirm_off, .. } => done = self.collaborate_dialog(ui, info, busy, confirm_off, accent),
                    Dialog::ConfirmDelete { .. } | Dialog::ConfirmClearCache | Dialog::ConfirmRemoveDownloads | Dialog::ArtistAbout { .. } | Dialog::ManualLyrics(_) | Dialog::AlbumCover(_) => unreachable!("drawn by their own cards"),
                }
            });
        });
        let dismissed = modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if !done && !dismissed {
            self.dialog = Some(dialog);
        } else if let Dialog::EditPlaylist { cover: Some(NewCover::Picked(uri, _)), .. } = &dialog {
            ctx.forget_image(uri);
        }
    }

    fn manual_lyrics_dialog(&mut self, ui: &mut Ui, d: &mut ManualLyrics, accent: Color32) -> bool {
        let r_title = text_field(ui, crate::tr!("dialog-lyrics-field-title"), &mut d.title, false, crate::tr!("dialog-lyrics-hint-title"));
        ui.add_space(12.0);
        let r_artist = text_field(ui, crate::tr!("dialog-lyrics-field-artist"), &mut d.artist, false, crate::tr!("dialog-lyrics-hint-artist"));
        ui.add_space(12.0);
        let total_w = ui.available_width();
        let gap = 12.0;
        let dur_w = 112.0_f32.min((total_w - gap) * 0.35);
        let alb_w = (total_w - gap - dur_w).max(120.0);
        let (mut r_album, mut r_dur) = (None, None);
        // Top-aligned, so both fields' labels and boxes line up.
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(egui::vec2(alb_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                r_album = Some(text_field(ui, crate::tr!("dialog-lyrics-field-album"), &mut d.album, false, crate::tr!("dialog-lyrics-hint-album")));
            });
            ui.allocate_ui_with_layout(egui::vec2(dur_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                r_dur = Some(text_field(ui, crate::tr!("dialog-lyrics-field-duration"), &mut d.duration, false, crate::tr!("dialog-lyrics-hint-duration")));
            });
        });
        let enter = [Some(&r_title), Some(&r_artist), r_album.as_ref(), r_dur.as_ref()]
            .into_iter()
            .flatten()
            .any(|r| r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
        ui.add_space(16.0);
        let can_search = !d.searching && !d.title.trim().is_empty();
        let (search_clicked, import_clicked, cancel) = dialog_buttons(
            ui,
            crate::tr!("dialog-lyrics-search"),
            Some(crate::tr!("dialog-lyrics-import")),
            can_search,
            accent,
        );
        if cancel {
            return true;
        }
        if can_search && (search_clicked || enter) {
            self.manual_lyrics_gen += 1;
            d.generation = self.manual_lyrics_gen;
            d.searching = true;
            d.import_error = None;
            d.results = None;
            let album = d.album.trim();
            let album = (!album.is_empty()).then(|| album.to_owned());
            let duration = crate::lyrics::parse_duration_input(&d.duration);
            self.backend.request(Req::ManualLyricsSearch {
                video_id: d.video_id.clone(),
                title: d.title.trim().to_owned(),
                artist: d.artist.trim().to_owned(),
                album,
                duration,
                generation: d.generation,
            });
        }
        if import_clicked {
            d.import_error = None;
            let (slot, ctx, song_ms) = (d.picked_import.clone(), ui.ctx().clone(), d.track_duration_ms);
            std::thread::spawn(move || {
                let path = super::picking(|| {
                    rfd::FileDialog::new()
                        .set_title(crate::tr!("dialog-lyrics-import"))
                        .add_filter(crate::tr!("dialog-lyrics-file-filter"), &["lrc", "txt"])
                        .pick_file()
                });
                if let Some(path) = path {
                    *slot.lock().unwrap() = Some(import_lyrics(&path, song_ms));
                    ctx.request_repaint();
                }
            });
        }
        if let Some(picked) = d.picked_import.lock().unwrap().take() {
            match picked {
                Ok(lyrics) => {
                    let edit = self.lyric_edits.begin(&d.video_id);
                    self.backend.request(Req::SaveCustomLyrics { video_id: d.video_id.clone(), lyrics, edit });
                    return true;
                }
                Err(msg) => d.import_error = Some(msg),
            }
        }
        ui.add_space(14.0);
        pages::divider(ui);
        ui.add_space(10.0);
        // A slice of the dialog that is always there, whatever it holds: the window is sized
        // from its content once, so a region that only appears with results makes it grow
        // while it's open and egui clips the grown part away rather than resizing.
        let tall = ui.available_height().max(120.0);
        let mut chosen = None;
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), tall), egui::Layout::top_down(egui::Align::Min), |ui| {
            if let Some(err) = &d.import_error {
                ui.add(egui::Label::new(egui::RichText::new(err).font(theme::regular(13.0)).color(theme::RED)).wrap());
            }
            if d.searching {
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.spinner();
                    ui.label(egui::RichText::new(crate::tr!("dialog-lyrics-searching")).font(theme::regular(13.5)).color(theme::text_dim()));
                });
            } else if let Some(res) = &d.results {
                match res {
                    Err(e) => {
                        ui.add(egui::Label::new(egui::RichText::new(e).font(theme::regular(13.0)).color(theme::RED)).wrap());
                    }
                    Ok(set) if set.sources.is_empty() => {
                        ui.add(egui::Label::new(egui::RichText::new(crate::tr!("dialog-lyrics-no-results")).font(theme::regular(13.5)).color(theme::text_dim())).wrap());
                    }
                    Ok(set) => {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            for (idx, l) in set.sources.iter().enumerate() {
                                if lyrics_result_row(ui, idx, l) {
                                    chosen = Some(l.clone());
                                }
                            }
                        });
                    }
                }
            }
        });
        if let Some(lyrics) = chosen {
            let edit = self.lyric_edits.begin(&d.video_id);
            self.backend.request(Req::SaveCustomLyrics { video_id: d.video_id.clone(), lyrics, edit });
            return true;
        }
        false
    }

    /// The prompt a refused bot-checked stream opens: turn the backup stream on (and
    /// pick the song up where it stopped), open it in Settings, or dismiss it.
    pub(super) fn draw_backup_prompt(&mut self, ctx: &egui::Context, compact: bool) -> bool {
        if self.backup_prompt != BackupPrompt::Open {
            return false;
        }
        if self.backup_stream {
            self.backup_prompt = BackupPrompt::Hidden;
            return false;
        }

        let id = egui::Id::unique("backup-stream-dialog");
        // The collapsed pill only has room for the message and one row of buttons.
        let short = compact && ctx.content_rect().height() < 90.0;
        let margin = if short { egui::Margin::same(5) } else if compact { egui::Margin::same(8) } else { egui::Margin { left: 26, right: 26, top: 24, bottom: 22 } };
        let modal = egui::Modal::new(id).frame(notes::surface()).backdrop_color(theme::shade(0.55)).show(ctx, |ui| {
            glass::framed(ui, margin, &glass::Material::dialog(glass::ambient(ctx)), |ui| {
            if compact {
                ui.set_width(310.0_f32.min(ctx.content_rect().width() - 28.0).max(0.0));
                if short {
                    ui.label("Backup stream requires sign-in.");
                } else {
                    ui.label(egui::RichText::new("Use the backup stream?").font(theme::bold(15.0)));
                    ui.label("It can resume this song. A sign-in is required.");
                }
                return ui.horizontal_wrapped(|ui| {
                    let enable = ui.button("Turn it on").clicked();
                    let open = ui.button(tr!("settings-backup-stream-prompt-settings")).clicked();
                    let dismiss = ui.button(tr!("settings-backup-stream-prompt-dismiss")).clicked();
                    (enable, open, dismiss)
                }).inner;
            }
            ui.set_width(400.0_f32.min(ctx.content_rect().width() - 48.0));
            ui.label(egui::RichText::new("Some songs stop on this network").font(theme::bold(22.0)).color(theme::text()));
            ui.add_space(10.0);
            let body = "YouTube refuses this network's usual stream partway through a song, on a VPN or the like. The backup stream plays through that; it needs a sign-in, and starts each song a little slower.";
            ui.add(egui::Label::new(egui::RichText::new(body).font(theme::regular(14.0)).color(theme::text_dim())).wrap().selectable(true));
            ui.add_space(22.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let enable = widgets::pill(ui, "Turn it on", None, true).clicked();
                let open = widgets::pill(ui, tr!("settings-shortcut-open-settings"), None, false).clicked();
                let dismiss = widgets::pill(ui, tr!("settings-backup-stream-prompt-dismiss"), None, false).clicked();
                (enable, open, dismiss)
            }).inner
            })
        });
        let (enable, open, dismiss) = modal.inner;
        let pressed_outside = modal.is_top_modal && ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(event, egui::Event::PointerButton { pos, pressed: true, .. } if !modal.response.rect.contains(*pos))
            })
        });
        if enable || open || dismiss || pressed_outside || modal.should_close() {
            self.backup_prompt = BackupPrompt::Dismissed;
        }
        if enable {
            self.backup_stream = true;
            self.backend.set_backup_stream(true);
            // The song waits where it stopped: reopen it there, now on the backup stream.
            if let Some(at) = self.resume_at {
                self.play_current_at(at, false);
            }
        }
        if open {
            self.settings_search.clear();
            self.settings_tab = pages::SettingsTab::Advanced;
            self.settings_page = true;
            self.reveal_backup_setting = true;
            self.go(Page::Settings);
            if compact {
                self.mini.request(false);
                ctx.request_repaint();
            }
        }
        true
    }

    /// The Collaborate dialog's body: the two switches, the invite link and who has
    /// joined. True once it's closed.
    fn collaborate_dialog(&mut self, ui: &mut Ui, info: &mut Option<crate::ytm::Collaboration>, busy: &mut bool, confirm_off: &mut bool, accent: Color32) -> bool {
        use crate::ytm::CollabChange;
        let Some(c) = info.clone() else {
            ui.label(egui::RichText::new(tr!("ui-loading")).font(theme::regular(14.0)).color(theme::text_dim()));
            ui.add_space(24.0);
            return done_button(ui);
        };
        let mut change = None;
        if *confirm_off {
            ui.label(egui::RichText::new(tr!("dialog-stop-collaboration")).font(theme::semibold(15.0)).color(theme::text()));
            ui.add_space(6.0);
            ui.label(egui::RichText::new(tr!("dialog-stop-collaboration-desc")).font(theme::regular(13.0)).color(theme::text_dim()));
            ui.add_space(24.0);
            let (ok, _, cancel) = dialog_buttons(ui, tr!("dialog-turn-off"), None, !*busy, accent);
            if ok {
                change = Some(CollabChange::Collaborate(false));
            }
            if ok || cancel {
                *confirm_off = false;
            }
        } else {
            ui.add_enabled_ui(!*busy, |ui| {
                let desc = if c.private && !c.on { tr!("dialog-collaboration-allow-private") } else { tr!("dialog-collaboration-allow") };
                pages::setting_row(ui, tr!("ui-collaborate"), Some(desc), |ui| {
                    let mut on = c.on;
                    if pages::toggle(ui, &mut on, tr!("ui-collaborate")).changed() {
                        if on { change = Some(CollabChange::Collaborate(true)) } else { *confirm_off = true }
                    }
                });
                if c.on {
                    pages::setting_row(ui, tr!("dialog-new-collaborators"), Some(tr!("dialog-new-collaborators-desc")), |ui| {
                        let mut on = c.allow_new;
                        if pages::toggle(ui, &mut on, tr!("dialog-new-collaborators")).changed() {
                            change = Some(CollabChange::AllowNew(on));
                        }
                    });
                }
            });
            if c.on {
                ui.add_space(10.0);
                if let Some(link) = c.invite_link.as_deref().filter(|_| c.allow_new) {
                    if widgets::pill(ui, tr!("dialog-copy-invite"), Some(theme::icon::LINK), true).clicked() {
                        ui.ctx().copy_text(link.to_owned());
                        self.toast(tr!("dialog-invite-copied"));
                    }
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(tr!("dialog-invite-instructions")).font(theme::regular(12.5)).color(theme::text_faint()));
                } else {
                    ui.label(egui::RichText::new("New collaborators can't join. Turn on Allow new collaborators for an invite link.").font(theme::regular(12.5)).color(theme::text_faint()));
                }
                ui.add_space(16.0);
                field_label(ui, tr!("dialog-collaborators"));
                if c.collaborators.is_empty() {
                    ui.label(egui::RichText::new(tr!("dialog-no-collaborators")).font(theme::regular(13.5)).color(theme::text_dim()));
                }
                for name in &c.collaborators {
                    ui.add(egui::Label::new(egui::RichText::new(name).font(theme::regular(14.0)).color(theme::text())).selectable(true));
                    ui.add_space(4.0);
                }
            }
            ui.add_space(24.0);
            // Each switch applies right away, so there's nothing to cancel.
            if done_button(ui) {
                return true;
            }
        }
        if let Some(change) = change {
            *busy = true;
            self.backend.request(Req::SetCollaboration { info: c, change });
        }
        false
    }
}

/// Pictures picked for Edit playlist so far: each gets an image URI of its own, so the
/// one shown is never a picture picked before it.
static PICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A button under Edit playlist's picture.
enum CoverPick {
    Change,
    Remove,
}

/// Edit playlist's picture: the cover now, the one picked to replace it, or none once
/// it's to be removed; and the buttons to pick one or remove it.
fn cover_picker(ui: &mut Ui, thumbs: &[crate::model::Thumb], change: Option<&NewCover>, pending: bool) -> Option<CoverPick> {
    use egui::{Sense, pos2, vec2};
    field_label(ui, tr!("dialog-picture"));
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 88.0), Sense::hover());
    let art = egui::Rect::from_min_size(row.min, vec2(88.0, 88.0));
    match change {
        Some(NewCover::Picked(uri, jpeg)) => {
            egui::Image::from_bytes(uri.clone(), egui::load::Bytes::Shared(jpeg.clone())).corner_radius(theme::corner(8.0)).paint_at(ui, art);
        }
        // YouTube Music picks its own once Save is done; until then, no picture.
        Some(NewCover::Removed) => widgets::paint_cover(ui, art, &[], 8.0, 1.0),
        None => widgets::paint_cover(ui, art, thumbs, 8.0, 1.0),
    }
    let buttons = egui::Rect::from_min_max(pos2(art.right() + 18.0, row.top()), row.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(buttons).layout(egui::Layout::left_to_right(egui::Align::Center)));
    child.spacing_mut().item_spacing.x = 8.0;
    let mut pick = None;
    if widgets::pill(&mut child, tr!("dialog-change-picture"), Some(theme::icon::UPLOAD), false).clicked() {
        pick = Some(CoverPick::Change);
    }
    if (pending || !matches!(change, Some(NewCover::Removed))) && widgets::pill(&mut child, tr!("dialog-remove-picture"), None, false).clicked() {
        pick = Some(CoverPick::Remove);
    }
    pick
}

fn field_label(ui: &mut Ui, label: &str) {
    ui.label(egui::RichText::new(label).font(theme::semibold(13.0)).color(theme::text_dim()));
    ui.add_space(8.0);
}

/// The playlist picker's search box, focused as it opens so typing narrows the list at once.
/// Whether the query changed.
pub(super) fn search_field(ui: &mut Ui, query: &mut String, height: f32) -> bool {
    use egui::{Sense, pos2, vec2};
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, height / 2.0, theme::glass(0.08));
    widgets::icon_at(ui, pos2(rect.left() + 18.0, rect.center().y), theme::icon::SEARCH, 15.0, theme::text_dim());
    let inner = egui::Rect::from_min_max(pos2(rect.left() + 34.0, rect.top() + 3.0), pos2(rect.right() - 12.0, rect.bottom() - 3.0));
    let edit = ui.put(
        inner,
        egui::TextEdit::singleline(query)
            .hint_text(egui::RichText::new("Search playlists").color(theme::text_faint()))
            .font(theme::regular(14.0))
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER)
            .desired_width(inner.width()),
    );
    if ui.memory(|m| m.focused().is_none()) {
        edit.request_focus();
    }
    edit.changed()
}

/// A labelled text box on a glass fill, like the jam and transfer pages' inputs.
pub(super) fn text_field(ui: &mut Ui, label: &str, text: &mut String, multiline: bool, hint: &str) -> egui::Response {
    use egui::{Sense, vec2};
    if !label.is_empty() {
        field_label(ui, label);
    }
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), if multiline { 96.0 } else { 42.0 }), Sense::hover());
    // Painted first, so the text box draws over it.
    let bg = ui.painter().add(egui::Shape::Noop);
    let inner = rect.shrink2(vec2(14.0, if multiline { 10.0 } else { 4.0 }));
    let edit = if multiline {
        egui::TextEdit::multiline(text).desired_rows(4)
    } else {
        egui::TextEdit::singleline(text).align(egui::Align2::LEFT_CENTER).clip_text(true)
    };
    let resp = ui.put(
        inner,
        edit.hint_text(egui::RichText::new(hint).color(theme::text_faint())).font(theme::regular(14.0)).frame(egui::Frame::NONE).desired_width(inner.width()),
    );
    let focus = theme::anim_bool(ui.ctx(), resp.id.with("focus"), resp.has_focus(), 0.15);
    ui.painter().set(bg, egui::Shape::Vec(vec![
        egui::Shape::rect_filled(rect, theme::corner(10.0), theme::glass(0.08 + 0.03 * focus)),
        egui::Shape::rect_stroke(rect, theme::corner(10.0), egui::Stroke::new(1.0, theme::glass(0.06 + 0.18 * focus)), egui::StrokeKind::Inside),
    ]));
    resp
}

/// Private / Unlisted / Public as one segmented control; nothing picked keeps the current setting.
fn privacy_picker(ui: &mut Ui, privacy: &mut Option<String>) {
    use egui::{Sense, vec2};
    let (track, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
    ui.painter().rect_filled(track, theme::corner(10.0), theme::glass(0.08));
    let options = [("PRIVATE", tr!("dialog-private")), ("UNLISTED", tr!("dialog-unlisted")), ("PUBLIC", tr!("dialog-public"))];
    let w = (track.width() - 6.0) / options.len() as f32;
    for (i, (value, label)) in options.into_iter().enumerate() {
        let r = egui::Rect::from_min_size(track.min + vec2(3.0 + w * i as f32, 3.0), vec2(w, track.height() - 6.0));
        let resp = widgets::named(ui.interact(r, ui.scope_id().with(("privacy", value)), Sense::click()), label).on_hover_cursor(egui::CursorIcon::PointingHand);
        let on = privacy.as_deref() == Some(value);
        let s = theme::anim_bool(ui.ctx(), resp.id.with("s"), on, 0.15);
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
        let fill = theme::lerp_color(theme::glass(0.06 * h), theme::text(), s);
        if fill.a() > 0 { ui.painter().rect_filled(r, theme::corner(8.0), fill); }
        let color = theme::lerp_color(theme::with_alpha(theme::text(), 0.7 + 0.3 * h), theme::on_text(), s);
        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, label, theme::semibold(13.0), color);
        if resp.clicked() {
            *privacy = if on { None } else { Some(value.to_owned()) };
        }
    }
    if privacy.is_none() {
        ui.add_space(8.0);
        ui.label(egui::RichText::new(tr!("dialog-visibility-prompt")).font(theme::regular(12.5)).color(theme::text_faint()));
    }
}

/// Which songs `playlist` has already, by title: the first three, and how many more.
/// None named: YouTube Music only said some are.
fn duplicates_body(playlist: &str, duplicates: &[String]) -> String {
    if duplicates.is_empty() {
        return format!("Some of these songs are already in “{playlist}”. Add them anyway?");
    }
    let shown = duplicates.len().min(3);
    let songs = duplicates[..shown].join(", ");
    if duplicates.len() == 1 {
        format!("“{songs}” is already in “{playlist}”. Add it anyway?")
    } else if duplicates.len() == shown {
        format!("These {} songs are already in “{playlist}”: {songs}. Add them anyway?", duplicates.len())
    } else {
        format!("These {} songs are already in “{playlist}”: {songs} and {} more. Add them anyway?", duplicates.len(), duplicates.len() - shown)
    }
}

/// Cancel, an optional middle pill and a primary button, right-aligned:
/// (primary clicked, middle clicked, cancel clicked).
fn dialog_buttons(ui: &mut Ui, primary: &str, middle: Option<&str>, enabled: bool, accent: Color32) -> (bool, bool, bool) {
    use egui::{Sense, vec2};
    let (mut ok, mut middle_clicked, mut cancel) = (false, false, false);
    // Just the buttons' height: in a window with room below, a layout given all of it
    // would center the row in that room.
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 38.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let fg = if accent.r() as u32 + accent.g() as u32 + accent.b() as u32 > 480 { Color32::from_gray(15) } else { Color32::WHITE };
        let g = ui.painter().layout_no_wrap(primary.to_owned(), theme::semibold(14.0), fg);
        let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 40.0, 38.0), if enabled { Sense::click() } else { Sense::hover() });
        let resp = widgets::named(resp, primary);
        let resp = if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
        let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered() && enabled, 0.15);
        let fill = theme::lerp_color(accent, Color32::WHITE, 0.12 * h);
        ui.painter().rect_filled(rect, 19.0, theme::with_alpha(fill, if enabled { 1.0 } else { 0.35 }));
        ui.painter().galley_with_override_text_color(rect.center() - g.size() / 2.0, g, theme::with_alpha(fg, if enabled { 1.0 } else { 0.6 }));
        ok = resp.clicked();
        if let Some(pill) = middle {
            middle_clicked = widgets::pill(ui, pill, None, false).clicked();
        }
        cancel = widgets::pill(ui, tr!("ui-cancel"), None, false).clicked();
    });
    (ok, middle_clicked, cancel)
}

/// A lone right-aligned Done for a dialog whose changes apply as they're made.
fn done_button(ui: &mut Ui) -> bool {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| widgets::pill(ui, tr!("ui-done"), None, true).clicked()).inner
}

/// Which playlists the Add to playlist dialog ticks: what YouTube Music says already
/// has the song (`initial`), and what's currently ticked in the dialog (`on`). Changes
/// stay local until Done commits the diff.
pub(super) struct Ticks {
    initial: HashSet<String>,
    pub on: HashSet<String>,
    known: Membership,
    /// The pointer went down while YouTube was being asked, and hasn't come up.
    held: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Membership {
    /// YouTube Music is being asked which playlists have the song.
    Asking,
    /// `initial` is every playlist that has the song: unticking one removes it on Done.
    Known,
    /// `on` is only the ones ticked here (several songs, or YouTube Music didn't say).
    AddOnly,
}

/// A playlist row's box.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tick {
    Off,
    On,
    /// Not known yet.
    Unknown,
}

impl Ticks {
    pub fn new(known: Membership) -> Self {
        Ticks { initial: HashSet::new(), on: HashSet::new(), known, held: false }
    }

    /// Playlist `id` has the song after all (an untick undone or refused): ticked again.
    /// Only where unticks take songs out, one song's, YouTube having said which have it
    /// (or while it's still being asked: the answer then keeps this tick).
    pub fn put_back(&mut self, id: &str) {
        if matches!(self.known, Membership::Known | Membership::Asking) {
            self.initial.insert(id.to_owned());
            self.on.insert(id.to_owned());
        }
    }

    /// Playlist `id` doesn't have the song after all (an earlier add failed).
    pub fn take_out(&mut self, id: &str) {
        self.initial.remove(id);
        self.on.remove(id);
    }

    /// Whether the dialog opened with the song already in playlist `id` — YouTube
    /// Music's say-so, not a tick made by hand since: only that one is an earlier add's
    /// to take back out when it fails, a newer picker's fresh pick stays ticked.
    pub fn opened_with(&self, id: &str) -> bool {
        self.initial.contains(id)
    }

    /// YouTube Music's answer: the playlists that have the song, or `None` if it didn't
    /// say. Ones ticked meanwhile stay. `pending` — playlists whose removal of the song
    /// is still to go or in flight here — aren't ones that have it, whatever YouTube
    /// Music hasn't heard yet: their boxes stay off.
    pub fn answered(&mut self, ids: Option<HashSet<String>>, pending: &HashSet<String>) {
        if self.known != Membership::Asking {
            return;
        }
        match ids {
            Some(ids) => {
                let kept: HashSet<String> = ids.into_iter().filter(|p| !pending.contains(p)).collect();
                self.on.extend(kept.iter().cloned());
                self.initial = kept;
                self.known = Membership::Known;
            }
            None => self.known = Membership::AddOnly,
        }
    }

    fn toggle(&mut self, id: &str) {
        match self.tick(id) {
            Tick::Off | Tick::Unknown => {
                self.on.insert(id.to_owned());
            }
            Tick::On if self.held => {}
            Tick::On => {
                self.on.remove(id);
            }
        }
    }

    fn tick(&self, id: &str) -> Tick {
        match (self.on.contains(id), self.known) {
            (true, _) => Tick::On,
            (false, Membership::Asking) => Tick::Unknown,
            (false, _) => Tick::Off,
        }
    }

    /// Playlists newly ticked and newly unticked since the dialog opened.
    fn diff(&self) -> (Vec<String>, Vec<String>) {
        let mut added: Vec<String> = self.on.difference(&self.initial).cloned().collect();
        let mut removed: Vec<String> = if self.known == Membership::Known {
            self.initial.difference(&self.on).cloned().collect()
        } else {
            Vec::new()
        };
        added.sort();
        removed.sort();
        (added, removed)
    }
}

/// What the Add to playlist dialog's Done sent: the adds its toast already told of, and
/// the playlists that had some of the songs already, asked about one after another.
#[derive(Default)]
pub(super) struct DoneAdds {
    /// Each add sent, by playlist and songs, until YouTube Music answers it.
    quiet: Vec<(String, Vec<String>)>,
    /// Duplicates questions waiting for the one showing to be answered.
    questions: VecDeque<Dialog>,
}

impl DoneAdds {
    pub fn sent(&mut self, id: &str, tracks: &[Track]) {
        self.quiet.push((id.to_owned(), tracks.iter().map(|t| t.id.clone()).collect()));
    }

    /// YouTube Music answered an add of `video_ids` to playlist `id` that Done sent: whether
    /// it's still waited for (not after signing in as someone else).
    pub fn answered(&mut self, id: &str, video_ids: &[String]) -> bool {
        let Some(i) = self.quiet.iter().position(|(p, v)| p == id && v == video_ids) else { return false };
        self.quiet.remove(i);
        true
    }

    /// A Done add to playlist `id` went through: its toast already told of it.
    pub fn answered_playlist(&mut self, id: &str) -> bool {
        let Some(i) = self.quiet.iter().position(|(p, _)| p == id) else { return false };
        self.quiet.remove(i);
        true
    }

    pub fn ask_later(&mut self, question: Dialog) {
        self.questions.push_back(question);
    }

    pub fn waiting(&self) -> bool {
        !self.questions.is_empty()
    }

    pub fn next_question(&mut self) -> Option<Dialog> {
        self.questions.pop_front()
    }
}

/// Signed in or out: picks made and questions asked about the last account's playlists
/// go, so none is sent as this one.
pub(super) fn forget_account(dialog: &mut Option<Dialog>, done_adds: &mut DoneAdds) {
    if matches!(dialog, Some(Dialog::PickPlaylist { .. } | Dialog::ConfirmAddDuplicates { .. })) {
        *dialog = None;
    }
    *done_adds = DoneAdds::default();
}

/// A playlist (or "New playlist") row in the Add to playlist dialog, with its box
/// (`tick`) for a playlist.
fn dialog_row(ui: &mut Ui, thumbs: Option<&[crate::model::Thumb]>, glyph: Option<char>, label: &str, tick: Option<Tick>) -> bool {
    use egui::{Sense, pos2, vec2};
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
    let resp = widgets::named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    if h > 0.0 { ui.painter().rect_filled(rect, theme::corner(10.0), theme::glass(0.08 * h)); }
    let art = egui::Rect::from_center_size(pos2(rect.left() + 28.0, rect.center().y), vec2(40.0, 40.0));
    match (thumbs, glyph) {
        (Some(t), _) => widgets::paint_cover(ui, art, t, theme::corner(6.0), 1.0),
        (None, Some(g)) => {
            ui.painter().rect_filled(art, theme::corner(6.0), theme::glass(0.1));
            widgets::icon_at(ui, art.center(), g, 18.0, theme::text());
        }
        _ => {}
    }
    let x = art.right() + 14.0;
    let right = match tick {
        Some(tick) => {
            let on = theme::anim_bool(ui.ctx(), resp.id.with("on"), tick == Tick::On, 0.15);
            let b = egui::Rect::from_center_size(pos2(rect.right() - 22.0, rect.center().y), vec2(20.0, 20.0));
            // Faint while YouTube Music is asked which have the song.
            let a = if tick == Tick::Unknown { 0.4 } else { 1.0 };
            let edge = theme::with_alpha(theme::text_dim(), a * (1.0 - on));
            ui.painter().rect_stroke(b, 6.0, egui::Stroke::new(1.5, edge), egui::StrokeKind::Inside);
            if on > 0.0 {
                ui.painter().rect_filled(b, 6.0, theme::with_alpha(theme::text(), on));
                widgets::icon_at(ui, b.center(), theme::icon::CHECK, 14.0, theme::with_alpha(theme::on_text(), on));
            }
            b.left() - 12.0
        }
        None => rect.right() - 10.0,
    };
    widgets::text_at(ui, pos2(x, rect.center().y - 9.0), label, theme::semibold(14.0), theme::text(), right - x);
    resp.clicked()
}

/// A question like "Delete playlist?" as a modal card, its answer in red: Some(true)
/// yes, Some(false) cancel, None still open. `name` is the button's, for screen readers.
fn confirm(ctx: &egui::Context, heading: &str, body: &str, label: &str, name: &str) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::unique("confirm-delete")).frame(notes::surface()).backdrop_color(theme::shade(0.55)).show(ctx, |ui| {
        glass::framed(ui, egui::Margin { left: 26, right: 26, top: 24, bottom: 22 }, &glass::Material::dialog(glass::ambient(ctx)), |ui| {
            ui.set_width(400.0_f32.min(ctx.content_rect().width() - 48.0));
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.label(egui::RichText::new(heading).font(theme::bold(22.0)).color(theme::text()));
            ui.add_space(10.0);
            ui.add(egui::Label::new(egui::RichText::new(body).font(theme::regular(14.0)).color(theme::text_dim())).wrap().selectable(true));
            ui.add_space(22.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                // Destructive action in red, white text.
                let g = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(14.0), Color32::WHITE);
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(g.size().x + 40.0, 38.0), egui::Sense::click());
                let resp = widgets::named(resp, name).on_hover_cursor(egui::CursorIcon::PointingHand);
                let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
                ui.painter().rect_filled(rect, 19.0, theme::lerp_color(Color32::from_rgb(214, 40, 57), Color32::from_rgb(236, 56, 72), h));
                ui.painter().galley(rect.center() - g.size() / 2.0, g, Color32::WHITE);
                if resp.clicked() {
                    answer = Some(true);
                }
                if widgets::pill(ui, tr!("ui-cancel"), None, false).clicked() {
                    answer = Some(false);
                }
            });
        });
    });
    if answer.is_none() && (modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
        answer = Some(false);
    }
    answer
}

/// The artist page's About, opened from the card on the banner: the channel's picture,
/// its name and how many listen, and the full description the card only previews.
/// True once it's closed.
fn artist_about(ctx: &egui::Context, name: &str, description: &str, avatar: Option<&str>, subscribers: Option<u64>) -> bool {
    let mut closed = false;
    let modal = egui::Modal::new(egui::Id::unique("artist-about")).frame(notes::surface()).backdrop_color(theme::shade(0.55)).show(ctx, |ui| {
        glass::framed(ui, egui::Margin { left: 26, right: 26, top: 24, bottom: 22 }, &glass::Material::dialog(glass::ambient(ctx)), |ui| {
            ui.set_width(520.0_f32.min(ctx.content_rect().width() - 48.0));
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(56.0), egui::Sense::hover());
            match avatar {
                Some(url) => widgets::paint_remote(ui, url, r, 28.0, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE),
                None => {
                    ui.painter().circle_filled(r.center(), 28.0, theme::glass(0.12));
                    widgets::icon_at(ui, r.center(), theme::icon::CIRCLE_USER, 26.0, theme::text_dim());
                }
            }
            ui.add_space(14.0);
            ui.label(egui::RichText::new(name).font(theme::bold(22.0)).color(theme::text()));
            if let Some(s) = subscribers {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(tr!("status-subscribers", count = s, shown = crate::i18n::count(s))).font(theme::regular(13.0)).color(theme::text_dim()));
            }
            ui.add_space(16.0);
            egui::ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
                // Wikipedia's credit is a line of its own under the text, with its links.
                let (body, credit) = widgets::split_credit(description);
                let g = widgets::galley_wrapped(ui, body, theme::regular(14.0), theme::text_dim(), ui.available_width(), usize::MAX);
                ui.label(g);
                widgets::credit_line(ui, &credit);
            });
        });
    });
    if modal.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        closed = true;
    }
    closed
}

/// An album's cover opened from its page: the cover over a graying of the page behind.
pub(super) struct AlbumCover {
    thumbs: Vec<crate::model::Thumb>,
    /// When the page behind was asked for, and when the preview first showed.
    asked_at: Option<f64>,
    opened_at: Option<f64>,
    closing_at: Option<f64>,
    /// Set once the page behind is taken, which is a frame after it's asked for.
    taken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    backdrop: Backdrop,
}

/// The page behind the preview, in gray.
enum Backdrop {
    /// On its way, made gray off the UI thread.
    Coming(std::sync::mpsc::Receiver<egui::ColorImage>),
    /// Shown, fading in from `since`, at the window's size then (in pixels).
    Shown { texture: egui::TextureHandle, since: f64, size: [usize; 2] },
    /// None to show: it didn't come, it would have the preview in it, or the window changed
    /// size since. The live page is dimmed instead.
    Live,
}

impl AlbumCover {
    pub(super) fn new(thumbs: Vec<crate::model::Thumb>) -> Self {
        Self { thumbs, asked_at: None, opened_at: None, closing_at: None, taken: Default::default(), backdrop: Backdrop::Live }
    }

    /// Draws the preview; true once it's closed.
    fn show(&mut self, ctx: &egui::Context) -> bool {
        use std::sync::atomic::Ordering;
        let now = ctx.input(|i| i.time);
        let Some(asked_at) = self.asked_at else {
            let (send, image) = std::sync::mpsc::channel();
            let (wake, taken) = (ctx.clone(), self.taken.clone());
            // The page as drawn, album art and all. The integration takes it while painting
            // the next frame, so until then the preview isn't drawn, or it would be in it.
            ctx.request_screenshot(move |frame| {
                taken.store(true, Ordering::Relaxed);
                std::thread::spawn(move || {
                    let mut gray = std::sync::Arc::unwrap_or_clone(frame);
                    for pixel in &mut gray.pixels {
                        let [r, g, b, _] = pixel.to_srgba_unmultiplied();
                        let luma = (54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b)) / 256;
                        *pixel = Color32::from_gray(luma as u8);
                    }
                    if send.send(gray).is_ok() {
                        wake.request_repaint();
                    }
                });
            });
            self.asked_at = Some(now);
            self.backdrop = Backdrop::Coming(image);
            return false;
        };
        let opened_at = match self.opened_at {
            Some(at) => at,
            // A frame or two; past a tenth of a second the preview opens over the live page.
            None if !self.taken.load(Ordering::Relaxed) && now - asked_at < 0.1 => {
                ctx.request_repaint();
                return ctx.input(|i| i.key_pressed(egui::Key::Escape));
            }
            None => {
                if !self.taken.load(Ordering::Relaxed) {
                    self.backdrop = Backdrop::Live;
                }
                *self.opened_at.insert(now)
            }
        };
        if let Backdrop::Coming(image) = &self.backdrop {
            match image.try_recv() {
                Ok(image) => {
                    let size = image.size;
                    let texture = ctx.load_texture("album-cover-backdrop", image, egui::TextureOptions::LINEAR);
                    self.backdrop = Backdrop::Shown { texture, since: now, size };
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.backdrop = Backdrop::Live,
            }
        }
        // Stretched to a resized window it would no longer line up with the page.
        if let Backdrop::Shown { size, .. } = &self.backdrop {
            let window = (ctx.viewport_rect().size() * ctx.pixels_per_point()).round();
            if (window.x - size[0] as f32).abs() > 1.0 || (window.y - size[1] as f32).abs() > 1.0 {
                self.backdrop = Backdrop::Live;
            }
        }
        let backdrop = match &self.backdrop {
            Backdrop::Shown { texture, since, .. } => {
                let seen = if theme::speed() <= 0.0 { 1.0 } else { theme::ease_out(((now - since) / (0.2 * theme::speed() as f64)) as f32) };
                if seen < 1.0 {
                    ctx.request_repaint();
                }
                Some((texture, seen))
            }
            Backdrop::Coming(_) | Backdrop::Live => None,
        };
        draw_album_cover(ctx, &self.thumbs, now, opened_at, &mut self.closing_at, backdrop)
    }
}

/// `background`: the gray page behind, and how far it has faded in over the live one.
fn draw_album_cover(ctx: &egui::Context, thumbs: &[crate::model::Thumb], now: f64, opened_at: f64, closing_at: &mut Option<f64>, background: Option<(&egui::TextureHandle, f32)>) -> bool {
    use egui::{Rect, Sense, Vec2, vec2};

    let id = egui::Id::unique("album-cover-preview");
    let screen = ctx.content_rect();
    let side = (screen.width() - 72.0).min(screen.height() - 108.0).clamp(32.0, 800.0);
    let animations = theme::speed() > 0.0;
    let elapsed = now - opened_at;
    let progress = if animations { theme::ease_out((elapsed / (0.32 * theme::speed() as f64)) as f32) } else { 1.0 };
    let backdrop_in = if animations {
        theme::ease_in_out(((closing_at.unwrap_or(now) - opened_at) / (0.48 * theme::speed() as f64)) as f32)
    } else {
        1.0
    };
    let backdrop_out = closing_at.map_or(0.0, |closed| theme::ease_in_out(((now - closed) / (0.28 * theme::speed() as f64)) as f32));
    if closing_at.is_some() && (!animations || backdrop_out >= 1.0) {
        return true;
    }
    if closing_at.is_some() || progress < 1.0 || backdrop_in < 1.0 {
        ctx.request_repaint();
    }
    let backdrop_opacity = backdrop_in * (1.0 - backdrop_out);
    let modal = egui::Modal::new(id)
        .frame(egui::Frame::NONE)
        .backdrop_color(Color32::from_black_alpha((60.0 * backdrop_opacity * (1.0 - background.map_or(0.0, |(_, seen)| seen))) as u8))
        .show(ctx, |ui| {
            if let Some((texture, seen)) = background {
                ctx.layer_painter(ui.layer_id()).with_clip_rect(screen).image(
                    texture.id(),
                    ctx.viewport_rect(),
                    Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                    Color32::from_gray(205).gamma_multiply(backdrop_opacity * seen),
                );
            }
            if closing_at.is_some() {
                return false;
            }
            ui.set_opacity(progress);
            ui.set_width(side);
            let (slot, hover) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
            let art = Rect::from_center_size(slot.center(), slot.size() * egui::lerp(0.68..=1.0, progress));
            let pointer = hover.hover_pos().filter(|pos| art.contains(*pos));
            let normal = pointer.map_or(Vec2::ZERO, |pos| (pos - art.center()) / (side * 0.5));
            let tilt = if !animations {
                Vec2::ZERO
            } else {
                vec2(
                    ctx.animate_value_with_time(id.with("tilt-x"), normal.x, 0.14 * theme::speed()),
                    ctx.animate_value_with_time(id.with("tilt-y"), normal.y, 0.14 * theme::speed()),
                ) * progress * 0.16
            };
            // Rounded like the album page's cover, scaled up with it.
            let radius = (theme::card_radius() + 2.0) * art.width() / 232.0;
            widgets::paint_preview_cover(ui, art, thumbs, side, radius, tilt);
            ui.add_space(14.0);
            ui.vertical_centered(|ui| widgets::chip(ui, tr!("ui-close"), true).clicked()).inner
        });
    if closing_at.is_none() && (modal.inner || modal.should_close()) {
        if !animations {
            return true;
        }
        *closing_at = Some(now);
        ctx.request_repaint();
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{Dialog, DoneAdds, Membership, Tick, Ticks, Track, forget_account};

    fn songs(ids: &[&str]) -> Vec<Track> {
        ids.iter().map(|id| Track { id: (*id).to_owned(), ..Default::default() }).collect()
    }

    fn question(playlist: &str) -> Dialog {
        Dialog::ConfirmAddDuplicates { playlist_id: playlist.into(), playlist_title: playlist.into(), tracks: songs(&["a", "b"]), duplicates: Vec::new() }
    }

    fn asked_about(dialog: Option<Dialog>) -> Option<String> {
        match dialog {
            Some(Dialog::ConfirmAddDuplicates { playlist_id, .. }) => Some(playlist_id),
            _ => None,
        }
    }

    #[test]
    fn only_dones_own_adds_go_without_their_toast() {
        let mut adds = DoneAdds::default();
        let picked = songs(&["a", "b"]);
        let ids: Vec<String> = picked.iter().map(|t| t.id.clone()).collect();
        adds.sent("PL1", &picked);
        adds.sent("PL2", &picked);
        // Another add to the same playlist, answered first, isn't Done's.
        assert!(!adds.answered("PL1", &["c".to_owned()]));
        assert!(adds.answered("PL1", &ids));
        assert!(!adds.answered("PL1", &ids));
        assert!(adds.answered("PL2", &ids));
    }

    #[test]
    fn done_asks_about_duplicates_in_every_playlist_in_turn() {
        // Done added the same songs to three playlists; each already had some of them. The
        // first question shows, and the others wait for it.
        let mut adds = DoneAdds::default();
        adds.ask_later(question("PL2"));
        adds.ask_later(question("PL3"));
        assert_eq!(asked_about(adds.next_question()).as_deref(), Some("PL2"));
        assert_eq!(asked_about(adds.next_question()).as_deref(), Some("PL3"));
        assert!(adds.next_question().is_none());
    }

    #[test]
    fn switching_accounts_forgets_picks_and_questions() {
        for open in [
            Dialog::PickPlaylist { tracks: songs(&["a"]), query: String::new(), ticks: Ticks::new(Membership::AddOnly) },
            question("PL1"),
        ] {
            let mut dialog = Some(open);
            let mut adds = DoneAdds::default();
            adds.sent("PL1", &songs(&["a"]));
            adds.ask_later(question("PL2"));
            forget_account(&mut dialog, &mut adds);
            assert!(dialog.is_none());
            assert!(!adds.answered("PL1", &["a".to_owned()]));
            assert!(adds.next_question().is_none());
        }
        // A dialog not about its playlists stays.
        let mut dialog = Some(Dialog::ConfirmClearCache);
        forget_account(&mut dialog, &mut DoneAdds::default());
        assert!(dialog.is_some());
    }

    #[test]
    fn ticks_diff_tracks_added_and_removed_when_known() {
        let mut ticks = Ticks::new(Membership::Asking);
        ticks.answered(Some(HashSet::from(["PL1".into(), "PL2".into()])), &HashSet::new());
        assert_eq!(ticks.diff(), (vec![], vec![]));

        // Untick PL1, tick PL3, and toggle PL4 on then back off.
        ticks.toggle("PL1");
        ticks.toggle("PL3");
        ticks.toggle("PL4");
        ticks.toggle("PL4");
        assert_eq!(ticks.diff(), (vec!["PL3".to_owned()], vec!["PL1".to_owned()]));

        // Re-ticking PL1 cancels its removal.
        ticks.toggle("PL1");
        assert_eq!(ticks.diff(), (vec!["PL3".to_owned()], vec![]));
    }

    #[test]
    fn ticks_add_only_allows_unticking_before_done() {
        let mut ticks = Ticks::new(Membership::AddOnly);
        assert_eq!(ticks.tick("PL1"), Tick::Off);
        ticks.toggle("PL1");
        ticks.toggle("PL2");
        assert_eq!(ticks.tick("PL1"), Tick::On);
        ticks.toggle("PL1");
        assert_eq!(ticks.tick("PL1"), Tick::Off);
        assert_eq!(ticks.diff(), (vec!["PL2".to_owned()], vec![]));
    }

    #[test]
    fn ticks_asking_preserves_early_clicks_after_answer() {
        let mut ticks = Ticks::new(Membership::Asking);
        assert_eq!(ticks.tick("PL1"), Tick::Unknown);
        // Click PL1 (already on YouTube) and PL2 (new) before the answer arrives.
        ticks.toggle("PL1");
        ticks.toggle("PL2");
        ticks.held = true;
        ticks.answered(Some(HashSet::from(["PL1".into(), "PL3".into()])), &HashSet::new());
        // A press held across the answer doesn't untick PL3.
        ticks.toggle("PL3");
        assert_eq!(ticks.tick("PL3"), Tick::On);
        ticks.held = false;
        assert_eq!(ticks.diff(), (vec!["PL2".to_owned()], vec![]));
    }
}

/// Whether the lyrics search stays open: not once another song plays, its body is done
/// (a result picked, Cancel) or the window was closed, whichever the others say.
fn lyrics_search_stays(song_changed: bool, body_done: bool, closed: bool) -> bool {
    !(song_changed || body_done || closed)
}

/// One manual-search lyrics result card: provider, sync badge, line count, and a short preview.
fn lyrics_result_row(ui: &mut Ui, idx: usize, lyrics: &crate::lyrics::Lyrics) -> bool {
    use egui::{Sense, pos2, vec2};
    let preview: Vec<&str> = lyrics
        .lines
        .iter()
        .filter(|l| !l.instrumental && !l.text.trim().is_empty())
        .take(2)
        .map(|l| l.text.trim())
        .collect();
    let count = lyrics.lines.iter().filter(|l| !l.instrumental && !l.text.trim().is_empty()).count();
    let h = if preview.is_empty() { 40.0 } else if preview.len() == 1 { 56.0 } else { 72.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let resp = widgets::named(resp, lyrics.provider.name()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = theme::anim_bool(ui.ctx(), ui.scope_id().with(("lyrics-res", idx)), resp.hovered(), 0.12);
    ui.painter().rect_filled(rect, theme::corner(10.0), theme::glass(0.05 + 0.06 * hover));
    let pad = 12.0;
    let top_y = rect.top() + 18.0;
    let name_g = widgets::galley(ui, lyrics.provider.name(), theme::semibold(13.5), theme::text(), rect.width() * 0.55);
    let name_w = name_g.size().x;
    ui.painter().galley(pos2(rect.left() + pad, top_y - name_g.size().y / 2.0), name_g, theme::text());
    let sync = lyrics.provider.sync();
    let dot_x = rect.left() + pad + name_w + 10.0;
    ui.painter().circle_filled(pos2(dot_x, top_y), 3.0, super::nowplaying::sync_color(sync));
    let meta = format!("{} · {}", super::nowplaying::sync_label(sync), crate::tr!("dialog-lyrics-lines", count = count));
    let meta_x = dot_x + 8.0;
    let meta_w = (rect.right() - pad - meta_x).max(0.0);
    let meta_g = widgets::galley(ui, &meta, theme::regular(12.0), theme::text_dim(), meta_w);
    ui.painter().galley(pos2(meta_x, top_y - meta_g.size().y / 2.0), meta_g, theme::text_dim());
    let text_w = (rect.width() - pad * 2.0).max(0.0);
    for (i, line) in preview.iter().enumerate() {
        let g = widgets::galley(ui, line, theme::regular(12.5), theme::text_faint(), text_w);
        ui.painter().galley(pos2(rect.left() + pad, rect.top() + 32.0 + i as f32 * 16.0), g, theme::text_faint());
    }
    resp.clicked()
}

#[cfg(test)]
mod manual_lyrics_tests {
    use super::{IMPORT_LIMIT, lyrics_search_stays, read_import_file};

    /// Another song playing closes the lyrics search, even when its body (drawn or not)
    /// has nothing to say.
    #[test]
    fn a_song_change_closes_the_lyrics_search() {
        assert!(lyrics_search_stays(false, false, false));
        assert!(!lyrics_search_stays(true, false, false));
        assert!(!lyrics_search_stays(false, true, false));
        assert!(!lyrics_search_stays(false, false, true));
    }

    fn temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("bitchord-import-{name}"));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn import_reads_utf8_and_utf16_and_says_what_it_cannot_read() {
        let utf8 = temp("utf8.lrc", "[00:01.00]Xin chào\n[00:05.00]Thế giới\n".as_bytes());
        assert_eq!(read_import_file(&utf8).unwrap(), "[00:01.00]Xin chào\n[00:05.00]Thế giới\n");

        // A UTF-8 BOM is stripped, not left on the first line.
        let bom = temp("bom.lrc", b"\xEF\xBB\xBF[00:01.00]one\n");
        assert_eq!(read_import_file(&bom).unwrap(), "[00:01.00]one\n");

        // UTF-16, both byte orders, by its BOM.
        let mut le = vec![0xFF, 0xFE];
        le.extend("[00:01.00]một\n".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(read_import_file(&temp("le.lrc", &le)).unwrap(), "[00:01.00]một\n");
        let mut be = vec![0xFE, 0xFF];
        be.extend("[00:01.00]một\n".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(read_import_file(&temp("be.lrc", &be)).unwrap(), "[00:01.00]một\n");

        // Something that isn't text at all says so, instead of a raw UTF-8 error.
        let bad = temp("bad.lrc", &[0xFF, 0x00, 0xC3, 0x28]);
        assert_eq!(read_import_file(&bad).unwrap_err(), crate::tr!("dialog-lyrics-import-not-utf8"));

        // UTF-16 that isn't whole (an odd byte over, or half a surrogate pair) says so too,
        // instead of reading as replacement characters.
        let mut odd = le.clone();
        odd.push(b'a');
        assert_eq!(read_import_file(&temp("odd.lrc", &odd)).unwrap_err(), crate::tr!("dialog-lyrics-import-not-utf8"));
        let lone = [0xFF, 0xFE, 0x00, 0xD8, b'a', 0x00];
        assert_eq!(read_import_file(&temp("lone.lrc", &lone)).unwrap_err(), crate::tr!("dialog-lyrics-import-not-utf8"));

        // A file past the limit is refused, and one right at it is read.
        let big = temp("big.lrc", &vec![b'a'; IMPORT_LIMIT as usize + 1]);
        assert!(read_import_file(&big).unwrap_err().contains("2 MB"));
        let full = temp("full.lrc", &vec![b'a'; IMPORT_LIMIT as usize]);
        assert_eq!(read_import_file(&full).unwrap().len(), IMPORT_LIMIT as usize);

        // Parsed with the file: one with no usable lines says so.
        let blank = temp("blank.lrc", b" \n\t\n");
        assert_eq!(super::import_lyrics(&blank, 60_000).unwrap_err(), crate::tr!("dialog-lyrics-import-empty"));
        assert_eq!(super::import_lyrics(&utf8, 60_000).unwrap().lines.len(), 2);

        for p in [utf8, bom, bad, big, full, blank, temp("odd.lrc", b""), temp("lone.lrc", b"")] {
            let _ = std::fs::remove_file(p);
        }
    }
}
