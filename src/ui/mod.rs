//! The application UI: state, playback logic and the per-frame layout.
//!
//! Layout: animated album-art background (shader.rs) → sidebar, top bar and page
//! content → player bar → now-playing overlay (slides up) → toasts.

mod account;
mod actions;
mod arrive;
mod bar_swipe;
mod collections;
mod comments;
mod connect;
mod dev;
mod dialogs;
pub(crate) mod glass;
mod glyphs;
mod hero;
mod integrations;
mod island_glass;
mod jam;
mod karaoke;
mod keybinds;
mod lists;
pub(crate) mod lyric_prefs;
mod lyrics_ask;
mod mini;
mod notes;
mod nowplaying;
mod pace;
mod pages;
mod palette;
mod playback;
mod pointer_hide;
mod presence;
mod queue;
mod ratings;
mod responses;
mod resume;
mod row_drag;
mod saved;
mod settings_file;
mod seek_wheel;
mod shell;
mod sorts;
mod steer;
mod storage;
mod suggested;
mod titlebar;
pub use mini::{init_pill, set_hwnd as set_mini_hwnd};
pub use titlebar::{custom as custom_titlebar, init as init_titlebar, inset as titlebar_inset, set_hwnd as set_titlebar_hwnd};
#[cfg(target_os = "macos")]
mod macos_menu;
#[cfg(target_os = "macos")]
pub use macos_menu::init as init_macos_menu;
#[cfg(target_os = "macos")]
pub use titlebar::set_view as set_titlebar_view;
mod transfer;
mod transition;
mod recognize;
mod undo;
mod vector;
mod visualizer;
mod volume_wheel;
mod wheel;
mod widgets;

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossbeam_channel::Receiver;
use egui::{Color32, Ui};
use souvlaki::MediaControlEvent;

use crate::audio::{AudioEvent, AudioHandle};
use crate::backend::{ArtistPage, Backend, Discovery, Explore, Library, Req, Resp, SearchResults};
use crate::link::Link;
use crate::lyrics::LyricsSet;
use crate::media::Media;
use crate::model::{Card, Chip, Shelf, Target, Track};
use crate::shader::Background;
use crate::theme;
use lists::{LIBRARY_SONGS, LIKED_MUSIC, Lists};
use queue::Queue;
use dev::{dev_script, dev_screenshot, dev_var};
use dialogs::text_field;
pub use queue::Repeat;

#[derive(Clone, PartialEq, Hash, Debug)]
pub enum Page {
    Home,
    New,
    /// Explore's Show all for new releases: every new album and single.
    NewReleases,
    /// A Moods & genres category, by its browse params.
    Mood(String),
    Library(LibTab),
    Search(String),
    Downloads,
    Album(String),
    Playlist(String),
    Artist(String),
    /// One of an artist's shelves with all of it (a Show all): `artist` is the artist's
    /// id and `title` names the shelf (Albums / Singles / Songs).
    ArtistShelf { artist: String, title: String },
    Settings,
    /// Transfer from Spotify.
    Transfer,
    /// Listen together.
    Jam,
    /// Mochy Link device integration.
    Connect,
    /// BitChord Connect to Phone (v1.11+ encrypted two-way handoff).
    PhoneConnect,
}

#[derive(Clone, Copy, PartialEq, Hash, Debug)]
pub enum LibTab {
    Playlists,
    /// Every song saved to the library (`LIBRARY_SONGS`), as the website's Songs.
    Saved,
    /// Liked songs: the Liked Music playlist.
    Songs,
    Albums,
    /// Subscribed artists.
    Artists,
    /// Saved podcast shows (with Settings › Playback › Show podcasts on).
    Podcasts,
    History,
    Uploads,
}

#[derive(Clone, Copy, PartialEq)]
pub enum NpTab {
    Lyrics,
    UpNext,
    Comments,
    /// Neither panel: just the artwork.
    Art,
}

/// An artist shelf opened with Show all: everything the artist has for one kind of
/// release (or every song the page listed, when YouTube named no playlist for it).
pub struct ShelfPage {
    /// The artist's id and the shelf's name, what the page is keyed by.
    pub key: (String, String),
    /// The shelf as its header says it ("Singles & EPs" keeps its own name).
    pub title: String,
    /// The artist, as the page's strap.
    pub artist_name: String,
    /// The releases, when the shelf is one of releases.
    pub cards: Vec<Card>,
    /// The songs, when the shelf is the artist's songs.
    pub tracks: Option<Vec<Track>>,
    /// The discography request is out and nothing is here yet.
    pub loading: bool,
}

/// The shelf-page keys, as the artist page's Show-all buttons open them.
pub(super) const SONGS_SHELF: &str = "Songs";
pub(super) const SINGLES_SHELF: &str = "Singles";

/// What a shelf page is headed: the artist page's own name for the shelf when it has
/// one, else the key.
fn shelf_title(key: &str) -> String {
    match key {
        SONGS_SHELF => tr!("nav-songs").to_owned(),
        SINGLES_SHELF => "Singles & EPs".to_owned(),
        other => other.to_owned(),
    }
}

/// User intents collected while drawing; applied after the frame's UI pass.
pub enum Action {
    Play(Vec<Track>, usize),
    /// Like Play, with each song's playlist row carried; `Some(order)` when shuffled.
    PlayRows(Vec<queue::Entry>, usize, Option<Vec<Track>>),
    /// Start the found songs as the whole queue, even if the first is already playing.
    PlayFound(Vec<Track>),
    /// A song shelf's Play all button: its visible songs in order, replacing the queue.
    PlayAll(Vec<Track>),
    PlayCollection(Target, bool),
    /// An album's or playlist's songs after the current one (`true`), or at the end of the queue.
    QueueCollection(Target, bool),
    /// Click on a card: songs start a radio, everything else opens its page.
    Open(Target),
    /// A pasted link: a song plays (with true, it goes to the queue's end), the rest opens.
    OpenLink(Link, bool),
    PlayNext(Track),
    Enqueue(Track),
    Radio(Track),
    Go(Page),
    QueueJump(usize),
    QueueRemove(usize),
    /// The songs the picking in the queue picked out, the one playing staying.
    QueueRemoveMany(Vec<usize>),
    /// A song in the queue moves to just after the one playing.
    QueueNext(usize),
    /// Everything in the queue but the song playing goes.
    QueueClear,
    /// Take back what the toast up now says was done.
    Undo,
    /// A dragged row landed: move the song from one queue place to another, if the song
    /// `id` is still at `from` (see `Queue::move_track`).
    QueueMove { from: usize, gap: usize, id: String },
    /// A song dragged in from another list, let go at the gap between songs `gap` (see
    /// `Queue::insert_at`).
    QueueInsert { gap: usize, track: Track },
    /// Open up next (the player's) or the queue drawer (the bar's).
    ViewQueue,
    Seek(f32),
    /// Moving video or the picture, for music videos.
    ToggleVideo,
    /// The Song/Video switch on a song: its music video in its place (`true`), or the
    /// song again.
    SongVideo(bool),
    Like(Track, bool),
    /// Like (or unlike) a selection of songs.
    LikeMany(Vec<Track>, bool),
    /// A song's Hide song (true) or Unhide song (false), by its id.
    Hide(String, bool),
    Share(Target),
    /// Keep a playlist at the top of the sidebar and Library › Playlists (true), or not.
    Pin(String, bool),
    AddToPlaylist(Vec<Track>),
    /// Rows (indices into the open playlist) to take out of it.
    RemoveFromPlaylist(Vec<usize>),
    /// The playlist row a queued song was played from, to take out of that playlist.
    RemoveQueuedFromPlaylist(std::sync::Arc<queue::Row>),
    Download(Track),
    /// Download an album or playlist (fetched whole when the songs are `None`), or a
    /// selection (no target), by its name.
    DownloadMany(Option<Target>, String, Option<Vec<Track>>),
    /// Save a playlist's songs to a file, picked in the Save dialog first.
    ExportPlaylist { id: String, title: String, format: crate::playlist_export::Format },
    /// Take a song's file out of the downloads folder.
    DeleteDownload(Track),
    /// Stop a download of many songs, by its `DownloadRun::key`.
    CancelDownload(String),
    NewPlaylist(Vec<Track>),
    EditPlaylist,
    /// Save one of your playlist's sort orders to it: (playlist id, what to send).
    SortPlaylist(String, serde_json::Value),
    /// The open playlist's collaboration settings.
    Collaborate,
    DeletePlaylist,
    /// An album's cover, opened from its page for a full-size preview.
    PreviewAlbumCover(Vec<crate::model::Thumb>),
    /// A song (to Library › Songs), an album or someone else's playlist: saved (true) or removed.
    SaveToLibrary(Target, bool),
    /// Pin a Listen again card to the Speed dial (true), or unpin it.
    SpeedDial(Target, bool),
    /// Subscribe to the open artist (true), or unsubscribe.
    Subscribe(bool),
    OpenNowPlaying(bool),
    /// Into the mini player (true) or back to the full window.
    Mini(bool),
    /// Play/pause what's already loaded (a card's button on the playing item).
    TogglePlay,
    /// Drop the hi-res stream and replay the current song from YouTube at the same spot.
    RevertQuality,
    /// Clear a quality revert and replay, asking hi-res sources again.
    UpgradeQuality,
    /// A song chosen on the search page as the Spotify transfer's match.
    TransferPick(Track),
    /// Keep this song out of what Home grows from what you play (see `listening`).
    NotRecommended(Track),
    /// Keep the artist (by name) out of what Home grows and what lines up around
    /// a song — Mochy's BlockedArtists, undone from the toast while it shows.
    BlockArtist(String),
}

/// Giving memory back while the window stays hidden (`trim_hidden`).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Trim {
    /// Not yet.
    No,
    /// Pictures forgotten; one frame is painted so their textures go now.
    Paint,
    /// Painted: what's no longer used can be paged out.
    Page,
    /// Done, until the window is shown again.
    Done,
}

/// Edit playlist's picture, changed.
enum NewCover {
    /// A picture picked, with its image URI and the JPEG to send.
    Picked(String, Arc<[u8]>),
    /// Back to YouTube Music's own cover.
    Removed,
}

enum Dialog {
    /// `query` narrows the list down to the playlists whose names have its words.
    PickPlaylist { tracks: Vec<Track>, query: String, ticks: dialogs::Ticks },
    NewPlaylist { title: String, tracks: Vec<Track> },
    /// `thumbs`: its cover now; `cover`: what Save does to it.
    EditPlaylist { id: String, title: String, description: String, privacy: Option<String>, thumbs: Vec<crate::model::Thumb>, cover: Option<NewCover>, pending_cover: Option<Receiver<anyhow::Result<Vec<u8>>>> },
    ConfirmDelete { id: String, title: String },
    /// Clearing the cache (Settings › Storage), asked about first.
    ConfirmClearCache,
    /// Removing every download (Settings › Storage), asked about first.
    ConfirmRemoveDownloads,
    /// A large download (`count` songs to go) asked about before it starts.
    ConfirmDownload { target: Option<Target>, title: String, tracks: Vec<Track>, count: usize },
    /// An add YouTube Music refused, as some of `tracks` are in the playlist already:
    /// add them anyway, skip those, or not. `duplicates` names them, by title, when known.
    ConfirmAddDuplicates { playlist_id: String, playlist_title: String, tracks: Vec<Track>, duplicates: Vec<String> },
    /// `info` until it loads; `busy` while a change is on its way; `confirm_off` asks
    /// before turning collaboration off (that removes the collaborators).
    Collaborate { id: String, info: Option<crate::ytm::Collaboration>, busy: bool, confirm_off: bool },
    /// The artist page's About, from the card on the banner: the channel's picture and
    /// the full description, which the card only previews.
    ArtistAbout { name: String, description: String, avatar: Option<String>, subscribers: Option<u64> },
    /// Manual lyrics search and local file import for a track.
    ManualLyrics(dialogs::ManualLyrics),
    /// An album's cover at full size, over a gray of the page behind it.
    AlbumCover(dialogs::AlbumCover),
}

/// The backup-stream prompt's state: hidden until a bot-checked stream is refused,
/// dismissed once the listener answers it (either way).
#[derive(Default, PartialEq, Eq)]
enum BackupPrompt {
    #[default]
    Hidden,
    Open,
    Dismissed,
}

/// Songs picked in a list for a batch action: Ctrl-click toggles one, Shift-click a range,
/// or the Select button makes every click pick.
#[derive(Default)]
pub struct Selection {
    /// The page the picks belong to; on any other page there are none.
    pub page: Option<Page>,
    /// Row indices into that page's list.
    pub rows: std::collections::BTreeSet<usize>,
    pub anchor: Option<usize>,
    /// Select mode: a plain click picks instead of playing.
    pub active: bool,
}

impl Selection {
    pub fn on(&self, page: &Page) -> bool {
        self.page.as_ref() == Some(page) && (self.active || !self.rows.is_empty())
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Start select mode on `page` with nothing picked yet.
    pub fn start(&mut self, page: &Page) {
        *self = Self { page: Some(page.clone()), active: true, ..Self::default() };
    }

    /// Toggle row `i`, or with `range` pick every row from the last one toggled to it, as
    /// they're `shown` (a list sorted; `None` is the whole list in its order).
    pub fn pick(&mut self, page: &Page, i: usize, range: bool, shown: Option<&[usize]>) {
        if self.page.as_ref() != Some(page) {
            *self = Self { page: Some(page.clone()), ..Self::default() };
        }
        match self.anchor.filter(|_| range) {
            Some(a) => self.rows.extend(sorts::run(shown, a, i)),
            None => {
                if !self.rows.remove(&i) {
                    self.rows.insert(i);
                }
                self.anchor = Some(i);
            }
        }
    }

    /// Pick row `i` alone, as a click does with Double-click to play on.
    pub fn only(&mut self, page: &Page, i: usize) {
        *self = Self { page: Some(page.clone()), rows: [i].into(), anchor: Some(i), active: false };
    }

    /// Do what a click on row `i` was for (`widgets::row_click`): `true` when it plays.
    pub fn click(&mut self, page: &Page, i: usize, shown: Option<&[usize]>, click: widgets::RowClick) -> bool {
        match click.pick {
            Some(widgets::RowPick::Only) => self.only(page, i),
            Some(p) => self.pick(page, i, p == widgets::RowPick::Range, shown),
            None => {}
        }
        click.play
    }
}

pub struct HomeState {
    pub chips: Vec<Chip>,
    pub shelves: Vec<Shelf>,
    pub continuation: Option<String>,
    /// When the next shelves were requested (app time, s), while they load.
    pub loading_more: Option<f64>,
    pub picks_loading: bool,
    pub picks_expanded: bool,
}

/// Home's recommendation rows, grown from the listening history (the
/// HomeRecommender port): what landed per kind, and the arranged order the page
/// draws. A fetch that answers with nothing keeps what's already on screen.
#[derive(Default)]
pub struct Reco {
    because: Vec<crate::recommend::Row>,
    more_like: Vec<crate::recommend::Row>,
    your_genres: Vec<crate::recommend::Row>,
    new_genres: Vec<crate::recommend::Row>,
    /// The rows as Home draws them: a song row, an artist row and a genre row in
    /// turn, new genres last (see `recommend::arrange`).
    pub rows: Vec<crate::recommend::Row>,
    /// "New from your artists", slotted in after the first round of rows.
    pub new_from: Vec<Card>,
}

impl Reco {
    /// Rows landed (one request's worth): into their kinds, then the whole lot
    /// arranged again.
    fn land(&mut self, rows: Vec<crate::recommend::Row>) {
        for r in rows {
            match r.kind {
                crate::recommend::Kind::BecauseYouLike => self.because.push(r),
                crate::recommend::Kind::MoreLike => self.more_like.push(r),
                crate::recommend::Kind::YourGenre => self.your_genres.push(r),
                crate::recommend::Kind::NewGenre => self.new_genres.push(r),
            }
        }
        self.arrange();
    }

    fn arrange(&mut self) {
        self.rows = crate::recommend::arrange(self.because.clone(), self.more_like.clone(), self.your_genres.clone(), self.new_genres.clone());
    }
}

/// Home's local rows, straight off the listening history — Mochy's local half,
/// with its songs and albums (this fork keeps no playlists of its own to show
/// there, and artists' cards would come without covers).
#[derive(Default)]
pub struct HomeRows {
    /// The last songs played, as cards.
    pub recently_played: Vec<Card>,
    /// The most played of the last month, ranked.
    pub most_played: Vec<Track>,
    /// Old favourites drifted from.
    pub forgotten: Vec<Track>,
    /// What to pick back up: songs past the top of the fortnight and their albums.
    pub keep: Vec<Card>,
}

impl HomeRows {
    /// Whether anything of the local rows has anything to show.
    fn is_empty(&self) -> bool {
        self.recently_played.is_empty() && self.most_played.is_empty() && self.forgotten.is_empty() && self.keep.is_empty()
    }
}

pub struct Channels {
    pub resp_rx: Receiver<Resp>,
    pub audio_rx: Receiver<AudioEvent>,
    pub media_rx: Receiver<MediaControlEvent>,
}

/// Settings › Network's connection test: not run (`None`), running (`Some(None)`), or
/// its answer (works, message).
type ProxyTest = Option<Option<(bool, String)>>;

/// A hi-res source's Test: the same shape as a [`ProxyTest`], with the probe's verdict
/// (there and usable, or the reason it isn't) once it's in.
type SourceTest = Option<Option<(bool, String)>>;

/// What the one-button custom provider add learned about a link: the addon format's
/// verdict once its probe answers (`None` while it runs).
#[derive(Clone, Debug, Default)]
pub(super) struct ProviderVerdicts {
    /// The Bitchord addon format (manifest + search + stream).
    pub bitchord: Option<(bool, String)>,
}

/// A thing opened from a search, shown on the search landing with its artwork.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct RecentSearch {
    /// The search it was clicked from.
    pub query: String,
    /// What was opened; `None` for entries saved by an earlier version, which only kept
    /// the query and open the search again.
    #[serde(default)]
    pub target: Option<Target>,
    pub title: String,
    pub subtitle: String,
    pub thumb: Option<String>,
    /// An artist, whose picture is round.
    pub round: bool,
}

/// A decoded animated cover, uploaded to a texture as frames arrive.
pub struct MotionView {
    motion: std::sync::Arc<crate::motion::Motion>,
    tex: Option<egui::TextureHandle>,
    seen: u64,
    /// The width this decoder was started at: a larger view replaces it once.
    width: u32,
    /// When this view was last asked for: the least recently used one makes way at
    /// the cap, and one nothing has asked for lately is dropped outright.
    last_used: std::time::Instant,
}

impl MotionView {
    fn new(motion: std::sync::Arc<crate::motion::Motion>, width: u32) -> Self {
        Self { motion, tex: None, seen: 0, width, last_used: std::time::Instant::now() }
    }

    /// Whether the clip's clock runs: paused, the sleeve holds its last frame.
    fn set_playing(&self, on: bool) {
        self.motion.set_playing(on);
    }

    /// The newest frame as a texture, once one has been decoded, and the colours of its
    /// first frame — taken unless the song's are kept already (`known`). `None`: no
    /// frame yet.
    fn texture(&mut self, ctx: &egui::Context, known: bool) -> Option<(&egui::TextureHandle, Option<crate::art::Art>)> {
        let mut colours = None;
        if let Some((version, frame)) = self.motion.latest()
            && version != self.seen
        {
            self.seen = version;
            let image = egui::ColorImage::from_rgba_unmultiplied([frame.w, frame.h], &frame.rgba);
            // The clip is what's on screen, and a song's single and album covers can
            // differ: its first frame sets the colours (kept for the song). They stay
            // put while it plays: each theme decides whether its background moves.
            if !known
                && self.tex.is_none()
                && let Some(art) = crate::art::from_cover_frame(&image)
            {
                colours = Some(art);
            }
            match &mut self.tex {
                Some(tex) => nowplaying::overwrite(tex, image),
                None => self.tex = Some(ctx.load_texture("motion-cover", image, egui::TextureOptions::LINEAR)),
            }
        }
        self.tex.as_ref().map(|t| (t, colours))
    }
}

impl Drop for MotionView {
    fn drop(&mut self) {
        // Off screen: the decoder stops at its next frame instead of looping on.
        self.motion.stop();
    }
}

pub struct App {
    backend: Backend,
    audio: AudioHandle,
    ch: Channels,
    media: Option<Media>,
    discord: Option<crate::discord::Discord>,
    discord_enabled: bool,
    /// Last card sent to Discord, to send only real changes.
    discord_sent: Option<crate::discord::Card>,
    discord_updates: crate::discord::Updates,
    discord_edit: Option<(crate::discord::Prefs, std::time::Instant)>,
    discord_applied: Option<crate::discord::Prefs>,
    discord_artwork: crate::discord_artwork::Artwork,
    /// How the card reads: one wording for both paths, the plain IPC card and the
    /// linked account's gateway one.
    discord_prefs: crate::discord::Prefs,
    /// Fallback Discord account token (used only when no local Discord desktop app
    /// is answering over IPC): its on-demand gateway service, the token (kept in the
    /// vault), and who the account is, for the settings row.
    discord_link: Option<Arc<crate::discord_link::Service>>,
    discord_link_token: Option<String>,
    discord_link_user: Option<crate::discord_link::User>,
    /// Verifying a pasted fallback Discord token against `/users/@me`.
    discord_link_busy: bool,
    /// Inline token paste field open in Settings › Discord.
    discord_show_token: bool,
    discord_token_draft: String,
    /// Notice kept on the fallback token row after a token refusal or error.
    discord_link_notice: Option<String>,
    /// Active Rich Presence transport so switching IPC ↔ fallback gateway resets sent state.
    discord_route: integrations::DiscordRoute,
    /// The Last.fm account scrobbles go to; a sign-in in progress and its outcome.
    lastfm_user: Option<String>,
    lastfm_busy: Arc<AtomicBool>,
    lastfm_result: Arc<std::sync::Mutex<Option<Result<String, String>>>>,
    /// The play generation Last.fm last heard about, and whether it was scrobbled.
    scrobble: Option<(u64, bool)>,
    /// Generation started by a timestamped link, which is a new play, not a counted resume.
    /// Generation of a play that still owes its scrobble even when it starts past half:
    /// a new play (`report`) or a timestamped link.
    scrobble_unscrobbled_generation: Option<u64>,
    /// The ListenBrainz account scrobbles go to, plus web/token sign-in state.
    listenbrainz_user: Option<String>,
    listenbrainz_busy: Arc<AtomicBool>,
    listenbrainz_web_busy: bool,
    listenbrainz_result: Arc<std::sync::Mutex<Option<Result<String, String>>>>,
    listenbrainz_show_token: bool,
    listenbrainz_token_draft: String,
    /// The play generation ListenBrainz last heard about, its start time, accumulated
    /// listening duration (excluding seeks/pauses/buffering), and submission state.
    lb_scrobble: Option<integrations::LbScrobbleState>,
    /// Last session's song, restored paused: Play starts it from here.
    resume_at: Option<Duration>,
    /// That song came from another device's queue, so playing it here is a new play.
    resume_counts: bool,
    /// Song picked on a music video's switch while it was paused: Play starts its song
    /// version, as the switch does while it plays.
    resume_as_song: bool,
    /// Settings › Playback: last session's song plays on from where it stopped when the
    /// app opens. Pending until the first frame has taken the links it was opened with.
    resume_on_open: bool,
    resume_on_open_pending: bool,
    /// When something last played here (unix seconds), to tell whether another
    /// device has played since. When the cross-device queue was last asked for (`now`).
    listened_at: u64,
    queue_checked: Option<f64>,
    /// When Liked Music was last asked for on the window regaining focus (see
    /// `sync_server_queue`): likes changed elsewhere show, at most every ten minutes.
    liked_checked: Option<f64>,
    /// Settings › Mini player: shrink the full window while another application is in
    /// front, and expand it again when the application itself is activated.
    auto_mini_on_focus_loss: bool,
    /// The mini player was opened automatically and should expand on application
    /// activation, unless the user interacted with the mini player to focus it.
    focus_mini_active: bool,
    focus_mini_interacted: bool,
    focus_mini_restore_at: Option<f64>,
    /// Focus went elsewhere: when to turn into the mini player if it hasn't come back.
    focus_mini_switch_at: Option<f64>,
    was_focused: bool,
    /// Album / playlist / artist the queue was started from, so its card shows pause.
    queue_source: Option<Target>,
    /// The list the queue was started from (see `queue::QueueList`), kept across launches.
    queue_list: Option<queue::QueueList>,
    /// The name of a source played straight from its card, which isn't kept (see `playing_from`).
    played_title: Option<(Target, String)>,
    /// Asked to play (shuffled?) before its songs are here: a playlist's first page, or
    /// an album's or artist's songs (`Req::PlayCollection`). The number is the ask's,
    /// whose answer (`Resp::PlayQueue`) — or failure (`Resp::PlayAskFailed`) — is its own.
    play_pending: Option<(Target, bool, u64)>,
    /// Asked to queue (after the current one?) before its songs are here: the same ask as
    /// `play_pending`'s, each intent kept by its ask's number, so the two can't answer
    /// each other's requests.
    queue_pending: Vec<(Target, bool, u64)>,
    /// The last link to play or open whose answer (`Req::Link`) isn't here yet.
    link_pending: Option<Link>,
    /// The song a link is playing and where in it the link starts it, while it's started
    /// (`play_from_link`).
    link_start: Option<(String, Duration)>,
    /// The last song link in the search box that was looked up: its song, or why there's none.
    link_preview: Option<(Link, Result<Track, String>)>,
    bg: Option<Background>,
    /// The glass surfaces' blur backend, for its GPU resources' teardown and the cover
    /// feed (glass.rs).
    glass: glass::Glass,
    /// The player island's own glass: the page blurred under the pill (island_glass.rs).
    island_glass: island_glass::Glass,

    // navigation
    page: Page,
    back: Vec<Page>,
    forward: Vec<Page>,
    page_changed: f64,
    /// The page whose scroll was last opened at its top, so the reset rides only the
    /// frame a page changes — set every frame, it would pin the scroll in place.
    page_at_top: Option<Page>,
    loading: bool,
    /// The current page's request failed with nothing cached: show a retry, not a skeleton.
    load_failed: bool,
    /// The last load number handed out: the page shown's request is `page_load`, the last
    /// Home request `home_load`, so a failure for a page left meanwhile is told apart.
    loads: u64,
    page_load: u64,
    home_load: u64,
    search_text: String,
    /// The route query the box was last filled from, so clearing it isn't undone.
    search_synced: String,
    /// Past searches, newest first, for the search landing.
    recent_searches: Vec<RecentSearch>,
    /// A search whose results are on screen, waiting for the first result to be opened.
    search_pending: bool,
    /// What was typed, the search terms for it, and the songs, artists and albums it
    /// most likely means.
    suggestions: (String, Vec<crate::ytm::Suggestion>, Vec<Card>),
    /// Up to 32 query results, oldest first, scoped to the current suggestion round.
    suggest_cache: VecDeque<(String, Vec<crate::ytm::Suggestion>, Vec<Card>)>,
    /// The suggestion picked with the arrow keys, which Enter searches (or, past the
    /// terms, plays or opens).
    suggest_sel: Option<usize>,
    /// Bumped when a past search is removed or the account changes: suggestions
    /// requested before that are dropped when they arrive, rather than bring it back.
    suggest_round: u64,
    /// Removals sent and not yet confirmed: the list is asked for again once they're done.
    forgets_pending: u32,
    suggest_due: Option<f64>,

