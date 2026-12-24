//! Settings › Advanced › Export settings and Import settings: the listener's preferences
//! in a file of their own, e.g. to take to another computer. Only the preferences listed
//! here go in or come back: never the sign-in, account, cookies, tokens or anything
//! else from the vault, and not what belongs to this computer (the window's place, the
//! audio device, the downloads folder, opening at sign-in).

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use super::App;

/// What a settings file says it is.
const APP: &str = "bitchord settings";
const VERSION: u32 = 1;
/// No file of preferences comes close; a bigger one isn't read.
pub const MAX_BYTES: u64 = 1 << 20;

/// The preferences a settings file holds, by their key in the app's saved settings.
pub const KEYS: &[&str] = &[
    // Playback
    "autoplay", "double_click_to_play", "resume_on_open", "normalize", "log_volume", "volume_step", "skip_silence",
    "high_quality", "backup_stream", "local_network", "play_songs", "show_video", "video_quality",
    "video_fill", "ambient_light", "animated_covers", "sponsorblock", "time_left", "lock_volume",
    "disable_direct_stream", "show_nerd_stats", "eq", "eq_gains", "eq_no_clip", "tempo", "keep_pitch",
    "reverb_room",
    // Sources (the fork's own)
    "jiosaavn", "jiosaavn_quality", "addons_on", "youtube_on", "source_priority", "prefer_atmos",
    "hires_source", "hires_disabled", "signature_api",
    // Content
    "hide_search_videos", "home_videos", "home_video_widescreen", "hide_explicit", "playlist_suggestions", "podcasts", "comments", "restricted_mode", "hidden_home_sections", "hidden_tracks",
    "language",
    // Likes and dislikes
    "ratings_player_button", "ratings_list_icons", "ratings_confirm_unlike", "ratings_unlike_notices",
    "ratings_unlike_hold_ms",
    // Storage
    "audio_cache", "audio_cache_gb", "download_format",
    // Look
    "appearance", "theme", "font", "accent_controls", "dynamic_colours", "dynamic_playing", "anim_bg",
    "reactive_bg", "disable_blur", "sidebar_collapsed", "artist_column", "reduce_motion",
    "rubber_band", "cover_fx", "np_art", "np_bg", "np_vol_dial", "np_visualizer", "visual_preset",
    // Lyrics
    "show_roman", "roman_only", "show_trans", "lyrics_full_rate", "lyric_providers", "lyric_lang", "lyric_offset",
    "lyric_trim_word", "lyric_trim_line", "lyric_scale", "lyric_glow", "lyric_glow_strength",
    "lyric_fx", "lyric_light", "lyric_look", "lyric_font",
    // Window, mini player, tray
    "close_to_tray", "tray_click_plays", "song_notifications", "media_controls", "auto_mini_on_focus_loss", "mini_pinned",
    "mini_all_spaces", "mini_lyrics", "mini_translation", "mini_lyrics_autohide", "mini_swipe_to_corner", "mini_transparent_lyrics", "mini_cover_bg",
    "mini_pill_extended", "mini_cover_blur", "mini_cover_opacity", "mini_pill_opacity",
    // Updates and Discord
    "update_channel", "discord_enabled", "discord",
];

/// The preferences saved as a number. The rest are saved as 1 or 0, apart from
/// `TEXT` and the few that `fits` names.
const NUMBERS: &[&str] = &[
    "volume_step", "video_quality", "lyric_offset", "lyric_trim_word", "lyric_trim_line", "lyric_scale",
    "lyric_glow_strength", "mini_cover_blur", "mini_cover_opacity", "mini_pill_opacity", "ratings_unlike_hold_ms",
    "audio_cache_gb",
];
/// The preferences saved as a word or a short line of text.
const TEXT: &[&str] = &[
    "normalize", "reverb_room", "jiosaavn_quality", "language", "appearance", "theme", "font",
    "lyric_providers", "lyric_lang", "lyric_look", "lyric_font", "signature_api", "np_bg", "np_visualizer",
    "visual_preset", "update_channel", "download_format",
];
/// No text preference comes close to this long.
const MAX_TEXT: usize = 1000;

