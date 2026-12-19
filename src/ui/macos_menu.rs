//! Native macOS application menu bar (`BitChord`, `File`, `Edit`, `Song`, `View`,
//! `Controls`, `Account`, `Window`, `Help`).
//!
//! `winit` installs a minimal single-menu bar on launch (just the app menu with About,
//! Services, Hide and Quit). Replacing it once the main window is up gives macOS users
//! the standard menus, SF Symbols icons and shortcuts they expect, while keeping `egui`'s
//! own text-editing shortcuts (`⌘C`, `⌘V`, `⌘X`, `⌘A`, `⌘Z`) and user-rebindable player
//! shortcuts intact. The Dock icon brings a hidden window back: the reopen Apple event
//! is answered here, beside the menu's own commands.

use std::cell::RefCell;
use std::sync::{Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSImage,
    NSMenu, NSMenuItem,
};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSObject, NSString, ns_string};

use super::Repeat;

/// Commands delivered from the macOS menu bar to [`super::App`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(isize)]
pub enum Cmd {
    Settings = 1,
    SettingsAccount = 2,
    SettingsConnections = 3,
    SettingsDiscord = 4,
    SettingsPlayback = 5,
    SettingsEqualizer = 6,
    SettingsSources = 7,
    SettingsLyrics = 8,
    SettingsAppearance = 9,
    SettingsGeneral = 10,
    SettingsShortcuts = 11,
    CheckUpdates = 12,
    Quit = 13,
    NewPlaylist = 14,
    CommandPalette = 15,
    ImportFiles = 16,
    ImportFolder = 17,
    UploadMusic = 18,
    Transfer = 19,
    ShowDownloads = 20,
    Recognize = 21,
    ListenTogether = 22,
    Search = 23,
    Home = 24,
    Explore = 25,
    LibPlaylists = 26,
    LibLiked = 27,
    LibSaved = 28,
    LibAlbums = 29,
    LibArtists = 30,
    LibHistory = 31,
    LibUploads = 32,
    Downloads = 33,
    Back = 34,
    Forward = 35,
    NowPlaying = 36,
    Lyrics = 37,
    Queue = 38,
    FullScreenPlayer = 39,
    MiniPlayer = 40,
    PlayPause = 41,
    Next = 42,
    Prev = 43,
    SeekForward = 44,
    SeekBackward = 45,
    Like = 46,
    AddToPlaylist = 47,
    SongRadio = 48,
    DownloadSong = 49,
    ShareSong = 50,
    ShuffleOn = 51,
    ShuffleOff = 52,
    RepeatOff = 53,
    RepeatAll = 54,
    RepeatOne = 55,
    ClearQueue = 56,
    VolumeUp = 57,
    VolumeDown = 58,
    Mute = 59,
    SignInOut = 60,
    OpenGitHub = 61,
    ReportIssue = 62,
    /// Window › Close, or ⌘W: what the red button does.
    Close = 63,
    /// The Dock icon clicked, or the app opened again, while it runs.
    Reopen = 64,
}