    // page data
    home: Option<HomeState>,
    home_loading: bool,
    /// Home is asked for on the next visit: none has arrived yet, the last request
    /// failed, or something changed it.
    home_stale: bool,
    /// Home's invalidation count, bumped whenever the feed goes stale, so a reply can
    /// tell whether it covers every invalidation yet (`home_asked`).
    home_revision: u64,
    /// The revision Home was last asked at: a reply clears staleness only when nothing
    /// has invalidated the feed since.
    home_asked: u64,
    /// The Home feed's generation, advanced whenever a fresh Home arrives or the music
    /// videos switch flips: a next page asked of an older feed is answered past its time.
    home_gen: u64,
    /// The Home last asked for is a mood's, not the plain feed (kept for the next launch).
    home_mood: bool,
    /// Home's recommendation rows, grown from the listening history.
    reco: Reco,
    /// When they were last asked for (app time, s), to pace the re-asks.
    reco_asked: Option<f64>,
    /// Home's local rows, off the same listening (rebuilt with the asks).
    home_rows: HomeRows,
    /// The hero pager: which card is showing, the slide under way, the swipe, and the
    /// gacha's reel (see `hero::Hero`).
    hero: hero::Hero,
    /// The songs a gacha rolls from, rebuilt with the local rows.
    gacha_pool: Vec<Track>,
    /// The hero's discoveries: what each grew from, what it found and the rest of
    /// its seed's radio — the card's own rows.
    discover: Vec<Discovery>,
    /// "All time hits", the charts page's most played, as cards.
    all_time_hits: Vec<Card>,
    /// "From the community": playlists off the artists you play, not YouTube's own.
    community: Vec<Card>,
    /// "Live shows" and "Music videos for you", off the same artists' pages.
    live_shows: Vec<Card>,
    videos_for_you: Vec<Card>,
    explore: Option<Explore>,
    /// The Moods & genres category last opened.
    mood: Option<crate::ytm::MoodPage>,
    search: Option<SearchResults>,
    /// Where a search looks: all of YouTube Music, or just your library or your uploads.
    search_scope: crate::ytm::Scope,
    /// The newest search request id (or lookup barrier); older answers are dropped.
    search_ask: u64,
    /// A search's Show all, and the search it was opened on: its full song or video list,
    /// loading more as it's scrolled. Back closes it; another search starts without it.
    search_all: Option<(String, crate::ytm::Scope, crate::backend::SearchSection)>,
    /// Albums and playlists opened lately, so going back to one shows it at once (and
    /// refreshes it quietly), and their loads under way.
    lists: Lists,
    /// Each list's chosen order, remembered.
    sorts: sorts::ListSorts,
    /// Playlists a sort was asked of, until they load in that order (or it fails).
    sorting: HashMap<String, lists::SortWait>,
    artist: Option<ArtistPage>,
    /// Subscribes and unsubscribes: the one under way, and what they settled.
    subscriptions: actions::Subscriptions,
    /// The artist shelf page that's open (a Show all): its key, title, artist's name,
    /// and either the cards or the songs it lists. One at a time — opening another
    /// artist's shelf replaces it, like `artist` does for artist pages.
    shelf: Option<ShelfPage>,
    /// A shelf page waiting for its artist page to come in (it wasn't kept), so the
    /// discography request can carry the shelf's More link.
    shelf_pending: Option<(String, String)>,
    library: Option<Library>,
    /// Playlists made here lately, with when: YouTube Music's own list takes a few
    /// seconds to have one, so a library loaded meanwhile is shown with them (#974).
    made_playlists: Vec<(Card, std::time::Instant)>,
    /// When the library was last requested; the sidebar spinner gives up after a while.
    library_requested: std::time::Instant,
    history: Option<Vec<Track>>,
    uploads: Option<Vec<Track>>,
    /// The Library's local music (see [`crate::local`]), read when the page opens or
    /// the index changes under it.
    local: Vec<Track>,
    /// The local index as this page last read it (`local::revision`).
    local_seen: u64,
    /// How many songs the last local add brought in, for a toast (set on the picker's thread).
    local_added: Arc<std::sync::Mutex<Option<usize>>>,
    /// The Downloads page, read from the download index when the page opens.
    downloads: Option<Vec<Track>>,
    /// How many of this session's saves `downloads` has (`downloads::saved_since`).
    downloads_seen: usize,
    /// Albums, playlists and selections downloading now.
    download_runs: Vec<crate::backend::DownloadRun>,
    /// The runs' veil fractions, reused by every frame and rebuilt only when they move.
    download_progress_snapshot: Arc<Vec<(String, f32)>>,
    /// Whether a collection's songs are all downloaded, by its id, as its page last
    /// found (with how many songs it had then); cleared when a download finishes.
    all_downloaded: HashMap<String, (u64, bool)>,
    /// Files chosen in the upload dialog, handed over from its thread.
    picked_uploads: Arc<std::sync::Mutex<Option<Vec<std::path::PathBuf>>>>,
    /// Settings › Advanced › Export or Import: the file picked, handed over from its thread.
    settings_file: Arc<std::sync::Mutex<Option<settings_file::Picked>>>,
    /// Preferences just imported, saved again over the ones in use as the app restarts.
    imported: Option<std::collections::BTreeMap<String, String>>,
    liked: HashSet<String>,
    ratings: ratings::Ratings,
    rating_settings: ratings::Settings,
    selection: Selection,
    account_name: Option<String>,
    account_avatar: Option<String>,
    /// The signed-in account's channels and which one is used, once Settings asked.
    channels: Option<crate::backend::Channels>,
    /// When they were last asked for (`ui.input` time).
    channels_asked: Option<f64>,
    /// The channel being switched to, named for the toast once it's done.
    switching_to: Option<String>,
    /// Last launch's playlists, shown in the sidebar until the library arrives.
    sidebar_cache: Option<Vec<Card>>,

    // playback
    /// Where long tracks (podcast episodes, mixes) were left, to pick up from there.
    resume: resume::Points,
    /// The song each playlist was played up to, for its Resume.
    left_lists: resume::Lists,
    /// The track playing, once it has started, for where it's left to be noted when another starts.
    left_from: Option<String>,
    /// The track about to start was picked (clicked, a list played, one jumped to in the
    /// queue), rather than come to by Next, the queue running on or radio: only then
    /// does a long one pick up where it was left.
    picked: bool,
    queue: Queue,
    generation: u64,
    /// Monotonic counter for assigning play and staged-gapless generation numbers without collisions.
    gen_counter: u64,
    /// Monotonic counter for the numbers given to play/queue collection asks (see
    /// `play_pending`), each answered — or ended — as its own.
    ask_counter: u64,
    /// Monotonic counter for playlist edits made here, so an answer is matched to the
    /// edit that asked for it.
    playlist_edit_counter: u64,
    /// Latest removal intent for each (playlist, song): kept from an untick through
    /// dispatch until YouTube Music answers that removal.
    removal_intents: HashMap<(String, String), u64>,
    /// Next song staged into the audio engine ahead of the current track's end for gapless playback.
    staged: Option<StagedNext>,
    buffering: bool,
    /// Unplayable songs skipped in a row; a run of them stops playback instead of
    /// racing through the queue.
    skip_streak: u32,
    /// Times the current song was reopened after its download failed.
    recoveries: u32,
    autoplay: bool,
    /// Settings › Playback › Double-click to play songs: single click selects a song row, double-click plays it.
    double_click_to_play: bool,
    /// What was played, skipped, banned and liked, kept between launches — the
    /// signal Home's local rows and recommendation rows grow from.
    listening: crate::listening::Listening,
    /// Which account's (or the signed-out) store `listening` is: the one-way key of
    /// the signed-in session it was loaded for, swapped with it at each sign-in and
    /// sign-out (see `responses.rs`), so the writes land in that scope's own file.
    listening_scope: Option<String>,
    /// The song being watched for its event, and how much of it has actually played
    /// (pauses and buffering don't count), for [`App::watch_listening`].
    watched: Option<Watched>,
    watched_frame: f64,
    /// The level volume normalization brings songs to.
    normalize: crate::audio::Normalize,
    log_volume: bool,
    /// How far a notch of the wheel, or Volume up / down, moves the volume, in percent.
    volume_step: u32,
    /// Songs end where they go silent for good.
    skip_silence: bool,
    high_quality: bool,
    backup_stream: bool,
    /// Settings › Storage › Keep played songs on disk, and the size it's kept to (GB).
    audio_cache: bool,
    audio_cache_gb: u32,
    /// Settings › Playback › Find speakers on your network, which network speakers need.
    local_network: bool,
    backup_prompt: BackupPrompt,
    reveal_backup_setting: bool,
    backup_setting_highlight_until: f64,
    /// Play an official music video as its song version when one is found.
    play_songs: bool,
    /// Show music videos moving, playing their own audio to stay in time.
    show_video: bool,
    /// The tallest a music video plays at, one of [`VIDEO_QUALITIES`].
    video_quality: u32,
    /// The video on show or on its way, by id.
    video: Option<(String, Option<crate::video::Player>)>,
    video_frame: Option<egui::TextureHandle>,
    /// Full screen fills the screen with the video, past the black bars that came with it.
    video_fill: bool,
    /// The video's picture inside those bars, as a fraction of the frame, widened frame by
    /// frame, and when it was last looked at.
    video_content: Option<egui::Rect>,
    video_content_at: f64,

    /// The glow around a video, from its colours.
    ambient_light: bool,
    glow: Option<nowplaying::Glow>,
    hide_search_videos: bool,
    /// Show music videos and video shelves in the Home feed.
    home_videos: bool,
    /// Render Home music video cards in 16:9 widescreen instead of square.
    home_video_widescreen: bool,
    /// Leave explicit songs out of lists and the queue.
    hide_explicit: bool,
    /// Podcast shows and episodes on Home, in search and in the library.
    show_podcasts: bool,
    /// Now playing's Comments panel. Off by default.
    show_comments: bool,
    /// With them, ask YouTube for its Restricted Mode too.
    restricted_mode: bool,
    /// The song version playing in place of the current music video.
    playing_as: Option<PlayingAs>,
    /// The play (its generation) whose music video is still being looked up as a song:
    /// whether a song version or the video plays isn't known yet.
    song_lookup: Option<u64>,
    /// The Song/Video switch's choice for the current play, apart from the "Show music
    /// videos" setting. A new play starts from the setting again.
    video_choice: Option<VideoChoice>,
    /// Songs' music videos, for the Song/Video switch: looked up once each (`None`: it has
    /// none, or the answer hasn't come yet).
    music_videos: HashMap<String, Option<crate::ytm::MusicVideo>>,
    /// Where the music plays ("Play on"), and its name, for when it's not there; and the
    /// sound cards last listed there.
    destination: crate::destination::Destination,
    destination_name: String,
    output_devices: Vec<crate::audio::OutputDevice>,
    /// The two devices the switch shortcut jumps between (Settings > Playback pins them; the
    /// shortcut is unset until it's picked). Sound cards alone, never the same one twice, and
    /// these belong to this computer like the picked device does.
    pinned_a: Option<Pin>,
    pinned_b: Option<Pin>,
    /// The sound cards the pin pickers offer, listed when one opens. Kept apart from
    /// `output_devices`, which is listed around the device playing.
    pin_devices: Vec<crate::audio::OutputDevice>,
    /// When speakers were last wanted here (the "Play on" menu up, or the setting turned on):
    /// with the music playing on this computer, looking for them stops a while after.
    speakers_wanted: Option<std::time::Instant>,
    output_mode: crate::audio::OutputMode,
    asio_device: Option<String>,
    asio_device_name: String,
    asio_devices: Vec<crate::audio::OutputDevice>,
    /// Whether the ASIO driver list has been enumerated, empty result included: an
    /// empty registry would otherwise re-enumerate on every filtered frame.
    asio_enumerated: bool,
    bit_perfect: bool,
    lock_volume: bool,
    radio_pending: bool,
    /// Radio seeds this session's autoplay has already grown from, so the queue
    /// drifts forward rather than orbiting one station (not kept: a fresh session
    /// may want the same station back).
    used_radio_seeds: std::collections::VecDeque<String>,
    /// When autoplay may ask again after an answer that landed nothing — a dead
    /// station must not become a request a frame.
    radio_retry_at: Option<std::time::Instant>,
    seek_drag: Option<f32>,
    /// The mouse wheel over a seek bar: where it's seeking to until it rests.
    seek_wheel: seek_wheel::SeekWheel,
    /// The mouse wheel over a cover, which sets the volume.
    volume_wheel: volume_wheel::VolumeWheel,

    // visuals
    art_key: Option<String>,
    /// `art_key`'s song got no cover: asked again next time, in case it was the network.
    art_uncovered: bool,
    art_changed: f64,
    /// The animated cover found for each song asked this session, per song id. Filled
    /// by Apple's lookup (ytm-rs's `canvas`, which remembers its answers on disk) or
    /// Spotify's canvas fallback.
    canvas_covers: std::collections::HashMap<String, String>,
    /// Songs whose Apple lookup is done, found or not: a miss hands the song to
    /// Spotify's canvas.
    canvas_apple_done: std::collections::HashSet<String>,
    /// Apple animated-cover lookups already in flight.
    canvas_apple_waiting: std::collections::HashSet<String>,
    /// Songs Spotify had nothing for when last asked, and when: asked again after a
    /// while, since a lookup can fail on a network hiccup rather than for good.
    canvas_missed: std::collections::HashMap<String, std::time::Instant>,
    /// Spotify canvas lookups already in flight.
    canvas_waiting: std::collections::HashSet<String>,
    /// Spotify's canvas for the song, asked for the lyrics panel's backdrop alone —
    /// looked up whatever Apple's sleeve found, the way BitChord-PC's LyricsPanel
    /// reads it, and remembered separately from the sleeve's own map.
    canvas_lyrics: std::collections::HashMap<String, String>,
    /// Lyrics canvas lookups already in flight.
    canvas_lyrics_waiting: std::collections::HashSet<String>,
    /// Songs the lyrics canvas had nothing for, and when: asked again after a while.
    canvas_lyrics_missed: std::collections::HashMap<String, std::time::Instant>,
    /// Lyrics canvas asks that broke, and when: a brief backoff, not an absence —
    /// the song might have a canvas the moment the breakage heals.
    canvas_lyrics_failed: std::collections::HashMap<String, std::time::Instant>,
    /// The song whose album was last asked for (`ask_album`): once a play.
    album_asked: Option<String>,

    /// Decoders for the animated covers on screen.
    motion_views: std::collections::HashMap<String, MotionView>,
    /// Settings › Artist pages: the listener's own signature service, or empty.
    signature_api: String,
    /// Signatures already uploaded, by name key (`artist_signature::key`).
    signature_tex: std::collections::HashMap<String, egui::TextureHandle>,
    /// Signatures fetched but not yet uploaded, keyed the same way.
    signature_images: std::collections::HashMap<String, (usize, usize, Vec<u8>)>,
    /// Names the service had nothing for, and when: asked again after a minute.
    signature_missed: std::collections::HashMap<String, std::time::Instant>,
    /// Signature lookups already in flight.
    signature_waiting: std::collections::HashSet<String>,
    /// Settings › Music sources: the listener's Bitchord addon links, in the order given.
    hires_sources: Vec<String>,
    /// Each addon's on/off switch, parallel to [`Self::hires_sources`].
    hires_enabled: Vec<bool>,
    /// The "+ Add a source" row is open.
    hires_adding: bool,
    /// What's typed in that row, before it's added.
    hires_draft: String,
    /// Focus the draft row as soon as it opens.
    hires_focus: bool,
    /// Each source's Test (by the link as typed), the way the proxy test runs: a slot
    /// the check's thread fills while the page draws — `None` not run, `Some(None)`
    /// running, `Some(Some(..))` the verdict. Keyed by the link, so edits start fresh.
    hires_tests: HashMap<String, Arc<std::sync::Mutex<SourceTest>>>,
    /// Ask the addons for Dolby Atmos renditions.
    prefer_atmos: bool,
    /// Windows source-quality preference (Auto, Atmos, Stereo).
    #[cfg(windows)]
    windows_quality: crate::backend::WindowsQuality,
    /// Windows displays explicitly opted into DD+ passthrough, by endpoint id.
    #[cfg(windows)]
    windows_receiver_endpoints: Vec<String>,
    /// Debounced tracker for settled Windows route/capability changes.
    #[cfg(windows)]
    windows_route: WindowsRouteTracker,
    /// Settings › Music sources: whether the whole Bitchord addons row is on, and
    /// JioSaavn's provider row, ported from Mochy-Music.
    addons_on: bool,
    youtube_on: bool,
    /// The sources' priority: which is tried before which, as the rows list them.
    source_order: Vec<crate::backend::MusicSource>,
    /// Settings › Music sources: JioSaavn's provider is on, and the stream quality its
    /// row picked.
    jiosaavn: bool,
    jiosaavn_quality: crate::providers::SaavnQuality,
    /// The "+ Add a custom provider" row is open.
    provider_adding: bool,
    /// What's typed in that row, before it's added.
    provider_draft: String,
    /// Focus the draft row as soon as it opens.
    provider_focus: bool,
    /// Each link's add-probe, by the link as typed: a slot the
    /// check's thread fills while the page draws.
    provider_tests: HashMap<String, Arc<std::sync::Mutex<Option<Option<ProviderVerdicts>>>>>,
    /// What the last add found, so it stays on the page after the row closes.
    provider_last: Option<ProviderVerdicts>,
    /// JioSaavn's Test, the way the hi-res sources' run.
    saavn_test: Arc<std::sync::Mutex<SourceTest>>,
    /// What the playing stream is (codec, rate, depth, size), when a hi-res source
    /// supplied it, with the generation it belongs to.
    audio_info: Option<(u64, crate::hires::Info)>,
    /// Stats for nerds: show the codec, sample rate and bitrate of what's playing at
    /// the foot of the cover in Now playing, whatever the source.
    show_nerd_stats: bool,
    /// What `generation`'s decoder is being fed, whatever the source.
    stream_stats: Option<(u64, crate::stream::Stats)>,
    /// A background upgrade from YouTube to a hi-res copy is under way.
    upgrading_quality: bool,
    /// The last upgrade event said a copy actually landed.
    upgraded_quality: bool,
    /// The pending "Upgrade quality" ask's identity: each ask its own, so only its
    /// own close may report a miss — the aggregate indicator never speaks for it.
    upgrade_asked: Option<u64>,
    /// Monotonic counter for the numbers given to manual quality asks.
    upgrade_ask_counter: u64,
    /// Play YouTube first and upgrade to hi-res in the background, instead of waiting
    /// for the addons before the song starts.
    disable_direct_stream: bool,
    accent: Color32,
    /// The still cover of the song playing, as the accent and background were last set
    /// from it (`art_key` says whose it is).
    track_art: Option<crate::art::Art>,
    /// Settings › Appearance: pages take their background and accent colours from
    /// artwork. Off (the default) nothing adapts; on, an artist, album or playlist
    /// page wears its own artwork's colours, and every other page stays as it stands.
    dynamic_colours: bool,
    /// With `dynamic_colours` on, the playing song's artwork colours stand in for the
    /// page's own, so an artist page wears them even while another artist's plays.
    dynamic_playing: bool,
    /// The pages' artwork colours (the palette pass's `Art`) and the cover they were
    /// taken from, by the page's id, kept once a fetch lands while `dynamic_colours`
    /// shows them. The cover is the revision: a page that changed its art asks again.
    page_arts: HashMap<String, (String, crate::art::Art)>,
    /// The cover each page's artwork colours were asked for already this visit, by the
    /// page's id, so a miss isn't asked again every frame; a new visit clears it so a
    /// failure can retry, and a page whose art changed asks under its new cover.
    page_art_asked: HashMap<String, String>,
    /// The latest cover each page's artwork colours are for, whether asked for or
    /// already cached, by the page's id. Unlike `page_art_asked` it survives a visit,
    /// so a late answer for a cover the page has since replaced is told apart.
    page_art_want: HashMap<String, String>,
    /// What the background's colours wear: the source's key and its art, so the shader
    /// is fed once per change (`set_art` starts a crossfade) and the pages' full-bleed
    /// headers melt into the same colours.
    worn: Option<(String, crate::art::Art)>,
    /// First-frame colours by song, kept when a decoder goes away.
    clip_art: std::collections::HashMap<String, crate::art::Art>,
    /// The frame just drawn had the playing song's animated cover up.
    clip_shown: bool,
    /// The song whose visible clip supplies the accent and background.
    clip_leads: Option<String>,
    /// Selected theme preset (see `preset.rs`).
    theme_id: String,
    /// Preset whose chrome (glass, corner radius) is installed in the egui style.
    chrome_applied: Option<String>,
    /// Light or dark pages (the ytm-rs theme's; see `light_pages`).
    appearance: theme::Appearance,
    anim_bg: bool,
    reactive_bg: bool,
    pub disable_blur: bool,
    /// The play button and volume slider in the accent colour, like the progress line.
    accent_controls: bool,
    /// The time left in place of the song's length beside a running time (click the time).
    time_left: bool,
    /// On a wide song list, the artists in a column of their own instead of under the title.
    artist_column: bool,
    /// Skip the parts of music videos SponsorBlock marks as not music.
    sponsorblock: bool,
    /// How songs run into each other, and how pausing, playing and skipping fade
    /// (Settings › Playback's Transition section; see `crate::transition`).
    transition: crate::transition::Settings,
    /// The equalizer: whether it's on, its bands (dB) and whether it keeps clear of clipping.
    eq_on: bool,
    eq_gains: crate::audio::eq::Gains,
    eq_no_clip: bool,
    /// Playback speed: whether it's on (saved, and it puts a button in the player bar),
    /// and the speed (not saved: 1× each launch).
    tempo_on: bool,
    speed: f32,
    /// Speed changes the tempo only, not the pitch (saved; on unless switched off).
    keep_pitch: bool,
    /// The reverb, 0 (off) to 100: not saved either, so it's never left on unnoticed
    /// for every song. Its room is saved, as a taste.
    reverb: u8,
    reverb_room: crate::audio::reverb::RoomSize,
    /// The next song starts because this one is ending: crossfade into it.
    handoff: Option<crate::audio::Blend>,
    /// The handoff just begun, for the play that starts the next song to pick up.
    pending_mix: Option<MixFrom>,
    /// The song an Automix handoff came from, shown until the next one is louder.
    mix_from: Option<MixFrom>,
    /// Last natural finish, for radio continuation and Discord presence.
    finished_generation: Option<u64>,
    /// This generation must not advance automatically after its sleep timer fires.
    sleep_blocked_generation: Option<u64>,
    /// The sleep timer, when it's set (not saved).
    sleep: Option<Sleep>,
    /// SponsorBlock segments for a video, and when one was last skipped.
    segments: Option<(String, Vec<crate::sponsorblock::Segment>)>,
    segment_skipped: Option<std::time::Instant>,
    /// YouTube's "Most replayed" graphs this run, by video id: `None` while one is on its
    /// way, or when the video has none.
    heatmaps: HashMap<String, Option<crate::heatmap::Heatmap>>,
    /// Background animation clock: advances only while music plays, so pausing
    /// freezes the motion instead of jumping when resumed.
    bg_time: f64,
    last_frame: f64,
    search_rect: Option<egui::Rect>,
    search_focused: bool,
    /// Give the search box its focus back (removing a past search takes it away).
    search_refocus: bool,
    /// A past search was removed during the current press: the rows below slide up
    /// under the held pointer, and must not go too.
    forget_held: bool,
    /// The past search being removed (its token) and when: it folds away first.
    forgetting: Option<(String, f64)>,
    /// Smooth scrolling: wheel distance still to be scrolled, or a touchpad coast.
    wheel: wheel::Glide,

    // now playing
    np_open: bool,
    np_tab: NpTab,
    suggested: suggested::State,
    /// Settings › Content: the suggested songs under your own playlists.
    playlist_suggestions: bool,
    /// Settings › Appearance: the backdrop now playing uses, when it isn't the theme's
    /// own (`None`), without editing a theme.
    np_bg: Option<crate::preset::BgMode>,
    /// Settings › Appearance: Now playing's edge volume as the half disc pressed on
    /// the window's border, rather than the bar (the default) the view grew up with.
    np_vol_dial: bool,
    /// Settings › Appearance: how the spectrum is drawn at Now playing's foot (Sonora's
    /// visualizer, ported); Off leaves it out.
    np_visualizer: visualizer::Style,
    /// The visualizer's eased levels and how far they've come into view (not saved).
    visualizer: visualizer::Drive,
    /// A queue row being dragged to a new place (see `row_drag`).
    row_drag: Option<row_drag::RowDrag>,
    /// Settings › Appearance: the covers Apple Music moves (where it has a clip for the
    /// song or its album) move here too, in Now playing and on artist pages.
    animated_covers: bool,
    /// Settings › Connections: Spotify's canvas behind the lyrics panel, once signed
    /// in to Spotify (BitChord-PC's CanvasToggle).
    spotify_canvas: bool,
    /// Settings › Appearance › Visual preset: which bundle set the visual settings, so
    /// the dropdown can say so until one of them is changed by hand.
    visual: theme::VisualPreset,
    /// Settings › Appearance: no UI transition takes time — panels, hovers and the
    /// now-playing slide land at once, and a record cover doesn't spin.
    reduce_motion: bool,
    /// Whether scrolling with the trackpad pulls a page past its ends and springs it back (macOS only).
    rubber_band: bool,
    /// Settings › Appearance: the shadow and glow under the cover in Now playing.
    cover_fx: bool,
    /// Settings › Appearance: the theme's blur and glow on the lyrics in Now playing.
    lyric_fx: bool,
    /// Settings › Appearance: the light lyrics renderer (Sonora's) — whole words, a
    /// clipped sweep, one eased scroll, no per-letter work. Barebones sets it.
    lyric_light: bool,
    /// Settings › Appearance: which look the synced lyrics wear
    /// (`preset::lyric_looks`), as the id the setting stores. Only the lyrics take it
    /// on — the rest of the app keeps the theme it has.
    lyric_look: String,
    /// The look's lyrics with the effects off (see `lyric_fx`): kept here so its
    /// address is stable — the karaoke view caches its layout by it.
    plain_style: Option<(&'static str, crate::preset::LyricStyle)>,
    /// The keyboard shortcuts, and one being picked in Settings (see `keybinds`).
    keybinds: keybinds::State,
    queue_open: bool,
    /// The side Up next's width, as its left edge was last dragged to.
    queue_w: f32,
    fullscreen: bool,
    /// Full screen is the video alone, its controls showing while the pointer moves.
    video_full: bool,
    /// The mini player: the window shrunk to a strip.
    mini: mini::Mini,
    /// Every source's lyrics for the current song (by video ID).
    lyrics: Option<(String, Arc<LyricsSet>)>,
    /// Whether the current song's lyrics were manually chosen or imported by the user.
    lyrics_custom: bool,
    /// Monotonic counter for matching manual lyrics search responses.
    manual_lyrics_gen: u64,
    /// Custom-lyrics saves and resets per song, so a late answer doesn't undo a newer one.
    lyric_edits: lyrics_ask::LyricEdits,
    /// Romanization/translation for one source's lines: (video ID, source key, language, extras).
    lyrics_extras: Option<Arc<(String, String, String, crate::translate::Extras)>>,
    /// The lyrics' decoration key with the identity it was hashed at (see `synced`).
    decorations_key: Option<(u64, u64)>,
    /// Which extras are in hand or not needed for the shown lyrics, so each is requested once.
    extras_asked: Option<playback::ExtrasAsked>,
    /// Bumped by every extras request, and when the shown lyrics change under one still on
    /// its way (a custom pick, a reset), so only the latest request's answer is shown.
    lyrics_extras_gen: u64,
    /// When the playing song's lyrics are asked for (`ask_lyrics`).
    lyrics_ask: lyrics_ask::LyricsAsk,
    show_roman: bool,
    roman_only: bool,
    show_trans: bool,
    /// Synced lyrics animate at the screen's refresh rate rather than 60 fps.
    lyrics_full_rate: bool,
    lyric_prefs: lyric_prefs::Prefs,
    lyric_view: karaoke::View,
    lyric_clock: lyric_prefs::Clock,
    /// Rotation of a "record" cover (radians); advances only while playing.
    record_angle: f64,

    // account / misc
    logged_in: bool,
    /// The Spotify transfer, running on the network runtime.
    transfer: Arc<crate::transfer::Transfer>,
    xfer: transfer::Setup,
    /// Recognize song (Shazam): what it's doing or found.
    recognize: Arc<crate::recognize::Recognizer>,
    /// It paused our playback to listen; play again once it has.
    recognizing: recognize::Recognizing,
    /// Whether the window runs under Wayland, refreshed each frame (it can't be raised
    /// or focused there; the recognize card brings the app back without a frame at hand).
    wayland: bool,
    /// Listen together: the room we're in, if any.
    jam: jam::Session,
    /// BitChord LAN Connect host & UI state, and the Mochy Link hub.
    connect: connect::ConnectUi,
    /// The phone this computer steers, and this computer's own queue set aside
    /// while the player shows the phone's (mochy_link).
    steer: Option<steer::Steer>,
    /// Listen together: the relay to use; empty for the app's own.
    jam_server: String,
    /// This device's ids on the relay. They are derived from the data directory the first
    /// time and kept, so a reconnect joins as the same member rather than a stranger.
    jam_user: String,
    jam_device: String,
    signing_in: Arc<AtomicBool>,
    cookie_import_open: bool,
    cookie_input: String,
    toast: Option<(String, f64)>,
    /// What the toast up now can undo.
    undo: Option<undo::Undo>,
    /// Removals from the library sent and not answered yet.
    library_removals: undo::LibraryRemovals,
    /// The folder a toast's Open folder opens, with the toast it's for (an export's).
    toast_folder: Option<(String, std::path::PathBuf)>,

    // updates
    updater: Option<crate::update::Updater>,
    /// What Settings › Storage measures and clears.
    storage: crate::cache::Storage,
    /// Updates from the nightly channel rather than stable.
    update_nightly: bool,
    /// When the last automatic update check ran (app time, s).
    update_checked: Option<f64>,
    update_announced: std::collections::HashSet<String>,
    /// The newest .deb version whose "update is out" dialog was shown, so it isn't
    /// re-announced on every check (the sidebar keeps saying so until it's installed).
    update_seen: Option<String>,
    /// Release notes dialog (update ready, or "See all notes").
    notes_dialog: Option<notes::NotesDialog>,
    /// Version whose "Updated to" card is showing, on the first launch after an update.
    whats_new: Option<String>,
    /// The user picked "Restart to update": install on exit, then relaunch.
    restart_for_update: bool,
    /// Settings › Network: the saved proxy setting (`proxy::active()` is this run's),
    /// the mode picked on the page, the custom address being typed, its error, and
    /// the last connection test (`Some(None)` while one runs).
    proxy_saved: crate::proxy::Setting,
    proxy_mode: crate::proxy::Setting,
    proxy_url: String,
    proxy_error: Option<String>,
    proxy_test: Arc<std::sync::Mutex<ProxyTest>>,
    /// Close and start again (the proxy changed).
    restart_app: bool,
    /// The media controls' cover as a local file (video id, `file://` path), fetched
    /// through the proxy: Windows would otherwise download the URL itself, directly.
    media_cover: Arc<std::sync::Mutex<Option<(String, String)>>>,

    // window
    /// The language picked in Settings (`None`: the system's), saved; this run shows
    /// [`crate::i18n::current`] until the next start.
    language: Option<String>,
    /// Clicking × hides the window to the tray instead of quitting.
    close_to_tray: bool,
    /// A left click on the tray icon plays or pauses instead of bringing the window back
    /// (Windows and macOS: on Linux a click always opens the icon's menu).
    tray_click_plays: bool,
    /// When a tray click that plays or pauses came, while it may still turn out a double-click.
    tray_click: Option<std::time::Instant>,
    /// Linux, Wayland session: an X11 window from the next start, so the mini player can
    /// stay above other windows.
    mini_x11: bool,
    /// Launch at login, read from the OS once at startup and written through
    /// `crate::autostart` (the OS keeps the truth; see `autostart.rs`).
    launch_at_login: bool,
    /// Settings › Window: draw with wgpu (Vulkan) from the next start (renderer.rs).
    pub(super) wgpu_renderer: bool,
    /// The app icon (`appicon::ALL` id) shown on the window and in the tray.
    app_icon: &'static str,
    /// The tray icon, up from the first frame (ForkChord's tray: Open, transport,
    /// Launch at login, Quit). None when it couldn't be had, or the session is --no-tray.
    tray: Option<crate::tray::Tray>,
    /// When the tray icon was last registered (Windows re-registers it now and then).
    #[cfg_attr(not(windows), allow(dead_code))]
    tray_registered_at: Option<std::time::Instant>,
    /// After a failed icon registration, don't try again until then (one attempt per
    /// re-register interval, not per frame).
    tray_retry_at: Option<std::time::Instant>,
    /// What the tray's Play/Pause label last said, so it only changes with the player.
    /// This session runs without any tray icon (--no-tray): × quits for real.
    tray_off: bool,
    /// Why the tray can't work on this system (`tray::Unsupported`), shown under the
    /// setting.
    tray_error: Option<String>,
    /// Frames left to keep re-asserting a show (some shells drop the first one).
    show_asserts: u8,
    /// When this copy started, so a close that arrives moments later can be told
    /// apart from a user's click on ×.
    started_at: std::time::Instant,
    /// Closing for real (Quit from the tray, restart to update): don't hide.
    exiting: bool,
    /// Minimized, or hidden in the tray: the window's geometry isn't worth saving.
    window_hidden: bool,
    /// The full window is up but can't be seen: other windows cover it, or it's on
    /// another virtual desktop. Its geometry is still worth saving.
    occluded: bool,
    /// Tells winit when the window gets covered or uncovered, where the OS doesn't (Windows).
    occlusion: crate::occluded::Watch,
    /// When the app last saved (`save_hidden`).
    last_saved: std::time::Instant,
    /// When the window was last hidden (`trim_hidden`).
    hidden_since: Option<std::time::Instant>,
    /// How far giving memory back has got while hidden.
    trim: Trim,
    /// Settings › Window: a notification for each new song while the window is in the background.
    song_notifications: bool,
    /// Settings › Window: the song in the OS's media controls, which take play and pause from there.
    media_controls: bool,
    /// Made when first needed.
    notifier: Option<crate::notify::Notifier>,
    /// The playback generation last looked at for a notification, and its song.
    notified: Option<(u64, String)>,
    /// The window is behind the tray icon (a close with "Close to tray" on).
    hidden_to_tray: bool,
    /// eframe's saved window geometry ("window") from the last time it was visible.
    good_window: Option<String>,
    /// The sidebar is a narrow icon rail.
    sidebar_collapsed: bool,
    /// The sidebar playlists' order (by id), and the ones hidden from it.
    playlist_order: Vec<String>,
    hidden_playlists: HashSet<String>,
    /// Playlists kept at the top of the sidebar and Library › Playlists, last pinned first.
    pinned: Vec<String>,
    /// The collection page whose inline search is open, and what's typed in it.
    coll_search: Option<(String, String)>,
    /// What's typed into Settings' own search box, which hides the rows it doesn't
    /// match. Session-only: a new visit starts clean.
    settings_search: String,
    /// Settings: open (a sheet over the page), the category on show, and what its search
    /// box is looking for.
    settings_open: bool,
    settings_tab: pages::SettingsTab,
    /// In a narrow window, a category rather than the list of them.
    settings_page: bool,
    /// The command palette (Ctrl+K).
    palette: palette::Palette,
    actions: Vec<Action>,
    dialog: Option<Dialog>,
    /// What the Add to playlist dialog's Done sent, until YouTube Music answers.
    done_adds: dialogs::DoneAdds,
    /// Home sections hidden from their ⋮ menu, by their title as shown.
    hidden_home: Vec<String>,
    /// Songs hidden from their menu, by id: the queue skips them. Shared with the menus
    /// (`widgets::song_hidden`).
    pub hidden_tracks: Arc<HashSet<String>>,
    share_pending: Option<String>,
    smoke: Option<String>,
    /// The one part of egui's memory that's saved (see `save`).
    zoom: f32,
}

/// A pinned device: where it plays, and its name as it was picked.
pub(super) type Pin = (crate::destination::Destination, String);

/// A pinned device from its saved keys: where it plays and its name together, an empty
/// id meaning nothing pinned.
fn pinned(id: Option<String>, name: Option<String>) -> Option<Pin> {
    let id = id.filter(|i| !i.is_empty())?;
    Some((crate::destination::Destination::parse(&id), name.unwrap_or_default()))
}

/// The two pins as saved, the second let go when it's the first again: switching between
/// them would go nowhere, and its picker doesn't offer the other pin's device.
fn distinct_pins(a: Option<Pin>, b: Option<Pin>) -> (Option<Pin>, Option<Pin>) {
    let b = b.filter(|b| a.as_ref().is_none_or(|a| a.0 != b.0));
    (a, b)
}

/// The equalizer's bands as saved: ten comma-separated dB values.
fn parse_gains(s: &str) -> Option<crate::audio::eq::Gains> {
    let mut out = [0.0; 10];
    let mut parts = s.split(',');
    for g in &mut out {
        *g = parts.next()?.trim().parse::<f32>().ok().filter(|v| v.is_finite())?.clamp(-crate::audio::eq::MAX_DB, crate::audio::eq::MAX_DB);
    }
    parts.next().is_none().then_some(out)
}

#[cfg(windows)]
const WINDOWS_QUALITY_KEY: &str = "windows_quality";
#[cfg(windows)]
const WINDOWS_RECEIVER_ENDPOINTS_KEY: &str = "windows_receiver_endpoints";
#[cfg(windows)]
const WINDOWS_ROUTE_DEBOUNCE_SECS: f64 = 0.4;

/// Windows source quality as saved. Automatic is the fresh default; an old
/// `prefer_atmos=1` keeps Atmos, while `prefer_atmos=0` was saved by default and
/// becomes Automatic unless an explicit stereo choice exists.
#[cfg(any(windows, test))]
fn windows_quality_key(saved: Option<&str>, legacy_prefer_atmos: Option<&str>) -> &'static str {
    match saved {
        Some("atmos") => "atmos",
        Some("stereo") => "stereo",
        Some("auto") => "auto",
        _ => match legacy_prefer_atmos {
            Some("1") => "atmos",
            Some("stereo") => "stereo",
            _ => "auto",
        },
    }
}