/// Whether `v` is the kind of value the app saves for `k`, and the kind the loader
/// that reads it back takes: an import that reports success can't fall back to
/// defaults after the restart it forces.
fn fits(k: &str, v: &str) -> bool {
    let number = |v: &str| v.parse::<f64>().is_ok_and(f64::is_finite);
    match k {
        // The equalizer's ten gains, as parse_gains reads them back.
        "eq_gains" => super::parse_gains(v).is_some(),
        // The Discord card's own shape, as Prefs::from_saved reads it.
        "discord" => crate::discord::Prefs::from_saved(v).is_some(),
        // Lists of names and of song ids, as the loaders take them.
        "hidden_home_sections" => serde_json::from_str::<Vec<String>>(v).is_ok(),
        "hidden_tracks" => serde_json::from_str::<HashSet<String>>(v).is_ok(),
        // Lists the fork writes one a line: the sources' order, the hi-res addons.
        "source_priority" | "hires_source" | "hires_disabled" => v.split('\n').all(|l| l.len() <= MAX_TEXT && !l.chars().any(char::is_control)),
        _ if NUMBERS.contains(&k) => number(v),
        _ if TEXT.contains(&k) => v.len() <= MAX_TEXT && !v.chars().any(char::is_control),
        _ => v == "1" || v == "0",
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct File {
    app: String,
    version: u32,
    settings: BTreeMap<String, String>,
}

/// The preferences `get` has, as a settings file's text.
pub fn export(get: impl Fn(&str) -> Option<String>) -> String {
    let settings = KEYS.iter().filter_map(|k| Some(((*k).to_owned(), get(k)?))).collect();
    serde_json::to_string_pretty(&File { app: APP.to_owned(), version: VERSION, settings }).unwrap_or_default()
}

/// Why a file couldn't be imported.
#[derive(Debug, PartialEq)]
pub enum Bad {
    /// Not a settings file of this app's: another file, or one damaged.
    NotSettings,
    /// From a newer version of the app.
    Newer,
    /// A settings file with none of the preferences in it.
    Empty,
    /// The file couldn't be read, or is far too big for one.
    Unreadable,
    /// A preference with a value the app wouldn't have saved, by its key.
    Value(String),
}

impl Bad {
    fn say(&self) -> String {
        match self {
            Bad::NotSettings => tr!("status-settings-not-a-settings-file").to_owned(),
            Bad::Newer => tr!("status-settings-from-newer-app").to_owned(),
            Bad::Empty => tr!("status-settings-file-empty").to_owned(),
            Bad::Unreadable => tr!("status-settings-file-unreadable").to_owned(),
            Bad::Value(key) => tr!("status-settings-bad-value", setting = key.as_str()),
        }
    }
}

/// What a picker's thread hands over.
pub enum Picked {
    /// Where to export to.
    Export(PathBuf),
    /// A file's preferences, read and checked.
    Import(Result<BTreeMap<String, String>, Bad>),
}

/// A file's preferences, read and checked: no more than a byte past `MAX_BYTES` is read.
pub fn read(path: &std::path::Path) -> Result<BTreeMap<String, String>, Bad> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path).and_then(|f| f.take(MAX_BYTES + 1).read_to_string(&mut text)).map_err(|_| Bad::Unreadable)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(Bad::Unreadable);
    }
    parse(&text)
}