impl Cmd {
    fn from_tag(tag: isize) -> Option<Self> {
        match tag {
            1 => Some(Self::Settings),
            2 => Some(Self::SettingsAccount),
            3 => Some(Self::SettingsConnections),
            4 => Some(Self::SettingsDiscord),
            5 => Some(Self::SettingsPlayback),
            6 => Some(Self::SettingsEqualizer),
            7 => Some(Self::SettingsSources),
            8 => Some(Self::SettingsLyrics),
            9 => Some(Self::SettingsAppearance),
            10 => Some(Self::SettingsGeneral),
            11 => Some(Self::SettingsShortcuts),
            12 => Some(Self::CheckUpdates),
            13 => Some(Self::Quit),
            14 => Some(Self::NewPlaylist),
            15 => Some(Self::CommandPalette),
            16 => Some(Self::ImportFiles),
            17 => Some(Self::ImportFolder),
            18 => Some(Self::UploadMusic),
            19 => Some(Self::Transfer),
            20 => Some(Self::ShowDownloads),
            21 => Some(Self::Recognize),
            22 => Some(Self::ListenTogether),
            23 => Some(Self::Search),
            24 => Some(Self::Home),
            25 => Some(Self::Explore),
            26 => Some(Self::LibPlaylists),
            27 => Some(Self::LibLiked),
            28 => Some(Self::LibSaved),
            29 => Some(Self::LibAlbums),
            30 => Some(Self::LibArtists),
            31 => Some(Self::LibHistory),
            32 => Some(Self::LibUploads),
            33 => Some(Self::Downloads),
            34 => Some(Self::Back),
            35 => Some(Self::Forward),
            36 => Some(Self::NowPlaying),
            37 => Some(Self::Lyrics),
            38 => Some(Self::Queue),
            39 => Some(Self::FullScreenPlayer),
            40 => Some(Self::MiniPlayer),
            41 => Some(Self::PlayPause),
            42 => Some(Self::Next),
            43 => Some(Self::Prev),
            44 => Some(Self::SeekForward),
            45 => Some(Self::SeekBackward),
            46 => Some(Self::Like),
            47 => Some(Self::AddToPlaylist),
            48 => Some(Self::SongRadio),
            49 => Some(Self::DownloadSong),
            50 => Some(Self::ShareSong),
            51 => Some(Self::ShuffleOn),
            52 => Some(Self::ShuffleOff),
            53 => Some(Self::RepeatOff),
            54 => Some(Self::RepeatAll),
            55 => Some(Self::RepeatOne),
            56 => Some(Self::ClearQueue),
            57 => Some(Self::VolumeUp),
            58 => Some(Self::VolumeDown),
            59 => Some(Self::Mute),
            60 => Some(Self::SignInOut),
            61 => Some(Self::OpenGitHub),
            62 => Some(Self::ReportIssue),
            63 => Some(Self::Close),
            _ => None,
        }
    }
}

/// Live UI state mirrored into dynamic menu items (labels, enabled flags, checkmarks).
#[derive(Clone, PartialEq)]
pub struct State {
    pub logged_in: bool,
    pub account_name: Option<String>,
    pub has_track: bool,
    pub playing: bool,
    pub liked: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub muted: bool,
    pub queue_shown: bool,
    pub lyrics_shown: bool,
    pub mini: bool,
    pub fullscreen_player: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            logged_in: false,
            account_name: None,
            has_track: false,
            playing: false,
            liked: false,
            shuffle: false,
            repeat: Repeat::Off,
            muted: false,
            queue_shown: false,
            lyrics_shown: false,
            mini: false,
            fullscreen_player: false,
        }
    }
}

static PENDING: Mutex<Vec<Cmd>> = Mutex::new(Vec::new());
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, sender: &NSMenuItem) {
            if let Some(cmd) = Cmd::from_tag(sender.tag()) {
                PENDING.lock().unwrap().push(cmd);
                if let Some(wake) = WAKE.get() {
                    wake();
                }
            }
        }

        /// The Dock icon clicked, or the app opened again, while it runs: the window
        /// comes back (the handler is registered in [`init`]).
        #[unsafe(method(handleReopen:withReplyEvent:))]
        fn handle_reopen(&self, _event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            PENDING.lock().unwrap().push(Cmd::Reopen);
            if let Some(wake) = WAKE.get() {
                wake();
            }
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(());
        // SAFETY: `NSObject`'s designated initializer `init`.
        unsafe { msg_send![super(this), init] }
    }
}

struct MenuHandle {
    /// Kept alive for the lifetime of the app so AppKit's weak target pointers remain valid.
    _target: Retained<MenuTarget>,
    upload_music: Retained<NSMenuItem>,
    account_header: Retained<NSMenuItem>,
    account_subtitle: Retained<NSMenuItem>,
    sign_in_out: Retained<NSMenuItem>,
    play_pause: Retained<NSMenuItem>,
    next: Retained<NSMenuItem>,
    prev: Retained<NSMenuItem>,
    seek_fwd: Retained<NSMenuItem>,
    seek_bwd: Retained<NSMenuItem>,
    like: Retained<NSMenuItem>,
    add_to_playlist: Retained<NSMenuItem>,
    song_radio: Retained<NSMenuItem>,
    download_song: Retained<NSMenuItem>,
    share_song: Retained<NSMenuItem>,
    shuffle_on: Retained<NSMenuItem>,
    shuffle_off: Retained<NSMenuItem>,
    repeat_off: Retained<NSMenuItem>,
    repeat_all: Retained<NSMenuItem>,
    repeat_one: Retained<NSMenuItem>,
    clear_queue: Retained<NSMenuItem>,
    mute: Retained<NSMenuItem>,
    now_playing: Retained<NSMenuItem>,
    lyrics: Retained<NSMenuItem>,
    queue: Retained<NSMenuItem>,
    fullscreen_player: Retained<NSMenuItem>,
    mini: Retained<NSMenuItem>,
    last: State,
}