#[cfg(any(windows, test))]
fn windows_quality_from_key(key: &str) -> crate::backend::WindowsQuality {
    use crate::backend::WindowsQuality;
    match key {
        "atmos" => WindowsQuality::Atmos,
        "stereo" => WindowsQuality::Stereo,
        _ => WindowsQuality::Auto,
    }
}

#[cfg(any(windows, test))]
fn windows_quality_key_of(quality: crate::backend::WindowsQuality) -> &'static str {
    use crate::backend::WindowsQuality;
    match quality {
        WindowsQuality::Auto => "auto",
        WindowsQuality::Atmos => "atmos",
        WindowsQuality::Stereo => "stereo",
    }
}

/// Remembered display endpoints, one cpal WASAPI id per line.
#[cfg(any(windows, test))]
fn parse_receiver_endpoints(saved: &str) -> Vec<String> {
    saved.lines().map(str::trim).filter(|id| !id.is_empty()).map(str::to_owned).collect()
}

/// What the Windows route recheck depends on: the play, selected endpoint,
/// spatial format, immersive eligibility, quality preference, and receiver
/// eligibility. Source stream changes and renderer route changes are excluded.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowsRouteKey {
    generation: u64,
    endpoint_id: Arc<str>,
    spatial: Option<Arc<str>>,
    immersive: bool,
    quality: crate::backend::WindowsQuality,
    receiver: bool,
}

/// Debounces capability changes so a transient reopen or endpoint switch only
/// sends one current-track recheck once the state has settled.
#[cfg(any(windows, test))]
#[derive(Default)]
struct WindowsRouteTracker {
    last: Option<WindowsRouteKey>,
    pending: Option<(WindowsRouteKey, f64)>,
}

#[cfg(any(windows, test))]
impl WindowsRouteTracker {
    fn clear_pending(&mut self) {
        self.pending = None;
    }

    fn pending_deadline(&self, debounce: f64) -> Option<f64> {
        self.pending.as_ref().map(|(_, since)| since + debounce)
    }

    fn is_new_generation(&self, key: &WindowsRouteKey) -> bool {
        !self.last.as_ref().is_some_and(|last| last.generation == key.generation)
    }

    /// Arm a debounced recheck for the settled key when the backend reports that
    /// its lookup was cancelled by a transient policy change.
    fn arm_retry(&mut self, key: WindowsRouteKey, now: f64) {
        if self.pending.is_none() && self.last.as_ref() == Some(&key) {
            self.pending = Some((key, now));
        }
    }

    /// Returns true when the backend should evaluate the observed state: once for
    /// a new play whose key differs from the backend's applied policy, once for a
    /// change stable for `debounce` seconds, and once when a pending change
    /// settles back on the baseline that its transient excursion cancelled.
    /// Matching a new play's applied policy keeps the baseline silent.
    fn observe(&mut self, key: WindowsRouteKey, applied_matches: bool, now: f64, debounce: f64) -> bool {
        if self.is_new_generation(&key) {
            self.last = Some(key);
            self.pending = None;
            return !applied_matches;
        }
        if let Some((pending, since)) = &self.pending {
            if pending == &key {
                if now - *since >= debounce {
                    self.last = Some(key);
                    self.pending = None;
                    true
                } else {
                    false
                }
            } else {
                self.pending = Some((key, now));
                false
            }
        } else if self.last.as_ref() == Some(&key) {
            false
        } else {
            self.pending = Some((key, now));
            false
        }
    }
}

/// The song an Automix handoff came from. Its last stretch is still what you hear
/// while the next one eases in, so the player keeps showing it (with its art and
/// lyrics) until the next song is the louder of the two rather than switching at
/// the first beat of the blend.
pub(super) struct MixFrom {
    pub(super) track: Track,
    /// Its length and the handoff's length, in seconds.
    pub(super) total: f32,
    pub(super) mix: f32,
    /// The audio thread has taken the handoff: the position reads the next song's again.
    pub(super) started: bool,
    /// The player has handed the screen to the next song. The mix keeps running after
    /// that, with this song's tail under it, so the "Mixing" caption stays until its end.
    pub(super) released: bool,
}

impl App {
    pub fn new(
        backend: Backend,
        audio: AudioHandle,
        ch: Channels,
        media: Option<Media>,
        bg: Option<Background>,
        glass: glass::Glass,
        no_tray: bool,
        storage: Option<&dyn eframe::Storage>,
    ) -> Self {
        let get = |k: &str| storage.and_then(|s| s.get_string(k));
        // Dev hook: YTM_FONT=<font name> tries a font without saving it. Nothing is
        // forced on a fresh install: the theme's own font shows until the listener
        // picks one.
        theme::set_font_choice(&dev_var("YTM_FONT").map(str::to_owned).or_else(|| get("font")).unwrap_or_default());
        theme::set_lyric_font_choice(&get("lyric_font").unwrap_or_default());
        let discord_enabled = get("discord_enabled").is_none_or(|v| v == "1");
        let discord_prefs = get("discord")
            .and_then(|s| crate::discord::Prefs::from_saved(&s))
            .unwrap_or_else(|| crate::discord::Prefs::migrated(&get("discord_options").unwrap_or_default()));
        let (discord_dir, pictures) = (backend.data_dir().to_owned(), discord_prefs.images.clone());
        backend.spawn(async move {
            let _ = tokio::task::spawn_blocking(move || crate::discord_artwork::prune_custom(&discord_dir, &pictures)).await;
        });
        let app_icon = crate::appicon::load(backend.data_dir());
        let wgpu_renderer = crate::renderer::load(backend.data_dir()) == crate::renderer::Renderer::Wgpu;
        // Updates reinstall the shortcuts with the chosen icon, which the installer
        // gives them now: this keeps them pointed at this exe's icon file (appicon.rs).
        crate::appicon::sync_shortcuts(app_icon, backend.data_dir());
        crate::downloads::init(backend.data_dir(), &get("download_dir").unwrap_or_default(), crate::downloads::FileFormat::from_key(&get("download_format").unwrap_or_default()));
        crate::lastfm::init(backend.data_dir());
        crate::listenbrainz::init(backend.data_dir());
        crate::local::init(backend.data_dir());
        let logged_in = backend.is_logged_in();
        saved::reset(logged_in);
        // Before any request: a song started at launch (dev hooks) must see this setting.
        backend.set_high_quality(get("high_quality").is_none_or(|v| v == "1"));
        let backup_stream = get("backup_stream").is_some_and(|v| v == "1");
        backend.set_backup_stream(backup_stream);
        let audio_cache = get("audio_cache").is_some_and(|v| v == "1");
        let audio_cache_gb = get("audio_cache_gb").and_then(|v| v.parse().ok()).filter(|g| crate::audio_cache::CAPS_GB.contains(g)).unwrap_or(crate::audio_cache::DEFAULT_GB);
        backend.set_audio_cache(if audio_cache { crate::audio_cache::cap_bytes(audio_cache_gb) } else { 0 });
        let hide_explicit = get("hide_explicit").is_some_and(|v| v == "1");
        let restricted_mode = get("restricted_mode").is_some_and(|v| v == "1");
        backend.set_hide_explicit(hide_explicit, restricted_mode);
        let show_podcasts = get("podcasts").is_some_and(|v| v == "1");
        let show_comments = get("comments").is_some_and(|v| v == "1");
        let home_videos = get("home_videos").is_some_and(|v| v == "1");
        crate::ytm::set_podcasts(show_podcasts);
        // Before any request: a song started at launch must see the addon sources too.
        // They live in their own atomically-written file (see `sources`), which says
        // the last word whenever it exists — empty included, or removals would come
        // back from app.ron's older copy. app.ron is only the first run's, before
        // that file exists.
        let (hires_source, hires_disabled_saved) = match crate::sources::load(backend.data_dir()) {
            Some(s) => (s.hires_source, s.hires_disabled),
            None => (get("hires_source").unwrap_or_default(), get("hires_disabled").unwrap_or_default()),
        };
        let hires_sources: Vec<String> = dedupe_hires(hires_source.lines().map(str::trim).filter(|l| !l.is_empty()));
        // The switched-off ones, saved as their links, survive reordering and removals.
        let hires_disabled: std::collections::HashSet<String> = hires_disabled_saved.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
        let hires_enabled: Vec<bool> = hires_sources.iter().map(|s| !hires_disabled.contains(s.as_str())).collect();
        let hires_on: Vec<&str> = hires_sources.iter().enumerate().filter(|(i, _)| hires_enabled[*i]).map(|(_, s)| s.as_str()).collect();
        backend.set_hires_source(&hires_on.join("\n"));
        let saved_prefer_atmos = get("prefer_atmos");
        #[cfg(not(windows))]
        backend.set_prefer_atmos(saved_prefer_atmos.as_deref() == Some("1"));
        #[cfg(windows)]
        let windows_quality = {
            let quality = windows_quality_from_key(windows_quality_key(
                get(WINDOWS_QUALITY_KEY).as_deref(),
                saved_prefer_atmos.as_deref(),
            ));
            backend.set_windows_quality(quality);
            quality
        };
        #[cfg(windows)]
        let windows_receiver_endpoints = parse_receiver_endpoints(&get(WINDOWS_RECEIVER_ENDPOINTS_KEY).unwrap_or_default());
        #[cfg(windows)]
        audio.set_receiver_endpoints(windows_receiver_endpoints.clone());
        #[cfg(not(windows))]
        let prefer_atmos = saved_prefer_atmos.as_deref() == Some("1");
        #[cfg(windows)]
        let prefer_atmos = windows_quality == crate::backend::WindowsQuality::Atmos;
        backend.load_lossless_songs(&get("lossless_songs").unwrap_or_default());
        let show_nerd_stats = get("show_nerd_stats").is_some_and(|v| v == "1");
        // The fork's own default: start every song from YouTube at once and swap the
        // hi-res copy in when a source answers. A save that turned it off ("0") keeps it off.
        let disable_direct_stream = get("disable_direct_stream").is_none_or(|v| v == "1");
        backend.set_disable_direct_stream(disable_direct_stream);
        // Before any request: a song started at launch must see the music sources too.
        let jiosaavn = get("jiosaavn").is_some_and(|v| v == "1");
        let jiosaavn_quality = crate::providers::SaavnQuality::from_key(&get("jiosaavn_quality").unwrap_or_default());
        let addons_on = get("addons_on").is_none_or(|v| v == "1");
        let youtube_on = get("youtube_on").is_none_or(|v| v == "1");
        // The sources' saved order, with any row a new version added at its default place.
        let source_order = {
            let mut order: Vec<crate::backend::MusicSource> = get("source_priority").unwrap_or_default().lines().filter_map(crate::backend::MusicSource::from_key).collect();
            for kind in crate::backend::MusicSource::ALL {
                if !order.contains(&kind) {
                    order.push(kind);
                }
            }
            order.truncate(crate::backend::MusicSource::ALL.len());
            order
        };
        let source_cfg: Vec<(crate::backend::MusicSource, bool)> = source_order
            .iter()
            .map(|kind| {
                let on = match kind {
                    crate::backend::MusicSource::Addons => addons_on,
                    crate::backend::MusicSource::JioSaavn => jiosaavn,
                    crate::backend::MusicSource::Youtube => youtube_on,
                };
                (*kind, on)
            })
            .collect();
        backend.set_saavn_quality(jiosaavn_quality);
        backend.set_sources(&source_cfg);
        // Load 1, which Home waits for (`home_load`).
        backend.request_load(Req::Home(None, home_videos), 1);
        if logged_in {
            backend.request(Req::Library);
            backend.request(Req::Account);
            backend.warm_signed_in();
        }
        let transfer_handle = {
            let b = backend.clone();
            crate::transfer::Transfer::new(backend.data_dir(), Arc::new(move || b.wake()))
        };
        let data_dir = backend.data_dir().to_owned();
        let listening_scope = backend.listening_scope();
        let connect = connect::ConnectUi::new(&backend);
        let (pinned_a, pinned_b) = distinct_pins(pinned(get("pinned_a"), get("pinned_a_name")), pinned(get("pinned_b"), get("pinned_b_name")));
        let discord = discord_enabled.then(|| integrations::spawn_discord_ipc(&backend)).flatten();
        let mut app = Self {
            backend,
            audio,
            ch,
            media,
            discord,
            discord_link: None,
            discord_link_token: crate::vault::get("discord token", &data_dir).and_then(|b| String::from_utf8(b).ok()),
            discord_link_user: get("discord_user").and_then(|s| serde_json::from_str(&s).ok()),
            discord_link_busy: false,
            discord_show_token: false,
            discord_token_draft: String::new(),
            discord_link_notice: None,
            discord_route: integrations::DiscordRoute::Off,
            discord_prefs,
            discord_enabled,
            discord_sent: None,
            discord_updates: Default::default(),
            finished_generation: None,
            sleep_blocked_generation: None,
            discord_edit: None,
            discord_applied: None,
            discord_artwork: Default::default(),
            lastfm_user: crate::lastfm::user(),
            lastfm_busy: Default::default(),
            lastfm_result: Default::default(),
            scrobble: None,
            scrobble_unscrobbled_generation: None,
            listenbrainz_user: crate::listenbrainz::user(),
            listenbrainz_busy: Default::default(),
            listenbrainz_web_busy: false,
            listenbrainz_result: Default::default(),
            listenbrainz_show_token: false,
            listenbrainz_token_draft: String::new(),
            lb_scrobble: None,
            resume_at: None,
            resume_counts: false,
            resume_as_song: false,
            resume_on_open: get("resume_on_open").is_some_and(|v| v == "1"),
            resume_on_open_pending: false,
            listened_at: 0,
            queue_checked: None,
            liked_checked: None,
            auto_mini_on_focus_loss: get("auto_mini_on_focus_loss").is_some_and(|v| v == "1"),
            focus_mini_active: false,
            focus_mini_interacted: false,
            focus_mini_restore_at: None,
            focus_mini_switch_at: None,
            was_focused: false,
            queue_source: None,
            queue_list: None,
            played_title: None,
            play_pending: None,
            queue_pending: Vec::new(),
            link_pending: None,
            link_start: None,
            link_preview: None,
            bg,
            glass,
            island_glass: island_glass::Glass::new(crate::renderer::active() == crate::renderer::Renderer::OpenGl),
            page: Page::Home,
            back: Vec::new(),
            forward: Vec::new(),
            page_changed: 0.0,
            page_at_top: None,
            loading: false,
            load_failed: false,
            loads: 1,
            page_load: 0,
            home_load: 1,
            search_text: String::new(),
            search_synced: String::new(),
            recent_searches: get("recent_searches").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
            search_pending: false,
            suggestions: Default::default(),
            suggest_cache: VecDeque::new(),
            suggest_sel: None,
            suggest_round: 0,
            forgets_pending: 0,
            suggest_due: None,
            home: None,
            home_loading: true,
            home_stale: true,
            home_revision: 1,
            // The startup request (Req::Home, above) is asked at that revision, so its
            // reply clears the startup staleness instead of asking for the feed twice.
            home_asked: 1,
            home_gen: 0,
            home_mood: false,
            reco: Default::default(),
            reco_asked: None,
            home_rows: Default::default(),
            hero: hero::Hero::default(),
            gacha_pool: Vec::new(),
            discover: Vec::new(),
            all_time_hits: Vec::new(),
            community: Vec::new(),
            live_shows: Vec::new(),
            videos_for_you: Vec::new(),
            zoom: 1.0,
            explore: None,
            mood: None,
            search: None,
            search_scope: Default::default(),
            search_ask: 0,
            search_all: None,
            lists: Lists::default(),
            sorts: sorts::ListSorts::default(),
            sorting: HashMap::new(),
            artist: None,
            subscriptions: actions::Subscriptions::default(),
            shelf: None,
            shelf_pending: None,
            library: None,
            made_playlists: Vec::new(),
            library_requested: std::time::Instant::now(),
            history: None,
            uploads: None,
            local: crate::local::tracks(),
            local_seen: crate::local::revision(),
            local_added: Default::default(),
            downloads: None,
            downloads_seen: 0,
            download_runs: Vec::new(),
            download_progress_snapshot: Arc::new(Vec::new()),
            all_downloaded: HashMap::new(),
            picked_uploads: Default::default(),
            settings_file: Default::default(),
            imported: None,
            liked: HashSet::new(),
            ratings: Default::default(),
            rating_settings: ratings::Settings::load(get),
            selection: Selection::default(),
            account_name: None,
            account_avatar: None,
            channels: None,
            channels_asked: None,
            switching_to: None,
            sidebar_cache: None,
            queue: Queue::new(match get("repeat").as_deref() {
                Some("all") => Repeat::All,
                Some("one") => Repeat::One,
                _ => Repeat::Off,
            }),
            generation: 0,
            gen_counter: 0,
            ask_counter: 0,
            playlist_edit_counter: 0,
            removal_intents: HashMap::new(),
            staged: None,
            buffering: false,
            skip_streak: 0,
            recoveries: 0,
            autoplay: get("autoplay").is_none_or(|v| v == "1"),
            double_click_to_play: get("double_click_to_play").is_some_and(|v| v == "1"),
            listening: crate::listening::Listening::load(&data_dir, listening_scope.as_deref()),
            listening_scope,
            watched: None,
            watched_frame: 0.0,
            normalize: get("normalize").map_or_else(Default::default, |v| crate::audio::Normalize::from_key(&v)),
            log_volume: get("log_volume").is_none_or(|v| v == "1"),
            volume_step: get("volume_step").and_then(|v| v.parse().ok()).filter(|s| volume_wheel::STEPS.contains(s)).unwrap_or(volume_wheel::DEFAULT_STEP),
            skip_silence: get("skip_silence").is_some_and(|v| v == "1"),
            high_quality: get("high_quality").is_none_or(|v| v == "1"),
            backup_stream,
            audio_cache,
            audio_cache_gb,
            local_network: get("local_network").is_some_and(|v| v == "1"),
            backup_prompt: BackupPrompt::default(),
            reveal_backup_setting: false,
            backup_setting_highlight_until: 0.0,
            play_songs: get("play_songs").is_none_or(|v| v == "1"),
            show_video: dev_var("YTM_VIDEO").is_some() || get("show_video").is_some_and(|v| v == "1"),
            video_quality: get("video_quality").and_then(|v| v.parse().ok()).filter(|h| VIDEO_QUALITIES.contains(h)).unwrap_or(720),
            video: None,
            video_frame: None,
            video_fill: get("video_fill").is_some_and(|v| v == "1"),
            video_content: None,
            video_content_at: 0.0,
            ambient_light: get("ambient_light").is_some_and(|v| v == "1"),
            glow: None,
            hide_search_videos: get("hide_search_videos").is_some_and(|v| v == "1"),
            home_videos,
            home_video_widescreen: get("home_video_widescreen").is_some_and(|v| v == "1"),
            hide_explicit,
            show_podcasts,
            show_comments,
            restricted_mode,
            playing_as: None,
            song_lookup: None,
            video_choice: None,
            music_videos: HashMap::new(),
            destination: crate::destination::Destination::parse(&get("output_device").unwrap_or_default()),
            destination_name: get("output_device_name").unwrap_or_default(),
            output_devices: Vec::new(),
            pinned_a,
            pinned_b,
            pin_devices: Vec::new(),
            speakers_wanted: None,
            output_mode: crate::audio::OutputMode::from_key(&get("output_mode").unwrap_or_default()),
            asio_device: get("asio_device").filter(|v| !v.is_empty()),
            asio_device_name: get("asio_device_name").unwrap_or_default(),
            asio_devices: Vec::new(),
            asio_enumerated: false,
            bit_perfect: get("bit_perfect").is_none_or(|v| v == "1"),
            lock_volume: get("lock_volume").is_some_and(|v| v == "1"),
            updater: None,
            storage: Default::default(),
            close_to_tray: !no_tray && get("close_to_tray").is_none_or(|v| v == "1"),
            tray_click_plays: get("tray_click_plays").is_some_and(|v| v == "1"),
            tray_click: None,
            language: get("language").filter(|l| !l.is_empty()),
            mini_x11: get("mini_x11").is_some_and(|v| v == "1"),
            launch_at_login: crate::autostart::enabled(),
            wgpu_renderer,
            app_icon,
            tray: None,
            tray_registered_at: None,
            tray_retry_at: None,
            tray_off: no_tray,
            tray_error: None,
            show_asserts: 0,
            started_at: std::time::Instant::now(),
            exiting: false,
            window_hidden: false,
            occluded: false,
            occlusion: crate::occluded::Watch::new(),
            last_saved: std::time::Instant::now(),
            hidden_since: None,
            trim: Trim::No,
            song_notifications: get("song_notifications").is_some_and(|v| v == "1"),
            media_controls: get("media_controls").is_none_or(|v| v == "1"),
            notifier: None,
            notified: None,
            hidden_to_tray: false,
            good_window: get("window"),
            sidebar_collapsed: get("sidebar_collapsed").is_none_or(|v| v == "1"),
            playlist_order: get("playlist_order").map(|v| v.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()).unwrap_or_default(),
            hidden_playlists: get("hidden_playlists").map(|v| v.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()).unwrap_or_default(),
            pinned: get("pinned_playlists").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
            resume: get("resume_points").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
            left_lists: get("playlist_left_at").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
            left_from: None,
            picked: false,
            coll_search: None,
            update_checked: None,
            update_nightly: crate::update::launch_nightly(
                get("update_channel").as_deref(),
                get("last_version").as_deref(),
                &crate::update::build_version(),
                crate::update::flatpak(),
            ),
            update_announced: get("update_seen").into_iter().collect(),
            update_seen: get("update_seen"),
            notes_dialog: None,
            // First launch of a newer version than last time: show what changed.
            // YTM_WHATS_NEW=1 shows the card for this version regardless.
            whats_new: {
                let current = crate::update::current_version();
                let last = get("last_version");
                (std::env::var_os("YTM_WHATS_NEW").is_some() || last.is_some_and(|v| crate::update::newer(&current, &v))).then_some(current)
            },
            restart_for_update: false,
            proxy_saved: crate::proxy::active().clone(),
            proxy_mode: crate::proxy::active().clone(),
            proxy_url: match crate::proxy::active() {
                crate::proxy::Setting::Custom(u) => u.clone(),
                _ => String::new(),
            },
            proxy_error: None,
            proxy_test: Default::default(),
            restart_app: false,
            media_cover: Default::default(),
            radio_pending: false,
            used_radio_seeds: Default::default(),
            radio_retry_at: None,
            seek_drag: None,
            seek_wheel: seek_wheel::SeekWheel::default(),
            volume_wheel: volume_wheel::VolumeWheel::default(),
            art_key: None,
            art_uncovered: false,
            track_art: None,
            dynamic_colours: get("dynamic_colours").map_or(true, |v| v == "1"),
            dynamic_playing: get("dynamic_playing").is_some_and(|v| v == "1"),
            page_arts: HashMap::new(),
            page_art_asked: HashMap::new(),
            page_art_want: HashMap::new(),
            worn: None,
            clip_art: Default::default(),
            clip_shown: false,
            clip_leads: None,
            canvas_covers: Default::default(),
            canvas_apple_done: Default::default(),
            canvas_apple_waiting: Default::default(),
            canvas_missed: Default::default(),
            canvas_waiting: Default::default(),
            canvas_lyrics: Default::default(),
            canvas_lyrics_waiting: Default::default(),
            canvas_lyrics_missed: Default::default(),
            canvas_lyrics_failed: Default::default(),
            album_asked: None,
            motion_views: Default::default(),
            signature_api: get("signature_api").unwrap_or_default(),
            signature_tex: Default::default(),
            signature_images: Default::default(),
            signature_missed: Default::default(),
            signature_waiting: Default::default(),
            hires_sources,
            hires_enabled,
            hires_adding: false,
            hires_draft: String::new(),
            hires_focus: false,
            hires_tests: Default::default(),
            prefer_atmos,
            #[cfg(windows)]
            windows_quality,
            #[cfg(windows)]
            windows_receiver_endpoints,
            #[cfg(windows)]
            windows_route: WindowsRouteTracker::default(),
            addons_on,
            youtube_on,
            source_order,
            jiosaavn,
            jiosaavn_quality,
            saavn_test: Default::default(),
            provider_adding: false,
            provider_draft: String::new(),
            provider_focus: false,
            provider_tests: Default::default(),
            provider_last: None,
            audio_info: None,
            show_nerd_stats,
            stream_stats: None,
            upgrading_quality: false,
            upgraded_quality: false,
            upgrade_asked: None,
            upgrade_ask_counter: 0,
            disable_direct_stream,
            art_changed: -10.0,
            accent: theme::RED,
            theme_id: crate::preset::DEFAULT_ID.to_owned(),
            chrome_applied: None,
            // Dev hook: YTM_APPEARANCE=light|dark|system tries a mode without saving it.
            appearance: theme::Appearance::from_key(&dev_var("YTM_APPEARANCE").map(str::to_owned).or_else(|| get("appearance")).unwrap_or_default()),
            accent_controls: get("accent_controls").is_some_and(|v| v == "1"),
            anim_bg: get("anim_bg").is_none_or(|v| v == "1"),
            reactive_bg: get("reactive_bg").is_none_or(|v| v == "1"),
            disable_blur: get("disable_blur").is_some_and(|v| v == "1"),
            time_left: get("time_left").is_some_and(|v| v == "1"),
            artist_column: artist_column(get("artist_column").as_deref()),
            sponsorblock: get("sponsorblock").is_some_and(|v| v == "1"),
            transition: crate::transition::Settings::load(&get),
            handoff: None,
            pending_mix: None,
            mix_from: None,
            sleep: None,
            eq_on: get("eq").is_some_and(|v| v == "1"),
            eq_gains: get("eq_gains").and_then(|v| parse_gains(&v)).unwrap_or_default(),
            eq_no_clip: get("eq_no_clip").is_none_or(|v| v == "1"),
            tempo_on: get("tempo").is_some_and(|v| v == "1"),
            speed: 1.0,
            keep_pitch: get("keep_pitch").is_none_or(|v| v == "1"),
            reverb: 0,
            reverb_room: get("reverb_room").map(|v| crate::audio::reverb::RoomSize::from_key(&v)).unwrap_or_default(),
            segments: None,
            heatmaps: HashMap::new(),
            segment_skipped: None,
            bg_time: 0.0,
            last_frame: 0.0,
            search_rect: None,
            search_focused: false,
            search_refocus: false,
            forget_held: false,
            forgetting: None,
            wheel: wheel::Glide::default(),
            np_open: false,
            np_tab: if get("np_art").is_some_and(|v| v == "1") { NpTab::Art } else { NpTab::Lyrics },
            np_bg: get("np_bg").and_then(|v| crate::preset::BgMode::from_name(&v)),
            // The bar is the default; the dial is a choice.
            np_vol_dial: get("np_vol_dial").is_some_and(|v| v == "1"),
            np_visualizer: visualizer::Style::from_key(&get("np_visualizer").unwrap_or_default()),
            visualizer: Default::default(),
            animated_covers: get("animated_covers").is_none_or(|v| v == "1"),
            spotify_canvas: get("spotify_canvas").is_none_or(|v| v == "1"),
            visual: theme::VisualPreset::from_key(&get("visual_preset").unwrap_or_default()),
            reduce_motion: get("reduce_motion").is_some_and(|v| v == "1"),
            rubber_band: get("rubber_band").is_none_or(|v| v == "1"),
            cover_fx: get("cover_fx").is_none_or(|v| v == "1"),
            lyric_fx: get("lyric_fx").is_none_or(|v| v == "1"),
            lyric_light: get("lyric_light").is_some_and(|v| v == "1"),
            // Older versions saved only whether the Light engine was on; without an
            // explicit look, existing installs start with ytm-rs too.
            lyric_look: get("lyric_look")
                .unwrap_or_else(|| crate::preset::LYRIC_LOOK_DEFAULT.to_owned()),
            plain_style: None,
            row_drag: None,
            keybinds: keybinds::State::load(&get),
            queue_open: get("queue_open").is_some_and(|v| v == "1"),
            suggested: Default::default(),
            playlist_suggestions: get("playlist_suggestions").is_none_or(|v| v == "1"),
            queue_w: shell::load_queue_w(get("queue_width")),
            fullscreen: false,
            video_full: false,
            mini: mini::Mini::load(get),
            lyrics: None,
            lyrics_custom: false,
            manual_lyrics_gen: 0,
            lyric_edits: lyrics_ask::LyricEdits::default(),
            lyrics_extras: None,
            decorations_key: None,
            extras_asked: None,
            lyrics_extras_gen: 0,
            lyrics_ask: Default::default(),
            show_roman: get("show_roman").is_none_or(|v| v == "1"),
            roman_only: get("roman_only").is_some_and(|v| v == "1"),
            show_trans: get("show_trans").is_none_or(|v| v == "1"),
            lyrics_full_rate: get("lyrics_full_rate").is_some_and(|v| v == "1"),
            lyric_prefs: lyric_prefs::Prefs::load(&get),
            lyric_view: Default::default(),
            lyric_clock: Default::default(),
            record_angle: 0.0,
            logged_in,
            signing_in: Default::default(),
            cookie_import_open: false,
            cookie_input: String::new(),
            transfer: transfer_handle,
            xfer: Default::default(),
            recognize: crate::recognize::Recognizer::new(),
            recognizing: Default::default(),
            wayland: false,
            jam: Default::default(),
            connect,
            steer: None,
            jam_server: String::new(),
            jam_user: String::new(),
            jam_device: String::new(),
            toast: None,
            undo: None,
            library_removals: Default::default(),
            toast_folder: None,
            settings_search: String::new(),
            settings_open: false,
            settings_tab: Default::default(),
            settings_page: false,
            palette: Default::default(),
            actions: Vec::new(),
            dialog: None,
            done_adds: Default::default(),
            hidden_home: get("hidden_home_sections").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
            hidden_tracks: Arc::new(get("hidden_tracks").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()),
            share_pending: None,
            smoke: None,
        };
        app.request_liked(false);
        // The transitions multiplier, before the first frame styles its animation time.
        theme::set_motion(!app.reduce_motion);
        // A saved bundle re-asserts itself at launch, so a setting it came to own since
        // (the lyrics' intensive glow) is in force, not merely remembered. Dev hook:
        // YTM_VISUAL=barebones|high tries a preset without saving it as the listener's.
        if let Some(v) = dev_var("YTM_VISUAL") {
            app.visual = theme::VisualPreset::from_key(v);
            app.apply_visual(None);
        } else if app.visual != theme::VisualPreset::Custom {
            app.apply_visual(None);
        }
        app.queue.hide_explicit = hide_explicit;
        app.sorts.sorts = get("list_sorts").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
        // Dev hooks: YTM_SMOKE="query" searches and plays the first song ("id:<videoId>[,<videoId>…]"
        // plays that video; with YTM_VIDEO, shown as a video); YTM_SEARCH
        // only searches; YTM_PAGE opens a page; YTM_NOWPLAYING opens the overlay.
        if let Some(s) = get(SESSION_KEY).filter(|_| std::env::var_os("YTM_SMOKE").is_none()) {
            app.restore_session(&s);
            app.resume_on_open_pending = app.resume_on_open && app.resume_at.is_some();
        }
        let smoke = std::env::var("YTM_SMOKE").ok().filter(|q| !q.is_empty());
        if let Some(ids) = smoke.as_deref().and_then(|q| q.strip_prefix("id:")) {
            // "id:a,b,c" queues several.
            let track = |id: &str| Track { id: id.to_owned(), title: id.to_owned(), music_video: dev_var("YTM_VIDEO").is_some(), ..Default::default() };
            app.play_list(ids.split(',').map(track).collect(), 0);
        } else if let Some(q) = smoke {
            app.go(Page::Search(q.clone()));
            app.smoke = Some(q);
        } else if let Some(q) = std::env::var("YTM_SEARCH").ok().filter(|q| !q.is_empty()) {
            app.go(Page::Search(q));
        }
        match std::env::var("YTM_PAGE").as_deref() {
            Ok("home") => app.go(Page::Home),
            Ok("new") | Ok("explore") => app.go(Page::New),
            Ok("new-releases") => app.go(Page::NewReleases),
            Ok("library") => app.go(Page::Library(LibTab::Playlists)),
            Ok("uploads") => app.go(Page::Library(LibTab::Uploads)),
            Ok("songs") => app.go(Page::Library(LibTab::Saved)),
            Ok("liked") => app.go(Page::Library(LibTab::Songs)),
            Ok("history") => app.go(Page::Library(LibTab::History)),
            Ok("settings") => app.go(Page::Settings),
            Ok("transfer") => app.go(Page::Transfer),
            Ok("jam") => app.go(Page::Jam),
            Ok("connect") => app.go(Page::Connect),
            Ok("phone") | Ok("phone-connect") => {
                app.connect.on_open_phone_page();
                app.go(Page::PhoneConnect);
            }
            Ok(p) if p.starts_with("album:") => app.go(Page::Album(p[6..].to_owned())),
            Ok(p) if p.starts_with("mood:") => app.go(Page::Mood(p[5..].to_owned())),
            Ok(p) if p.starts_with("artist:") => app.go(Page::Artist(p[7..].to_owned())),
            Ok(p) if p.starts_with("playlist:") => app.go(Page::Playlist(p[9..].to_owned())),
            Ok(p) if p.starts_with("search:") => app.go(Page::Search(p[7..].to_owned())),
            _ => {}
        }
        // YTM_UPLOAD=<file> uploads that file as if it had been picked.
        if let Some(f) = std::env::var_os("YTM_UPLOAD") {
            *app.picked_uploads.lock().unwrap() = Some(vec![f.into()]);
        }
        // Dev hooks: YTM_EXPORT_SETTINGS=<file> and YTM_IMPORT_SETTINGS=<file> act as if that
        // file had been picked in Settings › Advanced; not again in the copy an import restarts.
        let restarted = std::env::args().any(|a| a.starts_with("--after="));
        if let Some(f) = dev_var("YTM_EXPORT_SETTINGS") {
            *app.settings_file.lock().unwrap() = Some(settings_file::Picked::Export(f.into()));
        } else if let Some(f) = dev_var("YTM_IMPORT_SETTINGS").filter(|_| !restarted) {
            *app.settings_file.lock().unwrap() = Some(settings_file::Picked::Import(settings_file::read(f.as_ref())));
        }
        // Dev hook: YTM_PROXY_INPUT=<address> opens Settings › Network on Custom with it typed in.
        if let Some(v) = dev_var("YTM_PROXY_INPUT") {
            app.proxy_mode = crate::proxy::Setting::Custom(String::new());
            app.proxy_url = v.to_owned();
        }
        if std::env::var("YTM_NOWPLAYING").is_ok() {
            app.np_open = true;
        }
        // Dev hook: YTM_NP_TAB=comments|upnext|art opens that panel.
        match std::env::var("YTM_NP_TAB").as_deref() {
            Ok("comments") => app.np_tab = NpTab::Comments,
            Ok("upnext") => app.np_tab = NpTab::UpNext,
            Ok("art") => app.np_tab = NpTab::Art,
            _ => {}
        }
        app.jam.name = get("jam_name").unwrap_or_default();
        app.jam_server = get("jam_server").unwrap_or_default();
        app.jam_user = get("jam_user").unwrap_or_default();
        app.jam_device = get("jam_device").unwrap_or_default();
        // Last launch's name, picture and playlists, so they show at once; the account
        // menu and the library replace them when they arrive.
        if app.logged_in
            && let Some(c) = get("account_cache").and_then(|j| serde_json::from_str::<AccountCache>(&j).ok())
        {
            app.account_name = c.name;
            app.account_avatar = c.avatar;
            app.sidebar_cache = Some(c.playlists).filter(|p| !p.is_empty());
        }
        // Last launch's Home, so it shows at once; the request above replaces it.
        // The bans apply to it too — a cache written before a ban isn't a loophole.
        if let Some(c) = std::fs::read(app.backend.data_dir().join(HOME_CACHE))
            .ok()
            .and_then(|b| serde_json::from_slice::<HomeCache>(&b).ok())
            .filter(|c| c.logged_in == app.logged_in && c.videos == app.home_videos && !c.shelves.is_empty())
        {
            let shelves = responses::drop_banned_shelves(c.shelves, &app.listening.banned);
            if !shelves.is_empty() {
                app.home = Some(HomeState { chips: c.chips, shelves, continuation: None, loading_more: None, picks_loading: false, picks_expanded: false });
            }
        }
        // Dev hook: YTM_QUEUE opens the queue drawer.
        if std::env::var_os("YTM_QUEUE").is_some() {
            app.queue_open = true;
        }
        jam::dev_hooks(&mut app);
        // An account's first launch here: its taste starts from its own history and
        // likes (see `Resp::SeedTaste`); what plays here takes over from there.
        if app.logged_in && !app.listening.seeded {
            app.request_for_listening(Req::SeedTaste);
        }
        app.rebuild_home_rows();
        app.audio.set_normalize(app.normalize);
        app.set_transition();
        app.audio.set_skip_silence(app.skip_silence);
        app.set_eq();
        // The saved repeat goes out now, not on the first frame: a widget can ask as soon
        // as the name appears.
        if let Some(m) = &mut app.media {
            m.set_enabled(app.media_controls);
            m.sync_modes(app.queue.shuffled(), app.queue.repeat);
        }
        app
    }