impl App {
    /// Settings › Advanced › Export: where to, picked on its own thread.
    pub(super) fn pick_settings_export(&self, ctx: &egui::Context) {
        let (slot, ctx) = (self.settings_file.clone(), ctx.clone());
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().set_title(tr!("settings-export-settings-title")).set_file_name("bitchord settings.json").add_filter("JSON", &["json"]);
            if let Some(path) = super::picking(|| dialog.save_file()) {
                *slot.lock().unwrap() = Some(Picked::Export(path));
                ctx.request_repaint();
            }
        });
    }

    /// Settings › Advanced › Import: the file picked and read on its own thread.
    pub(super) fn pick_settings_import(&self, ctx: &egui::Context) {
        let (slot, ctx) = (self.settings_file.clone(), ctx.clone());
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().set_title(tr!("settings-import-settings-title")).add_filter("JSON", &["json"]);
            if let Some(path) = super::picking(|| dialog.pick_file()) {
                *slot.lock().unwrap() = Some(Picked::Import(read(&path)));
                ctx.request_repaint();
            }
        });
    }

    /// Export to, or import from, the file a picker handed over. An import that's
    /// fine is saved and the app starts again with it; anything wrong with the file
    /// changes nothing and says why.
    pub(super) fn settings_file_picked(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let Some(picked) = self.settings_file.lock().unwrap().take() else { return };
        let Some(storage) = frame.storage_mut() else { return };
        match picked {
            Picked::Export(path) => {
                // What's on screen now, not what was last saved.
                eframe::App::save(self, storage);
                let text = export(|k| storage.get_string(k));
                match std::fs::write(&path, text) {
                    Ok(()) => self.toast(tr!("status-settings-exported")),
                    Err(e) => {
                        log::warn!("settings: couldn't export: {e}");
                        self.toast(tr!("status-settings-export-failed", error = e.to_string()));
                    }
                }
            }
            Picked::Import(Err(bad)) => self.toast(bad.say()),
            Picked::Import(Ok(settings)) => {
                // The addon sources live in sources.json, which wins over the app's
                // settings once it exists: an import that changed them only here would
                // come back the old ones after the restart. The exit save writes that
                // file from the in-memory list, so the imported one is put there now,
                // split the way startup splits it.
                if let Some(hires_source) = settings.get("hires_source").map(String::as_str) {
                    let hires_sources: Vec<String> = super::dedupe_hires(hires_source.lines().map(str::trim).filter(|l| !l.is_empty()));
                    let disabled: HashSet<String> = settings.get("hires_disabled").map(String::as_str).into_iter().flat_map(|d| d.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned)).collect();
                    let hires_enabled: Vec<bool> = hires_sources.iter().map(|s| !disabled.contains(s.as_str())).collect();
                    let on: Vec<&str> = hires_sources.iter().enumerate().filter(|(i, _)| hires_enabled[*i]).map(|(_, s)| s.as_str()).collect();
                    self.backend.set_hires_source(&on.join("\n"));
                    self.hires_sources = hires_sources;
                    self.hires_enabled = hires_enabled;
                }
                for (k, v) in &settings {
                    storage.set_string(k, v.clone());
                }
                storage.flush();
                // Saving again as the app closes mustn't put the old ones back.
                self.imported = Some(settings);
                self.toast(tr!("status-settings-imported"));
                self.restart(ctx);
            }
        }
    }
}