thread_local! {
    static HANDLE: RefCell<Option<MenuHandle>> = const { RefCell::new(None) };
}

/// Install the native macOS menu bar on `NSApplication`. Safe to call once on the main
/// thread after `winit` has created the window.
pub fn init(wake: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(wake));
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let target = MenuTarget::new(mtm);
    let target_obj: &AnyObject = target.as_ref();

    let menubar = NSMenu::new(mtm);

    // 1. BitChord (application menu)
    let app_menu = NSMenu::new(mtm);
    app_menu.addItem(&std_item(mtm, ns_string!("About BitChord"), Some(sel!(orderFrontStandardAboutPanel:)), ns_string!(""), None));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let settings_menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("Settings"));
    settings_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Settings\u{2026}"), Cmd::Settings, ns_string!(","), None, Some("gearshape")));
    settings_menu.addItem(&NSMenuItem::separatorItem(mtm));
    settings_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("settings-account")), Cmd::SettingsAccount, ns_string!(""), None, Some("person.crop.circle")));
    settings_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("settings-playback")), Cmd::SettingsPlayback, ns_string!(""), None, Some("play.circle")));
    settings_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Music sources"), Cmd::SettingsSources, ns_string!(""), None, Some("music.note.list")));
    settings_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Lyrics"), Cmd::SettingsLyrics, ns_string!(""), None, Some("quote.bubble")));
    settings_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("settings-appearance")), Cmd::SettingsAppearance, ns_string!(""), None, Some("paintbrush")));
    settings_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("settings-general")), Cmd::SettingsGeneral, ns_string!(""), None, Some("gear")));
    settings_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("settings-keyboard-shortcuts")), Cmd::SettingsShortcuts, ns_string!(""), None, Some("keyboard")));
    let settings_item = std_item(mtm, ns_string!("Settings"), None, ns_string!(""), None);
    set_symbol(&settings_item, "gearshape");
    settings_item.setSubmenu(Some(&settings_menu));
    app_menu.addItem(&settings_item);
    app_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Check for Updates\u{2026}"), Cmd::CheckUpdates, ns_string!(""), None, Some("arrow.triangle.2.circlepath")));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let services_menu = NSMenu::new(mtm);
    let services_item = std_item(mtm, ns_string!("Services"), None, ns_string!(""), None);
    services_item.setSubmenu(Some(&services_menu));
    app_menu.addItem(&services_item);
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    app_menu.addItem(&std_item(mtm, ns_string!("Hide BitChord"), Some(sel!(hide:)), ns_string!("h"), None));
    app_menu.addItem(&std_item(
        mtm,
        ns_string!("Hide Others"),
        Some(sel!(hideOtherApplications:)),
        ns_string!("h"),
        Some(NSEventModifierFlags::Option | NSEventModifierFlags::Command),
    ));
    app_menu.addItem(&std_item(mtm, ns_string!("Show All"), Some(sel!(unhideAllApplications:)), ns_string!(""), None));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Quit BitChord"), Cmd::Quit, ns_string!("q"), None, None));
    add_submenu(mtm, &menubar, ns_string!("BitChord"), &app_menu);

    // 2. File
    let file_menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("File"));
    file_menu.setAutoenablesItems(false);
    let new_menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("New"));
    new_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Playlist\u{2026}"), Cmd::NewPlaylist, ns_string!(""), None, Some("music.note.list")));
    new_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Listen Together Session"), Cmd::ListenTogether, ns_string!(""), None, Some("person.2")));
    let new_item = std_item(mtm, ns_string!("New"), None, ns_string!(""), None);
    set_symbol(&new_item, "plus");
    new_item.setSubmenu(Some(&new_menu));
    file_menu.addItem(&new_item);
    file_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Command Palette\u{2026}"), Cmd::CommandPalette, ns_string!(""), None, Some("magnifyingglass")));
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));

    file_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Import Local Files\u{2026}"), Cmd::ImportFiles, ns_string!(""), None, Some("square.and.arrow.down")));
    file_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Import Local Folder\u{2026}"), Cmd::ImportFolder, ns_string!(""), None, Some("folder.badge.plus")));
    let upload_music = cmd_item(mtm, target_obj, ns_string!("Upload Music\u{2026}"), Cmd::UploadMusic, ns_string!(""), None, Some("icloud.and.arrow.up"));
    file_menu.addItem(&upload_music);
    file_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Transfer from Spotify\u{2026}"), Cmd::Transfer, ns_string!(""), None, Some("arrow.left.arrow.right")));
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));

    file_menu.addItem(&cmd_item(
        mtm,
        target_obj,
        ns_string!("Show Downloads in Finder"),
        Cmd::ShowDownloads,
        ns_string!("r"),
        Some(NSEventModifierFlags::Shift | NSEventModifierFlags::Command),
        Some("folder"),
    ));
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    file_menu.addItem(&std_item(mtm, ns_string!("Close Window"), Some(sel!(performClose:)), ns_string!("w"), None));
    add_submenu(mtm, &menubar, ns_string!("File"), &file_menu);

    // 3. Edit
    // Standard responder actions let native controls handle them while staying disabled
    // over winit's view so Cmd+Z/X/C/V/A pass straight through to egui's text inputs.
    let edit_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(tr!("ui-edit")));
    edit_menu.addItem(&std_item(mtm, &NSString::from_str(tr!("ui-undo")), Some(sel!(undo:)), ns_string!("z"), None));
    edit_menu.addItem(&std_item(
        mtm,
        ns_string!("Redo"),
        Some(sel!(redo:)),
        ns_string!("z"),
        Some(NSEventModifierFlags::Shift | NSEventModifierFlags::Command),
    ));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&std_item(mtm, ns_string!("Cut"), Some(sel!(cut:)), ns_string!("x"), None));
    edit_menu.addItem(&std_item(mtm, &NSString::from_str(tr!("settings-copy")), Some(sel!(copy:)), ns_string!("c"), None));
    edit_menu.addItem(&std_item(mtm, ns_string!("Paste"), Some(sel!(paste:)), ns_string!("v"), None));
    edit_menu.addItem(&std_item(mtm, ns_string!("Select All"), Some(sel!(selectAll:)), ns_string!("a"), None));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Find\u{2026}"), Cmd::Search, ns_string!(""), None, Some("magnifyingglass")));
    add_submenu(mtm, &menubar, &NSString::from_str(tr!("ui-edit")), &edit_menu);

    // 4. Song
    let song_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(tr!("ui-song")));
    song_menu.setAutoenablesItems(false);
    let like = cmd_item(mtm, target_obj, ns_string!("Like Song"), Cmd::Like, ns_string!(""), None, Some("heart"));
    let add_to_playlist = cmd_item(mtm, target_obj, ns_string!("Add to Playlist\u{2026}"), Cmd::AddToPlaylist, ns_string!(""), None, Some("text.badge.plus"));
    let song_radio = cmd_item(mtm, target_obj, ns_string!("Start Song Radio"), Cmd::SongRadio, ns_string!(""), None, Some("dot.radiowaves.left.and.right"));
    let download_song = cmd_item(mtm, target_obj, ns_string!("Download Song"), Cmd::DownloadSong, ns_string!(""), None, Some("arrow.down.circle"));
    let share_song = cmd_item(mtm, target_obj, ns_string!("Share Song Link"), Cmd::ShareSong, ns_string!(""), None, Some("square.and.arrow.up"));
    song_menu.addItem(&like);
    song_menu.addItem(&add_to_playlist);
    song_menu.addItem(&song_radio);
    song_menu.addItem(&NSMenuItem::separatorItem(mtm));
    song_menu.addItem(&download_song);
    song_menu.addItem(&share_song);
    song_menu.addItem(&NSMenuItem::separatorItem(mtm));
    song_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Recognize Song"), Cmd::Recognize, ns_string!(""), None, Some("waveform.badge.magnifyingglass")));
    add_submenu(mtm, &menubar, &NSString::from_str(tr!("ui-song")), &song_menu);

    // 5. View
    let view_menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("View"));
    view_menu.setAutoenablesItems(false);
    view_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("settings-home")), Cmd::Home, ns_string!(""), None, Some("house")));
    view_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-explore")), Cmd::Explore, ns_string!(""), None, Some("safari")));

    let lib_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(tr!("nav-library")));
    lib_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-playlists")), Cmd::LibPlaylists, ns_string!(""), None, Some("music.note.list")));
    lib_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("transfer-liked-songs")), Cmd::LibLiked, ns_string!(""), None, Some("heart")));
    lib_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Saved Songs"), Cmd::LibSaved, ns_string!(""), None, Some("music.note")));
    lib_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-albums")), Cmd::LibAlbums, ns_string!(""), None, Some("square.stack")));
    lib_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-artists")), Cmd::LibArtists, ns_string!(""), None, Some("music.mic")));
    lib_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-history")), Cmd::LibHistory, ns_string!(""), None, Some("clock")));
    lib_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-uploads")), Cmd::LibUploads, ns_string!(""), None, Some("icloud")));
    let lib_item = std_item(mtm, &NSString::from_str(tr!("nav-library")), None, ns_string!(""), None);
    set_symbol(&lib_item, "books.vertical");
    lib_item.setSubmenu(Some(&lib_menu));
    view_menu.addItem(&lib_item);

    view_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("settings-downloads")), Cmd::Downloads, ns_string!(""), None, Some("arrow.down.circle")));
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    view_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-back")), Cmd::Back, ns_string!(""), None, Some("chevron.left")));
    view_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("nav-forward")), Cmd::Forward, ns_string!(""), None, Some("chevron.right")));
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let queue = cmd_item(mtm, target_obj, ns_string!("Show Playing Next"), Cmd::Queue, ns_string!(""), None, Some("list.bullet"));
    let lyrics = cmd_item(mtm, target_obj, ns_string!("Show Lyrics"), Cmd::Lyrics, ns_string!(""), None, Some("quote.bubble"));
    let fullscreen_player = cmd_item(mtm, target_obj, ns_string!("Full-Screen Player"), Cmd::FullScreenPlayer, ns_string!(""), None, Some("arrow.up.left.and.arrow.down.right"));
    view_menu.addItem(&queue);
    view_menu.addItem(&lyrics);
    view_menu.addItem(&fullscreen_player);
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    view_menu.addItem(&std_item(
        mtm,
        ns_string!("Enter Full Screen"),
        Some(sel!(toggleFullScreen:)),
        ns_string!("f"),
        Some(NSEventModifierFlags::Control | NSEventModifierFlags::Command),
    ));
    add_submenu(mtm, &menubar, ns_string!("View"), &view_menu);

    // 6. Controls
    let controls_menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("Controls"));
    controls_menu.setAutoenablesItems(false);
    let play_pause = cmd_item(mtm, target_obj, ns_string!("Play"), Cmd::PlayPause, ns_string!(""), None, Some("play.fill"));
    let next = cmd_item(mtm, target_obj, ns_string!("Next Track"), Cmd::Next, ns_string!(""), None, Some("forward.fill"));
    let prev = cmd_item(mtm, target_obj, ns_string!("Previous Track"), Cmd::Prev, ns_string!(""), None, Some("backward.fill"));
    let seek_fwd = cmd_item(mtm, target_obj, ns_string!("Seek Forward"), Cmd::SeekForward, ns_string!(""), None, Some("goforward.5"));
    let seek_bwd = cmd_item(mtm, target_obj, ns_string!("Seek Backward"), Cmd::SeekBackward, ns_string!(""), None, Some("gobackward.5"));

    let shuffle_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(tr!("ui-shuffle")));
    let shuffle_on = cmd_item(mtm, target_obj, ns_string!("On"), Cmd::ShuffleOn, ns_string!(""), None, None);
    let shuffle_off = cmd_item(mtm, target_obj, ns_string!("Off"), Cmd::ShuffleOff, ns_string!(""), None, None);
    shuffle_menu.addItem(&shuffle_on);
    shuffle_menu.addItem(&shuffle_off);
    let shuffle_item = std_item(mtm, &NSString::from_str(tr!("ui-shuffle")), None, ns_string!(""), None);
    set_symbol(&shuffle_item, "shuffle");
    shuffle_item.setSubmenu(Some(&shuffle_menu));

    let repeat_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(tr!("ui-repeat")));
    let repeat_off = cmd_item(mtm, target_obj, ns_string!("Off"), Cmd::RepeatOff, ns_string!(""), None, None);
    let repeat_all = cmd_item(mtm, target_obj, ns_string!("All"), Cmd::RepeatAll, ns_string!(""), None, None);
    let repeat_one = cmd_item(mtm, target_obj, ns_string!("One"), Cmd::RepeatOne, ns_string!(""), None, None);
    repeat_menu.addItem(&repeat_off);
    repeat_menu.addItem(&repeat_all);
    repeat_menu.addItem(&repeat_one);
    let repeat_item = std_item(mtm, &NSString::from_str(tr!("ui-repeat")), None, ns_string!(""), None);
    set_symbol(&repeat_item, "repeat");
    repeat_item.setSubmenu(Some(&repeat_menu));

    let clear_queue = cmd_item(mtm, target_obj, ns_string!("Clear Queue"), Cmd::ClearQueue, ns_string!(""), None, Some("trash"));
    let vol_up = cmd_item(mtm, target_obj, ns_string!("Increase Volume"), Cmd::VolumeUp, ns_string!(""), None, Some("speaker.plus"));
    let vol_down = cmd_item(mtm, target_obj, ns_string!("Decrease Volume"), Cmd::VolumeDown, ns_string!(""), None, Some("speaker.minus"));
    let mute = cmd_item(mtm, target_obj, &NSString::from_str(tr!("ui-mute")), Cmd::Mute, ns_string!(""), None, Some("speaker.slash"));

    controls_menu.addItem(&play_pause);
    controls_menu.addItem(&next);
    controls_menu.addItem(&prev);
    controls_menu.addItem(&NSMenuItem::separatorItem(mtm));
    controls_menu.addItem(&seek_fwd);
    controls_menu.addItem(&seek_bwd);
    controls_menu.addItem(&NSMenuItem::separatorItem(mtm));
    controls_menu.addItem(&shuffle_item);
    controls_menu.addItem(&repeat_item);
    controls_menu.addItem(&clear_queue);
    controls_menu.addItem(&NSMenuItem::separatorItem(mtm));
    controls_menu.addItem(&vol_up);
    controls_menu.addItem(&vol_down);
    controls_menu.addItem(&mute);
    add_submenu(mtm, &menubar, ns_string!("Controls"), &controls_menu);

    // 7. Account
    let account_menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(tr!("settings-account")));
    account_menu.setAutoenablesItems(false);
    let account_header = std_item(mtm, ns_string!("Not Signed In"), None, ns_string!(""), None);
    account_header.setEnabled(false);
    let account_subtitle = std_item(mtm, ns_string!("Signed in with Google"), None, ns_string!(""), None);
    account_subtitle.setEnabled(false);
    account_subtitle.setHidden(true);
    let sign_in_out = cmd_item(mtm, target_obj, ns_string!("Sign In\u{2026}"), Cmd::SignInOut, ns_string!(""), None, None);

    account_menu.addItem(&account_header);
    account_menu.addItem(&account_subtitle);
    account_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Account Settings\u{2026}"), Cmd::SettingsAccount, ns_string!(""), None, Some("person.crop.circle")));
    account_menu.addItem(&sign_in_out);
    account_menu.addItem(&NSMenuItem::separatorItem(mtm));
    account_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Listen Together"), Cmd::ListenTogether, ns_string!(""), None, Some("person.2")));
    account_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Connections\u{2026}"), Cmd::SettingsConnections, ns_string!(""), None, Some("link")));
    account_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Discord Settings\u{2026}"), Cmd::SettingsDiscord, ns_string!(""), None, Some("bubble.left.and.bubble.right")));
    account_menu.addItem(&NSMenuItem::separatorItem(mtm));
    account_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Transfer from Spotify\u{2026}"), Cmd::Transfer, ns_string!(""), None, Some("arrow.left.arrow.right")));
    add_submenu(mtm, &menubar, &NSString::from_str(tr!("settings-account")), &account_menu);

    // 8. Window
    let window_menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("Window"));
    window_menu.setAutoenablesItems(false);
    window_menu.addItem(&std_item(mtm, &NSString::from_str(tr!("window-minimize")), Some(sel!(performMiniaturize:)), ns_string!("m"), None));
    window_menu.addItem(&cmd_item(mtm, target_obj, &NSString::from_str(tr!("window-mac-close")), Cmd::Close, ns_string!("w"), None, None));
    window_menu.addItem(&std_item(mtm, &NSString::from_str(tr!("settings-zoom")), Some(sel!(performZoom:)), ns_string!(""), None));
    window_menu.addItem(&NSMenuItem::separatorItem(mtm));
    window_menu.addItem(&cmd_item(
        mtm,
        target_obj,
        &NSString::from_str(tr!("settings-equalizer")),
        Cmd::SettingsEqualizer,
        ns_string!("e"),
        Some(NSEventModifierFlags::Option | NSEventModifierFlags::Command),
        Some("slider.vertical.3"),
    ));
    let mini = cmd_item(
        mtm,
        target_obj,
        ns_string!("Mini Player"),
        Cmd::MiniPlayer,
        ns_string!("m"),
        Some(NSEventModifierFlags::Option | NSEventModifierFlags::Command),
        Some("pip"),
    );
    let now_playing = cmd_item(
        mtm,
        target_obj,
        ns_string!("Now Playing"),
        Cmd::NowPlaying,
        ns_string!("f"),
        Some(NSEventModifierFlags::Shift | NSEventModifierFlags::Command),
        Some("music.note"),
    );
    window_menu.addItem(&mini);
    window_menu.addItem(&now_playing);
    window_menu.addItem(&NSMenuItem::separatorItem(mtm));
    window_menu.addItem(&std_item(mtm, ns_string!("Bring All to Front"), Some(sel!(arrangeInFront:)), ns_string!(""), None));
    add_submenu(mtm, &menubar, ns_string!("Window"), &window_menu);

    // 9. Help
    let help_menu = NSMenu::initWithTitle(mtm.alloc(), ns_string!("Help"));
    help_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Keyboard Shortcuts\u{2026}"), Cmd::SettingsShortcuts, ns_string!(""), None, Some("keyboard")));
    help_menu.addItem(&NSMenuItem::separatorItem(mtm));
    help_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("BitChord on GitHub"), Cmd::OpenGitHub, ns_string!(""), None, Some("safari")));
    help_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Report an Issue\u{2026}"), Cmd::ReportIssue, ns_string!(""), None, Some("exclamationmark.bubble")));
    help_menu.addItem(&NSMenuItem::separatorItem(mtm));
    help_menu.addItem(&cmd_item(mtm, target_obj, ns_string!("Check for Updates\u{2026}"), Cmd::CheckUpdates, ns_string!(""), None, Some("arrow.triangle.2.circlepath")));
    add_submenu(mtm, &menubar, ns_string!("Help"), &help_menu);

    app.setServicesMenu(Some(&services_menu));
    app.setWindowsMenu(Some(&window_menu));
    app.setHelpMenu(Some(&help_menu));
    app.setMainMenu(Some(&menubar));

    // The Dock's reopen, answered by `MenuTarget` above. Sent directly: the typed
    // binding needs objc2-core-services just for these two u32s.
    let manager = NSAppleEventManager::sharedAppleEventManager();
    let _: () = unsafe {
        msg_send![
            &manager,
            setEventHandler: target_obj,
            andSelector: sel!(handleReopen:withReplyEvent:),
            forEventClass: CORE_EVENT_CLASS,
            andEventID: REOPEN_APPLICATION
        ]
    };

    let handle = MenuHandle {
        _target: target,
        upload_music,
        account_header,
        account_subtitle,
        sign_in_out,
        play_pause,
        next,
        prev,
        seek_fwd,
        seek_bwd,
        like,
        add_to_playlist,
        song_radio,
        download_song,
        share_song,
        shuffle_on,
        shuffle_off,
        repeat_off,
        repeat_all,
        repeat_one,
        clear_queue,
        mute,
        now_playing,
        lyrics,
        queue,
        fullscreen_player,
        mini,
        last: State::default(),
    };
    apply_state(&handle, &State::default());
    HANDLE.with(|cell| *cell.borrow_mut() = Some(handle));
}