    /// Write the listening to its own scope's store, off the UI thread (see
    /// `listening_scope`): every place the store changes calls this, so none has to
    /// know which account's file is current.
    fn store_listening(&self) {
        self.listening.store(self.backend.data_dir(), self.listening_scope.as_deref());
    }

    fn request_for_listening(&self, req: Req) {
        self.backend.request_scoped(req, Some(self.listening_scope.clone()));
    }

    // ---------------------------------------------------------------- navigation

    fn go(&mut self, page: Page) {
        // An episode's show stands where a song's artist does; it opens as the playlist it is.
        let page = match page {
            Page::Artist(id) if crate::ytm::list_id(&id) != id => Page::Playlist(id),
            p => p,
        };
        self.np_open = false;
        // Settings opens over the page, which stays where it is.
        if page == Page::Settings {
            self.settings_open = true;
            self.settings_search.clear();
            return;
        }
        self.settings_open = false;
        if matches!(page, Page::Search(_)) {
            self.search_all = None;
        }
        if page == self.page {
            // Clicking the page you're on refreshes it. Not Home, which only the refresh
            // button reloads, unless a visit would load it.
            if page != Page::Home || self.home_due() {
                self.refresh();
            }
            return;
        }
        // Leaving a page deloads its motion clips: no decoder keeps running unseen.
        self.motion_views.clear();
        let prev = std::mem::replace(&mut self.page, page);
        self.back.push(prev);
        self.forward.clear();
        self.page_loaded();
    }

    /// In full screen, back leaves it, as Esc does.
    fn nav_back(&mut self, ctx: &egui::Context) {
        if self.fullscreen {
            self.set_fullscreen(ctx, false);
        } else if self.np_open {
            self.np_open = false;
        } else if self.settings_open {
            self.settings_open = false;
        } else if self.search_all_shown().is_some() {
            self.show_search_all(None);
        } else if let Some(p) = self.back.pop() {
            self.motion_views.clear();
            self.forward.push(std::mem::replace(&mut self.page, p));
            self.page_loaded();
        }
    }

    fn nav_forward(&mut self) {
        if let Some(p) = self.forward.pop() {
            self.motion_views.clear();
            self.back.push(std::mem::replace(&mut self.page, p));
            self.page_loaded();
        }
    }

    /// The Show all open on the search page shown.
    fn search_all_shown(&self) -> Option<crate::backend::SearchSection> {
        match (&self.page, &self.search_all) {
            // Not once the tab it was opened on is gone (signed out), or its videos are hidden.
            (Page::Search(q), Some((on, scope, section)))
                if on == q && *scope == self.search_scope && !(*section == crate::backend::SearchSection::Videos && self.hide_search_videos) =>
            {
                Some(*section)
            }
            _ => None,
        }
    }

    /// Open a Show all on the search page shown, or close it, as a page of its own arrives.
    fn show_search_all(&mut self, section: Option<crate::backend::SearchSection>) {
        self.search_all = match (&self.page, section) {
            (Page::Search(q), Some(section)) => {
                // Like going to a page: what was ahead of it isn't any more.
                self.forward.clear();
                Some((q.clone(), self.search_scope, section))
            }
            _ => None,
        };
        self.page_changed = -1.0;
    }

    /// Reload the current page's data in place: no page transition, the page stays as
    /// it is until the new data arrives.
    fn refresh(&mut self) {
        if self.page == Page::Home {
            self.invalidate_home();
        }
        let changed = self.page_changed;
        self.page_loaded();
        self.page_changed = changed;
    }

    /// The Home feed is no longer what it shows: the next visit asks for it again. Each
    /// invalidation bumps the count a reply must cover (`home_asked`).
    fn invalidate_home(&mut self) {
        self.home_stale = true;
        self.home_revision = self.home_revision.wrapping_add(1);
    }

    /// Whether a visit to Home asks for it.
    fn home_due(&self) -> bool {
        home_due(self.home_loading, self.home_stale, self.home.as_ref().map(|h| h.shelves.len()))
    }

    /// The search box holds the query of the search page you're on, and is empty elsewhere.
    fn reset_search(&mut self) {
        self.search_synced = match &self.page {
            Page::Search(q) => q.clone(),
            _ => String::new(),
        };
        self.search_text = self.search_synced.clone();
        self.suggestions = Default::default();
        self.suggest_sel = None;
    }

    /// Start the page transition and (re)load the page's data. A page refreshes on each
    /// visit (things change outside the app: likes, other devices, new releases), showing
    /// the cached copy meanwhile. Home doesn't: its feed stays until it's refreshed, and a
    /// visit asks for it only when it's due (`home_stale`).
    fn page_loaded(&mut self) {
        self.page_changed = -1.0; // stamped with the frame time on the next pass
        // A new visit may ask again for colours a fetch missed last time; within the
        // visit the set still dedupes, so a failure isn't a request a frame.
        self.page_art_asked.clear();
        self.reset_search();
        // A page still looked up from a link isn't the newest place to go any more.
        self.link_pending.take_if(|l| matches!(l, Link::Resolve(_)));
        self.xfer.page_shown(&self.page);
        if let Some(id) = self.page_list().map(str::to_owned) {
            self.lists.move_to_front(&id);
        }
        let req = match &self.page.clone() {
            Page::Home if self.home_due() => {
                self.home_asked = self.home_revision;
                self.home_loading = true;
                self.home_mood = false;
                Some(Req::Home(None, self.home_videos))
            }
            Page::New => Some(Req::Explore(self.preferred_artist_ids())),
            // Explore's own list: asked for only when opened without it (a restart, a link).
            Page::NewReleases if self.explore.is_none() => Some(Req::Explore(self.preferred_artist_ids())),
            Page::Mood(p) if self.mood.as_ref().is_none_or(|m| &m.params != p) => Some(Req::Mood(p.clone())),
            // The empty search is the page's landing state: nothing to ask for.
            Page::Search(q) if !q.trim().is_empty() && self.search.as_ref().is_none_or(|s| &s.query != q || s.scope != self.search_scope) => match self.search_scope {
                crate::ytm::Scope::Everywhere => Some(self.search_req(q)),
                scope => {
                    let ask = self.next_search_ask();
                    Some(Req::SearchIn { query: q.clone(), scope, ask })
                }
            },
            Page::Album(id) | Page::Playlist(id) => {
                self.visit_list(id, matches!(self.page, Page::Album(_)));
                None
            }
            Page::Artist(id) => Some(Req::Artist(id.clone())),
            Page::ArtistShelf { artist, title } => self.open_shelf(artist, title),
            Page::Library(LibTab::History) if self.logged_in => Some(Req::History),
            // The tab's local half is on this computer: the files are read again on each
            // visit, and the uploads above them only ask when signed in.
            Page::Library(LibTab::Uploads) => {
                self.read_local();
                self.logged_in.then(|| Req::Uploads)
            }
            // On this computer: no request, and the files are read again on each visit.
            Page::Downloads => {
                self.read_downloads();
                self.all_downloaded.clear();
                None
            }
            Page::Library(LibTab::Saved) => {
                if self.logged_in {
                    self.visit_list(LIBRARY_SONGS, false);
                }
                None
            }
            Page::Library(LibTab::Songs) => {
                if self.logged_in {
                    self.visit_list(LIKED_MUSIC, false);
                }
                None
            }
            Page::Library(_) if self.logged_in => Some(Req::Library),
            _ => None,
        };
        // The spinner is only for a page with nothing to show yet.
        let cached = match &self.page {
            Page::Home => self.home.is_some(),
            Page::New | Page::NewReleases => self.explore.is_some(),
            Page::Mood(p) => self.mood.as_ref().is_some_and(|m| &m.params == p),
            Page::Album(id) | Page::Playlist(id) => self.opened(id).is_some(),
            Page::Artist(id) => self.artist.as_ref().is_some_and(|a| &a.id == id),
            Page::ArtistShelf { artist, title } => self.shelf.as_ref().is_some_and(|s| s.key == (artist.clone(), title.clone()) && !s.loading),
            Page::Library(LibTab::History) => self.history.is_some(),
            Page::Library(LibTab::Uploads) => self.uploads.is_some() || !self.logged_in,
            Page::Downloads => true,
            Page::Library(LibTab::Songs) => self.opened(LIKED_MUSIC).is_some(),
            Page::Library(LibTab::Saved) => self.opened(LIBRARY_SONGS).is_some(),
            Page::Library(_) => self.library.is_some(),
            _ => false,
        };
        let coming = self.page_list().is_some_and(|id| self.lists.loading(id));
        self.loading = (req.is_some() || coming) && !cached;
        self.load_failed = false;
        // Its requests carry this load, so only their failure fails the page. An album's or
        // playlist's says so with its own load number (`Resp::CollectionMore`).
        self.page_load = self.next_load();
        match req {
            Some(Req::Home(params, _)) => self.request_home(params),
            Some(Req::Library) => {
                self.library_requested = std::time::Instant::now();
                self.backend.request_load(Req::Library, self.page_load);
            }
            Some(r) => self.backend.request_load(r, self.page_load),
            None => {}
        }
    }

    fn next_load(&mut self) -> u64 {
        self.loads += 1;
        self.loads
    }

    /// The next id for a search answer the page still wants.
    fn next_search_ask(&mut self) -> u64 {
        self.search_ask += 1;
        self.search_ask
    }

    /// The request for a search of everything: the Spotify import's own query goes signed out.
    fn search_req(&mut self, q: &str) -> Req {
        let ask = self.next_search_ask();
        if self.xfer.signed_out_query.as_deref() == Some(q) {
            Req::SearchSignedOut { query: q.to_owned(), ask }
        } else {
            Req::Search { query: q.to_owned(), ask }
        }
    }

    /// Ask for Home (`params`: a mood's): Home waits for this one now.
    pub(super) fn request_home(&mut self, params: Option<String>) {
        self.invalidate_home();
        self.home_asked = self.home_revision;
        self.home_load = self.next_load();
        self.backend.request_load(Req::Home(params, self.home_videos), self.home_load);
    }

    /// The album or playlist the page shows (the Library's liked songs are Liked Music).
    fn page_list(&self) -> Option<&str> {
        match &self.page {
            Page::Album(id) | Page::Playlist(id) => Some(id),
            Page::Library(LibTab::Songs) => Some(LIKED_MUSIC),
            Page::Library(LibTab::Saved) => Some(LIBRARY_SONGS),
            _ => None,
        }
    }

    /// A shelf page (a Show all) is opening: keep the copy the artist page already
    /// holds, or ask for the shelf's full list from its More link. `None` when the
    /// kept copy stands.
    fn open_shelf(&mut self, artist: &str, title: &str) -> Option<Req> {
        if self.shelf.as_ref().is_some_and(|s| s.key == (artist.to_owned(), title.to_owned()) && !s.loading) {
            return None;
        }
        // The songs' Show all lists what the artist page holds when YouTube named no
        // playlist for them; with one, the shelf never opens (the playlist does).
        let Some(a) = self.artist.as_ref().filter(|a| a.id == artist) else {
            self.shelf = Some(ShelfPage { key: (artist.to_owned(), title.to_owned()), title: title.to_owned(), artist_name: String::new(), cards: Vec::new(), tracks: None, loading: true });
            self.shelf_pending = Some((artist.to_owned(), title.to_owned()));
            return Some(Req::Artist(artist.to_owned()));
        };
        let name = a.name.clone();
        let shelf_title = shelf_title(title);
        if title == SONGS_SHELF {
            self.shelf = Some(ShelfPage { key: (artist.to_owned(), title.to_owned()), title: shelf_title, artist_name: name, cards: Vec::new(), tracks: Some(a.top.clone()), loading: false });
            return None;
        }
        let more = if title == SINGLES_SHELF { a.singles_more.clone() } else { a.albums_more.clone() };
        match more {
            Some(link) => {
                self.shelf = Some(ShelfPage { key: (artist.to_owned(), title.to_owned()), title: shelf_title, artist_name: name, cards: Vec::new(), tracks: None, loading: true });
                Some(Req::ArtistShelf { browse_id: link.browse_id, params: link.params, artist: artist.to_owned(), title: title.to_owned() })
            }
            // No More button (YouTube offered none): the page's own cards are the shelf.
            None => {
                let cards = if title == SINGLES_SHELF { a.singles.clone() } else { a.albums.clone() };
                self.shelf = Some(ShelfPage { key: (artist.to_owned(), title.to_owned()), title: shelf_title, artist_name: name, cards, tracks: None, loading: false });
                None
            }
        }
    }

