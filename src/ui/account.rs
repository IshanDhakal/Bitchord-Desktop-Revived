//! The Google and Spotify sign-in windows, uploading songs to the account, and the
//! local music files picked (or dropped) for the Library's Uploads page.

use std::sync::atomic::Ordering;

use crate::backend::Req;

use super::App;

impl App {
    /// Open the system file picker for songs to upload; it runs on its own thread.
    pub(super) fn pick_uploads(&self, ctx: &egui::Context) {
        let (slot, ctx) = (self.picked_uploads.clone(), ctx.clone());
        std::thread::spawn(move || {
            let files = super::picking(|| rfd::FileDialog::new().set_title(tr!("nav-upload-music")).add_filter(tr!("ui-audio-quality"), UPLOAD_EXTS).pick_files());
            if let Some(files) = files {
                *slot.lock().unwrap() = Some(files);
                ctx.request_repaint();
            }
        });
    }

    /// Pick and convert a picture off the UI thread. Each pick has its own receiver
    /// so the dialog can discard a result it no longer wants.
    pub(super) fn pick_cover(ctx: &egui::Context) -> crossbeam_channel::Receiver<anyhow::Result<Vec<u8>>> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let file = super::picking(|| rfd::FileDialog::new().set_title(tr!("dialog-change-picture")).add_filter("Images", &["jpg", "jpeg", "png", "webp"]).pick_file());
            if let Some(file) = file {
                let result = std::fs::read(file).map_err(Into::into).and_then(|b| crate::art::playlist_cover(&b));
                let _ = tx.send(result);
            }
            // Close the channel before repainting so the dialog also sees cancellation.
            drop(tx);
            ctx.request_repaint();
        });
        rx
    }

    pub(super) fn upload_files(&mut self, files: Vec<std::path::PathBuf>) {
        let (ok, skipped): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| {
            f.extension().and_then(|e| e.to_str()).is_some_and(|e| UPLOAD_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        });
        if !self.logged_in {
            self.toast(tr!("status-sign-in-upload"));
        } else if ok.is_empty() {
            if !skipped.is_empty() {
                self.toast(tr!("status-upload-formats"));
            }
        } else {
            self.toast(if ok.len() == 1 { "Uploading 1 song…".to_owned() } else { format!("Uploading {} songs…", ok.len()) });
            self.backend.request(Req::Upload(ok));
        }
    }

    /// Open the system file picker for local music. The files are read in (their tags
    /// and lengths) on the picker's own thread, so a big pick never holds a frame.
    pub(super) fn pick_local(&self, ctx: &egui::Context) {
        let (ctx, added) = (ctx.clone(), self.local_added.clone());
        std::thread::spawn(move || {
            if let Some(files) = super::picking(|| rfd::FileDialog::new().set_title("Add local music").add_filter(tr!("ui-audio-quality"), LOCAL_EXTS).pick_files()) {
                *added.lock().unwrap() = Some(crate::local::add(files));
                ctx.request_repaint();
            }
        });
    }

    /// The same for a whole folder: every audio file right in it (a folder a level deep
    /// says "this album"; walking a whole disk is what the file manager is for).
    pub(super) fn pick_local_folder(&self, ctx: &egui::Context) {
        let (ctx, added) = (ctx.clone(), self.local_added.clone());
        std::thread::spawn(move || {
            if let Some(dir) = super::picking(|| rfd::FileDialog::new().set_title("Add a folder of music").pick_folder()) {
                // `local::add` skips what isn't audio, so the folder is handed over as is.
                let files = std::fs::read_dir(&dir).map(|d| d.filter_map(|e| e.ok().and_then(|e| e.path().is_file().then_some(e.path()))).collect()).unwrap_or_default();
                *added.lock().unwrap() = Some(crate::local::add(files));
                ctx.request_repaint();
            }
        });
    }

    /// Files dropped on the window: local music, read in on their own thread. They play
    /// from where they are — which is what dropping them in asks for, and what keeps a
    /// FLAC a FLAC rather than a YouTube Music upload of one.
    pub(super) fn add_local(&self, ctx: &egui::Context, files: Vec<std::path::PathBuf>) {
        let (ctx, added) = (ctx.clone(), self.local_added.clone());
        std::thread::spawn(move || {
            *added.lock().unwrap() = Some(crate::local::add(files));
            ctx.request_repaint();
        });
    }

    /// The local-add toast, set by whichever thread finished reading files in.
    pub(super) fn take_local_added(&self) -> Option<usize> {
        self.local_added.lock().unwrap().take()
    }

    pub(super) fn start_spotify_sign_in(&self, ctx: &egui::Context) {
        let xfer = self.transfer.clone();
        if xfer.signing_in.swap(true, Ordering::Relaxed) {
            return;
        }
        let (backend, ctx) = (self.backend.clone(), ctx.clone());
        crate::login::spawn(crate::login::Site::Spotify, xfer.spotify_profile(), move |outcome| {
            match outcome {
                crate::login::Outcome::Cookie(c) => xfer.set_cookie(Some(c), &backend),
                // A token is the Discord window's outcome; this one never returns one.
                crate::login::Outcome::Token(_) => {}
                crate::login::Outcome::Cancelled => {}
                crate::login::Outcome::Failed(e) => backend.report_error(format!("Spotify sign-in window failed: {e}")),
            }
            xfer.signing_in.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    pub(super) fn start_sign_in(&self, ctx: &egui::Context) {
        if self.signing_in.swap(true, Ordering::Relaxed) {
            return;
        }
        let (backend, busy, ctx) = (self.backend.clone(), self.signing_in.clone(), ctx.clone());
        crate::login::spawn(crate::login::Site::Google, self.backend.login_profile(), move |outcome| {
            match outcome {
                crate::login::Outcome::Cookie(c) => backend.request(Req::SetCookie(c)),
                // A token is the Discord window's outcome; this one never returns one.
                crate::login::Outcome::Token(_) => {}
                crate::login::Outcome::Cancelled => {}
                crate::login::Outcome::Failed(e) => backend.report_error(format!("Sign-in window failed: {e}")),
            }
            busy.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }
}

/// File types YouTube Music accepts for upload.
const UPLOAD_EXTS: &[&str] = &["mp3", "m4a", "flac", "ogg", "wma"];

/// What local music plays (see [`crate::local`]): the audio rodio opens, which is one
/// list shorter than YouTube Music's — nothing here decodes WMA.
const LOCAL_EXTS: &[&str] = &["mp3", "m4a", "mp4", "m4b", "aac", "flac", "ogg", "oga", "wav", "webm", "mka", "mkv"];

/// Expandable "Sign in with cookies" input shared by Google account settings and
/// Spotify transfer settings. Returns `true` when the user submits a non-empty value.
pub(super) fn cookie_paste_box(
    ui: &mut egui::Ui,
    text: &mut String,
    instructions: &str,
    hint: &str,
    url: &str,
    busy: bool,
) -> bool {
    use egui::{RichText, Sense, vec2};

    ui.label(RichText::new(instructions).font(crate::theme::regular(12.5)).color(crate::theme::text_dim()));
    ui.add_space(8.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
    ui.painter().rect_filled(rect, crate::theme::corner(10.0), crate::theme::glass(0.08));
    let inner = rect.shrink2(vec2(12.0, 4.0));
    let edit = ui.put(
        inner,
        egui::TextEdit::singleline(text)
            .password(true)
            .hint_text(RichText::new(hint).color(crate::theme::text_faint()))
            .font(crate::theme::regular(13.5))
            .frame(egui::Frame::NONE)
            .align(egui::Align2::LEFT_CENTER)
            .desired_width(inner.width()),
    );
    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let can_submit = !busy && !text.trim().is_empty();
    ui.add_space(8.0);
    let mut submit = false;
    ui.horizontal(|ui| {
        if super::widgets::pill(ui, crate::tr!("settings-open-in-browser"), Some(crate::theme::icon::LINK), false).clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
        ui.add_space(8.0);
        if ui.add_enabled_ui(can_submit, |ui| super::widgets::pill(ui, crate::tr!("settings-sign-in"), None, true)).inner.clicked() {
            submit = true;
        }
    });
    submit || (enter && can_submit)
}

/// The Cookie header as pasted from browser DevTools, without an optional `Cookie:` prefix
/// or outer quotes. Cookies hold no spaces, and the one-line paste box turns line breaks
/// into spaces, so a header copied over several lines is put back together at each space:
/// with `; ` where a new cookie (`name=…`) starts, and as is where it broke inside one.
pub(super) fn normalize_cookie_header(raw: &str) -> String {
    let mut header = unquote(raw.trim());
    if let Some((name, rest)) = header.split_once(':')
        && name.trim().eq_ignore_ascii_case("cookie")
    {
        header = unquote(rest.trim());
    }
    let mut out = String::new();
    for part in header.split(char::is_whitespace).filter(|p| !p.is_empty()) {
        let new_cookie = part.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        });
        if new_cookie && !out.is_empty() && !out.ends_with(';') {
            out.push(';');
        }
        if out.ends_with(';') {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

/// `s` without a pair of outer quotes (a lone quote stays).
fn unquote(s: &str) -> &str {
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).map_or(s, str::trim)
}

/// Whether a Google cookie header is made of real `name=value` pairs.
pub(super) fn valid_google_cookie_header(header: &str) -> bool {
    let mut any = false;
    for part in header.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((name, _value)) = part.split_once('=') else { return false };
        if name.trim().is_empty() {
            return false;
        }
        any = true;
    }
    any
}

/// Accept either a raw `sp_dc` value or a `sp_dc=...` / full `Cookie:` header snippet.
pub(super) fn normalize_spotify_sp_dc(raw: &str) -> String {
    let header = normalize_cookie_header(raw);
    if let Some(val) = header
        .split(';')
        .find_map(|part| part.trim().strip_prefix("sp_dc="))
    {
        return val.trim().to_owned();
    }
    header
}

#[cfg(test)]
mod tests {
    use super::{normalize_cookie_header, normalize_spotify_sp_dc, valid_google_cookie_header};

    #[test]
    fn cookie_header_strips_optional_header_prefix() {
        assert_eq!(normalize_cookie_header("  SAPISID=abc; SID=xyz  "), "SAPISID=abc; SID=xyz");
        assert_eq!(normalize_cookie_header("Cookie: SAPISID=abc; SID=xyz"), "SAPISID=abc; SID=xyz");
        assert_eq!(normalize_cookie_header("cookie:  SAPISID=abc "), "SAPISID=abc");
    }

    #[test]
    fn cookie_header_pasted_over_several_lines_is_joined() {
        assert_eq!(normalize_cookie_header("SAPISID=abc\nSID=def"), "SAPISID=abc; SID=def");
        // As the one-line paste box hands it over: line breaks turned into spaces.
        assert_eq!(normalize_cookie_header("SAPISID=abc SID=def"), "SAPISID=abc; SID=def");
        assert_eq!(normalize_cookie_header("SAPISID=ab cd;  SID=def ; X=1"), "SAPISID=abcd; SID=def; X=1");
        assert_eq!(normalize_cookie_header("SAPISID=abc;\r\nSID=def;\n__Secure-1PAPISID=ghi"), "SAPISID=abc; SID=def; __Secure-1PAPISID=ghi");
        assert_eq!(normalize_cookie_header("Cookie:\n  SAPISID=abc\n\n  SID=def\n"), "SAPISID=abc; SID=def");
        // A line break inside a value or before a `;` joins as is.
        assert_eq!(normalize_cookie_header("SAPISID=ab\ncd; SID=def"), "SAPISID=abcd; SID=def");
        assert_eq!(normalize_cookie_header("SAPISID=abc\n; SID=def"), "SAPISID=abc; SID=def");
    }

    #[test]
    fn cookie_header_drops_only_a_pair_of_outer_quotes() {
        assert_eq!(normalize_cookie_header("\"SAPISID=abc; SID=def\""), "SAPISID=abc; SID=def");
        assert_eq!(normalize_cookie_header("Cookie: \"SAPISID=abc\""), "SAPISID=abc");
        assert_eq!(normalize_cookie_header("SAPISID=abc; X=\"q\""), "SAPISID=abc; X=\"q\"");
        assert_eq!(normalize_cookie_header("X=\"q"), "X=\"q");
    }

    #[test]
    fn google_cookie_header_requires_name_value_pairs() {
        assert!(valid_google_cookie_header("SAPISID=abc; SID=xyz"));
        assert!(valid_google_cookie_header("SAPISID=auth; SID=session; optional="));
        assert!(!valid_google_cookie_header("rawsecretvaluewithoutanequals"));
        assert!(!valid_google_cookie_header("SAPISID=abc; broken"));
        assert!(!valid_google_cookie_header("=value"));
    }

    #[test]
    fn spotify_sp_dc_accepts_raw_value_or_cookie_header() {
        assert_eq!(normalize_spotify_sp_dc("  aqc123  "), "aqc123");
        assert_eq!(normalize_spotify_sp_dc("sp_dc=aqc123"), "aqc123");
        assert_eq!(normalize_spotify_sp_dc("Cookie: sp_t=foo; sp_dc=aqc123; sp_landing=bar"), "aqc123");
    }
}