/// The preferences a settings file's text holds. Anything else in it, such as a key
/// that isn't a preference, is left out; a preference with a value the app wouldn't
/// have saved fails the whole file.
pub fn parse(text: &str) -> Result<BTreeMap<String, String>, Bad> {
    let file: File = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| Bad::NotSettings)?;
    if file.app != APP {
        return Err(Bad::NotSettings);
    }
    if file.version > VERSION {
        return Err(Bad::Newer);
    }
    let settings: BTreeMap<String, String> = file.settings.into_iter().filter(|(k, _)| KEYS.contains(&k.as_str())).collect();
    if let Some((k, _)) = settings.iter().find(|(k, v)| !fits(k, v)) {
        return Err(Bad::Value(k.clone()));
    }
    match settings.is_empty() {
        true => Err(Bad::Empty),
        false => Ok(settings),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_holds_preferences_and_never_the_account_or_this_computers() {
        let saved: BTreeMap<&str, &str> = BTreeMap::from([
            ("theme", "midnight"),
            ("eq_gains", "1,2,3,4,5,6,7,8,9,10"),
            ("lyric_pins", "{\"song\":\"pinned\"}"),
            ("lyric_song_offsets", "{\"song\":0.5}"),
            ("mini_x11", "1"),
            ("account_cache", "{\"name\":\"Me\"}"),
            ("session", "secret"),
            ("window", "(maximized:true)"),
            ("download_dir", "D:\\Music"),
            ("output_device", "speakers"),
            ("output_mode", "exclusive"),
            ("bit_perfect", "1"),
            ("autostart", "tray"),
            ("jam_name", "Me"),
            ("jam_server", "wss://jam.example"),
            ("queue_width", "320"),
            ("lossless_songs", "{\"a\":true}"),
            ("pinned_a", "wasapi:desk-card"),
            ("pinned_a_name", "Desk Speakers"),
            ("pinned_b", "wasapi:usb-headset"),
            ("pinned_b_name", "USB Headset"),
        ]);
        let text = export(|k| saved.get(k).map(|v| (*v).to_owned()));
        for kept_out in ["account_cache", "session", "window", "download_dir", "output_device", "output_mode", "bit_perfect", "autostart", "jam_name", "jam_server", "queue_width", "lossless_songs", "secret", "Me", "lyric_pins", "pinned", "lyric_song_offsets", "mini_x11", "320", "exclusive", "desk-card", "Desk Speakers", "usb-headset", "USB Headset"] {
            assert!(!text.contains(kept_out), "{kept_out} is in the file");
        }
        let back = parse(&text).unwrap();
        assert_eq!(back, BTreeMap::from([("eq_gains".to_owned(), "1,2,3,4,5,6,7,8,9,10".to_owned()), ("theme".to_owned(), "midnight".to_owned())]));
    }

    #[test]
    fn no_key_outside_the_preferences_is_ever_imported() {
        let text = r#"{"app":"bitchord settings","version":1,"settings":{"theme":"midnight","account_cache":"x","session":"y","volume":"1.0","discord_user":"z"}}"#;
        assert_eq!(parse(text).unwrap(), BTreeMap::from([("theme".to_owned(), "midnight".to_owned())]));
        let never = [
            "account_cache", "session", "window", "egui", "download_dir", "output_device", "output_device_name", "output_mode",
            "asio_device", "asio_device_name", "bit_perfect", "autostart", "jam_name", "jam_server", "jam_user", "jam_device",
            "queue_width", "mini_x11", "volume", "repeat", "recent_searches", "list_sorts", "playlist_order", "hidden_playlists",
            "pinned_playlists", "resume_points", "playlist_left_at", "lossless_songs", "update_seen", "last_version",
            "discord_user", "discord_options", "lyric_pins", "lyric_song_offsets", "pinned_a", "pinned_a_name", "pinned_b", "pinned_b_name",
        ];
        for k in KEYS {
            assert!(!never.contains(k), "{k}");
        }
    }

    #[test]
    fn a_bad_file_is_an_error_not_a_change() {
        assert_eq!(parse(""), Err(Bad::NotSettings));
        assert_eq!(parse("not json {"), Err(Bad::NotSettings));
        assert_eq!(parse(r#"{"theme":"midnight"}"#), Err(Bad::NotSettings));
        assert_eq!(parse(r#"{"app":"other","version":1,"settings":{"theme":"x"}}"#), Err(Bad::NotSettings));
        assert_eq!(parse(r#"{"app":"bitchord settings","version":1,"settings":{"theme":1}}"#), Err(Bad::NotSettings));
        assert_eq!(parse(r#"{"app":"bitchord settings","version":1,"settings":[]}"#), Err(Bad::NotSettings));
        assert_eq!(parse(r#"{"app":"bitchord settings","version":2,"settings":{"theme":"x"}}"#), Err(Bad::Newer));
        assert_eq!(parse(r#"{"app":"bitchord settings","version":1,"settings":{"session":"x"}}"#), Err(Bad::Empty));
        // A value the app wouldn't have saved fails the file, and names the setting.
        let with = |k: &str, v: &str| {
            let settings = serde_json::json!({ "theme": "x", k: v });
            parse(&serde_json::json!({ "app": APP, "version": VERSION, "settings": settings }).to_string())
        };
        for (k, v) in [
            ("autoplay", "yes"),
            ("volume_step", "NaN"),
            ("eq_gains", "1,x,3"),
            ("eq_gains", "1,2,3"),
            ("discord", "{not json"),
            ("discord", "3"),
            ("hidden_home_sections", "[3]"),
            ("hidden_tracks", "{\"song\":true}"),
            ("theme", "a\nb"),
            ("signature_api", "http://\u{7}"),
        ] {
            assert_eq!(with(k, v), Err(Bad::Value(k.to_owned())), "{k}");
        }
        assert_eq!(with("lyric_providers", &"x".repeat(MAX_TEXT + 1)), Err(Bad::Value("lyric_providers".to_owned())));
        let fine = [
            ("autoplay", "0"),
            ("volume_step", "5"),
            // Ten gains, as parse_gains takes them, and the Discord card's shapes.
            ("eq_gains", "0,-3.5,2,1,1,1,1,1,1,1"),
            ("discord", "{}"),
            // The card's container-level default takes an empty list as all-defaults.
            ("discord", "[]"),
            ("hidden_home_sections", "[\"Shorts\"]"),
            ("hidden_tracks", "[\"dQw4w9WgXcQ\"]"),
            ("language", ""),
            ("source_priority", "youtube\njiosaavn"),
            ("hires_source", "https://example.com/addon"),
            ("hires_disabled", ""),
        ];
        for (k, v) in fine {
            assert!(with(k, v).is_ok(), "{k}");
        }
        // Saved by an editor with a byte-order mark, it still reads.
        assert!(parse("\u{feff}{\"app\":\"bitchord settings\",\"version\":1,\"settings\":{\"theme\":\"x\"}}").is_ok());
    }

    #[test]
    fn every_preference_is_one_the_app_saves() {
        let sources = [include_str!("mod.rs"), include_str!("ratings.rs"), include_str!("mini.rs"), include_str!("lyric_prefs.rs")].concat();
        for k in KEYS {
            assert!(sources.contains(&format!("\"{k}\"")), "{k} isn't one of the app's settings");
        }
        let mut seen = std::collections::HashSet::new();
        assert!(KEYS.iter().all(|k| seen.insert(k)), "a key listed twice");
        // Every kind named is a preference here, and every 1-or-0 one is saved as a flag.
        for k in NUMBERS.iter().chain(TEXT) {
            assert!(KEYS.contains(k), "{k}");
        }
        let special = ["eq_gains", "hidden_home_sections", "hidden_tracks", "discord", "source_priority", "hires_source", "hires_disabled"];
        for k in KEYS.iter().filter(|k| !NUMBERS.contains(k) && !TEXT.contains(k) && !special.contains(k)) {
            let flag = [format!("\"{k}\", b("), format!("\"{k}\", if self."), format!("(\"{k}\", self.")];
            assert!(flag.iter().any(|f| sources.contains(f.as_str())), "{k} isn't saved as 1 or 0");
        }
    }

    #[test]
    fn keeping_played_songs_goes_with_the_settings() {
        assert!(KEYS.contains(&"audio_cache") && KEYS.contains(&"audio_cache_gb"));
        assert!(fits("audio_cache", "1") && !fits("audio_cache", "yes"));
        assert!(fits("audio_cache_gb", "5") && !fits("audio_cache_gb", "lots"));
        let app = include_str!("mod.rs");
        assert!(app.contains("storage.set_string(\"audio_cache\", b(self.audio_cache))"));
        assert!(app.contains("storage.set_string(\"audio_cache_gb\", self.audio_cache_gb.to_string())"));
    }

    #[test]
    fn a_file_too_big_is_never_read_whole() {
        let path = std::env::temp_dir().join(format!("bitchord-settings-big-{}.json", std::process::id()));
        std::fs::write(&path, " ".repeat(MAX_BYTES as usize + 10)).unwrap();
        let got = read(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(got, Err(Bad::Unreadable));
    }
}