    /// The song's animated cover, the way ytm-rs draws it: Apple Music's clip for its
    /// release (looked up once per song, the answer remembered on disk), or Spotify's
    /// canvas for the song where Apple has none. The newest frame of it, started the
    /// first time it's seen; `None` until a source has answered (or if neither has one).
    fn animated_cover(&mut self, ctx: &egui::Context, track: &crate::model::Track, max_width: u32) -> Option<widgets::MotionSprite> {
        if !self.animated_covers || track.id.is_empty() {
            return None;
        }
        // Borrowed for the lookups: this runs every frame, and the id only needs
        // owning on the one frame a lookup is started.
        let id = track.id.as_str();
        if let Some(url) = self.canvas_covers.get(id).cloned() {
            let sprite = self.motion_sprite(ctx, id, &url, max_width, 0)?;
            if self.current_id() == Some(id) {
                self.clip_shown = true;
                if self.clip_leads.as_deref() != Some(id) && self.clip_art.contains_key(id) {
                    self.clip_leads = Some(id.to_owned());
                    let now = ctx.input(|i| i.time);
                    self.show_cover_colours(now);
                }
            }
            return Some(sprite);
        }
        // Apple first, once per song. `canvas` remembers found clips and misses on
        // disk, so neither is asked again for days.
        if !self.canvas_apple_done.contains(id) {
            if !self.canvas_apple_waiting.contains(id) {
                self.canvas_apple_waiting.insert(id.to_owned());
                self.backend.request(Req::Canvas { track: track.clone() });
            }
            return None;
        }
        // Spotify's canvas for the song, for a listener signed in to Spotify.
        if self.canvas_missed.get(id).is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(600)) {
            return None;
        }
        if !self.canvas_waiting.contains(id) {
            self.canvas_waiting.insert(id.to_owned());
            let artist = track.artists.first().map(|a| a.name.clone()).unwrap_or_else(|| track.artist_line());
            self.backend.request(Req::SpotifyCanvas { key: track.id.clone(), title: track.title.clone(), artist, duration_ms: track.duration.map(|d| d as u64 * 1000), lyrics: false });
        }
        None
    }

    /// The lyrics panel's own song's Spotify canvas backdrop
    /// (BitChord-PC's `useCanvas`): looked up only where it can be shown — the
    /// Spotify setting on, no reduced motion — whatever Apple found for the sleeve,
    /// and once per song, with a miss remembered for ten minutes and a broken ask
    /// for one. The clip's URL once one is known; the panel hands it to
    /// [`Self::motion_sprite`].
    pub(super) fn lyrics_canvas(&mut self, track: &crate::model::Track) -> Option<String> {
        if !self.spotify_canvas || crate::theme::motion() <= 0.0 || track.id.is_empty() {
            return None;
        }
        // The backdrop is a signed-in ask, start to showing: a sign-out in
        // Settings › Connections ends it at once — a cached clip is not reused, a
        // lookup is not sent — the same session lifetime the switch's own offer
        // lives inside.
        if !self.transfer.spotify_session() {
            return None;
        }
        if let Some(url) = self.canvas_lyrics.get(&track.id) {
            return Some(url.clone());
        }
        if self.canvas_lyrics_missed.get(&track.id).is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(600)) {
            return None;
        }
        // a failed ask waits a minute, not ten: whatever broke may heal
        if self.canvas_lyrics_failed.get(&track.id).is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60)) {
            return None;
        }
        if !self.canvas_lyrics_waiting.contains(&track.id) {
            self.canvas_lyrics_waiting.insert(track.id.clone());
            let artist = track.artists.first().map(|a| a.name.clone()).unwrap_or_else(|| track.artist_line());
            self.backend.request(Req::SpotifyCanvas { key: track.id.clone(), title: track.title.clone(), artist, duration_ms: track.duration.map(|d| d as u64 * 1000), lyrics: true });
        }
        None
    }

    /// The artist's handwritten signature, from the service in Settings: asked for once
    /// per name, uploaded the frame it arrives. `None` while it's on its way or when
    /// the service has none for them.
    fn signature_texture(&mut self, ctx: &egui::Context, name: &str) -> Option<egui::TextureHandle> {
        let endpoint = crate::artist_signature::endpoint(&self.signature_api);
        // The service keys by the artist: `Billie Eilish - Topic` must ask (and cache)
        // as `Billie Eilish`.
        let name = crate::artist_signature::canonical(name);
        let canon = crate::artist_signature::key(&name);
        if endpoint.is_empty() || canon.is_empty() {
            return None;
        }
        // The link is part of the key: an answer from a service the field no longer
        // holds is not this artist's signature.
        let key = format!("{endpoint}\u{1}{canon}");
        if let Some(tex) = self.signature_tex.get(&key) {
            return Some(tex.clone());
        }
        if let Some((w, h, rgba)) = self.signature_images.remove(&key) {
            let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            let tex = ctx.load_texture("artist-signature", image, egui::TextureOptions::LINEAR);
            // A few artists' marks at most: the header never shows two at once.
            if self.signature_tex.len() >= 8 {
                self.signature_tex.clear();
            }
            self.signature_tex.insert(key, tex.clone());
            return Some(tex);
        }
        if self.signature_missed.get(&key).is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60)) {
            return None;
        }
        if self.signature_waiting.insert(key.clone()) {
            self.backend.request(Req::ArtistSignature { key, endpoint, name });
        }
        None
    }

    /// A new link is a different service: what was read from the old one is no longer
    /// evidence.
    pub(super) fn signature_reset(&mut self) {
        self.signature_tex.clear();
        self.signature_images.clear();
        self.signature_missed.clear();
        self.signature_waiting.clear();
    }

    /// The sources' priority as Settings has it now, handed to the backend: the rows'
    /// order with each one's switch.
    pub(super) fn apply_sources(&self) {
        let cfg = self
            .source_order
            .iter()
            .map(|kind| {
                let on = match kind {
                    crate::backend::MusicSource::Addons => self.addons_on,
                    crate::backend::MusicSource::JioSaavn => self.jiosaavn,
                    crate::backend::MusicSource::Youtube => self.youtube_on,
                };
                (*kind, on)
            })
            .collect::<Vec<_>>();
        self.backend.set_sources(&cfg);
    }

    /// The newest frame of a motion clip, started the first time it's seen. The decoders
    /// on screen are capped so old pages don't leave threads behind.
    fn motion_sprite(&mut self, ctx: &egui::Context, id: &str, url: &str, max_width: u32, blur: usize) -> Option<widgets::MotionSprite> {
        // Never decode wider than the player's sleeve needs; frames and textures are
        // sized by this, so it bounds the whole feature's memory.
        let max_width = max_width.clamp(64, 640);
        // A view that scrolled away stops being asked for; its decoder goes soon after.
        self.motion_views.retain(|_, v| v.last_used.elapsed() < Duration::from_secs(6));
        // One decoder per cover. The strip and the player ask for different sizes, and
        // replacing it per caller would restart the clip every frame and never show a
        // frame: a bigger view takes over only when it needs a wider decode.
        let stale = self.motion_views.get(id).map_or(true, |v| v.width < max_width);
        if stale {
            // At the cap, the least recently used view makes way for the new one.
            if self.motion_views.len() >= MOTION_VIEWS
                && let Some(oldest) = self.motion_views.iter().min_by_key(|(_, v)| v.last_used).map(|(k, _)| k.clone())
            {
                self.motion_views.remove(&oldest);
            }
            // Apple's clips arrive as an HLS master playlist; Spotify's canvases are
            // one plain mp4, which decodes through its own download path.
            let is_mp4 = url.split(['?', '#']).next().is_some_and(|p| p.to_ascii_lowercase().ends_with(".mp4"));
            let motion = if is_mp4 { crate::motion::play_mp4(ctx, url, max_width, blur) } else { crate::motion::play(ctx, url, max_width) };
            self.motion_views.insert(id.to_owned(), MotionView::new(motion, max_width));
        }
        // The clip's clock follows the music: paused, the cover holds still.
        // Read before the borrow of `motion_views`: `playing` wants all of `self`.
        let playing = self.playing() || self.buffering;
        // The song's clip colours are kept already: its first frame needn't be taken again.
        let known = self.clip_art.contains_key(id);
        let view = self.motion_views.get_mut(id)?;
        view.last_used = std::time::Instant::now();
        view.set_playing(playing);
        let (tex, colours) = view.texture(ctx, known)?;
        // The backdrop's clip is a film behind frosted glass: no accent reads its
        // colours, and the palettes keep for the sleeve's covers alone — a
        // backdrop-only cache would only grow, one 64 × 64 art a song.
        if let Some(art) = colours.filter(|_| !id.starts_with("lyrics:")) {
            self.clip_art.insert(id.to_owned(), art);
        }
        Some(widgets::MotionSprite { id: tex.id(), size: tex.size_vec2() })
    }

    /// The playing cover's colours arrived: the accent wears them (now playing reads
    /// it from here), and the background follows where [`Self::worn_source`] says
    /// they're wanted.
    fn show_cover_colours(&mut self, now: f64) {
        let Some(art) = self.cover_colours().cloned() else { return };
        self.accent = art.accent;
        // The background and the pages' accent follow [`Self::worn_source`]: now
        // playing keeps this cover's colours, the pages wear them only where Settings
        // › Appearance says (`sync_colours`, run every frame).
        self.sync_colours(now);
    }

    /// The playing song's cover colours, preferring its visible animated cover.
    fn cover_colours(&self) -> Option<&crate::art::Art> {
        let id = self.current_id()?;
        (self.clip_leads.as_deref() == Some(id))
            .then(|| self.clip_art.get(id))
            .flatten()
            .or_else(|| self.track_art.as_ref().filter(|_| self.art_key.as_deref() == Some(id)))
    }

    /// What the background and the pages' accent wear: the source's key, naming where
    /// the colours came from so a change feeds the shader once, and the art itself.
    /// Now playing keeps the playing cover's colours whatever the switches say — the
    /// overlay paints over this same background and with this same accent; its art
    /// still arriving keeps the song before's palette up (the idle backdrop when
    /// there is none), so the two never mix songs. The pages follow Settings ›
    /// Appearance: with dynamic colours
    /// on, an artist, album or playlist page wears artwork colours — the playing
    /// song's with the override on, else the page's own — and every other page (and
    /// the feature off, its default) wears the idle backdrop, the app as it stands
    /// with nothing playing. The accent's side of this decision, read per widget
    /// draw, is [`Self::worn_accent`].
    fn worn_source(&self) -> Option<(String, &crate::art::Art)> {
        if self.np_open {
            if let Some(id) = self.current_id()
                && let Some(art) = self.cover_colours()
            {
                // A clip's colours stand in for the still cover's while it leads, and the
                // key says which, so the handover between the two refeeds.
                let kind = if self.clip_leads.as_deref() == Some(id) { "clip" } else { "track" };
                return Some((format!("{kind}:{id}"), art));
            }
            // The song's cover is still on its way: the song before's palette stays up,
            // background and accent alike, rather than a page's colours under another
            // song's accent. With no song before to keep, the idle backdrop.
            return Some(self.track_art.as_ref().map_or_else(
                || ("idle".into(), crate::art::idle()),
                |art| (format!("track:{}", self.art_key.as_deref().unwrap_or("wait")), art),
            ));
        }
        if !self.dynamic_colours {
            return Some(("idle".into(), crate::art::idle()));
        }
        let (id, key) = match &self.page {
            Page::Artist(id) => (id, format!("artist:{id}")),
            Page::Album(id) | Page::Playlist(id) => (id, format!("list:{id}")),
            _ => return Some(("idle".into(), crate::art::idle())),
        };
        // The playing song stands in only on the pages that wear artwork at all:
        // Home, Search and the rest keep the idle backdrop even with this on.
        if self.dynamic_playing && let Some(art) = self.cover_colours() {
            let id = self.current_id().unwrap_or_default();
            let kind = if self.clip_leads.as_deref() == Some(id) { "clip" } else { "track" };
            return Some((format!("{kind}:{id}"), art));
        }
        // A cached palette wears only the cover the page shows now. A playlist that
        // changed its art, a refresh that dropped its thumbnails, or a fetch that
        // failed leaves no usable cover — the last palette standing (the page's old
        // one, or the artist page's colours the visit started from) isn't it. Fall
        // to the idle backdrop until one lands; the background crossfades it in.
        let url = self.page_cover(id);
        match self.page_arts.get(id).filter(|(u, _)| Some(u.as_str()) == url.as_deref()) {
            Some((_, a)) => Some((key, a)),
            None => Some(("idle".into(), crate::art::idle())),
        }
    }

    /// The cover the page's own artwork colours are for: the artist's banner (its
    /// avatar when there's no banner) or the collection's cover. The same URL
    /// [`Self::page_art_request`] asks under, read by the worn selection so a cached
    /// palette wears only the cover the page shows now.
    fn page_cover(&self, id: &str) -> Option<String> {
        match &self.page {
            Page::Artist(_) => self.artist.as_ref().filter(|a| &a.id == id).and_then(|a| {
                crate::model::pick(&a.banner, 544).or_else(|| crate::model::pick(&a.avatar, 544)).map(str::to_owned)
            }),
            Page::Album(_) | Page::Playlist(_) => {
                self.lists.get(id).and_then(|o| crate::model::pick(&o.c.thumbs, 544).map(str::to_owned))
            }
            _ => None,
        }
    }

    /// The background wears [`Self::worn_source`]: fed when its source changes, since
    /// `set_art` starts a crossfade and a feed per frame would never let it finish.
    /// `self.worn` keeps what was fed, for the pages' full-bleed headers, which melt
    /// into the same colours ([`shell::page_line_color`]).
    fn sync_colours(&mut self, now: f64) {
        let Some((key, art)) = self.worn_source() else { return };
        // Same key, same art: the background is already this. A retry that replaced
        // the art under the same key (a cover that failed, then arrived) still feeds.
        // Compared while borrowed: the equality decides before a clone is paid for.
        if self.worn.as_ref().is_some_and(|(k, a)| *k == key && *a == *art) {
            return;
        }
        let owned = art.clone();
        if let Some(bg) = &self.bg {
            bg.set_art(owned.clone());
        }
        // The wgpu blur frosts whatever the background wears (egui-prismglass's
        // backdrop image), so its glass surfaces follow the same source selection
        // the pages do — Dynamic colours off turns them to the idle backdrop with
        // the background, and Now playing keeps the track cover — fed once per
        // change, the same feed the background gets.
        self.glass.feed_art(&owned);
        self.worn = Some((key, owned));
        self.art_changed = now;
    }

    /// The current scoped page's artwork colours, asked for on each visit while
    /// dynamic colours show them and until a fetch lands: the artist's banner (its
    /// avatar when there's no banner) or the collection's cover, through the same
    /// palette pass the playing cover's takes (`Req::Art`, answered under a `page:` key).
    fn page_art_request(&mut self) {
        if !self.dynamic_colours {
            return;
        }
        let (id, url) = match &self.page {
            Page::Artist(id) | Page::Album(id) | Page::Playlist(id) => (id, self.page_cover(id)),
            _ => return,
        };
        let Some(url) = url else { return };
        // The identity a late answer is measured against, kept even when the cover is
        // already cached and no request goes out.
        self.page_art_want.insert(id.clone(), url.clone());
        // The same cover, already asked for or worn: nothing to do. A page whose cover
        // changed (a playlist's new art) asks again under the new URL, while a miss of
        // the same one still isn't a request a frame.
        let asked = self.page_art_asked.get(id.as_str()).is_some_and(|u| *u == url);
        let known = self.page_arts.get(id.as_str()).is_some_and(|(u, _)| *u == url);
        if asked || known {
            return;
        }
        self.page_art_asked.insert(id.clone(), url.clone());
        self.backend.request(Req::Art { key: format!("page:{id}"), url: Some(url) });
    }

    /// The animated cover went off screen (Now playing closed, the window hidden): the
    /// colours go back to the still cover's if they were the clip's.
    fn drop_cover_clip(&mut self, now: f64) {
        if self.clip_leads.take().is_some() {
            self.show_cover_colours(now);
        }
    }

    /// The art the background's colours wear ([`Self::worn_source`]), for the pages'
    /// full-bleed headers, which melt into the colour the shader paints under them.
    fn worn_art(&self) -> Option<&crate::art::Art> {
        self.worn.as_ref().map(|(_, a)| a)
    }

    /// Whether the background wears a page's own artwork rather than the idle
    /// backdrop: artist, album and playlist pages wear theirs (and Now playing the
    /// track's), while home, search and the rest sit on the idle backdrop, whose
    /// colour never changes — there the background is a flat fill, not the shader.
    fn page_wears_art(&self) -> bool {
        self.worn.as_ref().is_some_and(|(key, _)| key != "idle")
    }

    /// The accent [`Self::worn_source`]'s colours carry, read without building or
    /// cloning a backdrop — `accent_color` runs for every widget drawn, and the art
    /// behind the source is a 64×64 image a clone per read would copy for nothing.
    /// The branches stand where [`Self::worn_source`]'s do, so the two keep deciding
    /// the same thing.
    fn worn_accent(&self) -> Option<Color32> {
        if self.np_open {
            // Same branches as `worn_source`: the playing cover, else the song before's
            // palette while the new one's art is on its way.
            return Some(self.cover_colours().map(|a| a.accent).or_else(|| self.track_art.as_ref().map(|a| a.accent)).unwrap_or(crate::art::IDLE_ACCENT));
        }
        if !self.dynamic_colours {
            return Some(crate::art::IDLE_ACCENT);
        }
        let id = match &self.page {
            Page::Artist(id) | Page::Album(id) | Page::Playlist(id) => id,
            _ => return Some(crate::art::IDLE_ACCENT),
        };
        if self.dynamic_playing && let Some(art) = self.cover_colours() {
            return Some(art.accent);
        }
        // Same cover the worn selection matches: a palette from another cover (the
        // page's old one, a fetch that failed) isn't worn, so its accent isn't either.
        let url = self.page_cover(id);
        match self.page_arts.get(id).filter(|(u, _)| Some(u.as_str()) == url.as_deref()) {
            Some((_, art)) => Some(art.accent),
            // The page's art hasn't landed: the background still wears the last art,
            // so its accent keeps the two from showing different sleeves.
            None => self.worn.as_ref().map(|(_, art)| art.accent).or(Some(crate::art::IDLE_ACCENT)),
        }
    }

    fn accent_color(&self) -> Color32 {
        // Now playing wears the playing cover's accent (the song before's while the new
        // art is on its way); the pages wear their scoped artwork's, or the idle
        // backdrop's when nothing adapts — the app as it stands with nothing playing.
        let c = self.look().accent(self.worn_accent().unwrap_or(self.accent));
        if theme::light() {
            // A pale cover colour would barely show on light pages: deepen it.
            let luma = 0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32;
            if luma > 150.0 {
                return theme::lerp_color(c, Color32::BLACK, ((luma - 150.0) / 105.0 * 0.45).min(0.45));
            }
        }
        c
    }

    /// Whether pages draw light: only the ytm-rs theme has a light mode, and it follows
    /// Settings › Appearance › Mode.
    fn light_pages(&self, ctx: &egui::Context) -> bool {
        self.look().id == crate::preset::DEFAULT_ID && self.appearance.is_light(ctx)
    }

    /// The active theme preset. Synced once per frame (`sync_look`), so this is a plain
    /// index, not a search.
    fn look(&self) -> &'static crate::preset::Preset {
        crate::preset::active()
    }

    fn sync_look(&self) {
        let id = self.theme_id.as_str();
        if crate::preset::active().id != id {
            crate::preset::set_active(id);
        }
    }

    #[cfg(windows)]
    pub(super) fn set_windows_quality(&mut self, quality: crate::backend::WindowsQuality) {
        self.windows_quality = quality;
        self.prefer_atmos = quality == crate::backend::WindowsQuality::Atmos;
        self.backend.set_windows_quality(quality);
    }

    #[cfg(windows)]
    pub(super) fn windows_receiver_enabled(&self, endpoint_id: &str) -> bool {
        !endpoint_id.is_empty() && self.windows_receiver_endpoints.iter().any(|id| id.eq_ignore_ascii_case(endpoint_id))
    }

    #[cfg(windows)]
    pub(super) fn set_windows_receiver_endpoint(&mut self, endpoint_id: &str, on: bool) {
        if endpoint_id.is_empty() {
            return;
        }
        if on {
            if !self.windows_receiver_endpoints.iter().any(|id| id.eq_ignore_ascii_case(endpoint_id)) {
                self.windows_receiver_endpoints.push(endpoint_id.to_owned());
            }
        } else {
            self.windows_receiver_endpoints.retain(|id| !id.eq_ignore_ascii_case(endpoint_id));
        }
        self.audio.set_receiver_endpoints(self.windows_receiver_endpoints.clone());
    }

    /// Recheck the current track once after endpoint, spatial, immersive, quality
    /// or receiver eligibility has settled into a different value.
    #[cfg(windows)]
    fn sync_windows_route(&mut self, ctx: &egui::Context, now: f64) {
        if !self.audio.status.started(self.generation) {
            self.windows_route.clear_pending();
            return;
        }
        let key = {
            let status = &self.audio.status;
            let endpoint = status.windows_endpoint();
            let receiver = endpoint.display && endpoint.ddplus && self.windows_receiver_enabled(&endpoint.id);
            WindowsRouteKey {
                generation: self.generation,
                endpoint_id: endpoint.id,
                spatial: endpoint.spatial,
                immersive: status.windows_immersive(),
                quality: self.windows_quality,
                receiver,
            }
        };
        let new_generation = self.windows_route.is_new_generation(&key);
        let applied_matches = new_generation
            && self.playing_track().is_some_and(|track| self.backend.windows_route_policy_matches(self.generation, &track.id));
        let notify = self.windows_route.observe(key.clone(), applied_matches, now, WINDOWS_ROUTE_DEBOUNCE_SECS);
        if notify {
            if let Some(track) = self.playing_track().cloned() {
                self.backend.windows_route_changed(self.generation, &track);
            }
        } else {
            if self.windows_route.pending_deadline(WINDOWS_ROUTE_DEBOUNCE_SECS).is_none()
                && self.backend.windows_route_retry_pending(self.generation)
            {
                self.windows_route.arm_retry(key, now);
            }
            if let Some(deadline) = self.windows_route.pending_deadline(WINDOWS_ROUTE_DEBOUNCE_SECS) {
                ctx.request_repaint_after(Duration::from_secs_f64((deadline - now).max(0.0)));
            }
        }
    }

    /// Height of the bottom player area: the capsule's 50 points plus the margin it
    /// floats on.
    fn bar_height(&self) -> f32 {
        80.0
    }

    pub(super) fn open_manual_lyrics_dialog(&mut self) {
        let Some(track) = self.playing_track().cloned() else { return };
        let secs = track
            .duration
            .or_else(|| self.audio.status.duration().map(|d| d.as_secs() as u32).filter(|&s| s > 0));
        let duration = secs.map(fmt_time).unwrap_or_default();
        // A day at most: no song is longer, and it keeps the milliseconds in range.
        let track_duration_ms = secs.map_or(0, |s| s.min(86_400) as i32 * 1000);
        self.dialog = Some(Dialog::ManualLyrics(dialogs::ManualLyrics {
            video_id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist_line(),
            album: track.album.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
            duration,
            track_duration_ms,
            searching: false,
            generation: 0,
            results: None,
            import_error: None,
            picked_import: std::sync::Arc::default(),
        }));
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.settle();
        self.toast = Some((without_urls(msg.into()), -1.0));
    }

    /// A toast with an Open folder button that opens `dir`.
    fn toast_folder(&mut self, msg: impl Into<String>, dir: std::path::PathBuf) {
        let msg = without_urls(msg.into());
        self.toast_folder = Some((msg.clone(), dir));
        self.toast(msg);
    }

    /// The folder the toast up now opens, if it has an Open folder button.
    fn shown_folder(&self) -> Option<&std::path::PathBuf> {
        let (msg, _) = self.toast.as_ref()?;
        self.toast_folder.as_ref().filter(|(m, _)| m == msg).map(|(_, dir)| dir)
    }

    /// How long the toast stays before it fades: long enough to reach its Undo or Open
    /// folder, if it has one.
    fn toast_hold(&self) -> f32 {
        if self.undo.is_some() || self.shown_folder().is_some() { 7.0 } else { 4.1 }
    }

    /// Settings › Storage › Keep played songs on disk, as set now, to the backend; a smaller
    /// size is trimmed to at once.
    pub(super) fn apply_audio_cache(&mut self) {
        self.backend.set_audio_cache(if self.audio_cache { crate::audio_cache::cap_bytes(self.audio_cache_gb) } else { 0 });
    }

    /// Settings › Storage's Clear cache, once asked. An update that's downloading or
    /// waiting to install keeps its files.
    fn clear_cache(&mut self, ctx: &egui::Context) {
        use crate::update::State;
        let keep_updates = self.updater.as_ref().is_some_and(|u| matches!(u.state(), State::Downloading { .. } | State::Ready { .. }));
        self.storage.clear(ctx, self.backend.data_dir(), &crate::downloads::folder(), keep_updates);
    }

    /// Settings › Storage's Remove all downloads, once asked.
    fn remove_downloads(&mut self, ctx: &egui::Context) {
        self.storage.remove_downloads(ctx, self.backend.data_dir(), &crate::downloads::folder());
    }

    /// Settings › Appearance › Visual preset: set every setting the bundle owns — the
    /// rest (Mode, Font, Zoom…) are the listener's own. The lyrics' intensive glow is
    /// one of them (it lives in Appearance now, not Lyrics). `ctx` re-styles the
    /// animation time; `None` at launch, where the first frame styles it anyway.
    pub(super) fn apply_visual(&mut self, ctx: Option<&egui::Context>) {
        use crate::theme::VisualPreset;
        match self.visual {
            VisualPreset::Custom => {}
            // Older computers: no animation or glow anywhere. The backdrop stays the
            // theme's own — held still by the no-animation settings — and its heavy
            // blur with it. Playback itself is untouched.
            VisualPreset::Barebones => {
                self.anim_bg = false;
                self.reactive_bg = false;
                self.disable_blur = false;
                self.animated_covers = false;
                self.ambient_light = false;
                self.reduce_motion = true;
                self.cover_fx = false;
                self.lyric_fx = false;
                self.lyric_prefs.glow_boost = false;
                self.lyric_light = true;
                self.np_bg = None;
                self.lyrics_full_rate = false;
                self.np_visualizer = visualizer::Style::Off;
            }
            VisualPreset::High => {
                self.anim_bg = true;
                self.reactive_bg = true;
                self.disable_blur = false;
                self.animated_covers = true;
                self.ambient_light = true;
                self.reduce_motion = false;
                self.cover_fx = true;
                self.lyric_fx = true;
                self.lyric_prefs.glow_boost = true;
                self.lyric_light = false;
                self.np_bg = None;
                self.lyrics_full_rate = true;
                if self.np_visualizer == visualizer::Style::Off {
                    self.np_visualizer = visualizer::Style::default();
                }
            }
        }
        theme::set_motion(!self.reduce_motion);
        if let Some(ctx) = ctx {
            theme::install_style(ctx);
        }
    }

}



#[derive(Clone, Copy)]
struct FocusChange {
    lost: bool,
    regained: bool,
    pointer_over: bool,
    now: f64,
}

#[derive(Clone, Copy)]
struct WindowAvailability {
    busy: bool,
    hidden: bool,
    fullscreen: bool,
}

const FOCUS_MINI_RESTORE_DELAY: f64 = 0.05;
/// How long focus stays away before the window turns into the mini player. A window
/// restored from minimized still reports the focus it lost then, for a frame or two.
const FOCUS_MINI_SWITCH_DELAY: f64 = 0.1;
/// A switch whose frame comes this much later waited behind a minimized window, where no
/// frames run, so the focus it saw is out of date: wait again.
const FOCUS_MINI_STALE: f64 = 0.5;

/// System file pickers open: they take focus from the window like another app would,
/// but the window should stay as it is behind them.
static PICKERS_OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Runs a system file picker, which blocks until it's closed (call it off the UI thread).
pub(crate) fn picking<T>(pick: impl FnOnce() -> T) -> T {
    PICKERS_OPEN.fetch_add(1, Ordering::Relaxed);
    let picked = pick();
    PICKERS_OPEN.fetch_sub(1, Ordering::Relaxed);
    picked
}

/// The same for a picker awaited in async code (rfd's AsyncFileDialog, on the backend).
pub(crate) async fn picking_async<T>(pick: impl Future<Output = T>) -> T {
    PICKERS_OPEN.fetch_add(1, Ordering::Relaxed);
    let picked = pick.await;
    PICKERS_OPEN.fetch_sub(1, Ordering::Relaxed);
    picked
}

fn auto_mini_allowed(
    enabled: bool,
    google_sign_in: bool,
    spotify_sign_in: bool,
    tray_interacting: bool,
    picker_open: bool,
) -> bool {
    enabled && !google_sign_in && !spotify_sign_in && !tray_interacting && !picker_open
}

fn focus_mini_request(
    enabled: bool,
    active: &mut bool,
    interacted: &mut bool,
    restore_at: &mut Option<f64>,
    switch_at: &mut Option<f64>,
    window: WindowAvailability,
    change: FocusChange,
) -> Option<bool> {
    if change.lost {
        *restore_at = None;
        *interacted = false;
        *switch_at = Some(change.now + FOCUS_MINI_SWITCH_DELAY);
    }
    if change.regained {
        *switch_at = None;
    }
    if let Some(at) = *switch_at {
        if !enabled || *active || window.busy || window.hidden || window.fullscreen {
            *switch_at = None;
        } else if change.now >= at + FOCUS_MINI_STALE {
            *switch_at = Some(change.now + FOCUS_MINI_SWITCH_DELAY);
        } else if change.now >= at {
            *switch_at = None;
            *active = true;
            return Some(true);
        }
    }
    if !*active {
        *restore_at = None;
        return None;
    }
    if change.regained {
        *restore_at = (!change.pointer_over).then_some(change.now + FOCUS_MINI_RESTORE_DELAY);
    }
    if restore_at.is_some_and(|at| change.now >= at) {
        *restore_at = None;
        if change.pointer_over {
            return None;
        }
        let keep_mini = std::mem::take(interacted);
        if !keep_mini {
            *active = false;
            return Some(false);
        }
    }
    None
}

impl App {
    /// While the window is hidden, when the next thing that goes by the clock is due.
    /// `None`: nothing is, and only an event (the audio thread's, a click on the tray)
    /// wakes it.
    fn hidden_wait(&self, playing: bool) -> Option<Duration> {
        let sleep = match self.sleep {
            Some(Sleep::At(at)) => Some(at.saturating_duration_since(std::time::Instant::now())),
            _ => None,
        };
        // A song loading: its stalls and retries are timed by frames.
        let buffering = self.buffering.then_some(Duration::from_secs(1));
        // A jam keeps in step with the others' positions.
        let jam = self.jam.active().then_some(Duration::from_secs(1));
        [self.scrobble_wait(), sleep, buffering, jam].into_iter().flatten().min()
    }