/// Update dynamic menu labels, checkmarks and enabled flags when player state changes.
pub fn sync(state: State) {
    HANDLE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(handle) = guard.as_mut() else {
            return;
        };
        if handle.last == state {
            return;
        }
        apply_state(handle, &state);
        handle.last = state;
    });
}

/// Drain any menu clicks queued since the last frame.
pub fn take() -> Vec<Cmd> {
    std::mem::take(&mut *PENDING.lock().unwrap())
}

// 'aevt' and 'rapp': the Apple event the Dock sends a running app when its icon is clicked.
const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const REOPEN_APPLICATION: u32 = u32::from_be_bytes(*b"rapp");

fn apply_state(h: &MenuHandle, s: &State) {
    h.upload_music.setEnabled(s.logged_in);
    if s.logged_in {
        let name = s.account_name.as_deref().unwrap_or("Google Account");
        h.account_header.setTitle(&NSString::from_str(name));
        h.account_subtitle.setHidden(false);
        h.sign_in_out.setTitle(ns_string!("Sign Out"));
    } else {
        h.account_header.setTitle(ns_string!("Not Signed In"));
        h.account_subtitle.setHidden(true);
        h.sign_in_out.setTitle(ns_string!("Sign In\u{2026}"));
    }

    let pause_title = if s.playing { NSString::from_str(tr!("ui-pause")) } else { NSString::from_str("Play") };
    h.play_pause.setTitle(&pause_title);
    set_symbol(&h.play_pause, if s.playing { "pause.fill" } else { "play.fill" });
    h.next.setEnabled(s.has_track);
    h.prev.setEnabled(s.has_track);
    h.seek_fwd.setEnabled(s.has_track);
    h.seek_bwd.setEnabled(s.has_track);

    h.like.setEnabled(s.has_track);
    h.like.setTitle(if s.liked { ns_string!("Remove Like") } else { ns_string!("Like Song") });
    set_symbol(&h.like, if s.liked { "heart.fill" } else { "heart" });
    h.add_to_playlist.setEnabled(s.has_track);
    h.song_radio.setEnabled(s.has_track);
    h.download_song.setEnabled(s.has_track);
    h.share_song.setEnabled(s.has_track);
    h.clear_queue.setEnabled(s.has_track);

    h.now_playing.setEnabled(s.has_track);
    h.lyrics.setEnabled(s.has_track);
    h.lyrics.setTitle(if s.lyrics_shown { ns_string!("Hide Lyrics") } else { ns_string!("Show Lyrics") });
    h.queue.setTitle(if s.queue_shown { ns_string!("Hide Playing Next") } else { ns_string!("Show Playing Next") });
    h.fullscreen_player.setEnabled(s.has_track);
    h.fullscreen_player.setState(if s.fullscreen_player { NSControlStateValueOn } else { NSControlStateValueOff });

    h.shuffle_on.setState(if s.shuffle { NSControlStateValueOn } else { NSControlStateValueOff });
    h.shuffle_off.setState(if !s.shuffle { NSControlStateValueOn } else { NSControlStateValueOff });
    h.repeat_off.setState(if s.repeat == Repeat::Off { NSControlStateValueOn } else { NSControlStateValueOff });
    h.repeat_all.setState(if s.repeat == Repeat::All { NSControlStateValueOn } else { NSControlStateValueOff });
    h.repeat_one.setState(if s.repeat == Repeat::One { NSControlStateValueOn } else { NSControlStateValueOff });

    h.mute.setState(if s.muted { NSControlStateValueOn } else { NSControlStateValueOff });
    h.mini.setState(if s.mini { NSControlStateValueOn } else { NSControlStateValueOff });
}