    /// Saves while the window is hidden. eframe saves only on frames it draws, none of
    /// which run then, so something changed meanwhile (from the tray, media keys, a
    /// remote) would wait for the window to come back. Saved here instead, a while after
    /// the frame that may have changed it: frames run hidden only when something happens.
    /// The file is written only when something in it changed.
    fn save_hidden(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !self.window_hidden {
            return;
        }
        let left = AUTO_SAVE.saturating_sub(self.last_saved.elapsed());
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        let Some(storage) = frame.storage_mut() else { return };
        eframe::App::save(self, storage);
        storage.flush();
        // Playing, the place in the song moves on with no frame to save it: come back
        // for it in a while. Paused, nothing changes until something wakes a frame.
        if self.playing() {
            ctx.request_repaint_after(AUTO_SAVE);
        }
    }
}

/// Seconds on a clock that keeps going while the window is hidden. egui's
/// (`ctx.input(|i| i.time)`) stands still then, as only `logic` runs: this one is for what
/// must run out unseen (a toast's Undo, the switch to the mini player).
pub(super) fn clock() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// How often what the app keeps is saved.
const AUTO_SAVE: Duration = Duration::from_secs(30);

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // The app paints every pixel of its own windows, so the root never sees this.
        [0.0, 0.0, 0.0, 0.0]
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        pace::frame(ctx);
        theme::set_rubber_band(ctx, self.rubber_band);
        self.lyric_view.release_hidden(ctx.cumulative_pass_nr());
        self.mini.release_hidden(ctx.cumulative_pass_nr());
        let now = ctx.input(|i| i.time);
        let wall = clock();
        let focused = ctx.input(|i| i.focused);
        let pointer_over = ctx.input(|i| i.pointer.hover_pos()).is_some();
        let lost_focus = self.was_focused && !focused;
        let refocused = focused && !self.was_focused;
        self.was_focused = focused;
        let hidden = self.hidden_to_tray || ctx.input(|i| i.viewport().minimized == Some(true));
        let tray_interacting = crate::tray::interacting()
            || (self.tray.is_some() && ctx.input(|i| i.viewport().close_requested()));
        let auto_mini = auto_mini_allowed(
            self.auto_mini_on_focus_loss,
            self.signing_in.load(Ordering::Relaxed),
            self.transfer.signing_in.load(Ordering::Relaxed),
            tray_interacting,
            PICKERS_OPEN.load(Ordering::Relaxed) > 0,
        );
        if let Some(on) = focus_mini_request(
            auto_mini,
            &mut self.focus_mini_active,
            &mut self.focus_mini_interacted,
            &mut self.focus_mini_restore_at,
            &mut self.focus_mini_switch_at,
            WindowAvailability {
                busy: self.mini.busy(),
                hidden,
                fullscreen: self.fullscreen,
            },
            FocusChange { lost: lost_focus, regained: refocused, pointer_over, now },
        ) {
            self.mini.request(on);
        }
        for at in [self.focus_mini_restore_at, self.focus_mini_switch_at].into_iter().flatten() {
            ctx.request_repaint_after(Duration::from_secs_f64((at - now).max(0.0)));
        }
        if tray_interacting && self.focus_mini_active {
            self.focus_mini_interacted = true;
        }
        // The clip's colours stand in only while it's on screen — the frame just drawn
        // said so (`animated_cover`); once one hasn't, back to the still cover's.
        if !self.clip_shown || self.clip_leads.as_deref() != self.current_id() {
            self.drop_cover_clip(now);
        }
        self.clip_shown = false;
        self.sync_look();
        self.page_art_request();
        self.pump(ctx, now);
        #[cfg(windows)]
        self.sync_windows_route(ctx, now);
        // The background's colours follow the page, the now-playing state and the
        // switches, decided here so every change lands in one place — after the pump so
        // a page's art answered this pass is worn by the same pass that draws it.
        self.sync_colours(now);
        self.sync_sleep();
        self.sync_staged();
        // The queue may have turned onto the same album's songs or away from them.
        self.sync_transition();
        // A sorted playlist that loads again in a while, for its new order.
        if let Some(t) = self.sorting.values().filter_map(lists::SortWait::due).reduce(f64::min) {
            ctx.request_repaint_after(Duration::from_secs_f64((t - now).max(0.0)));
        }
        self.skip_segments(ctx);
        // System media controls and taskbar buttons follow the player however it changed.
        let playing = self.playing() || self.buffering;
        if let Some(m) = &mut self.media {
            // Play and pause from the OS skip the frame while they'd do what `toggle` does.
            m.set_direct(self.queue.index.is_some() && self.resume_at.is_none() && !self.jam.locked());
            // Not for a song shown without loading, while the last one may still be stopping.
            if self.resume_at.is_none() {
                m.sync_length(self.audio.status.stream_duration(self.generation));
            }
            // A song not loaded yet is at its start point; the player may still be stopping.
            m.sync(playing, self.buffering, self.resume_at.unwrap_or_else(|| self.audio.status.position()));
            if let Some(wait) = m.sync_volume(self.audio.volume()) {
                ctx.request_repaint_after(wait);
            }
            m.sync_modes(self.queue.shuffled(), self.queue.repeat);
        }
        self.request_lyric_extras();
        // Upload: files from the picker. Files dropped on the window are local music:
        // they play from where they are, which is what dropping them in asks for.
        let picked = self.picked_uploads.lock().unwrap().take().unwrap_or_default();
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !picked.is_empty() {
            self.upload_files(picked);
        }
        if !dropped.is_empty() {
            self.add_local(ctx, dropped);
        }
        // Local music: files added or removed since the page last looked, and the last
        // add's count for its toast.
        if self.local_seen != crate::local::revision() {
            self.read_local();
        }
        if let Some(n) = self.take_local_added() {
            self.toast(if n == 0 {
                "No new songs in those files".to_owned()
            } else if n == 1 {
                "Added 1 song to Local music".to_owned()
            } else {
                format!("Added {n} songs to Local music")
            });
        }
        self.settings_file_picked(ctx, frame);
        transfer::poll(self, ctx, now);
        // A lyrics clip a backdrop can no longer take retires here, not in the
        // draw path: the panel that showed it may already be closed, and the
        // sweep inside `motion_sprite` only runs while something else wants a
        // decoder — Animated covers off with it, the decoder would loop on
        // behind a backdrop that's gone.
        if !self.spotify_canvas || crate::theme::motion() <= 0.0 || !self.transfer.spotify_session() {
            self.motion_views.retain(|k, _| !k.starts_with("lyrics:"));
        } else {
            // Eligible but unused — the panel closed on it, and with Animated
            // covers off nothing calls the sweep in `motion_sprite` — a lyrics
            // clip expires here the same six seconds after its last ask.
            self.motion_views.retain(|k, v| !k.starts_with("lyrics:") || v.last_used.elapsed() < Duration::from_secs(6));
        }
        let wayland = integrations::is_wayland(frame);
        self.wayland = wayland;
        if crate::deeplink::take_show() {
            self.bring_back(ctx, wayland);
        }
        for invite in crate::deeplink::take() {
            // Opened with a link (a jam or party invite): that's what's wanted, not last
            // session's song, even while the invite is still being joined.
            self.resume_on_open_pending = false;
            self.bring_back(ctx, wayland);
            match invite {
                crate::deeplink::Invite::Jam(code) => jam::open_link(self, code, None),
                crate::deeplink::Invite::Party(code, server) => jam::open_link(self, code, server),
            }
        }
        for a in std::mem::take(&mut self.actions) {
            self.apply(a);
        }
        if std::mem::take(&mut self.resume_on_open_pending) {
            self.resume_on_open();
        }
        jam::tick(self, ctx);
        connect::tick(self, ctx);
        self.seek_wheel_rest(ctx, now);
        jam::dev_script(self, ctx, now);
        // Fallback Discord token check landed: store the account; sync_discord will use
        // it automatically whenever no local Discord desktop client is answering over IPC.
        if let Some(r) = self.take_discord_link_result() {
            match r {
                integrations::LinkOutcome::Connected(token, user) => {
                    self.discord_link_notice = None;
                    self.discord_token_draft.clear();
                    self.discord_show_token = false;
                    if let Some(link) = self.discord_link.take() {
                        link.shutdown();
                    }
                    self.discord_link_token = Some(token);
                    // An unanswered lookup links without details: don't keep an old account name.
                    self.discord_link_user = user;
                    let ipc_active = self.discord_enabled && self.discord.as_ref().is_some_and(|d| d.is_connected());
                    // Preserve active local IPC sent-state when only saving a standby fallback token
                    // so stopping playback still sends a clear to the local Discord client.
                    if !ipc_active {
                        self.discord_sent = None;
                        self.discord_updates = Default::default();
                    }
                    self.toast(match (&self.discord_link_user, ipc_active) {
                        (Some(u), true) => format!("Fallback Discord account saved as {} (local IPC is active)", u.name),
                        (None, true) => "Fallback Discord token saved (local IPC is active)".to_owned(),
                        (Some(u), false) => format!("Discord connected as {}", u.name),
                        (None, false) => "Discord connected".to_owned(),
                    });
                }
                integrations::LinkOutcome::Failed(e) => {
                    self.discord_link_notice = Some(e.clone());
                    self.toast(format!("Connecting Discord failed: {e}"));
                }
            }
        }
        if self.page_changed < 0.0 {
            self.page_changed = now;
        }
        // Dev hook: YTM_NP_TOGGLE_AT=<secs>[,<secs>…] clicks the Lyrics chip at those times.
        if let Some(v) = dev_var("YTM_NP_TOGGLE_AT") {
            let times: Vec<f64> = v.split(',').filter_map(|t| t.parse().ok()).collect();
            let id = egui::Id::unique("dev-np-toggles");
            let done: usize = ctx.data(|d| d.get_temp(id)).unwrap_or(0);
            if let Some(&t) = times.get(done) {
                if now >= t {
                    ctx.data_mut(|d| d.insert_temp(id, done + 1));
                    self.np_tab = if self.np_tab == NpTab::Lyrics { NpTab::Art } else { NpTab::Lyrics };
                } else {
                    ctx.request_repaint_after(Duration::from_secs_f64(t - now));
                }
            }
        }
        fit_window_to_monitor(ctx);
        // Dev hook: YTM_MINI=<secs>[,<secs>…] switches between the mini player and the
        // full window at those times (YTM_MINI=1: the mini player after a second).
        if let Some(v) = dev_var("YTM_MINI") {
            let times: Vec<f64> = v.split(',').filter_map(|t| t.parse().ok()).collect();
            let id = egui::Id::unique("dev-mini");
            let done: usize = ctx.data(|d| d.get_temp(id)).unwrap_or(0);
            if let Some(&t) = times.get(done) {
                if now >= t {
                    ctx.data_mut(|d| d.insert_temp(id, done + 1));
                    self.mini.request(done.is_multiple_of(2));
                } else {
                    ctx.request_repaint_after(Duration::from_secs_f64((t - now).min(0.2)));
                }
            }
        }
        if let Some(on) = self.mini.take_request() {
            self.set_mini(ctx, on, now);
        }
        self.mini.tick(ctx, now, self.fullscreen);
        self.mini.snap_after_swipe(ctx, frame, now);
        #[cfg(target_os = "macos")]
        self.mini.sync_spaces(frame);
        #[cfg(windows)]
        self.mini.sync_spaces(ctx, frame);
        recognize::tick(self, ctx);
        self.tray_window(ctx, frame);
        crate::tray::finish_interaction();
        #[cfg(target_os = "macos")]
        self.mini.sync_click_activation(ctx, frame);
        #[cfg(target_os = "macos")]
        self.mac_window(ctx);
        #[cfg(target_os = "macos")]
        self.sync_macos_menu(ctx);
        {
            // Only the full window: the mini player is small and kept in sight, and switching
            // to or from it changes the window under the check. One about to turn into it
            // (focus went to a window that may cover it) waits for that.
            let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
            let shown = !self.hidden_to_tray && !minimized && !self.mini.busy() && self.focus_mini_switch_at.is_none();
            if refocused {
                self.occlusion.recheck();
            }
            self.occlusion.poll(ctx, frame, shown);
            self.occluded = shown && ctx.input(|i| i.viewport().occluded == Some(true));
            self.window_hidden = self.hidden_to_tray || minimized || self.occluded;
        }
        self.save_hidden(ctx, frame);
        self.trim_hidden(ctx);
        comments::sweep_gifs();
        self.ask_lyrics(ctx);
        if let Some((slot, result)) = self.discord_artwork.take_import() {
            match result {
                Ok(file) => self.discord_prefs.images[slot].file = Some(file),
                Err(err) => self.toast(format!("Could not import Discord artwork: {err:#}")),
            }
        }
        self.sync_discord(ctx);
        self.sync_song_notification(ctx);
        self.sync_lastfm();
        self.sync_listenbrainz();
        self.sync_speaker_search(ctx);
        // Toasts go by `clock`: an Undo's time runs out with the window hidden or covered
        // too, so they're timed, expired and settled above the hidden return — one that
        // ran out while covered would otherwise stay local until the window shows again.
        let hold = f64::from(self.toast_hold()) + 0.4;
        if let Some((_, t)) = &mut self.toast {
            if *t < 0.0 {
                *t = wall;
            } else if wall - *t > hold {
                self.toast = None;
            }
        }
        if self.toast.is_none() {
            self.settle();
        } else if self.undo.is_some()
            && let Some((_, t)) = &self.toast
        {
            // Woken for it to run out when nothing else draws (hidden, say).
            ctx.request_repaint_after(Duration::from_secs_f64((t + hold - wall).max(0.0) + 0.01));
        }
        // In the tray, or minimized: nothing would be seen, so nothing is drawn. eframe
        // skips a minimized window itself, but not one hidden in the tray (it can't tell on
        // Windows or X11), and would otherwise draw the whole window, background and all,
        // for every frame the player asks for. The player's bookkeeping above is all in
        // `logic`; `ui` below returns before drawing anything while hidden.
        if self.window_hidden {
            self.visualizer.hide();
            // In the tray, minimized or covered: nothing to draw, only the player
            // bookkeeping. The audio thread's events wake it; what goes by the clock asks
            // for its own time (see `hidden_wait`) — and the fork's own slow heartbeat
            // stays on top of both, so a show request (from the tray, or a later launch)
            // is always picked up within seconds, even if its wake-up was lost.
            let wait = self.hidden_wait(self.playing() || self.buffering).map_or(Duration::from_secs(2), |w| w.min(Duration::from_secs(2)));
            ctx.request_repaint_after(wait);
            return;
        }
        self.sync_tempo();
        self.sync_server_queue(refocused, now);
        self.tick_updates(ctx, now);
        let np = widgets::NowPlaying {
            song: self.playing_song(),
            // Autoplay moved on from it, say: its play button starts it again.
            source: self.queue_source.clone().filter(|_| !self.queue.plays_elsewhere()),
            playing: self.playing() || self.buffering,
        };
        ctx.data_mut(|d| d.insert_temp(widgets::NowPlaying::id(), np));
        // Frame pacing: idle costs nothing. While a song plays, the now-playing view and a
        // page with something moving (the playing row's bars, a drifting background) run
        // at ~30 fps so the seekbar glides; a still page at 10. The synced lyrics ask for
        // every frame while they animate (the karaoke sweep must be smooth). Paused draws
        // nothing; buffering polls at 4 fps. Each egui frame re-lays-out the UI, so frame
        // rate is the main CPU cost.
        let playing = self.playing();
        let np = nowplaying::open_progress(ctx, self.np_open && self.current().is_some());
        let np_transition = (self.np_open && np < 1.0) || (!self.np_open && np > 0.0);
        if np_transition {
            // The sheet's own flight, paused included: 33 ms until it lands either way.
            pace::repaint_after(ctx, Duration::from_millis(33));
        } else if self.np_open && playing && !self.mini.busy() {
            // Blur off halves the rate — but the record's spin and a moving cover
            // read as stutter at half of it, so they keep the full one.
            let spinning = !self.reduce_motion && self.look().cover.shape == crate::preset::Shape::Record;
            let clip = self.animated_covers && self.clip_leads.as_deref() == self.current_id();
            let wait = if self.disable_blur && !self.lyrics_full_rate && !spinning && !clip {
                Duration::from_millis(66)
            } else {
                Duration::from_millis(33)
            };
            pace::repaint_after(ctx, wait);
        } else if playing && !self.np_open && !self.mini.busy() && !widgets::equalizer_shown(ctx) && !shell::browse_moves(self) {
            // Browsing with nothing moving but the progress line and the time: the line
            // moves a few pixels a second, about one a frame at 10 fps.
            pace::repaint_after(ctx, Duration::from_millis(100));
        } else if playing {
            // The progress line and the time glide with the extrapolated position
            // (`position_smooth`), which needs a frame to show each step: at 4 fps it stepped.
            // A line a few pixels a second needs no more than the now-playing view's 30.
            pace::repaint_after(ctx, Duration::from_millis(33));
        } else if self.buffering {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Linux: links asked for this frame are opened with the session's own environment (see `open`).
        let _links = crate::open::DrainLinks(ctx.clone());
        // The recognize card's own window shows with the app's in the tray or minimized
        // too, so it goes on before the hidden window's early return.
        recognize::popout(self, &ctx);
        if self.window_hidden {
            if self.trim == Trim::Paint {
                // This frame was painted while hidden for it: the forgotten textures went
                // now, not with the first frame after the window is back.
                self.trim = Trim::Page;
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            // Hidden to the tray or minimized: nothing decodes for.
            if self.video.take().is_some() {
                self.video_frame = None;
                self.glow = None;
            }
            // Nothing shows while the window is hidden (tray, minimized).
            return;
        }
        // Picture in picture goes on with the video, on the way there and back included;
        // the strip doesn't.
        if self.mini.busy() && !mini::video_active() && self.video.take().is_some() {
            self.video_frame = None;
            self.glow = None;
        }
        self.shortcuts(&ctx);
        // Full screen is now playing's: whatever closes it (L, a link to a page, the queue
        // emptied under it) leaves full screen too, or the window would stay full screen
        // with nothing in it (#239).
        if self.fullscreen && !(self.np_open && self.current().is_some()) {
            self.set_fullscreen(&ctx, false);
        }
        self.rating_settings.share_unlike_settings(&ctx);
        widgets::set_double_click_to_play(&ctx, self.double_click_to_play);
        let now = ctx.input(|i| i.time);
        let screen = ctx.content_rect();

        self.sync_ratings(&ctx, now);
        self.sync_look();
        // Shortcuts above can open or close now playing (or move the page) after `logic`
        // synchronized: catch the colours up before the accent and background read them.
        self.sync_colours(now);
        // The glass materials read this off the static, not off the app: the widgets that
        // draw surfaces can't see `self` (glass.rs).
        glass::set_blur_enabled(!self.disable_blur);
        let look = self.look();
        // Now playing is dark; once it's most of the way up, so is the player bar under it.
        let np = nowplaying::open_progress(&ctx, self.np_open && self.current().is_some());
        let light = self.light_pages(&ctx) && np < 0.5 && !self.fullscreen;
        // Last, so it wins over whatever pointer a hover asked for.
        pointer_hide::after_frame(&ctx, self.fullscreen, now);
        theme::set_mode(&ctx, light);
        #[cfg(target_os = "linux")]
        theme::sync_window_theme(&ctx, self.light_pages(&ctx));
        if self.chrome_applied.as_deref() != Some(look.id.as_str()) {
            if self.chrome_applied.is_none() {
                ctx.add_texture_loader(Arc::new(crate::images::Textures::default()));
            }
            theme::apply_chrome(&ctx, look);
            self.chrome_applied = Some(look.id.clone());
        }
        let accent = self.accent_color();
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("accent"), accent));
        let app_style = &look.app;
        // Once now playing has slid all the way up it hides everything but the player
        // bar, so the pages and the full-screen background under it aren't drawn.
        let covered = !self.fullscreen && np >= 1.0;
        let bar_strip = egui::Rect::from_min_max(egui::pos2(screen.left(), screen.bottom() - self.bar_height()), screen.max);
        titlebar::set_fullscreen(&ctx, self.fullscreen);
        // The mini player, or nothing but the background while the window changes size.
        dev::dev_memory(&ctx, now);
        // Decoded copies of thumbnails whose widgets went away before a texture existed
        // (fast scrolling): egui's loaders keep them until forgotten by name.
        crate::images::sweep(&ctx);
        dev::dev_probe(&ctx);
        let layout = self.mini.layout(&ctx);
        // The settings sheet needs the full window; the mini player taking it closes it.
        // On the way back from the strip a request made mid-switch waits for the full
        // window instead: the layout still reads Mini until the window starts to move,
        // and closing there would drop it before the sheet could show.
        if layout != mini::Layout::Full && self.mini.active() {
            self.settings_open = false;
        }
        if layout != mini::Layout::Full || np <= 0.001 {
            self.visualizer.hide();
        }
        if np <= 0.001 {
            // The sheet is gone: the pill's art comes back from its flight.
            shell::set_flight(&ctx, false);
        }
        titlebar::sync(&ctx, layout == mini::Layout::Full);
        // Before the mini player's early returns: its card's menu copies links too.
        if let Some(url) = self.share_pending.take() { ctx.copy_text(url); }
        // Picture in picture comes before the rest: the video fills the window, and the
        // window keeps square corners.
        if layout == mini::Layout::Mini && mini::video_active() {
            crate::fullscreen::set_rounded(None);
            mini::video_pip(self, ui, now);
            // Any shape: by every edge and corner, unlike the strip.
            titlebar::resize_edges(&ctx);
            // A toast would cover the compact prompt.
            if !self.draw_backup_prompt(&ctx, true) {
                shell::toast(self, &ctx);
            }
            self.mini.fade_in(&ctx, now, Color32::BLACK);
            dev_screenshot(&ctx, now);
            return;
        }
        // The pill draws itself, its card, its shape and the toast.
        if layout == mini::Layout::Mini && mini::pill_active() {
            mini::pill(self, ui, frame, now);
            self.draw_backup_prompt(&ctx, true);
            dev_screenshot(&ctx, now);
            return;
        }
        // The strip's window is cut to the same corner as the artwork it frames; the
        // full window keeps its corners.
        crate::fullscreen::set_rounded((layout == mini::Layout::Mini).then(|| (theme::thumb_radius() + 1.0) * ctx.pixels_per_point()));
        if layout != mini::Layout::Full {
            shell::background(self, ui, screen, now, None);
            if layout == mini::Layout::Mini {
                mini::strip(self, ui, now);
                titlebar::resize_sides(&ctx);
                if !self.draw_backup_prompt(&ctx, true) {
                    shell::toast(self, &ctx);
                }
                self.mini.fade_in(&ctx, now, shell::base_color(self));
            }
            dev_screenshot(&ctx, now);
            return;
        }
        shell::background(self, ui, screen, now, covered.then_some(bar_strip));
        // Song menus everywhere (now playing's too) offer Hide or Unhide by it.
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("hidden-tracks"), Arc::clone(&self.hidden_tracks)));
        // The veil's fractions are consumed by page widgets. The snapshot is rebuilt only
        // when a run moved, and published only while the pages under the sheet are drawn,
        // so a covered page neither rebuilds the list nor refreshes the temp it can't show.
        if !covered {
            let progress_matches = self.download_progress_snapshot.len()
                == self.download_runs.iter().filter(|r| !r.title.is_empty()).count()
                && self.download_progress_snapshot.iter().zip(self.download_runs.iter().filter(|r| !r.title.is_empty()))
                    .all(|((key, done), run)| key == &run.key && *done == run.done as f32 / run.total.max(1) as f32);
            if !progress_matches {
                self.download_progress_snapshot = Arc::new(self.download_runs.iter().filter(|r| !r.title.is_empty())
                    .map(|r| (r.key.clone(), r.done as f32 / r.total.max(1) as f32)).collect());
            }
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique("download-progress"), Arc::clone(&self.download_progress_snapshot)));
        }
        if !self.fullscreen && !covered {
            // The top of the window, down to the search box's row: what's on it comes after.
            titlebar::drag_area(ui, egui::Rect::from_min_size(screen.min, egui::vec2(screen.width(), titlebar::HEIGHT)), "main");
        }
        if !self.fullscreen && covered {
            // Now playing hides the pages: the player bar keeps its full-width place.
            let page = screen;
            egui::Panel::bottom("player").resizable(false)
                .exact_size(self.bar_height())
                .frame(egui::Frame::new())
                .show_separator_line(false)
                .show(ui, |ui| shell::player_bar(self, ui, now, false, page));
        }
        if !self.fullscreen && !covered {
            use crate::preset::SidebarStyle;
            let side_alpha = app_style.sidebar_alpha.clamp(0.0, 1.0);
            let accent = self.accent_color();
            // The logo's row is 32 points tall. On macOS it starts below the traffic
            // lights, which have the top row to themselves.
            let below = titlebar::below_lights(&ctx) as i8;
            let side_margin = egui::Margin { left: 14, right: 14, top: titlebar::top_margin(16, 32.0) + below, bottom: 16 };
            // The glass sidebar's frame is see-through: the frosted panel is painted
            // inside, at the rect the margins leave (glass.rs), so the animated
            // background blurs through it instead of standing under a flat veil.
            let (side_frame, side_glass) = match app_style.sidebar {
                SidebarStyle::Glass => (
                    egui::Frame::new().inner_margin(side_margin),
                    Some((side_margin, glass::Material::panel(accent, side_alpha, 0.0))),
                ),
                SidebarStyle::Transparent => (egui::Frame::new().inner_margin(side_margin), None),
                SidebarStyle::Solid => (egui::Frame::new().fill(look.solid()).inner_margin(side_margin), None),
                SidebarStyle::Floating => {
                    let outer = egui::Margin { left: 10, right: 4, top: 10 + below, bottom: 10 };
                    let inner = egui::Margin::symmetric(12, 14);
                    (
                        egui::Frame::new().outer_margin(outer).inner_margin(inner),
                        Some((inner, glass::Material::panel(accent, side_alpha.max(0.3), (theme::panel_radius().max(12)) as f32))),
                    )
                }
            };
            // As wide as it's drawn: the rail's width once collapsed.
            let side_w = shell::SIDEBAR_W - (shell::SIDEBAR_W - shell::rail_w()) * shell::sidebar_collapse(self, &ctx);
            // The sidebar first, so it runs the window's full height: the player floats
            // over the main section only, and the page content scrolls under it.
            egui::Panel::left("nav").resizable(false)
                .exact_size(side_w)
                .frame(side_frame)
                .show_separator_line(false)
                .show(ui, |ui| {
                    if let Some((margin, m)) = &side_glass {
                        glass::frame_glass(ui, *margin, m);
                    }
                    shell::sidebar(self, ui)
                });
            let section = ui.available_rect_before_wrap();
            let q = theme::anim_bool(&ctx, "queue-drawer", self.queue_open && !self.np_open, 0.25);
            if q > 0.01 {
                // As wide as it was dragged, leaving the page room beside it.
                let room = screen.width() - side_w - shell::QUEUE_PAGE_MIN;
                let w = shell::queue_w(self, room);
                let queue_margin = egui::Margin { left: 14, right: titlebar::edge_inset() as i8, top: 16, bottom: 16 };
                let panel = egui::Panel::right("queue").resizable(false)
                    .exact_size(w * q)
                    // Only the scroll bar's strip stays off the window's edge (and the
                    // resize border): the bar hugs the edge there, clear of the rows.
                    .frame(egui::Frame::new().inner_margin(queue_margin))
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        glass::frame_glass(ui, queue_margin, &glass::Material::panel(accent, 0.42, 0.0));
                        shell::queue_drawer(self, ui);
                    });
                // Once it's all the way out: the left edge drags.
                if q >= 1.0 {
                    shell::queue_resize_handle(self, &ctx, panel.response.rect, room);
                }
            }
            let main_right = ui.available_rect_before_wrap().right();
            // The main section's room, so the island centres on the page and glides to
            // it as the sidebars come and go — held where it stands while the pointer
            // rests on it, so its buttons stay under the pointer (Sonora's island).
            let page = egui::Rect::from_min_max(egui::pos2(section.left(), screen.top()), egui::pos2(main_right, screen.bottom()));
            egui::CentralPanel::default()
                // Nothing at the right: the pages' scroll bar hugs the window's edge (the
                // page keeps its own gutter inside), like the base this fork came from.
                // `pages::PAGE_INSET` on the left: full-bleed art (the artist's banner,
                // home's hero) paints across it to reach the sidebar's edge.
                .frame(egui::Frame::new().inner_margin(egui::Margin { left: pages::PAGE_INSET, right: 0, top: titlebar::top_margin(14, 42.0), bottom: 0 }))
                .show(ui, |ui| {
                    shell::top_bar(self, ui);
                    ui.add_space(2.0);
                    pages::page(self, ui, now);
                });
            // The player: a floating island over the page's foot, whose last rows scroll under
            // it to the window's foot rather than stopping at a seam. The Area holds only the
            // island's own room — the pill and the band its swipes cover — so nothing on the
            // page above it answers to the player.
            let strip = egui::Rect::from_min_max(
                egui::pos2(page.left(), screen.bottom() - shell::island_band()),
                egui::pos2(main_right, screen.bottom()),
            );
            egui::Area::new(egui::Id::unique("player-bar"))
                .fixed_pos(strip.min)
                .order(egui::Order::Middle)
                .show(&ctx, |ui| {
                    ui.scope_builder(egui::UiBuilder::new().max_rect(strip).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                        shell::player_bar(self, ui, now, true, page);
                    });
                });
        }
        // Settings, over the pages; the player bar below it stays in reach. Now playing
        // opening over it closes it.
        if self.np_open {
            self.settings_open = false;
        }
        let under_bar = if self.fullscreen { 0.0 } else { self.bar_height() };
        pages::settings_sheet(self, &ctx, screen.with_max_y(screen.bottom() - under_bar));
        if np > 0.001 {
            let pages = theme::set_mode(&ctx, false);
            nowplaying::overlay(self, &ctx, now);
            theme::set_mode(&ctx, pages);
        }
        self.draw_dialog(&ctx);
        palette::show(self, &ctx);
        notes::card(self, &ctx);
        notes::dialog(self, &ctx);
        shell::suggestions(self, &ctx);
        recognize::inline(self, &ctx);
        shell::toast(self, &ctx);

        // The player keeps the window buttons too: the top right stays the window's.
        titlebar::window_buttons(&ctx);
        titlebar::resize_edges(&ctx);
        // Back from the mini player.
        self.mini.fade_in(&ctx, now, shell::base_color(self));

        if dev_var("YTM_THEME_TOUR").is_some() {
            self.theme_tour(&ctx, now);
        } else {
            dev_screenshot(&ctx, now);
        }
    }

    /// Dev hook: `YTM_FAKE_POINTER=x,y` parks a synthetic pointer there, for testing
    /// hover behaviour without touching the real mouse.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.zoom = ctx.zoom_factor();
        dev_script(ctx, raw);
        if self.focus_mini_active
            && raw.events.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: true, .. }))
        {
            self.focus_mini_interacted = true;
        }
        pointer_hide::note_input(ctx, &raw.events);
        // Dev hook: YTM_FAKE_WHEEL="secs,notches" injects one wheel event, for testing.
        if let Some((at, n)) = dev_var("YTM_FAKE_WHEEL").and_then(|v| {
            let (a, n) = v.split_once(',')?;
            Some((a.parse::<f64>().ok()?, n.parse::<f32>().ok()?))
        }) {
            let fired = egui::Id::unique("dev-wheel-fired");
            let t = raw.time.unwrap_or(0.0);
            if t >= at && !ctx.data(|d| d.get_temp::<bool>(fired).unwrap_or(false)) {
                ctx.data_mut(|d| d.insert_temp(fired, true));
                raw.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, -n),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                    source: egui::MouseWheelSource::Wheel,
                });
            } else if t < at {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        // Dev hook: YTM_LOG_WHEEL=1 logs the wheel events the window sends.
        if dev_var("YTM_LOG_WHEEL").is_some() {
            for e in raw.events.iter().filter(|e| matches!(e, egui::Event::MouseWheel { .. })) {
                log::info!("wheel t={:.3} {e:?}", raw.time.unwrap_or(0.0));
            }
        }
        // A two-finger swipe over the mini player owns the gesture before the playback controls.
        self.mini.swipe_input(ctx, raw);
        let viewport_h = raw.screen_rect.map_or(800.0, |r| r.height());
        // Ahead of smooth scrolling: the wheel over a cover sets the volume, and over a seek
        // bar seeks, rather than scrolls.
        let bars = std::mem::take(&mut self.seek_wheel.drawn);
        self.volume_by_wheel(ctx, &mut raw.events, raw.time.unwrap_or(0.0), &bars);
        self.seek_by_wheel(ctx, &mut raw.events, raw.time.unwrap_or(0.0));
        if self.wheel.filter(&mut raw.events, raw.time.unwrap_or(0.0), raw.predicted_dt, viewport_h) {
            ctx.request_repaint();
        }
        if let Some((x, y)) = dev_var("YTM_FAKE_POINTER").and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?))
        }) {
            raw.events.retain(|e| !matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerGone));
            raw.events.push(egui::Event::PointerMoved(egui::pos2(x, y)));
        }
    }

    /// egui's memory is a lot of scroll offsets and text cursors, written every 30 s
    /// and parsed at every launch. Nothing needs it back but the zoom, saved in `save`.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    /// Hidden, the app saves by itself (`save_hidden`). eframe would also write a made-up
    /// window size (in the tray or minimized) that `save` puts back, rewriting the file
    /// every time with nothing changed. Closing still saves.
    fn auto_save_interval(&self) -> Duration {
        if self.window_hidden { Duration::MAX } else { AUTO_SAVE }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.save_to(storage);
        self.last_saved = std::time::Instant::now();
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        self.connect.manager.stop();
        self.settle_now();
        if let (Some(bg), Some(gl)) = (&self.bg, gl) {
            bg.destroy(gl);
        }
        // The glass blur's programs and framebuffers go while the GL context is current.
        if let Some(gl) = gl {
            self.glass.destroy(gl);
        }
        // Presence doesn't come down with the app on its own — Discord keeps showing
        // it for a while after the app behind it goes — so the card goes here, before
        // anything that relaunches or installs.
        if let Some(d) = self.discord.take() {
            d.quit();
        }
        if let Some(link) = self.discord_link.take() {
            // The linked card lives on the account's gateway session; the session
            // goes here too, which takes the card with it.
            if let Some(token) = self.discord_link_token.clone() {
                link.set_presence(token, None);
            }
            link.shutdown();
        }
        // A downloaded update installs only when the user restarted for it; nothing is
        // installed behind their back as the app closes. The settings' backup into the
        // update is `main`'s to take, after `run_native` has torn eframe's storage
        // (and the background thread that writes app.ron) down — here that write
        // would still be on its way, and a backup taken off it could race it.
        if let Some(u) = &self.updater
            && self.restart_for_update
        {
            u.install(true);
        } else if self.restart_app {
            crate::RESTART.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl App {
    /// Everything the app keeps between runs, written to `storage`.
    fn save_to(&mut self, storage: &mut dyn eframe::Storage) {
        // Where eframe reads it back from, before it sizes the window: the saved size is
        // in points at this zoom. Everything else in egui's memory starts fresh.
        storage.set_string("egui", format!("(options:(zoom_factor:{:?}))", self.zoom));
        if std::env::var_os("YTM_MUTE").is_none() {
            storage.set_string("volume", self.audio.own_volume().to_string());
        }
        let repeat = match self.queue.repeat {
            Repeat::Off => "off",
            Repeat::All => "all",
            Repeat::One => "one",
        };
        storage.set_string("repeat", repeat.into());
        let b = |v: bool| if v { "1" } else { "0" }.to_owned();
        storage.set_string("autoplay", b(self.autoplay));
        storage.set_string("double_click_to_play", b(self.double_click_to_play));
        storage.set_string("resume_on_open", b(self.resume_on_open));
        storage.set_string("recent_searches", serde_json::to_string(&self.recent_searches).unwrap_or_default());
        storage.set_string("jam_name", self.jam.name.clone());
        storage.set_string("jam_server", self.jam_server.clone());
        storage.set_string("jam_user", self.jam_user.clone());
        storage.set_string("jam_device", self.jam_device.clone());
        let cache = self.logged_in.then(|| AccountCache {
            name: self.account_name.clone(),
            avatar: self.account_avatar.clone(),
            playlists: self.library.as_ref().map(|l| l.playlists.clone()).or_else(|| self.sidebar_cache.clone()).unwrap_or_default(),
        });
        storage.set_string("account_cache", cache.and_then(|c| serde_json::to_string(&c).ok()).unwrap_or_default());
        storage.set_string("normalize", self.normalize.key().to_owned());
        storage.set_string("log_volume", b(self.log_volume));
        storage.set_string("volume_step", self.volume_step.to_string());
        storage.set_string("skip_silence", b(self.skip_silence));
        storage.set_string("high_quality", b(self.high_quality));
        storage.set_string("backup_stream", b(self.backup_stream));
        storage.set_string("audio_cache", b(self.audio_cache));
        storage.set_string("audio_cache_gb", self.audio_cache_gb.to_string());
        storage.set_string("local_network", b(self.local_network));
        storage.set_string("play_songs", b(self.play_songs));
        storage.set_string("show_video", b(self.show_video));
        storage.set_string("video_quality", self.video_quality.to_string());
        storage.set_string("video_fill", b(self.video_fill));
        storage.set_string("ambient_light", b(self.ambient_light));
        storage.set_string("hide_search_videos", b(self.hide_search_videos));
        storage.set_string("home_videos", b(self.home_videos));
        storage.set_string("home_video_widescreen", b(self.home_video_widescreen));
        storage.set_string("hide_explicit", b(self.hide_explicit));
        storage.set_string("playlist_suggestions", b(self.playlist_suggestions));
        self.rating_settings.save(storage);
        storage.set_string("list_sorts", serde_json::to_string(&self.sorts.sorts).unwrap_or_default());
        storage.set_string("hidden_home_sections", serde_json::to_string(&self.hidden_home).unwrap_or_default());
        storage.set_string("hidden_tracks", serde_json::to_string(&self.hidden_tracks).unwrap_or_default());
        storage.set_string("podcasts", b(self.show_podcasts));
        storage.set_string("comments", b(self.show_comments));
        storage.set_string("restricted_mode", b(self.restricted_mode));
        let folder = crate::downloads::folder();
        storage.set_string("download_dir", if folder == crate::downloads::default_folder() { String::new() } else { folder.display().to_string() });
        storage.set_string("download_format", crate::downloads::format().key().to_owned());
        storage.set_string("output_device", self.destination.key());
        storage.set_string("output_device_name", self.destination_name.clone());
        let (pa, pa_name) = self.pinned_a.clone().unzip();
        storage.set_string("pinned_a", pa.map(|d| d.key()).unwrap_or_default());
        storage.set_string("pinned_a_name", pa_name.unwrap_or_default());
        let (pb, pb_name) = self.pinned_b.clone().unzip();
        storage.set_string("pinned_b", pb.map(|d| d.key()).unwrap_or_default());
        storage.set_string("pinned_b_name", pb_name.unwrap_or_default());
        storage.set_string("output_mode", self.output_mode.key().to_owned());
        storage.set_string("asio_device", self.asio_device.clone().unwrap_or_default());
        storage.set_string("asio_device_name", self.asio_device_name.clone());
        storage.set_string("bit_perfect", b(self.bit_perfect));
        storage.set_string("lock_volume", b(self.lock_volume));
        // eframe has just saved the window's geometry. Minimized or in the tray that's
        // 0×0 at -32000, which would reopen as a speck: keep the last real one instead.
        // Covered by other windows, it's where it is.
        if self.window_hidden && !self.occluded {
            if let Some(w) = &self.good_window {
                storage.set_string("window", w.clone());
            }
        } else {
            if let Some(area) = crate::fullscreen::work_area() {
                keep_maximized_on(storage, area);
            }
            self.good_window = storage.get_string("window");
        }
        // In the mini player, the full window's place is the one to reopen at.
        self.mini.save(storage);
        if let Some(w) = self.mini.full_window() {
            storage.set_string("window", w.clone());
            self.good_window = Some(w);
        }
        storage.set_string("close_to_tray", b(self.close_to_tray));
        storage.set_string("auto_mini_on_focus_loss", b(self.auto_mini_on_focus_loss));
        storage.set_string("tray_click_plays", b(self.tray_click_plays));
        storage.set_string("language", self.language.clone().unwrap_or_default());
        storage.set_string("mini_x11", b(self.mini_x11));
        storage.set_string("song_notifications", b(self.song_notifications));
        storage.set_string("media_controls", b(self.media_controls));
        storage.set_string("sidebar_collapsed", b(self.sidebar_collapsed));
        // The sidebar's playlist order, completed with any playlist that appeared since
        // it was last changed (so a drag can place them all).
        if let Some(l) = &self.library {
            for c in &l.playlists {
                if let Target::Playlist(id) = &c.target
                    && !self.playlist_order.contains(id)
                {
                    self.playlist_order.push(id.clone());
                }
            }
        }
        storage.set_string("playlist_order", self.playlist_order.join("\n"));
        storage.set_string("hidden_playlists", self.hidden_playlists.iter().cloned().collect::<Vec<_>>().join("\n"));
        storage.set_string("pinned_playlists", serde_json::to_string(&self.pinned).unwrap_or_default());
        // Pretend versions (dev hook) mustn't decide the real "what's new".
        if std::env::var_os("YTM_UPDATE_AS").is_none() {
            storage.set_string("last_version", crate::update::current_version());
        }
        if let Some(v) = &self.update_seen {
            storage.set_string("update_seen", v.clone());
        }
        storage.set_string("update_channel", if self.update_nightly { "nightly" } else { "stable" }.to_owned());
        // The drawer comes back the way the app was left, like its width does.
        storage.set_string("queue_open", b(self.queue_open));
        storage.set_string("queue_width", format!("{:.0}", self.queue_w));
        storage.set_string("discord_enabled", b(self.discord_enabled));
        storage.set_string("discord", serde_json::to_string(&self.discord_prefs).unwrap_or_default());
        storage.set_string("discord_user", self.discord_link_user.as_ref().and_then(|u| serde_json::to_string(u).ok()).unwrap_or_default());
        if dev_var("YTM_APPEARANCE").is_none() {
            storage.set_string("appearance", self.appearance.key().to_owned());
        }
        if std::env::var_os("YTM_THEME").is_none() {
            storage.set_string("theme", self.theme_id.clone());
        }
        if dev_var("YTM_FONT").is_none() {
            storage.set_string("font", theme::font_choice());
        }
        storage.set_string("lyric_font", theme::lyric_font_choice());
        storage.set_string("accent_controls", b(self.accent_controls));
        storage.set_string("dynamic_colours", b(self.dynamic_colours));
        storage.set_string("dynamic_playing", b(self.dynamic_playing));
        storage.set_string("anim_bg", b(self.anim_bg));
        storage.set_string("reactive_bg", b(self.reactive_bg));
        if dev_var("YTM_VISUAL").is_none() {
            storage.set_string("disable_blur", b(self.disable_blur));
        }
        storage.set_string("animated_covers", b(self.animated_covers));
        storage.set_string("spotify_canvas", b(self.spotify_canvas));
        storage.set_string("signature_api", self.signature_api.clone());
        let hires_source = dedupe_hires(self.hires_sources.iter().map(String::as_str)).join("\n");
        let hires_disabled: Vec<&str> = self.hires_sources.iter().enumerate().filter(|(i, _)| !self.hires_enabled.get(*i).copied().unwrap_or(true)).map(|(_, s)| s.trim()).filter(|s| !s.is_empty()).collect();
        let hires_disabled = hires_disabled.join("\n");
        // app.ron keeps its copy for a version that reads nothing else, but the
        // sources' own file is the one written to survive a kill mid-save.
        crate::sources::store(self.backend.data_dir(), &crate::sources::Sources { hires_source: hires_source.clone(), hires_disabled: hires_disabled.clone() });
        storage.set_string("hires_source", hires_source);
        storage.set_string("hires_disabled", hires_disabled);
        storage.set_string("prefer_atmos", b(self.prefer_atmos));
        #[cfg(windows)]
        {
            storage.set_string(WINDOWS_QUALITY_KEY, windows_quality_key_of(self.windows_quality).to_owned());
            let endpoints = self.windows_receiver_endpoints.iter().map(|id| id.trim()).filter(|id| !id.is_empty()).collect::<Vec<_>>().join("\n");
            storage.set_string(WINDOWS_RECEIVER_ENDPOINTS_KEY, endpoints);
        }
        // A test run mustn't rewrite the listener's per-song picks; a background
        // run that opted back in with YTM_SAVE_SESSION still saves them.
        let test_run = std::env::var_os("YTM_BACKGROUND").is_some() && std::env::var_os("YTM_SAVE_SESSION").is_none();
        if !test_run {
            storage.set_string("lossless_songs", self.backend.lossless_songs());
        }
        storage.set_string("show_nerd_stats", b(self.show_nerd_stats));
        storage.set_string("disable_direct_stream", b(self.disable_direct_stream));
        storage.set_string("jiosaavn", b(self.jiosaavn));
        storage.set_string("jiosaavn_quality", self.jiosaavn_quality.key().to_owned());
        storage.set_string("addons_on", b(self.addons_on));
        storage.set_string("youtube_on", b(self.youtube_on));
        storage.set_string("source_priority", self.source_order.iter().map(|k| k.key()).collect::<Vec<_>>().join("\n"));
        storage.set_string("sponsorblock", b(self.sponsorblock));
        storage.set_string("time_left", b(self.time_left));
        storage.set_string("artist_column", b(self.artist_column));
        self.transition.save(storage);
        storage.set_string("eq", b(self.eq_on));
        storage.set_string("eq_gains", self.eq_gains.map(|g| g.to_string()).join(","));
        storage.set_string("eq_no_clip", b(self.eq_no_clip));
        storage.set_string("tempo", b(self.tempo_on));
        storage.set_string("keep_pitch", b(self.keep_pitch));
        storage.set_string("reverb_room", self.reverb_room.key().to_owned());
        storage.set_string("show_roman", b(self.show_roman));
        storage.set_string("roman_only", b(self.roman_only));
        storage.set_string("show_trans", b(self.show_trans));
        storage.set_string("lyrics_full_rate", b(self.lyrics_full_rate));
        // Background test runs mustn't change the listener's sources or per-song picks.
        if std::env::var_os("YTM_BACKGROUND").is_none() || std::env::var_os("YTM_SAVE_SESSION").is_some() {
            self.lyric_prefs.save(storage);
        }
        storage.set_string("np_art", b(self.np_tab == NpTab::Art));
        storage.set_string("np_bg", self.np_bg.map(|m| m.name().to_owned()).unwrap_or_default());
        storage.set_string("np_vol_dial", b(self.np_vol_dial));
        storage.set_string("np_visualizer", self.np_visualizer.key().to_owned());
        // Dev hook: YTM_VISUAL tries a preset without saving it as the listener's.
        if dev_var("YTM_VISUAL").is_none() {
            storage.set_string("visual_preset", self.visual.key().to_owned());
        }
        storage.set_string("reduce_motion", b(self.reduce_motion));
        storage.set_string("rubber_band", b(self.rubber_band));
        storage.set_string("cover_fx", b(self.cover_fx));
        storage.set_string("lyric_fx", b(self.lyric_fx));
        storage.set_string("lyric_light", b(self.lyric_light));
        storage.set_string("lyric_look", self.lyric_look.clone());
        self.keybinds.bindings.save(storage);
        // Background test runs leave the user's real "last song" alone unless asked, and
        // where long tracks were left.
        if let Some(s) = self.session_json().filter(|_| !test_run) {
            storage.set_string(SESSION_KEY, s);
        }
        if !test_run {
            self.note_where_left();
            storage.set_string("resume_points", serde_json::to_string(&self.resume).unwrap_or_default());
            storage.set_string("playlist_left_at", serde_json::to_string(&self.left_lists).unwrap_or_default());
        }
        for (k, v) in self.imported.iter().flatten() {
            storage.set_string(k, v.clone());
        }
    }
}

const SESSION_KEY: &str = "session";

/// How many animated covers may be decoding at once: the player's sleeve, the mini
/// player's, and a few pages' worth. The least recently used one makes way for a new
/// view, and a view nothing has asked for lately is dropped outright.
const MOTION_VIEWS: usize = 8;

/// One entry per distinct addon link. Only an exact repeat is dropped: a second link on
/// the same addon host (a refreshed token, or another addon served from there) is a
/// source the user asked for and stays. The backend still talks to each exact link
/// once, so a link pasted twice can't fire duplicate searches and streams at one
/// server, which is how a working source starts answering 502.
fn dedupe_hires<'a>(links: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for link in links {
        let link = link.trim();
        if !link.is_empty() && seen.insert(link.to_owned()) {
            out.push(link.to_owned());
        }
    }
    out
}

/// The heights offered for music videos. Decoding is on the CPU: 720p is easy, 1080p takes
/// about three times as much.
const VIDEO_QUALITIES: [u32; 4] = [1080, 720, 480, 360];

/// The last unfiltered Home feed, shown at launch until the new one arrives.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct HomeCache {
    pub logged_in: bool,
    /// Parsed with music videos kept in (Show music videos on Home): a cache of the
    /// other setting isn't shown.
    #[serde(default)]
    pub videos: bool,
    pub chips: Vec<crate::model::Chip>,
    pub shelves: Vec<crate::model::Shelf>,
}

impl HomeCache {
    /// Writes it (`None` removes it) off the UI thread. A write started later always wins,
    /// and a half-written file is never left behind.
    pub(super) fn store(dir: &std::path::Path, cache: Option<Self>) {
        static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static WRITTEN: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
        let n = STARTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let path = dir.join(HOME_CACHE);
        std::thread::spawn(move || {
            let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            if *written > n {
                return;
            }
            *written = n;
            match cache.and_then(|c| serde_json::to_vec(&c).ok()) {
                Some(json) => {
                    let tmp = path.with_extension("json.tmp");
                    let _ = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path));
                }
                None => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        });
    }
}

const HOME_CACHE: &str = "home.json";

/// What the sidebar and the account button show, kept for the next launch.
#[derive(serde::Serialize, serde::Deserialize)]
struct AccountCache {
    name: Option<String>,
    avatar: Option<String>,
    playlists: Vec<Card>,
}

/// When the sleep timer pauses: at a moment (the audio thread pauses then, see
/// `AudioCmd::SleepAt`), or once the song playing ends, holding the next one at its start.
#[derive(Clone, Copy, PartialEq)]
enum Sleep {
    At(std::time::Instant),
    SongEnd,
}

/// What's saved between launches so the player picks up where it left off.
#[derive(serde::Serialize, serde::Deserialize)]
struct Session {
    queue: Vec<Track>,
    index: usize,
    position_ms: u64,
    duration_ms: u64,
    #[serde(default)]
    listened_at: u64,
    /// The song version that was playing for the current music video: the position is its.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    playing_as: Option<Track>,
    /// Shuffled: the order to go back to, so shuffle is still on after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unshuffled: Option<Vec<Track>>,
    /// The list the queue was started from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    list: Option<queue::QueueList>,
    /// Title of that list, so "Playing from" still has a name before it's opened again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_title: Option<String>,
}

/// The song playing now, for the event it's owed when it stops being current.
struct Watched {
    track: Track,
    /// Unix seconds once it actually began playing, which is the event's timestamp.
    started: Option<u64>,
    played: f32,
}

/// The song version playing in place of the music video `listed`, in play `generation`.
struct PlayingAs {
    generation: u64,
    listed: String,
    song: Track,
}

/// The Song/Video switch's choice for the play of `listed`: the music video, or its song
/// version. Kept apart from the "Show music videos" setting, which is the default for a
/// new play.
struct VideoChoice {
    listed: String,
    video: bool,
}

/// The next track staged into the audio engine for gapless handoff behind `after`.
struct StagedNext {
    after: u64,
    generation: u64,
    repeat_one: bool,
    want_song: bool,
    track: Track,
}


/// A restored window size can exceed the monitor (e.g. saved after maximizing),
/// leaving the player bar partly off-screen. Once at startup, maximize instead.
fn fit_window_to_monitor(ctx: &egui::Context) {
    let done = egui::Id::unique("fit-window-checked");
    if ctx.data(|d| d.get_temp::<bool>(done).unwrap_or(false)) {
        return;
    }
    if std::env::var_os("YTM_BACKGROUND").is_some() {
        // eframe re-applies the saved (often maximized) window state regardless of the
        // builder, so push the test window off-screen here, before it's ever shown.
        ctx.data_mut(|d| d.insert_temp(done, true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(-4000.0, 0.0)));
        // YTM_SIZE=WxH tests other window sizes (e.g. the narrow layout).
        let size = std::env::var("YTM_SIZE").ok().and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some(egui::vec2(w.parse().ok()?, h.parse().ok()?))
        });
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.unwrap_or(egui::vec2(1920.0, 1057.0))));
        return;
    }
    let (outer, monitor, maximized) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().monitor_size, i.viewport().maximized));
    let (Some(outer), Some(monitor)) = (outer, monitor) else { return };
    ctx.data_mut(|d| d.insert_temp(done, true));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, monitor);
    // A saved size below the minimum (closed while minimized saves a tiny one, which
    // eframe restores as-is) would open a window too small to see: start over centred.
    let min = egui::Vec2::from(crate::MIN_SIZE);
    if maximized != Some(true) && (outer.width() < min.x || outer.height() < min.y) {
        // On its own monitor, which on a second one doesn't start at the desktop's (0, 0).
        // Only Windows says where that is; elsewhere the monitor's size from there.
        let ppp = ctx.pixels_per_point();
        let area = crate::fullscreen::work_area()
            .map_or(egui::Rect::from_min_size(egui::Pos2::ZERO, monitor), |r| egui::Rect::from_min_max(r.min / ppp, r.max / ppp));
        let Some(size) = reset_size(area, min) else {
            // Even the minimum doesn't fit this monitor (a small one, zoomed in): grown, it
            // would reach onto the next one. Still tiny and on it, it's maximized there.
            log::info!("window {outer:?} is below the minimum size, which doesn't fit {area:?}; maximizing");
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            return;
        };
        log::info!("window {outer:?} is below the minimum size; resetting to {size:?} in {area:?}");
        // Moved first: grown where it was, it could reach onto the next monitor and take
        // that one's scale before the move (in points) is converted.
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(centered_in(area, size)));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        return;
    }
    // A little slack for the invisible resize borders Windows adds around the frame.
    if maximized != Some(true) && !screen.expand(12.0).contains_rect(outer) {
        log::info!("window {outer:?} exceeds monitor {monitor:?}; maximizing");
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
    }
}

/// The size a too-small window starts over at on a monitor's work `area`, or `None` when
/// even the `min`imum doesn't fit there.
fn reset_size(area: egui::Rect, min: egui::Vec2) -> Option<egui::Vec2> {
    let size = egui::Vec2::from(crate::DEFAULT_SIZE).min(area.size() * 0.9).max(min);
    (size.x <= area.width() && size.y <= area.height()).then_some(size)
}

/// The corner of a window of `size` in the middle of `area` (a monitor's, placed on the
/// whole desktop), kept inside it from the top left.
fn centered_in(area: egui::Rect, size: egui::Vec2) -> egui::Pos2 {
    (area.center() - size / 2.0).max(area.min)
}

/// eframe's saved window geometry ("window"), to move its normal place.
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedWindow {
    normal_geometry: SavedGeometry,
    fullscreen: bool,
    maximized: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedGeometry {
    outer_position_pixels: Option<egui::Pos2>,
    scale_factor: f32,
    inner_size_points: egui::Vec2,
}

/// eframe notes a window's normal place only when it saves, and keeps that one while the
/// window is maximized. One maximized on another monitor before a save noted it there
/// (dragged onto that monitor's top edge, or moved with Win+Shift+arrow) was saved with
/// its place on the monitor it left, so it reopened maximized on that one (#702). Its
/// normal place goes to the middle of the work `area` (pixels) it's maximized on instead.
fn keep_maximized_on(storage: &mut dyn eframe::Storage, area: egui::Rect) {
    let Some(mut w) = eframe::get_value::<SavedWindow>(storage, "window") else { return };
    let g = &mut w.normal_geometry;
    let Some(pos) = g.outer_position_pixels else { return };
    let size = g.inner_size_points * g.scale_factor;
    if w.maximized && !area.contains(egui::Rect::from_min_size(pos, size).center()) {
        g.outer_position_pixels = Some(centered_in(area, size).round());
        eframe::set_value(storage, "window", &w);
    }
}

/// Fisher-Yates with a clock-seeded xorshift; shuffling doesn't need a real RNG crate.
pub fn shuffle<T>(v: &mut [T]) {
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0x9e37_79b9_7f4a_7c15, |d| d.as_nanos() as u64)
        | 1;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

/// The OS's encrypted credential store, where sign-ins are kept: the settings text
/// names the one the app is actually using.
pub fn secret_store() -> &'static str {
    if cfg!(target_os = "macos") {
        "the login Keychain"
    } else if cfg!(windows) {
        "Windows Credential Manager"
    } else {
        "the system keyring"
    }
}

/// The output device picker's entry for following the OS's own choice, named after it.
pub fn system_device_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS default"
    } else if cfg!(windows) {
        tr!("settings-windows-default")
    } else {
        tr!("settings-system-default")
    }
}

/// Whether this copy looks for updates at all: the installed or portable app (which
/// update themselves), or the .deb (which is only told when a new version is out). It
/// can't change while running, and the check touches the disk, so it runs once.
fn updatable() -> bool {
    static UPDATABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *UPDATABLE.get_or_init(|| crate::update::installed() || crate::update::portable_dir().is_some() || crate::update::packaged())
}

pub fn fmt_time(secs: u32) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// The time still to go ("-0:51"), with `left` and a length to count down from. Whole
/// seconds of both, so the time so far and the time left add up to the length; never
/// past it.
fn fmt_left(pos: f32, total: f32, left: bool) -> Option<String> {
    (left && total > 0.0).then(|| format!("-{}", fmt_time((total as u32).saturating_sub(pos as u32))))
}