fn set_symbol(item: &NSMenuItem, name: &str) {
    if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None) {
        item.setImage(Some(&img));
    }
}

fn add_submenu(mtm: MainThreadMarker, menubar: &NSMenu, title: &NSString, submenu: &NSMenu) {
    let item = std_item(mtm, title, None, ns_string!(""), None);
    item.setSubmenu(Some(submenu));
    menubar.addItem(&item);
}

fn std_item(
    mtm: MainThreadMarker,
    title: &NSString,
    action: Option<Sel>,
    key: &NSString,
    masks: Option<NSEventModifierFlags>,
) -> Retained<NSMenuItem> {
    // SAFETY: valid AppKit selector (or nil) dispatched via the responder chain.
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), title, action, key) };
    if let Some(m) = masks {
        item.setKeyEquivalentModifierMask(m);
    }
    item
}

fn cmd_item(
    mtm: MainThreadMarker,
    target: &AnyObject,
    title: &NSString,
    cmd: Cmd,
    key: &NSString,
    masks: Option<NSEventModifierFlags>,
    symbol: Option<&str>,
) -> Retained<NSMenuItem> {
    let item = std_item(mtm, title, Some(sel!(menuAction:)), key, masks);
    // SAFETY: `MenuTarget` implements `menuAction:` and outlives the menu bar.
    unsafe { item.setTarget(Some(target)) };
    item.setTag(cmd as isize);
    if let Some(sym) = symbol {
        set_symbol(&item, sym);
    }
    item
}