/// The right end of a time split along a seek bar: the song's length, or with `left` the
/// time still to go ("0:36 ... -0:51").
pub fn fmt_end(pos: f32, total: f32, left: bool) -> String {
    fmt_left(pos, total, left).unwrap_or_else(|| fmt_time(total as u32))
}

/// A running time as one label: "0:36 / 1:27", or with `left` the time still to go of
/// the length ("-0:51 / 1:27"), so one side runs and the other stays put either way.
/// `msg` without the request URLs reqwest's errors name ("… for url (https://…)"), which
/// tell a listener nothing and run a toast across the window (#361). The log keeps them.
fn without_urls(mut msg: String) -> String {
    const AT: &str = " for url (";
    while let Some(start) = msg.find(AT) {
        // Up to the bracket that closes it.
        let open = start + AT.len() - 1;
        let mut depth = 0;
        let end = msg[open..].char_indices().find_map(|(i, c)| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            (depth == 0).then_some(open + i + 1)
        });
        let Some(end) = end else { break };
        msg.replace_range(start..end, "");
    }
    msg
}

/// Settings › Appearance › Artist column in song lists, from its saved key: off unless turned on.
fn artist_column(saved: Option<&str>) -> bool {
    saved == Some("1")
}

#[cfg(test)]
mod pin_tests {
    use super::{distinct_pins, pinned};
    use crate::destination::Destination;

    #[test]
    fn the_same_card_saved_in_both_pins_keeps_only_the_first() {
        let a = pinned(Some("wasapi:a".into()), Some("Desk".into()));
        let b = pinned(Some("wasapi:b".into()), Some("Headset".into()));
        assert_eq!(distinct_pins(a.clone(), b.clone()), (a.clone(), b.clone()));
        // Saved twice, even under another name: the second goes.
        let again = pinned(Some("wasapi:a".into()), Some("Desk (2)".into()));
        assert_eq!(distinct_pins(a.clone(), again.clone()), (a.clone(), None));
        assert_eq!(distinct_pins(None, again.clone()), (None, again));
        assert_eq!(distinct_pins(a.clone(), None), (a, None));
        // An empty id is nothing pinned.
        assert_eq!(pinned(Some(String::new()), Some("Desk".into())), None);
        assert_eq!(pinned(Some("wasapi:a".into()), None), Some((Destination::Local(Some("wasapi:a".into())), String::new())));
    }
}

#[cfg(test)]
mod artist_column_tests {
    #[test]
    fn the_artist_column_is_off_unless_turned_on() {
        // Never set (a new install, or one from before the setting), and turned off.
        assert!(!super::artist_column(None));
        assert!(!super::artist_column(Some("0")));
        assert!(!super::artist_column(Some("")));
        assert!(super::artist_column(Some("1")));
    }

    #[test]
    fn the_artist_column_is_saved_and_goes_in_a_settings_file() {
        let src = include_str!("mod.rs");
        assert!(src.contains(concat!("storage.set_string(\"artist_column\"", ", b(self.artist_column));")));
        assert!(super::settings_file::KEYS.contains(&"artist_column"));
        let text = super::settings_file::export(|k| (k == "artist_column").then(|| "1".to_owned()));
        let back = super::settings_file::parse(&text).unwrap();
        assert_eq!(back.get("artist_column").map(String::as_str), Some("1"));
        assert!(super::artist_column(back.get("artist_column").map(String::as_str)));
    }
}

#[cfg(test)]
mod toast_tests {
    #[test]
    fn toasts_leave_request_urls_out() {
        let msg = "Home failed: error sending request for url (https://music.youtube.com/youtubei/v1/browse?prettyPrint=false)";
        assert_eq!(super::without_urls(msg.into()), "Home failed: error sending request");
        // Every one, and what's around them stays.
        let chain = "HTTP status server error (500 Internal Server Error) for url (https://a.example/x?q=(1)): retried for url (http://b.example/)";
        assert_eq!(super::without_urls(chain.into()), "HTTP status server error (500 Internal Server Error): retried");
        for kept in ["Couldn't play \u{201c}Song\u{201d}: no data for 20 s", "Added to (my) playlist", "a for url (unclosed"] {
            assert_eq!(super::without_urls(kept.into()), kept);
        }
    }
}

pub fn fmt_running(pos: f32, total: f32, left: bool) -> String {
    format!("{} / {}", fmt_left(pos, total, left).unwrap_or_else(|| fmt_time(pos as u32)), fmt_time(total as u32))
}

#[cfg(test)]
mod time_tests {
    use super::{fmt_end, fmt_running, fmt_time};

    #[test]
    fn hours_are_shown_from_sixty_minutes_up() {
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(3599), "59:59");
        assert_eq!(fmt_time(3600), "1:00:00");
        assert_eq!(fmt_time(3725), "1:02:05");
        assert_eq!(fmt_time(5160), "1:26:00");
        assert_eq!(fmt_time(36_000), "10:00:00");
        assert_eq!(fmt_running(3665.0, 5160.0, false), "1:01:05 / 1:26:00");
        assert_eq!(fmt_running(3665.0, 5160.0, true), "-24:55 / 1:26:00");
    }

    #[test]
    fn the_time_left_adds_up_to_the_length() {
        assert_eq!(fmt_end(36.7, 87.9, false), "1:27");
        assert_eq!(fmt_end(36.7, 87.9, true), "-0:51");
        assert_eq!(fmt_end(0.0, 3725.0, true), "-1:02:05");
        // At the very end, and a position a hair past it.
        assert_eq!(fmt_end(87.9, 87.9, true), "-0:00");
        assert_eq!(fmt_end(90.0, 87.9, true), "-0:00");
        // A known length under a second is still one, with its time left.
        assert_eq!(fmt_end(0.2, 0.9, true), "-0:00");
        // No length (a live stream, or not known yet): nothing negative.
        assert_eq!(fmt_end(12.0, 0.0, true), "0:00");
        assert_eq!(fmt_end(f32::NAN, f32::NAN, true), "0:00");
    }

    #[test]
    fn one_label_counts_down_its_left_side() {
        assert_eq!(fmt_running(193.4, 236.2, false), "3:13 / 3:56");
        assert_eq!(fmt_running(193.4, 236.2, true), "-0:43 / 3:56");
        assert_eq!(fmt_running(240.0, 236.2, true), "-0:00 / 3:56");
        // No length: the time so far, as before.
        assert_eq!(fmt_running(12.0, 0.0, true), "0:12 / 0:00");
    }
}

/// Whether a visit to Home asks for its feed: not while one is on its way, and otherwise
/// only when it's stale or there's none to show (`shelves`: how many the one kept has).
fn home_due(loading: bool, stale: bool, shelves: Option<usize>) -> bool {
    !loading && (stale || shelves.is_none_or(|n| n == 0))
}

#[cfg(test)]
mod home_due_tests {
    use super::home_due;

    #[test]
    fn a_visit_asks_for_home_only_when_it_is_due() {
        // Loaded: a visit shows the feed as it is.
        assert!(!home_due(false, false, Some(8)));
        // Stale (the last request failed, or something changed it): asked for again.
        assert!(home_due(false, true, Some(8)));
        // One on its way is waited for, stale or not.
        assert!(!home_due(true, true, Some(8)));
        assert!(!home_due(true, true, None));
        // Nothing to show: asked for.
        assert!(home_due(false, false, None));
        assert!(home_due(false, false, Some(0)));
    }
}

#[cfg(test)]
mod windows_audio_tests {
    use std::sync::Arc;

    use super::{
        WindowsRouteKey, WindowsRouteTracker, parse_receiver_endpoints, windows_quality_from_key,
        windows_quality_key, windows_quality_key_of,
    };
    use crate::backend::WindowsQuality;

    fn key(
        generation: u64,
        endpoint: &str,
        spatial: Option<&str>,
        immersive: bool,
        quality: WindowsQuality,
        receiver: bool,
    ) -> WindowsRouteKey {
        WindowsRouteKey {
            generation,
            endpoint_id: Arc::from(endpoint),
            spatial: spatial.map(Arc::from),
            immersive,
            quality,
            receiver,
        }
    }

    #[test]
    fn windows_quality_migrates_old_atmos_and_defaults_old_zero_to_auto() {
        assert_eq!(windows_quality_key(None, None), "auto");
        assert_eq!(windows_quality_key(None, Some("0")), "auto");
        assert_eq!(windows_quality_key(None, Some("1")), "atmos");
        assert_eq!(windows_quality_key(Some("auto"), Some("1")), "auto");
        assert_eq!(windows_quality_key(Some("atmos"), Some("0")), "atmos");
        assert_eq!(windows_quality_key(Some("stereo"), Some("0")), "stereo");
        assert_eq!(windows_quality_key(Some("stereo"), Some("1")), "stereo");
        assert_eq!(windows_quality_key(None, Some("stereo")), "stereo");
        assert_eq!(windows_quality_key(Some("unexpected"), Some("1")), "atmos");
    }

    #[test]
    fn windows_quality_keys_map_to_the_backend_choices() {
        for (key, quality) in [
            ("auto", WindowsQuality::Auto),
            ("atmos", WindowsQuality::Atmos),
            ("stereo", WindowsQuality::Stereo),
        ] {
            assert_eq!(windows_quality_from_key(key), quality);
            assert_eq!(windows_quality_key_of(quality), key);
        }
        assert_eq!(windows_quality_from_key("unexpected"), WindowsQuality::Auto);
    }

    #[test]
    fn receiver_endpoints_parse_trims_and_ignores_blank_lines() {
        assert_eq!(parse_receiver_endpoints("\n display-a \n\n display-b\n"), ["display-a", "display-b"]);
    }

    #[test]
    fn route_tracker_debounces_until_a_change_settles() {
        let mut tracker = WindowsRouteTracker::default();
        let base = key(7, "speakers", None, false, WindowsQuality::Auto, false);
        assert!(!tracker.observe(base.clone(), true, 1.0, 0.5), "baseline");
        assert!(!tracker.observe(base.clone(), true, 2.0, 0.5), "steady");

        let changed = key(7, "receiver", None, false, WindowsQuality::Auto, false);
        assert!(!tracker.observe(changed.clone(), false, 2.1, 0.5));
        assert!(!tracker.observe(changed.clone(), false, 2.4, 0.5), "still settling");
        let other = key(7, "display", None, false, WindowsQuality::Auto, false);
        assert!(!tracker.observe(other.clone(), false, 2.45, 0.5), "transient resets the timer");
        assert!(!tracker.observe(other.clone(), false, 2.9, 0.5));
        assert!(tracker.observe(other.clone(), false, 2.96, 0.5), "settled once");
        assert!(!tracker.observe(other, false, 3.5, 0.5), "never twice for the same state");
    }

    #[test]
    fn route_tracker_catches_late_readiness_and_spatial_or_immersive_changes() {
        let mut tracker = WindowsRouteTracker::default();
        let starting = key(1, "", None, false, WindowsQuality::Auto, false);
        assert!(!tracker.observe(starting, true, 0.0, 0.5), "baseline before the endpoint is ready");

        let ready = key(1, "display-a", Some("Dolby Atmos for Home Theater"), true, WindowsQuality::Auto, false);
        assert!(!tracker.observe(ready.clone(), false, 1.0, 0.5));
        assert!(tracker.observe(ready.clone(), false, 1.5, 0.5), "late endpoint readiness notifies");
        assert!(!tracker.observe(ready, false, 2.0, 0.5), "no repeat");

        let spatial = key(1, "display-a", Some("Windows Sonic for Headphones"), true, WindowsQuality::Auto, false);
        assert!(!tracker.observe(spatial.clone(), false, 2.1, 0.5));
        assert!(tracker.observe(spatial.clone(), false, 2.6, 0.5), "spatial format change notifies");
        assert!(!tracker.observe(spatial, false, 3.0, 0.5), "no repeat");

        let not_immersive = key(1, "display-a", Some("Windows Sonic for Headphones"), false, WindowsQuality::Auto, false);
        assert!(!tracker.observe(not_immersive.clone(), false, 3.1, 0.5));
        assert!(tracker.observe(not_immersive, false, 3.6, 0.5), "immersive eligibility change notifies");
    }

    #[test]
    fn route_tracker_notifies_on_quality_change_and_receiver_or_endpoint_eligibility() {
        let mut tracker = WindowsRouteTracker::default();
        let base = key(3, "display-a", None, true, WindowsQuality::Auto, false);
        assert!(!tracker.observe(base, true, 0.0, 0.5));

        let atmos = key(3, "display-a", None, true, WindowsQuality::Atmos, false);
        assert!(!tracker.observe(atmos.clone(), false, 0.1, 0.5));
        assert!(tracker.observe(atmos.clone(), false, 0.6, 0.5), "quality change notifies");
        assert!(!tracker.observe(atmos.clone(), false, 1.0, 0.5), "no repeat");

        let stereo = key(3, "display-a", None, true, WindowsQuality::Stereo, true);
        assert!(!tracker.observe(stereo.clone(), false, 1.1, 0.5));
        assert!(tracker.observe(stereo.clone(), false, 1.6, 0.5), "receiver eligibility notifies");
        assert!(!tracker.observe(stereo, false, 2.0, 0.5), "no repeat");

        let endpoint = key(3, "display-b", None, true, WindowsQuality::Stereo, false);
        assert!(!tracker.observe(endpoint.clone(), false, 2.1, 0.5));
        assert!(tracker.observe(endpoint, false, 2.6, 0.5), "endpoint change notifies");
    }

    #[test]
    fn route_tracker_starts_a_new_play_without_notifying_and_clears_pending_on_pause() {
        let mut tracker = WindowsRouteTracker::default();
        let first = key(1, "speakers", None, false, WindowsQuality::Auto, false);
        assert!(!tracker.observe(first, true, 0.0, 0.5), "matching applied policy is the quiet new-play baseline");
        let changed = key(1, "receiver", None, false, WindowsQuality::Auto, false);
        assert!(!tracker.observe(changed, false, 0.1, 0.5));
        tracker.clear_pending();
        assert_eq!(tracker.pending_deadline(0.5), None);

        let second = key(2, "receiver", None, false, WindowsQuality::Atmos, false);
        assert!(!tracker.observe(second.clone(), true, 0.2, 0.5), "new play baseline");
        assert!(!tracker.observe(second, true, 1.0, 0.5), "baseline is stable");
    }

    #[test]
    fn route_tracker_debounces_return_to_the_cancelled_baseline() {
        let mut tracker = WindowsRouteTracker::default();
        let base = key(7, "speakers", None, false, WindowsQuality::Stereo, false);
        let changed = key(7, "speakers", None, false, WindowsQuality::Atmos, false);
        assert!(!tracker.observe(base.clone(), true, 0.0, 0.5), "baseline");
        assert!(!tracker.observe(changed.clone(), false, 0.1, 0.5), "leaving the baseline starts the debounce");
        assert!(!tracker.observe(base.clone(), false, 0.2, 0.5), "returning to the cancelled key waits for the debounce");
        assert!(!tracker.observe(base.clone(), false, 0.5, 0.5), "still settling");
        assert!(tracker.observe(base.clone(), false, 0.71, 0.5), "settled return to the cancelled key notifies once");
        assert!(!tracker.observe(base, false, 1.3, 0.5), "no repeat");
    }

    #[test]
    fn route_tracker_restarts_the_return_debounce_on_a_transient_flip() {
        let mut tracker = WindowsRouteTracker::default();
        let base = key(7, "speakers", None, false, WindowsQuality::Stereo, false);
        let changed = key(7, "speakers", None, false, WindowsQuality::Atmos, false);
        assert!(!tracker.observe(base.clone(), true, 0.0, 0.5));
        assert!(!tracker.observe(changed.clone(), false, 0.1, 0.5));
        assert!(!tracker.observe(base.clone(), false, 0.2, 0.5));
        assert!(!tracker.observe(changed.clone(), false, 0.3, 0.5));
        assert!(!tracker.observe(base.clone(), false, 0.4, 0.5));
        assert!(!tracker.observe(base.clone(), false, 0.8, 0.5), "0.4s is not enough after the last flip");
        assert!(tracker.observe(base, false, 0.91, 0.5), "settled once after the last flip");
    }

    #[test]
    fn route_tracker_first_observation_must_not_hide_a_mismatched_policy() {
        let mut tracker = WindowsRouteTracker::default();
        let first = key(7, "speakers", None, false, WindowsQuality::Auto, false);
        assert!(tracker.observe(first.clone(), false, 0.0, 0.5), "a first key differing from the backend's applied policy notifies");
        assert!(!tracker.observe(first, false, 0.1, 0.5), "the baseline is then stable");
    }

    #[test]
    fn route_tracker_arm_retry_debounces_a_cancelled_backend_lookup() {
        let mut tracker = WindowsRouteTracker::default();
        let base = key(7, "speakers", None, false, WindowsQuality::Stereo, false);
        let other = key(7, "receiver", None, false, WindowsQuality::Stereo, false);
        assert!(!tracker.observe(base.clone(), true, 0.0, 0.5));
        tracker.arm_retry(other.clone(), 1.0);
        assert_eq!(tracker.pending_deadline(0.5), None, "only the settled baseline can arm a retry");
        tracker.arm_retry(base.clone(), 1.0);
        assert_eq!(tracker.pending_deadline(0.5), Some(1.5));
        assert!(!tracker.observe(base.clone(), true, 1.2, 0.5), "retry waits out the debounce");
        assert!(!tracker.observe(base.clone(), true, 1.49, 0.5));
        assert!(tracker.observe(base.clone(), true, 1.5, 0.5), "settled cancelled policy rechecks once");
        assert!(!tracker.observe(base, true, 2.0, 0.5), "and does not repeat");
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    #[test]
    fn sessions_saved_before_song_versions_still_load() {
        let old = r#"{"queue":[{"id":"a","title":"A","artists":[],"album":null,"duration":null,"thumbs":[],"track_nr":null,"plays":null}],"index":0,"position_ms":5000,"duration_ms":0}"#;
        let s: Session = serde_json::from_str(old).unwrap();
        assert!(!s.queue[0].music_video && !s.queue[0].explicit && !s.queue[0].episode && s.playing_as.is_none());
        // A song (or a session without a song version) saves as before, so an older
        // version, or a jam guest on one, reads it too.
        let saved = serde_json::to_string(&s).unwrap();
        assert!(!saved.contains("music_video") && !saved.contains("explicit") && !saved.contains("episode") && !saved.contains("playing_as") && !saved.contains("source_title"), "{saved}");
        let video = Track { music_video: true, explicit: true, ..s.queue[0].clone() };
        let back: Track = serde_json::from_str(&serde_json::to_string(&video).unwrap()).unwrap();
        assert!(back.music_video && back.explicit);
        let episode = Track { episode: true, ..s.queue[0].clone() };
        let back: Track = serde_json::from_str(&serde_json::to_string(&episode).unwrap()).unwrap();
        assert!(back.episode);
    }
}

#[cfg(test)]
mod window_tests {
    use super::{centered_in, keep_maximized_on, reset_size};
    use eframe::Storage as _;
    use egui::{Rect, pos2, vec2};

    /// Settings as eframe keeps them: strings by key.
    #[derive(Default)]
    struct Strings(std::collections::HashMap<String, String>);

    impl eframe::Storage for Strings {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }
        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }
        fn flush(&mut self) {}
    }

    #[test]
    fn a_maximized_window_reopens_on_the_monitor_it_was_maximized_on() {
        // #702's: a main monitor at 125%, and a second one right of it. eframe saved the
        // window maximized on the second with its normal place still on the main one.
        let main = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1032.0));
        let second = Rect::from_min_max(pos2(1920.0, 0.0), pos2(3840.0, 1032.0));
        let saved = |maximized: bool| {
            format!("(normal_geometry:(outer_position_pixels:Some((x:160.0,y:160.0)),scale_factor:1.25,inner_size_points:(x:1200.0,y:780.0)),fullscreen:false,maximized:{maximized})")
        };
        let mut s = Strings::default();
        s.set_string("window", saved(true));
        keep_maximized_on(&mut s, second);
        let moved = "(normal_geometry:(outer_position_pixels:Some((x:2130.0,y:29.0)),scale_factor:1.25,inner_size_points:(x:1200.0,y:780.0)),fullscreen:false,maximized:true)";
        assert_eq!(s.get_string("window").as_deref(), Some(moved));
        // There now, it stays.
        keep_maximized_on(&mut s, second);
        assert_eq!(s.get_string("window").as_deref(), Some(moved));
        // Maximized on the monitor its place is on, or not maximized: as eframe saved it.
        for (window, area) in [(saved(true), main), (saved(false), second)] {
            s.set_string("window", window.clone());
            keep_maximized_on(&mut s, area);
            assert_eq!(s.get_string("window"), Some(window));
        }
    }

    #[test]
    fn a_window_reset_at_start_stays_on_its_own_monitor() {
        let size = vec2(1200.0, 780.0);
        // The main monitor.
        assert_eq!(centered_in(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1040.0)), size), pos2(360.0, 130.0));
        // A second one left of it, at negative x.
        assert_eq!(centered_in(Rect::from_min_size(pos2(-2560.0, 0.0), vec2(2560.0, 1400.0)), size), pos2(-1880.0, 310.0));
        // Right of it.
        assert_eq!(centered_in(Rect::from_min_size(pos2(1920.0, 0.0), vec2(2560.0, 1400.0)), size), pos2(2600.0, 310.0));
        // Stacked above it, and below.
        assert_eq!(centered_in(Rect::from_min_size(pos2(0.0, -1440.0), vec2(2560.0, 1400.0)), size), pos2(680.0, -1130.0));
        assert_eq!(centered_in(Rect::from_min_size(pos2(0.0, 1080.0), vec2(1920.0, 1040.0)), size), pos2(360.0, 1210.0));
        // A monitor smaller than the window: its corner stays on that monitor.
        assert_eq!(centered_in(Rect::from_min_size(pos2(-1024.0, 0.0), vec2(1024.0, 728.0)), size), pos2(-1024.0, 0.0));
    }

    #[test]
    fn a_window_reset_fits_its_monitor_or_maximizes() {
        let min = vec2(760.0, 480.0);
        assert_eq!(reset_size(Rect::from_min_size(pos2(2560.0, 192.0), vec2(1920.0, 1032.0)), min), Some(vec2(1200.0, 780.0)));
        // A small monitor: the minimum, which still fits.
        assert_eq!(reset_size(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 560.0)), min), Some(vec2(760.0, 504.0)));
        // A 720x1280 portrait one at 200%: 360 points wide, so not even the minimum fits.
        assert_eq!(reset_size(Rect::from_min_size(pos2(-360.0, 150.0), vec2(360.0, 620.0)), min), None);
    }
}

#[cfg(test)]
mod focus_mini_tests {
    use super::{FocusChange, WindowAvailability, auto_mini_allowed, focus_mini_request};

    const SHOWN: WindowAvailability = WindowAvailability { busy: false, hidden: false, fullscreen: false };
    const MINI: WindowAvailability = WindowAvailability { busy: true, hidden: false, fullscreen: false };

    /// The focus state, a frame at a time.
    #[derive(Default)]
    struct Focus {
        active: bool,
        interacted: bool,
        restore_at: Option<f64>,
        switch_at: Option<f64>,
    }

    impl Focus {
        fn frame(&mut self, enabled: bool, window: WindowAvailability, lost: bool, regained: bool, now: f64) -> Option<bool> {
            self.frame_over(enabled, window, lost, regained, false, now)
        }

        fn frame_over(
            &mut self,
            enabled: bool,
            window: WindowAvailability,
            lost: bool,
            regained: bool,
            pointer_over: bool,
            now: f64,
        ) -> Option<bool> {
            focus_mini_request(
                enabled,
                &mut self.active,
                &mut self.interacted,
                &mut self.restore_at,
                &mut self.switch_at,
                window,
                FocusChange { lost, regained, pointer_over, now },
            )
        }
    }

    #[test]
    fn sign_in_windows_suppress_auto_mini_until_all_are_closed() {
        for (enabled, google, spotify, allowed) in [
            (true, false, false, true),
            (true, true, false, false),
            (true, false, true, false),
            (true, true, true, false),
            (false, false, false, false),
        ] {
            let enabled = auto_mini_allowed(enabled, google, spotify, false, false);
            let mut f = Focus::default();
            assert_eq!(f.frame(enabled, SHOWN, true, false, 0.0), None);
            assert_eq!(f.frame(enabled, SHOWN, false, false, 0.1), allowed.then_some(true));
            assert_eq!(f.active, allowed);
        }
    }

    #[test]
    fn switches_only_when_enabled_and_restores_on_activation() {
        let mut f = Focus::default();
        assert_eq!(f.frame(true, SHOWN, true, false, 0.0), None);
        assert_eq!(f.frame(true, SHOWN, false, false, 0.05), None);
        assert_eq!(f.frame(true, SHOWN, false, false, 0.1), Some(true));
        assert!(f.active);
        assert_eq!(f.frame(true, MINI, false, true, 1.0), None);
        assert_eq!(f.frame(true, MINI, false, false, 1.05), Some(false));
        assert!(!f.active);
    }

    #[test]
    fn restoring_a_minimized_window_does_not_flash_the_mini_player() {
        // No frames run while minimized: the first one after restoring still sees the focus
        // lost back then, and the next one sees it come back.
        let mut f = Focus::default();
        assert_eq!(f.frame(true, SHOWN, true, false, 10.0), None);
        assert_eq!(f.frame(true, SHOWN, false, true, 10.02), None);
        assert_eq!(f.frame(true, SHOWN, false, false, 10.5), None);
        assert!(!f.active);
    }

    #[test]
    fn a_switch_that_waited_behind_a_minimized_window_waits_again() {
        let mut f = Focus::default();
        assert_eq!(f.frame(true, SHOWN, true, false, 0.0), None);
        // Minimized right after; the next frame comes on restoring, with focus coming back.
        assert_eq!(f.frame(true, SHOWN, false, false, 5.0), None);
        assert_eq!(f.frame(true, SHOWN, false, true, 5.02), None);
        assert!(!f.active);
        // Restored without focus: it still switches, a moment later.
        let mut f = Focus::default();
        assert_eq!(f.frame(true, SHOWN, true, false, 0.0), None);
        assert_eq!(f.frame(true, SHOWN, false, false, 5.0), None);
        assert_eq!(f.frame(true, SHOWN, false, false, 5.1), Some(true));
    }

    #[test]
    fn minimizing_cancels_a_pending_switch() {
        let mut f = Focus::default();
        assert_eq!(f.frame(true, SHOWN, true, false, 0.0), None);
        let hidden = WindowAvailability { busy: false, hidden: true, fullscreen: false };
        assert_eq!(f.frame(true, hidden, false, false, 0.05), None);
        assert_eq!(f.frame(true, SHOWN, false, false, 0.2), None);
        assert!(!f.active);
    }

    #[test]
    fn clicking_the_mini_player_keeps_it_open() {
        let mut f = Focus { active: true, ..Focus::default() };
        assert_eq!(f.frame(true, MINI, false, true, 1.0), None);
        f.interacted = true;
        assert_eq!(f.frame(true, MINI, false, false, 1.05), None);
        assert!(f.active);
        assert!(!f.interacted);
    }

    #[test]
    fn a_focus_that_follows_the_pointer_keeps_it_mini() {
        let mut f = Focus { active: true, ..Focus::default() };
        assert_eq!(f.frame_over(true, MINI, false, true, true, 1.0), None);
        assert_eq!(f.frame_over(true, MINI, false, false, true, 1.05), None);
        assert!(f.active);
        let mut f = Focus { active: true, ..Focus::default() };
        assert_eq!(f.frame_over(true, MINI, false, true, false, 1.0), None);
        assert_eq!(f.frame_over(true, MINI, false, false, false, 1.05), Some(false));
        assert!(!f.active);
    }

    #[test]
    fn a_pointer_that_arrives_after_the_focus_still_keeps_it_mini() {
        let mut f = Focus { active: true, ..Focus::default() };
        assert_eq!(f.frame_over(true, MINI, false, true, false, 1.0), None);
        assert_eq!(f.frame_over(true, MINI, false, false, true, 1.05), None);
        assert_eq!(f.frame_over(true, MINI, false, false, true, 1.1), None);
        assert!(f.active);
    }

    #[test]
    fn tray_interaction_suppresses_auto_mini() {
        assert!(!auto_mini_allowed(true, false, false, true, false));
        assert!(auto_mini_allowed(true, false, false, false, false));
    }

    #[test]
    fn an_open_file_picker_suppresses_auto_mini() {
        assert!(!auto_mini_allowed(true, false, false, false, true));
        let open = || super::PICKERS_OPEN.load(std::sync::atomic::Ordering::Relaxed) > 0;
        assert!(super::picking(open));
        assert!(!open());
    }

    #[test]
    fn unavailable_full_windows_do_not_switch() {
        for (busy, hidden, fullscreen) in [(true, false, false), (false, true, false), (false, false, true)] {
            let window = WindowAvailability { busy, hidden, fullscreen };
            let mut f = Focus::default();
            assert_eq!(f.frame(true, window, true, false, 0.0), None);
            assert_eq!(f.frame(true, window, false, false, 0.1), None);
            assert!(!f.active);
        }
        let mut f = Focus::default();
        assert_eq!(f.frame(false, SHOWN, true, false, 0.0), None);
        assert_eq!(f.frame(false, SHOWN, false, false, 0.1), None);
    }
}
