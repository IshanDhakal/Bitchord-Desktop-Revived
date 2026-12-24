//! Network side: a small tokio runtime talking to YouTube Music (`ytmapi`/`ytm`).
//!
//! The UI sends `Req`s and drains `Resp`s once per frame; every response wakes the UI.
//! Playback resolution also lives here: resolve stream → start progressive download →
//! build the decoder on a blocking thread → hand it to the audio engine.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Context;
use crossbeam_channel::Sender;
use tokio::runtime::Runtime;

use crate::art::Art;
use crate::audio::{AudioCmd, AudioHandle};
use crate::link::Link;
use crate::lyrics::{self, LyricsSet};
use crate::model::{self, Card, Target, Thumb, Track, sized};
use crate::stream::{self, Shared, UpgradeMode};
use crate::{hires, innertube, jsc, providers, webmusic, ytdlp, ytm, ytmapi};

pub enum Req {
    /// An own playlist's suggested songs, for request `generation` as the account of `epoch`:
    /// the first batch from the token its page named, or with `refresh` the next batch.
    Suggestions { playlist_id: String, token: String, refresh: bool, generation: u64, epoch: u64 },
    /// Home feed, optionally filtered by a mood chip's params, and whether music videos are
    /// kept in (Show music videos on Home, as it is when asked).
    Home(Option<String>, bool),
    /// Home's next page, with the same switch. `generation` is the feed the token belongs to
    /// (advanced whenever Home is re-fetched or the switch flips), so an answer from an
    /// older feed is told from the current one's.
    HomeMore(String, bool, u64),
    MoreQuickPicks(String),
    /// The account's history and its fifty newest likes, to start the local taste
    /// from on a first run (see `crate::listening`).
    SeedTaste,
    /// Home's "Because you like <song>" rows: each seed song's radio, picked. The
    /// taste parts travel along — the picking runs here, the listening lives on
    /// the UI thread.
    BecauseYouLike { seeds: Vec<Track>, taste: crate::recommend::TasteLite },
    /// Home's "More like <artist>" rows: each artist's radio minus the artist,
    /// one song per act. `artists`: (browse id, name), three of the top eight.
    MoreLike { artists: Vec<(String, String)>, taste: crate::recommend::TasteLite },
    /// Home's genre rows: the ones your top artists are filed under — iTunes knows
    /// a genre, YouTube doesn't — and a few you don't play yet. `artists`:
    /// (name, seconds listened) of the top twelve.
    GenreRows { artists: Vec<(String, u64)>, taste: crate::recommend::TasteLite },
    /// This year's and last's releases from the artists you play most, their ids.
    NewFromArtists(Vec<String>),
    /// The hero's discoveries: one unheard song (if there is one) off each seed
    /// song's radio, with what grew it.
    DailyDiscover { seeds: Vec<Track>, taste: crate::recommend::TasteLite },
    /// "All time hits": the charts page's most played.
    AllTimeHits,
    /// "From the community": playlists off the pages of `artists` — (browse id,
    /// name), three of the top ten — that aren't YouTube's own.
    CommunityPlaylists(Vec<(String, String)>),
    /// "Live shows" and "Music videos for you": the video shelves off the pages
    /// of `artists` — (browse id, name), the six most listened.
    ArtistVideos(Vec<(String, String)>),
    Explore(Vec<String>),
    /// A Moods & genres category, by its browse params.
    Mood(String),
    Search { query: String, ask: u64 },
    /// A search sent signed out even when signed in (the Spotify import's Search buttons).
    SearchSignedOut { query: String, ask: u64 },
    /// A search of only your library or only your uploads.
    SearchIn { query: String, scope: ytm::Scope, ask: u64 },
    /// The next page of a filtered search, by the token of the section it belongs to.
    SearchMore { query: String, scope: ytm::Scope, section: SearchSection, token: String },
    /// Suggestions for a query; `round` comes back with them, so stale ones can be dropped.
    Suggest { query: String, round: u64 },
    /// What a pasted link (a `Link::Song` or `Link::Resolve`) stands for.
    Link { link: Link, to: LinkUse },
    /// Remove a past search (its token) from the account's history.
    ForgetSearch(String),
    /// `load` comes back with the album, so an older answer can't replace a newer one.
    Album { id: String, load: u64 },
    Artist(String),
    /// A shelf's Show all: the artist's full discography for that shelf, as YouTube
    /// lists it behind its own More button (browseId and its params). `artist` and
    /// `title` come back with the answer, so a stale one can't fill a newer shelf.
    ArtistShelf { browse_id: String, params: String, artist: String, title: String },
    /// `stream`: send the first page as soon as it's in and the rest as they come,
    /// rather than all of it at the end.
    Playlist { id: String, load: u64, stream: bool },
    Library,
    History,
    /// Songs the account uploaded to YouTube Music.
    Uploads,
    /// The signed-in account's name and photo.
    Account,
    /// The channels the signed-in Google account can act as.
    Channels,
    /// Act as another of them from now on: a brand channel's page id, or `None` for the
    /// account's own channel. `epoch`: the list's, picked from.
    SwitchChannel { page_id: Option<String>, epoch: u64 },
    /// The queue another device left off with (YouTube Music's own cross-device queue).
    ServerQueue,
    /// The signed-in account's current rating of a song.
    SongRating { video_id: String, round: u64 },
    /// Upload audio files to the account's library.
    Upload(Vec<PathBuf>),
    /// Save a song's audio to the downloads folder. `for_video`: the music video it's the
    /// song version of, which then plays it from the file (offline too).
    Download { track: Track, for_video: Option<String> },
    /// Download the songs of an album or playlist (`target`; fetched whole when `tracks`
    /// is `None`) or of a selection (`target` `None`). Songs already downloaded are
    /// skipped. More than `LARGE_DOWNLOAD` to go asks first (`Resp::ConfirmDownload`)
    /// unless `confirmed`.
    DownloadMany { target: Option<Target>, title: String, tracks: Option<Vec<Track>>, confirmed: bool },
    /// Save a playlist's track list to a file, in the order it's in there.
    ExportPlaylist { id: String, title: String, format: crate::playlist_export::Format },
    /// Take one song's file out of the downloads folder, with its index entry.
    Delete { track: Track },
    /// A song's lyrics. `edit`: the newest custom-lyrics edit the song had when asked
    /// (see `lyrics_edit`), given back so a late answer doesn't undo a newer one.
    Lyrics { track: Track, edit: u64 },
    /// Manual lyrics search with user-supplied metadata (`generation` matches the response).
    ManualLyricsSearch { video_id: String, title: String, artist: String, album: Option<String>, duration: Option<u32>, generation: u64 },
    /// Save user-chosen or imported lyrics for a track. `edit` orders it among the song's
    /// other saves and resets: an older one finishing later doesn't undo it.
    SaveCustomLyrics { video_id: String, lyrics: lyrics::Lyrics, edit: u64 },
    /// Clear saved custom lyrics for a track and re-fetch automatic lyrics (`edit` as above).
    ClearCustomLyrics { track: Track, edit: u64 },
    /// SponsorBlock's parts of a video to skip.
    Segments { video_id: String },
    /// YouTube's "Most replayed" graph of a video.
    Heatmap { video_id: String },
    /// Romanization and translation for the lyric lines of one source. `generation` comes
    /// back with the answer, so one about lines the lyrics no longer are is never shown.
    LyricsExtras { video_id: String, source: String, lines: Vec<String>, lang: Option<String>, target: String, translate: bool, generation: u64 },
    /// Process cover art for the background; `key` is echoed back. `None`: the song has
    /// no cover (answered at once, with none).
    Art { key: String, url: Option<String> },
    /// The animated cover of a song, the way ytm-rs finds it: Apple Music's clip for
    /// its release, with the lookup and its answer cached on disk.
    Canvas { track: Track },
    /// Spotify's canvas for the playing song; `key` is what the UI asked for.
    /// `lyrics` asks for the panel behind the lyrics rather than the sleeve's
    /// fallback — the answer is routed to its own map.
    SpotifyCanvas { key: String, title: String, artist: String, duration_ms: Option<u64>, lyrics: bool },
    /// A handwritten signature for `name` from the service at `endpoint`; `key` is
    /// what the UI asked for.
    ArtistSignature { key: String, endpoint: String, name: String },
    /// Radio seeded from a track (`seed`, its id); appended to the queue. `song_of`: the
    /// track, when it's a music video to play as its song: the song's radio is asked for.
    /// The taste travels along — what the listening has ruled out never lines up around
    /// a song the listener chose, though the choice itself plays whatever it is.
    Radio { seed: String, song_of: Option<Track>, taste: crate::recommend::TasteLite },
    /// The queue topping itself up at its end: the same fetch and cascade as `Radio`,
    /// but picked rather than kept in order — autoplay grows from the taste the way
    /// Home's rows do, and what it serves is noted back into it.
    AutoRadio { seed: String, song_of: Option<Track>, taste: crate::recommend::TasteLite },
    /// A song's first page of comments (now playing's Comments panel).
    Comments { video_id: String },
    /// The next page of a comments list (more comments, a comment's replies, another
    /// sort), from its `next` continuation token.
    CommentsPage { token: String },
    /// A comment call as the account: `comment/create_comment`, `comment/create_comment_reply`
    /// or `comment/perform_comment_action` (like, unlike). `tag` comes back as the
    /// `CommentsPage` token.
    CommentAction { endpoint: String, body: serde_json::Value, tag: String },
    /// Fetch an album/playlist and play it from the start. `ask`: its number, given by
    /// the UI and echoed back in the answer, so a play or queue intent is matched to the
    /// request it belongs to — a failed one can't leave a stale intent behind.
    PlayCollection { target: Target, ask: u64 },
    /// `at`: start position (non-zero when resuming last session's song). `report`: tell
    /// YouTube about the play (not when picking up a song already counted). `song_of`:
    /// the track, when it's a music video to play as its song version if one is found.
    /// `song`: the song version already playing for the music video `video_id` (picked up
    /// mid-song): played without a lookup, and the video if it won't. `track`: the song as
    /// the UI lists it, for a hi-res source's search.
    Play { video_id: String, generation: u64, at: std::time::Duration, report: bool, song_of: Option<Track>, song: Option<Track>, track: Option<Track> },
    /// Resolve and download a track ahead of time so skipping to it is instant.
    Prefetch { video_id: String, song_of: Option<Track>, track: Option<Track> },
    /// Open and queue the next track's decoder ahead of the current song's end for gapless playback.
    StageNext { video_id: String, after: u64, generation: u64, song_of: Option<Track>, fallback_duration_ms: u64, track: Option<Track> },
    /// A staged gapless track began playing: promote its buffer to `current` and report the play.
    GaplessStarted { track: Track, generation: u64 },
    /// A video's stream, for showing it: the tallest at most `max_height`.
    VideoStream { video_id: String, max_height: u32 },
    /// A song's music video, for Now playing's Song/Video switch.
    MusicVideo(Track),
    /// The album of a song whose listing didn't name one (a song played from a card).
    SongAlbum(String),
    Like { video_id: String, like: bool },
    /// Take away just this like, not the other half's.
    Unlike(String),
    /// Several likes (or unlikes) one after another, for a selection.
    LikeMany { video_ids: Vec<String>, like: bool },
    CreatePlaylist { title: String, video_ids: Vec<String> },
    /// `cover`: its picture changed too.
    EditPlaylist { id: String, title: String, description: String, privacy: Option<String>, cover: Option<CoverChange> },
    /// `done`: the Add to playlist dialog's Done sent it.
    AddToPlaylist { playlist_id: String, tracks: Vec<Track>, duplicates: ytm::Duplicates, done: bool },
    /// Which of the account's playlists have the song, for the Add to playlist dialog's ticks.
    PlaylistsWith(String),
    /// `(videoId, setVideoId)` entries to take out of the playlist (a song without its
    /// setVideoId, an empty one, goes wherever it is). `seq`: the removal intent's
    /// number, echoed back so its answer is matched to it.
    RemoveFromPlaylist { playlist_id: String, items: Vec<(String, String)>, seq: u64 },
    DeletePlaylist(String),
    /// A playlist's collaboration settings and invite link.
    Collaboration(String),
    SetCollaboration { info: ytm::Collaboration, change: ytm::CollabChange },
    /// A song (to Library › Songs), an album or someone else's playlist.
    SaveToLibrary { target: Target, save: bool },
    /// Pin a Listen again item to the Speed dial (`pin`), or unpin it.
    SpeedDial { target: Target, pin: bool },
    /// Save one of your playlist's sort orders to it ([`PlaylistSort::actions`]).
    SortPlaylist { id: String, actions: serde_json::Value },
    Subscribe { channel_id: String, on: bool },
    SetCookie(String),
    Logout,
}

impl Req {
    fn name(&self) -> &'static str {
        match self {
            Req::Home(..) | Req::HomeMore(..) => "Loading home",
            Req::MoreQuickPicks(_) => "Loading more picks",
            Req::SeedTaste => "Loading your taste",
            Req::BecauseYouLike { .. } => "Growing your song rows",
            Req::MoreLike { .. } => "Growing your artist rows",
            Req::GenreRows { .. } => "Growing your genre rows",
            Req::NewFromArtists(_) => "Loading new releases",
            Req::DailyDiscover { .. } => "Growing the hero's picks",
            Req::AllTimeHits => "Loading all-time hits",
            Req::CommunityPlaylists(_) => "Finding community playlists",
            Req::ArtistVideos(_) => "Finding live shows and videos",
            Req::Explore(_) => "Loading new",
            Req::Mood(_) => "Loading the category",
            Req::Search { .. } | Req::SearchSignedOut { .. } | Req::SearchIn { .. } | Req::SearchMore { .. } => tr!("settings-search"),
            Req::Suggest { .. } => "Suggest",
            Req::ForgetSearch(_) => "Removing the search",
            Req::Album { .. } | Req::SongAlbum(_) => "Loading album",
            Req::Artist(_) => "Loading artist",
            Req::ArtistShelf { .. } => "Loading the artist's releases",
            Req::Playlist { .. } => "Loading playlist",
            Req::Library => "Loading library",
            Req::History => "Loading history",
            Req::Uploads => "Loading uploads",
            Req::Account => tr!("settings-account"),
            Req::Channels => "Channels",
            Req::SwitchChannel { .. } => tr!("backend-channel-switch"),
            Req::ServerQueue => "Queue from other devices",
            Req::SongRating { .. } => tr!("backend-rating"),
            Req::Upload(_) => "Upload",
            Req::Download { .. } | Req::DownloadMany { .. } => tr!("settings-download"),
            Req::ExportPlaylist { .. } => tr!("dialog-export-playlist"),
            Req::Delete { .. } => tr!("widget-delete-download"),
            Req::Lyrics { .. } | Req::ManualLyricsSearch { .. } | Req::SaveCustomLyrics { .. } | Req::ClearCustomLyrics { .. } => tr!("settings-lyrics"),
            Req::Segments { .. } => "SponsorBlock",
            Req::Heatmap { .. } => tr!("player-most-replayed"),
            Req::LyricsExtras { .. } => tr!("settings-translation"),
            Req::Art { .. } => "Art",
            Req::Canvas { .. } => "Animated cover",
            Req::SpotifyCanvas { .. } => "Spotify canvas",
            Req::ArtistSignature { .. } => "Artist signature",
            Req::Radio { .. } | Req::AutoRadio { .. } => "Loading radio",
            Req::Comments { .. } | Req::CommentsPage { .. } | Req::CommentAction { .. } => tr!("player-comments"),
            Req::Link { .. } => tr!("link-open"),
            Req::PlayCollection { .. } => tr!("settings-playback"),
            Req::Play { .. } => tr!("settings-playback"),
            Req::Prefetch { .. } | Req::StageNext { .. } | Req::GaplessStarted { .. } => "Prefetch",
            Req::VideoStream { .. } | Req::MusicVideo(_) => tr!("ui-video"),
            Req::Like { .. } | Req::LikeMany { .. } | Req::Unlike(_) => tr!("ui-like"),
            Req::CreatePlaylist { .. } => tr!("transfer-create-playlist"),
            Req::EditPlaylist { .. } => tr!("dialog-edit-playlist"),
            Req::AddToPlaylist { .. } | Req::PlaylistsWith(_) => tr!("ui-add-playlist"),
            Req::Suggestions { .. } => tr!("ui-suggested-songs"),
            Req::RemoveFromPlaylist { .. } => tr!("ui-remove-playlist"),
            Req::DeletePlaylist(_) => tr!("dialog-delete-playlist"),
            Req::Collaboration(_) => "Loading collaboration",
            Req::SetCollaboration { .. } => "Collaboration",
            Req::SaveToLibrary { save: true, .. } => tr!("ui-save-library"),
            Req::SaveToLibrary { save: false, .. } => tr!("ui-remove-library"),
            Req::SpeedDial { pin: true, .. } => tr!("widget-pin-speed-dial"),
            Req::SpeedDial { pin: false, .. } => tr!("widget-unpin-speed-dial"),
            Req::SortPlaylist { .. } => "Sort playlist",
            Req::Subscribe { .. } => tr!("ui-subscribe"),
            Req::SetCookie(_) => tr!("nav-sign-in"),
            Req::Logout => tr!("settings-sign-out"),
        }
    }

    /// Background requests fail quietly (logged, no toast).
    fn quiet(&self) -> bool {
        matches!(self, Req::Suggest { .. } | Req::Suggestions { .. } | Req::Account | Req::Channels | Req::ServerQueue | Req::SongRating { .. } | Req::Art { .. } | Req::Canvas { .. } | Req::SpotifyCanvas { .. } | Req::ArtistSignature { .. } | Req::Prefetch { .. } | Req::StageNext { .. } | Req::GaplessStarted { .. } | Req::HomeMore(..) | Req::SeedTaste | Req::BecauseYouLike { .. } | Req::MoreLike { .. } | Req::GenreRows { .. } | Req::NewFromArtists(_) | Req::DailyDiscover { .. } | Req::AllTimeHits | Req::CommunityPlaylists(_) | Req::ArtistVideos(_) | Req::MusicVideo(_) | Req::SongAlbum(_) | Req::AutoRadio { .. } | Req::Lyrics { .. } | Req::Segments { .. } | Req::Heatmap { .. } | Req::LyricsExtras { .. } | Req::Comments { .. } | Req::CommentsPage { .. } | Req::CommentAction { .. })
    }
}

/// The newest custom-lyrics edit (a save or reset) each song has had this run, so one that
/// finishes after a newer one doesn't undo it.
static LYRICS_EDITS: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

fn lyrics_edits() -> std::sync::MutexGuard<'static, Option<std::collections::HashMap<String, u64>>> {
    LYRICS_EDITS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Note `edit` as `video_id`'s newest, unless a newer one came first (false).
fn newest_edit(edits: &mut Option<std::collections::HashMap<String, u64>>, video_id: &str, edit: u64) -> bool {
    let edits = edits.get_or_insert_default();
    if edits.get(video_id).is_some_and(|&newest| newest > edit) {
        return false;
    }
    edits.insert(video_id.to_owned(), edit);
    true
}

/// `video_id`'s newest lyrics edit (save or reset), to tell later whether one came since.
fn lyrics_edit_now(edits: &Option<std::collections::HashMap<String, u64>>, video_id: &str) -> Option<u64> {
    edits.as_ref().and_then(|e| e.get(video_id)).copied()
}

/// What a link is looked up for.
#[derive(Clone, Copy, PartialEq)]
pub enum LinkUse {
    Open,
    /// Its song goes to the queue's end.
    Queue,
    /// Its song shows under the search box.
    Preview,
}

/// What a link turned out to be.
pub enum LinkTo {
    Page(Target),
    Song(Track),
    /// The song at this place in the album or playlist the link names.
    InList(Target, Vec<Track>, usize),
}

pub struct Explore {
    pub new_albums: Vec<Card>,
    /// Every new album and single, as YouTube Music's own page lists them: Show all's.
    pub new_all: Vec<Card>,
    pub charts: Vec<Card>,
    pub top: Vec<Track>,
    /// Moods & genres: the categories it opens.
    pub moods: Vec<ytm::MoodGroup>,
}

/// A search's list that opens in full from its Show all. The songs' and the videos' pages
/// turn over independently.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum SearchSection {
    Songs,
    Videos,
    /// Every artist, album or playlist found, where the page shows the few the search's
    /// own answer ranked.
    Artists,
    Albums,
    Playlists,
}

pub struct SearchResults {
    pub query: String,
    /// The search request that asked for it; older answers are dropped by the UI.
    pub ask: u64,
    /// All of YouTube Music, or just your library or your uploads.
    pub scope: ytm::Scope,
    /// YouTube Music's own Top result for the search, when it answered with one.
    pub top: Option<Card>,
    /// The spelling its answer went by, or offers.
    pub spelling: Option<ytm::Spelling>,
    pub tracks: Vec<Track>,
    /// The token for the songs after these, while YouTube Music has more.
    pub tracks_more: Option<String>,
    /// Whether those songs are on their way.
    pub tracks_more_loading: bool,
    /// Videos, including uploads that have no song version (remixes, live sets).
    pub videos: Vec<Track>,
    /// The token for the videos after these, while YouTube Music has more.
    pub videos_more: Option<String>,
    /// Whether those videos are on their way.
    pub videos_more_loading: bool,
    pub albums: Vec<Card>,
    pub artists: Vec<Card>,
    pub playlists: Vec<Card>,
    /// Every artist, album and playlist the searches of each kind found, for Show all,
    /// when the shelves above are the few the search's own answer ranked.
    pub all_artists: Vec<Card>,
    pub all_albums: Vec<Card>,
    pub all_playlists: Vec<Card>,
    /// Playlists made by YouTube Music's listeners.
    pub community: Vec<Card>,
    /// Podcast shows and episodes, when podcasts are shown.
    pub podcasts: Vec<Card>,
    pub episodes: Vec<Track>,
}

/// An album or playlist page.
pub struct Collection {
    pub id: String,
    pub is_album: bool,
    /// Album's playlist ID for saving it to the account library.
    pub save_id: Option<String>,
    pub title: String,
    pub subtitle: String,
    /// Album artists / playlist owner named in the subtitle, clickable.
    pub artists: Vec<model::Link>,
    pub description: Option<String>,
    pub thumbs: Vec<Thumb>,
    pub tracks: Vec<Track>,
    /// Each track's playlist entry id (`setVideoId`), for removing it; empty for albums.
    pub set_ids: Vec<Option<String>>,
    /// How many songs the playlist's header counts (unplayable ones too, so it can be more
    /// than `tracks`); kept in step with removals and unlikes made here.
    pub count: Option<u64>,
    /// The account's own playlist (editable), not one saved from someone else.
    pub owned: bool,
    /// Your own playlist's sort orders, from YouTube Music's menu. Empty for anything else.
    pub sorts: Vec<PlaylistSort>,
    /// The token that asks for your own playlist's suggested songs, from the page that
    /// listed it (see `ytm::playlist_suggestions`). `None` for anything else, or when
    /// YouTube Music offers none for it.
    pub suggestions_token: Option<String>,
}

/// One of YouTube Music's orders for your own playlist. Picking one saves it to the
/// playlist, as YouTube Music does, so it loads in that order everywhere. Manual ordering
/// brings the custom order back as it was.
pub struct PlaylistSort {
    pub name: String,
    /// The order it loads in now.
    pub on: bool,
    /// The custom order, the one songs can be dragged around in.
    pub manual: bool,
    /// What picking it sends to `browse/edit_playlist`.
    pub actions: serde_json::Value,
}

impl Collection {
    /// A podcast show: its page lists episodes.
    pub fn is_show(&self) -> bool {
        ytm::is_show(&self.id)
    }

    /// "songs", or what this lists instead.
    pub fn things(&self) -> &'static str {
        if self.is_show() { "episodes" } else { "songs" }
    }

    /// The subtitle, with the song count for a playlist.
    pub fn byline(&self) -> String {
        let things = self.things();
        match self.count {
            Some(n) if self.subtitle.is_empty() => format!("{n} {things}"),
            Some(n) => format!("{} • {n} {things}", self.subtitle),
            None => self.subtitle.clone(),
        }
    }

    /// Take rows out (sorted indices), and out of the count.
    pub fn remove_rows(&mut self, rows: &[usize]) {
        for &i in rows.iter().rev() {
            if i < self.tracks.len() {
                self.tracks.remove(i);
                if i < self.set_ids.len() {
                    self.set_ids.remove(i);
                }
                self.count = self.count.map(|n| n.saturating_sub(1));
            }
        }
    }
}

pub struct ArtistPage {
    pub id: String,
    pub name: String,
    pub banner: Vec<Thumb>,
    /// The channel's own square picture (the microformat's), for the About card.
    pub avatar: Vec<Thumb>,
    pub subscribers: Option<u64>,
    /// How many people listened in the last month, as YouTube Music counts them.
    pub monthly_audience: Option<u64>,
    /// The account subscribes to it (false signed out).
    pub subscribed: bool,
    /// What subscribing takes; it isn't always the page's id.
    pub channel_id: Option<String>,
    /// When it was asked for: a subscribe change answered since outranks `subscribed`.
    pub asked: std::time::Instant,
    pub description: Option<String>,
    pub top: Vec<Track>,
    /// "Top songs" playlist behind the shelf's Show all button.
    pub top_playlist: Option<String>,
    pub albums: Vec<Card>,
    /// Some of their songs in your library ("From your library"); signed in only.
    pub library: Vec<Card>,
    /// The playlist with all of them (see `ytm::library_artist`).
    pub library_list: Option<String>,
    /// The "Singles & EPs" shelf, kept apart from the albums since BitChord's
    /// artist page gives each its own Show all.
    pub singles: Vec<Card>,
    pub playlists: Vec<Card>,
    pub similar: Vec<Card>,
    /// The videos and live performances shelves' cards (music videos and other
    /// uploads), for Home's "Live shows" and "Music videos for you" rows.
    pub videos: Vec<Card>,
    /// Where a shelf's Show all goes: YouTube's own discography browse for that
    /// shelf (browseId with its params), which lists everything the artist has.
    pub albums_more: Option<ShelfLink>,
    pub singles_more: Option<ShelfLink>,
}

/// A shelf's More button, as its navigation endpoint carries it.
#[derive(Clone, Debug, PartialEq)]
pub struct ShelfLink {
    pub browse_id: String,
    pub params: String,
}

pub struct Library {
    pub playlists: Vec<Card>,
    pub albums: Vec<Card>,
    /// Saved podcast shows, when podcasts are shown.
    pub podcasts: Vec<Card>,
    /// Subscribed artists.
    pub artists: Vec<Card>,
    /// That part didn't load (YouTube Music refused it, say): the one shown stays.
    pub playlists_failed: bool,
    pub albums_failed: bool,
    pub artists_failed: bool,
}

/// The signed-in account's channels.
pub struct Channels {
    pub list: Vec<ytm::Channel>,
    /// The page id of the one requests go as (`None`: the account's own).
    pub current: Option<String>,
    /// [`ytmapi::Api::epoch`] when listed: a switch picked from here applies only then.
    pub epoch: u64,
}

/// A playlist's picture changed in Edit playlist.
pub enum CoverChange {
    /// A picture of the listener's own, a square JPEG (`art::playlist_cover`).
    Set(Vec<u8>),
    /// Back to YouTube Music's own cover.
    Remove,
}

/// One of the hero's discoveries: the seed it grew from, the unheard song the card
/// shows, and the rest of that seed's radio — the card's own rows, so two
/// discovery cards don't show the same songs.
pub struct Discovery {
    pub seed: Track,
    pub found: Track,
    pub more: Vec<Track>,
}

pub enum Resp {
    ForListening(Option<String>, Box<Resp>),
    Home(ytm::HomePage),
    /// `generation` echoes the request's feed, an older one's answer than the Home shown now.
    HomeMore { generation: u64, page: ytm::HomePage },
    QuickPicksMore { seed: String, tracks: Vec<Track> },
    Explore(Explore),
    Mood(ytm::MoodPage),
    Search(SearchResults),
    /// A search of your library or your uploads (`SearchResults::scope`).
    SearchIn(SearchResults),
    /// The next page of a search's songs or videos; `token` is the page it was asked by.
    SearchMore { query: String, scope: ytm::Scope, section: SearchSection, token: String, tracks: Vec<Track>, continuation: Option<String> },
    /// `None`: this video can't be shown; the picture stays.
    VideoStream { video_id: String, max_height: u32, stream: Option<innertube::VideoStream> },
    Suggest { query: String, round: u64, terms: Vec<ytm::Suggestion>, hits: Vec<Card> },
    /// An album or playlist; `more`: the rest of its songs follow in `CollectionMore`.
    Collection { load: u64, c: Collection, more: bool },
    /// The next page of a playlist sent as `Collection` with the same `load`.
    CollectionMore { id: String, load: u64, tracks: Vec<Track>, set_ids: Vec<Option<String>>, more: bool },
    Artist(ArtistPage),
    /// What a `Req::ArtistShelf` brought back: the shelf's cards, all of them.
    ArtistShelf { artist: String, title: String, cards: Vec<Card> },
    Library(Library),
    History(Vec<Track>),
    /// The account's history and newest likes, to seed the local taste from.
    SeedTaste { history: Vec<Track>, liked: Vec<Track> },
    /// Rows for Home, grown from the listening (see `crate::recommend`); a failed
    /// fetch answers with nothing, and the rows already on screen stay.
    RecoRows(Vec<crate::recommend::Row>),
    /// "New from your artists": this year's and last's releases, at least three
    /// of them (fewer answered nothing, and the row stays off).
    NewFromArtists(Vec<Card>),
    /// The hero's discoveries, and what each grew from; a failure answers with
    /// nothing, keeping what's already showing.
    DailyDiscover(Vec<Discovery>),
    /// "All time hits" as song cards, and the community playlists and the live/
    /// music-video rows; failures keep what's already on screen.
    AllTimeHits(Vec<Card>),
    CommunityPlaylists(Vec<Card>),
    ArtistVideos { live: Vec<Card>, videos: Vec<Card> },
    Uploads(Vec<Track>),
    Account { name: Option<String>, photo: Option<String> },
    Channels(Channels),
    /// A `Req::SwitchChannel` is done (requests go as `epoch` now), or `error` says why it isn't.
    SwitchedChannel { page_id: Option<String>, epoch: u64, error: Option<String> },
    ServerQueue(ytm::ServerQueue),
    /// Upload finished: how many files went up, and which failed.
    Uploaded { done: usize, failed: Vec<String> },
    Downloaded { title: String, path: PathBuf },
    /// A playlist saved to a file (`Req::ExportPlaylist`), at `path`.
    PlaylistExported { title: String, path: PathBuf },
    /// A song taken out of the downloads folder, with the path it had (`None`: it was already gone).
    Deleted { id: String, title: String, path: Option<PathBuf> },
    /// Every album, playlist or selection being downloaded, after one of them moved on.
    /// A finished one (`DownloadRun::finished`) is listed this once.
    Downloads(Vec<DownloadRun>),
    /// More than `LARGE_DOWNLOAD` songs (`count`) aren't downloaded yet: asked before
    /// sending the same `Req::DownloadMany` again, `confirmed`.
    ConfirmDownload { target: Option<Target>, title: String, tracks: Vec<Track>, count: usize },
    /// Every source's lyrics for a song (empty when nobody has them). `custom`: saved by the
    /// user. `edit`: the request's, older than the song's newest edit when it's out of date.
    Lyrics { video_id: String, lyrics: std::sync::Arc<LyricsSet>, custom: bool, edit: u64 },
    /// Results of a manual lyrics search (`generation` matches the request).
    ManualLyricsSearch { video_id: String, generation: u64, results: Result<LyricsSet, String> },
    /// User-chosen or imported lyrics saved for `video_id` (`edit`: the request's).
    CustomLyricsSaved { video_id: String, lyrics: std::sync::Arc<LyricsSet>, edit: u64 },
    /// A save of user-chosen or imported lyrics failed: nothing was written, and the
    /// begun `edit` holds the song's own lyrics back (the ask that would re-request
    /// them was spent on the save), so the song's lyrics have to be asked for again.
    CustomLyricsSaveFailed { video_id: String, edit: u64 },
    Segments { video_id: String, segments: Vec<crate::sponsorblock::Segment> },
    /// `Ok(None)`: YouTube has no graph for it. `Err`: the lookup failed (offline, say).
    Heatmap { video_id: String, heatmap: Result<Option<crate::heatmap::Heatmap>, String> },
    /// Romanization/translation for one source's lines, arriving after them.
    LyricsExtras { video_id: String, source: String, target: String, extras: crate::translate::Extras, generation: u64 },
    /// `None`: there's no cover to take colours from (the song has none, or it couldn't
    /// be fetched). `url` is what was asked for, so a caller caching by it can tell a
    /// stale answer from a fresh one.
    Art { key: String, url: Option<String>, art: Option<Art> },
    /// The animated cover found for a song (`None`: Apple has none); the UI hands the
    /// song to Spotify's canvas then.
    CanvasUrl { id: String, url: Option<String> },
    /// Spotify's canvas for the playing song; `key` is what the UI asked it for.
    SpotifyCanvas { key: String, url: Option<String>, lyrics: bool, failed: bool },
    /// A signature for an artist, already whitened for the header.
    ArtistSignature { key: String, signature: Option<crate::artist_signature::Signature> },
    Radio { seed: String, tracks: Vec<Track>, autoplay: bool },
    /// A comments response (`Req::Comments`, `CommentsPage` or `CommentAction`) by its tag;
    /// `None`: it failed.
    CommentsPage { token: String, page: Option<serde_json::Value> },
    /// What a pasted link stood for, or why it can't be opened.
    Link { link: Link, to: LinkUse, found: Result<LinkTo, String> },
    /// What was asked to play (a `Req::PlayCollection` as `ask`), its name, and its songs.
    PlayQueue { ask: u64, target: Target, title: String, tracks: Vec<Track> },
    /// A `Req::PlayCollection` (`ask`) that failed: the intent waiting on it — a play or
    /// a queue, kept by its ask — is spent, so a later ask for the same collection keeps
    /// its own answer.
    PlayAskFailed { ask: u64 },
    Liked { video_id: String, like: bool },
    SongRating { video_id: String, round: u64, rating: Result<Option<ytm::SongRating>, ()> },
    /// A run of likes or unlikes: `done` of `total` tried.
    LikeProgress { done: usize, total: usize, like: bool },
    /// The songs YouTube Music took, and the ones it refused.
    LikedMany { video_ids: Vec<String>, failed: Vec<String>, like: bool },
    /// The song `song`'s music video (`None`: it has none, or none was sure).
    MusicVideo { song: String, video: Option<ytm::MusicVideo> },
    /// `Req::SongAlbum`'s answer, when the song has an album.
    SongAlbum { video_id: String, album: crate::model::Link },
    /// A subscribe or unsubscribe went through (`ok`), or didn't.
    Subscribed { channel_id: String, on: bool, ok: bool },
    /// A playlist was made: its id and name, and how many songs it started with.
    PlaylistCreated { id: String, title: String, songs: usize },
    PlaylistChanged { id: String, message: &'static str, seq: Option<u64> },
    /// None of `tracks` went in: some are in the playlist already ([`ytm::Duplicates::Ask`]).
    /// `done`, here and in `AddFailed`: an answer to an add the Add to playlist dialog's
    /// Done sent.
    AlreadyInPlaylist { id: String, tracks: Vec<Track>, done: bool },
    /// Songs (`video_ids`) weren't added to this playlist. The Add to playlist dialog's
    /// tick for it comes off.
    AddFailed { id: String, video_ids: Vec<String>, error: String, done: bool },
    /// Songs (`video_ids`) weren't taken out of this playlist, though they've left it here
    /// already. `set_ids`: their entries, whose hiding here is given up. `seq`: the picker
    /// edit that asked for the removal.
    RemoveFailed { id: String, video_ids: Vec<String>, set_ids: Vec<String>, error: String, seq: u64 },
    /// The playlists that have the song (`None`: YouTube Music didn't say).
    PlaylistsWith { video_id: String, ids: Option<HashSet<String>> },
    /// A playlist's suggested songs, for that request and account epoch; `None` means it failed.
    Suggestions { id: String, generation: u64, epoch: u64, batch: Option<ytm::SuggestedSongs> },
    /// A removal from the library answered: `Ok`, the list it changed; `Err`, why YouTube
    /// Music didn't take it, though it's gone from here already.
    RemovedFromLibrary { target: Target, result: Result<String, String> },
    /// A playlist wasn't deleted, though it's left the library here already.
    DeleteFailed { error: String },
    Collaboration(ytm::Collaboration),
    /// Playback for `generation` failed before reaching the audio engine. `without_premium`:
    /// no stream was found, and the signed-in account is known not to have Premium, which
    /// the account's uploads need: what YouTube says of them then reads as any video gone.
    PlayError { generation: u64, msg: String, offer_backup_at: Option<std::time::Duration>, without_premium: bool },
    /// What `generation` is playing from a hi-res source (codec, rate, depth, size).
    AudioInfo { generation: u64, info: crate::hires::Info },
    /// Whether an upgrade for `generation` is preparing a playable copy, and when it
    /// stops, whether one actually handed off. Only a verified, worth-swapping copy
    /// shows it; a search that finds nothing stays silent.
    UpgradingQuality { generation: u64, active: bool, upgraded: bool },
    /// The manual quality ask `ask` for `generation` finished, with its own result:
    /// whether that ask's search handed off a finer copy. Only this close may say
    /// the ask found nothing; the aggregate above never speaks for an ask.
    UpgradeAskClosed { generation: u64, ask: u64, upgraded: bool },
    SongQualityNotice { generation: u64, revision: u64, message: String },
    /// What `generation`'s decoder is being fed, whatever the source (stats for nerds).
    StreamStats { generation: u64, stats: stream::Stats },
    /// Play `generation` is the song version of the music video that was asked for
    /// (`None`: that song wouldn't start, and the music video plays after all).
    PlayingAs { generation: u64, listed: String, song: Option<Track> },
    LoggedIn(bool),
    /// A past search left the account's history; the list already shows it gone.
    SearchForgotten,
    /// A Speed dial pin taken (true) or removed (false).
    SpeedDialChanged { pinned: bool },
    Error(String),
    /// A page's load (`Backend::request_load`) answered `Error`: that answer, with the
    /// load it was for, so a late one ends only its own page's wait.
    LoadFailed { load: u64, failed: Box<Resp> },
}

impl Resp {
    /// An answer that belongs to the signed-in account and channel it was asked as.
    fn is_account_scoped(&self) -> bool {
        matches!(
            self,
            Resp::Home(_)
                | Resp::HomeMore { .. }
                | Resp::QuickPicksMore { .. }
                | Resp::Suggest { .. }
                | Resp::Library(_)
                | Resp::History(_)
                | Resp::SeedTaste { .. }
                | Resp::RecoRows(_)
                | Resp::NewFromArtists(_)
                | Resp::DailyDiscover(_)
                | Resp::AllTimeHits(_)
                | Resp::CommunityPlaylists(_)
                | Resp::ArtistVideos { .. }
                | Resp::Uploads(_)
                | Resp::Account { .. }
                | Resp::Channels(_)
                | Resp::ServerQueue(_)
                | Resp::SearchIn(_)
                | Resp::SearchMore { .. }
                | Resp::Liked { .. }
                | Resp::SongRating { .. }
                | Resp::LikeProgress { .. }
                | Resp::LikedMany { .. }
                | Resp::AlreadyInPlaylist { .. }
                | Resp::PlaylistsWith { .. }
                // A playlist edit's answer belongs to the account and channel it ran as.
                | Resp::PlaylistChanged { .. }
                // So do a playlist's suggestions.
                | Resp::Suggestions { .. }
                // A library removal's answer does too.
                | Resp::RemovedFromLibrary { .. }
                // A failed add or removal says where it didn't land: the last
                // account's playlist, not this one's to unstick a tick for.
                | Resp::AddFailed { .. }
                | Resp::RemoveFailed { .. }
                | Resp::Artist(_)
                | Resp::Link { .. }
                | Resp::SpeedDialChanged { .. }
                | Resp::Subscribed { .. }
        )
    }

    /// An album or playlist load that ends without more songs: also sent when it fails,
    /// so the page stops waiting for it.
    fn ended(id: String, load: u64) -> Self {
        Resp::CollectionMore { id, load, tracks: Vec::new(), set_ids: Vec::new(), more: false }
    }
}

/// Likes and unlikes go one after another, this far apart. YouTube Music answers faster
/// ones as taken and then drops many: on a test account 9 of 20 unlikes sent back to back
/// stayed liked, against 1 of 20 sent 400 ms apart; on a limited account 576 of 1,296
/// likes sent back to back were dropped, and liking those again took as long as pacing.
pub const LIKE_GAP: std::time::Duration = std::time::Duration::from_millis(400);

/// One run of many likes at a time (a selection here, or a Spotify transfer): run side by
/// side, one undoes the other (a transfer skips songs as liked that an unlike run then
/// takes out).
pub static LIKES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A playlist's edits — an add and a removal for it — go one after another, like
/// [`LIKES`]: an untick right behind its own add would otherwise land first, and the
/// song stays in after all. One lock per playlist, so edits of different playlists
/// don't wait for each other.
static PLAYLIST_EDITS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// The lock of playlist `id`'s edits: made on first use, kept for the session.
fn playlist_edits(id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut all = PLAYLIST_EDITS.lock().unwrap();
    all.entry(id.to_owned()).or_default().clone()
}

/// How long one like or unlike may take. Taken ones answer in about a quarter second;
/// ones YouTube Music refuses while it limits the account are held 8–9 s before the 403
/// (two of ten unlikes cost 17 of 27 s; in a transfer one like in six or so hangs).
/// Sending it again is harmless (liking a liked song changes nothing) and usually goes
/// straight through.
pub const LIKE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// Like or unlike one song; whether YouTube Music took it. Refusals are retried by the
/// API (after its shared pause while the account is limited); one that hangs or fails is
/// sent again, up to three times in all. Nothing goes once the sign-in or channel isn't
/// `epoch`'s, the one it was asked as.
async fn like_one(api: &ytmapi::Api, id: &str, like: bool, epoch: u64) -> bool {
    for tries in 0..3 {
        if api.epoch() != epoch {
            return false;
        }
        match tokio::time::timeout(LIKE_WAIT, ytm::set_like(api, id, like)).await {
            Ok(Ok(())) => return true,
            Ok(Err(e)) => log::debug!("like={like} {id}: {e:#}"),
            // Not refused yet: again right away.
            Err(_) => {
                log::debug!("like={like} {id}: no answer in {LIKE_WAIT:?}; sending it again");
                continue;
            }
        }
        if tries < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    false
}

/// Like or unlike a selection, one at a time (paced, see `LIKE_GAP`), then check
/// Liked Music and try again what didn't take. `progress(taken, tried)` after each song.
/// Returns the ones taken and the ones refused; unlikes still listed once checking stops
/// getting anywhere count as refused, likes don't (songs that can't be played are liked but not listed).
/// One run at a time, transfers included (`LIKES`); `progress(None, 0)` while waiting its turn.
pub async fn like_many(api: &ytmapi::Api, ids: Vec<String>, like: bool, mut progress: impl FnMut(Option<&str>, usize)) -> (Vec<String>, Vec<String>) {
    let epoch = api.epoch();
    let _turn = match LIKES.try_lock() {
        Ok(turn) => turn,
        Err(_) => {
            progress(None, 0);
            LIKES.lock().await
        }
    };
    // A channel switch went first: these were picked in the other channel's lists.
    if api.epoch() != epoch {
        log::info!("likes: {} not sent, the account or channel changed while they waited", ids.len());
        return (Vec::new(), ids);
    }
    let total = ids.len();
    let mut failed = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let taken = like_one(api, id, like, epoch).await;
        if !taken {
            failed.push(id.clone());
        }
        progress(taken.then_some(id.as_str()), i + 1);
        tokio::time::sleep(LIKE_GAP).await;
    }
    // Check and try again while it gets anywhere: a throttled account takes a few rounds.
    let (mut before, mut stuck) = (usize::MAX, 0);
    for round in 0..10 {
        if total < 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let listed: std::collections::HashSet<String> = match ytm::playlist(api, "LM", true, None).await {
            Ok(lm) => lm.tracks.into_iter().map(|t| t.id).collect(),
            Err(e) => {
                log::warn!("checking likes: {e:#}");
                break;
            }
        };
        let left: Vec<String> = ids.iter().filter(|id| listed.contains(*id) != like && !failed.contains(*id)).cloned().collect();
        log::debug!("like={like} check {round}: Liked Music lists {}, {} of {total} not taken yet", listed.len(), left.len());
        if left.is_empty() {
            break;
        }
        stuck = if left.len() < before { 0 } else { stuck + 1 };
        before = left.len();
        if stuck == 2 || round == 9 {
            if !like {
                failed.extend(left);
            }
            break;
        }
        // The second go is paced either way.
        for id in &left {
            like_one(api, id, like, epoch).await;
            tokio::time::sleep(LIKE_GAP).await;
        }
    }
    let done: Vec<String> = ids.into_iter().filter(|id| !failed.contains(id)).collect();
    (done, failed)
}

/// Songs of an album or playlist downloaded at once (each over `stream::WORKERS`
/// connections, behind the playing song).
const DOWNLOADS_AT_ONCE: usize = 2;
/// More songs than this to download in one go are asked about first.
pub const LARGE_DOWNLOAD: usize = 100;

/// An album, playlist or selection being downloaded.
#[derive(Clone, Debug, Default)]
pub struct DownloadRun {
    /// The album's or playlist's id, or `selection-N` for a selection.
    pub key: String,
    /// Empty for a selection.
    pub title: String,
    /// All its songs (those downloaded already count as done from the start), and how many are through.
    pub total: usize,
    pub done: usize,
    pub saved: usize,
    /// Already downloaded (or already on the way for another run).
    pub skipped: usize,
    /// Titles of the songs that couldn't be downloaded.
    pub failed: Vec<String>,
    /// Their ids, in the same order: queued again, the run tries them again.
    pub failed_ids: Vec<String>,
    pub cancelled: bool,
}

impl DownloadRun {
    pub fn finished(&self) -> bool {
        self.done >= self.total
    }
}

/// Songs waiting to download, one queue for every run, worked through by up to
/// `DOWNLOADS_AT_ONCE` tasks.
#[derive(Default)]
struct DownloadQueue {
    waiting: std::collections::VecDeque<Track>,
    /// Each song waiting or downloading, with the keys of the runs that want it: it
    /// downloads once, for all of them.
    wanted: std::collections::HashMap<String, Vec<String>>,
    /// Unfinished runs.
    runs: Vec<DownloadRun>,
    workers: usize,
    /// Songs being saved now, by any download.
    saving: std::collections::HashSet<String>,
    /// Selections queued this session, for their keys.
    selections: usize,
}

impl DownloadQueue {
    /// Every run as it stands; a finished one is listed this once.
    fn snapshot(&mut self) -> Resp {
        let runs = self.runs.clone();
        self.runs.retain(|r| !r.finished());
        Resp::Downloads(runs)
    }

    /// Queue the songs `todo` of a list of `listed` songs (the others are downloaded
    /// already) for the run `key`, or a new selection's. One on its way for another run
    /// already downloads for this one too; one on its way for this run isn't queued
    /// twice. Queued again, a run takes on just the songs it didn't have, and tries again
    /// the ones that failed (they're its songs already: not counted twice). Returns the
    /// run's key and how many songs were queued for it.
    fn add(&mut self, key: Option<String>, title: String, listed: usize, todo: Vec<Track>) -> (String, usize) {
        let skipped = listed.saturating_sub(todo.len());
        let key = key.unwrap_or_else(|| {
            self.selections += 1;
            format!("selection-{}", self.selections)
        });
        let at = self.runs.iter().position(|r| r.key == key);
        let (mut queued, mut added) = (0, 0);
        for t in todo {
            match self.wanted.get_mut(&t.id) {
                Some(keys) if keys.contains(&key) => continue,
                Some(keys) => keys.push(key.clone()),
                None => {
                    self.wanted.insert(t.id.clone(), vec![key.clone()]);
                    self.waiting.push_back(t.clone());
                }
            }
            queued += 1;
            let run = at.map(|i| &mut self.runs[i]);
            match run.and_then(|r| Some((r.failed_ids.iter().position(|id| *id == t.id)?, r))) {
                Some((n, run)) => {
                    run.failed_ids.remove(n);
                    run.failed.remove(n);
                    run.done -= 1;
                }
                None => added += 1,
            }
        }
        // The ones on disk already count as done, so the progress (and the cover's veil)
        // starts from how much of the list is there.
        match at.map(|i| &mut self.runs[i]) {
            Some(run) => {
                run.total += added;
                run.cancelled = false;
            }
            None => self.runs.push(DownloadRun { key: key.clone(), title, total: added + skipped, done: skipped, skipped, ..Default::default() }),
        }
        (key, queued)
    }

    /// The next song to download, or none: then the worker asking stops.
    fn next(&mut self) -> Option<Track> {
        let next = self.waiting.pop_front();
        if next.is_none() {
            self.workers -= 1;
        }
        next
    }

    /// How many more workers to start for the songs waiting.
    fn more_workers(&mut self) -> usize {
        let start = DOWNLOADS_AT_ONCE.min(self.workers + self.waiting.len()).saturating_sub(self.workers);
        self.workers += start;
        start
    }

    /// A song is through, for every run that wanted it: `saved`, there already
    /// (`Ok(false)`), or failed.
    fn finish<E>(&mut self, t: &Track, result: &Result<bool, E>) {
        for key in self.wanted.remove(&t.id).unwrap_or_default() {
            let Some(run) = self.runs.iter_mut().find(|r| r.key == key) else { continue };
            run.done += 1;
            match result {
                Ok(true) => run.saved += 1,
                Ok(false) => run.skipped += 1,
                Err(_) => {
                    run.failed.push(t.title.clone());
                    run.failed_ids.push(t.id.clone());
                }
            }
        }
    }

    /// Stop the run `key`: its waiting songs are dropped (unless another run wants them
    /// too); the ones downloading now finish. False when there's no such run.
    fn cancel(&mut self, key: &str) -> bool {
        let mut dropped = 0;
        let DownloadQueue { waiting, wanted, .. } = self;
        waiting.retain(|t| {
            let Some(keys) = wanted.get_mut(&t.id) else { return true };
            let before = keys.len();
            keys.retain(|k| k != key);
            dropped += before - keys.len();
            let keep = !keys.is_empty();
            if !keep {
                wanted.remove(&t.id);
            }
            keep
        });
        let Some(run) = self.runs.iter_mut().find(|r| r.key == key) else { return false };
        run.total -= dropped;
        run.cancelled = true;
        true
    }
}

/// A song claimed for saving (`DownloadQueue::saving`), let go when dropped.
struct Saving(Arc<std::sync::Mutex<DownloadQueue>>, String);

impl Drop for Saving {
    fn drop(&mut self) {
        self.0.lock().unwrap().saving.remove(&self.1);
    }
}

/// The song's file if it's downloaded already (and then, given `for_video`, that music
/// video plays it too): disk work, off the async workers.
async fn reuse_download(song_id: &str, for_video: Option<String>) -> Option<PathBuf> {
    let id = song_id.to_owned();
    tokio::task::spawn_blocking(move || crate::downloads::reuse(&id, for_video.as_deref())).await.ok().flatten()
}

/// Downloaded already: the song, or a music video's song version.
pub fn is_downloaded(t: &Track) -> bool {
    crate::downloads::path(&t.id).is_some() || (t.music_video && crate::downloads::song_for(&t.id).is_some())
}

/// A video id and its stream buffer.
type StreamSlot = Arc<std::sync::Mutex<Option<(String, Arc<Shared>)>>>;
struct StagedTrack {
    generation: u64,
    video_id: String,
    shared: Arc<Shared>,
    // Keep the download and its head window alive even if audio drops its queued decoder.
    reader: stream::StreamReader,
    backup_revision: u64,
}

impl StagedTrack {
    fn new(generation: u64, video_id: String, shared: Arc<Shared>, backup_revision: u64) -> Self {
        let reader = stream::StreamReader::new(shared.clone());
        Self { generation, video_id, shared, reader, backup_revision }
    }
}

type StagedSlot = Arc<std::sync::Mutex<Option<StagedTrack>>>;
type SongCell = Arc<tokio::sync::OnceCell<Option<Track>>>;

/// A music video's stream opened while its song was looked up. Left unused, it stops.
struct EarlyVideo(Option<tokio::task::JoinHandle<anyhow::Result<Opened>>>);

type DeferredAddons = Option<(Vec<Arc<hires::Client>>, Track)>;
/// The opened buffer, its source, deferred addons, and any lower-rung addon copy
/// kept as a fallback if the chosen stream fails to decode.
type Opened = (Arc<Shared>, Source, DeferredAddons, Option<Box<ResolvedStream>>);
type PrefetchSlot = Arc<std::sync::Mutex<Option<(String, Opened)>>>;

impl Drop for EarlyVideo {
    fn drop(&mut self) {
        if let Some(open) = self.0.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(async move {
                if let Ok(Ok((s, ..))) = open.await {
                    s.cancel();
                }
            });
        }
    }
}

/// How long a play waits for a music video's song version before playing the video.
const PLAY_SONG_WAIT: std::time::Duration = std::time::Duration::from_millis(2500);
/// A lookup still going after this starts the music video's own stream alongside, so
/// it's ready to play when no song turns up.
const EARLY_VIDEO_AFTER: std::time::Duration = std::time::Duration::from_millis(200);
/// A prefetch has until the song before it ends.
const PREFETCH_SONG_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// How deep one radio fetch goes; the queue's own pick keeps pace with it.
const RADIO_FETCH: usize = 50;
/// Fewer usable songs than this from a source, and the next one is asked (Mochy's
/// rows drop under four; a shorter queue than that barely tops anything up).
const RADIO_MIN: usize = 4;
/// How long playback waits for the hi-res sources before falling back to YouTube. Every
/// source is asked at once and a miss is quick (the addon answers its search fast); this
/// bounds the ones that are slow, not the ones that don't have the track. It matches the
/// Android app's five-second play budget: past that the listener is better on YouTube
/// with an upgrade in the background than waiting on a cold addon resolve.
const HIRES_WAIT: std::time::Duration = std::time::Duration::from_secs(8);
/// The background upgrade runs with sound already playing, so it can afford the slower
/// window a cold addon resolve needs; nothing waits on this but the swap itself.
const UPGRADE_WAIT: std::time::Duration = std::time::Duration::from_secs(26);
const DIRECT_PROVIDER_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
/// The addon upgrade's own window, past the provider one: a manifest rendition is
/// fetched whole on this pass, and a self-hosted addon paces that download for
/// its origin's sake (three lanes, not six — see `dash`), so the window has to
/// cover a ~35 MB rendition walked at that pace, not just a cold resolve.
const UPGRADE_ADDON_WAIT: std::time::Duration = std::time::Duration::from_secs(45);
const ATMOS_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(25);
const ATMOS_RECHECKS: usize = 4;

#[derive(Clone, Copy)]
enum UpgradeRequest {
    Automatic,
    Manual,
    AtmosRecheck,
    /// A settled Windows route change re-evaluates the current song against the
    /// cached addon/provider answers before asking the network again.
    #[cfg(windows)]
    WindowsRoute,
    Song(u64),
    SavedFallback(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SongChoice {
    Follow,
    Once,
    Always,
}

#[derive(Default)]
struct SongQuality {
    // Map both the queue entry and the playing upload to one song. Resetting
    // it from either entry must remove the other entry's preference too.
    saved: std::collections::BTreeMap<String, String>,
    // A repeat, even of the same id, starts a new generation.
    once: Option<u64>,
}

impl SongQuality {
    fn load(value: &str) -> Self {
        Self { saved: serde_json::from_str(value).unwrap_or_default(), once: None }
    }

    fn encode(&self) -> String {
        serde_json::to_string(&self.saved).expect("song ids are strings")
    }

    fn choice(&self, generation: u64, id: &str) -> SongChoice {
        if self.once == Some(generation) {
            SongChoice::Once
        } else if self.saved.contains_key(id) {
            SongChoice::Always
        } else {
            SongChoice::Follow
        }
    }

    fn choose(&mut self, generation: u64, id: &str, listed: &str, choice: SongChoice) {
        self.once = (choice == SongChoice::Once).then_some(generation);
        let song = self.saved.get(id).cloned().unwrap_or_else(|| id.to_owned());
        if choice == SongChoice::Always {
            self.saved.insert(id.to_owned(), song.clone());
            self.saved.insert(listed.to_owned(), song);
        } else if choice == SongChoice::Follow {
            // Only resetting drops the pair: a one-play is for this generation
            // alone, so the saved map must outlive it — and its own failure —
            // for the next play to still use the saved pick.
            self.saved.retain(|key, value| key != listed && *value != song);
        }
    }
}

/// Upgrade attempts that have reached the engine and not yet been published, so a
/// Lossless choice can see a conflicting handoff from the moment the command is
/// sent rather than only after the acknowledgement is recorded. Keyed by an attempt
/// id so overlapping upgrades only clear their own marker.
#[derive(Default)]
struct PendingCommits {
    next: u64,
    active: std::collections::HashMap<u64, (u64, bool)>,
}

impl PendingCommits {
    fn begin(&mut self, generation: u64, conflicts: bool) -> u64 {
        let id = self.next;
        self.next += 1;
        self.active.insert(id, (generation, conflicts));
        id
    }

    fn end(&mut self, id: u64) -> bool {
        self.active.remove(&id).is_some()
    }

    fn conflicts(&self, generation: u64) -> bool {
        self.active.values().any(|&(g, conflict)| g == generation && conflict)
    }
}

/// One source's answer for a background quality upgrade. A candidate carries the
/// moment its source produced it, so time queued behind a busy install still
/// counts toward its hold.
enum UpgradeAnswer {
    Candidate { rank: usize, source: Source, stream: ResolvedStream, at: tokio::time::Instant },
    /// That source's lookup has ended; its place in the priority order is settled.
    Done { rank: usize },
}

/// An upgrade answer held until the sources above it in Settings' priority order
/// have finished looking, so a faster lower-priority source (JioSaavn's AAC) never
/// preempts a higher-priority one (the addons) that still has the song.
struct PendingUpgrade {
    rank: usize,
    source: Source,
    stream: ResolvedStream,
    /// When the source produced the answer, not when the loop drained it: an
    /// answer queued behind a busy install must not start its wait over.
    at: tokio::time::Instant,
}

/// How one in-flight install ended: having run its course, or cut short by a
/// worthier addon answer that installs instead.
enum InstallOutcome {
    /// Published, or dropped by one of the install's own checks.
    Finished(bool),
    /// A worthier addon answer cut the preparation short — the candidate was
    /// already spending itself on a download that is now cancelled, so the
    /// caller retries from its spare copy.
    Cut,
}

/// The one install allowed in flight, so the engine's commit order and the
/// publication locks never see two installs racing.
struct FlyingInstall {
    task: tokio::task::JoinHandle<InstallOutcome>,
    /// Set when a worthier addon answer arrived: a provider's preparation ends
    /// early so the finer copy installs without waiting it out. The addons'
    /// own installs are never cut.
    cut: Arc<std::sync::atomic::AtomicBool>,
    /// The source being installed, for the cut rule above.
    source: Source,
    /// A spare copy of the provider candidate the install is spending: if the
    /// cut ends it, the candidate goes back in line — behind the addon that
    /// won — and is retried against whatever is playing once that install is
    /// done.
    spare: Option<PendingUpgrade>,
}

/// The pending answer to try now: the highest-priority source is taken once every
/// source above it has finished its lookup, or once the copy has waited
/// `UPGRADE_WAIT` for a higher-priority source still busy (a stuck addon must not
/// keep a provider's copy from filling in forever). The addons' own answers are
/// never held: a provider ranked above them in Settings must not park a ready
/// addon copy behind its lookup — the finer copy installs as soon as it arrives.
/// Within one source the finest copy goes first.
fn ready_upgrade(pending: &[PendingUpgrade], finished: &[bool], now: tokio::time::Instant) -> Option<usize> {
    let tier = |p: &PendingUpgrade| std::cmp::Reverse(stream::upgrade_tier(p.stream.info.as_ref()));
    pending.iter().enumerate()
        .filter(|(_, p)| p.source == Source::HiRes || finished[..p.rank].iter().all(|&done| done) || now.saturating_duration_since(p.at) >= UPGRADE_WAIT)
        .min_by_key(|(_, p)| (p.rank, tier(p)))
        .map(|(i, _)| i)
}

/// Whether a stream's metadata describes a stereo lossless copy, the copy the
/// Lossless choice can confirm without another lookup.
fn lossless_stereo(info: Option<&hires::Info>) -> bool {
    info.is_some_and(|i| !i.atmos && i.lossless() && i.channels.is_none_or(|c| c == 2))
}

/// Windows source preference: follow the active endpoint route, always prefer
/// verified Atmos, or always prefer stereo/lossless. Other platforms keep the
/// existing boolean preference.
#[cfg(any(windows, test))]
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowsQuality {
    #[default]
    Auto,
    Atmos,
    Stereo,
}

#[cfg(any(windows, test))]
impl WindowsQuality {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Atmos,
            2 => Self::Stereo,
            _ => Self::Auto,
        }
    }

    fn as_u8(self) -> u8 {
        self as u8
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowsPolicy {
    quality: WindowsQuality,
    immersive: bool,
    decoders: bool,
}

#[cfg(any(windows, test))]
impl WindowsPolicy {
    pub(crate) fn new(quality: WindowsQuality, immersive: bool, decoders: bool) -> Self {
        Self { quality, immersive, decoders }
    }

    pub(crate) fn prefer_atmos(self) -> bool {
        match self.quality {
            WindowsQuality::Auto => self.immersive,
            WindowsQuality::Atmos => true,
            WindowsQuality::Stereo => false,
        }
    }

    pub(crate) fn atmos_fallback_allowed(self) -> bool {
        // Auto without an immersive route still accepts unsolicited Atmos as a
        // fallback ranked below lossless, but an endpoint with no local Dolby
        // decoder cannot play it; Stereo skips Atmos entirely.
        match self.quality {
            WindowsQuality::Auto => self.decoders || self.immersive,
            WindowsQuality::Atmos => true,
            WindowsQuality::Stereo => false,
        }
    }

    fn automatic(self) -> bool {
        matches!(self.quality, WindowsQuality::Auto)
    }

    pub(crate) fn upgrade_mode(self) -> UpgradeMode {
        UpgradeMode::Windows {
            prefer_atmos: self.prefer_atmos(),
            allow_atmos_fallback: self.atmos_fallback_allowed(),
            automatic: self.automatic(),
        }
    }

    fn key(self) -> (bool, bool, bool) {
        (self.prefer_atmos(), self.atmos_fallback_allowed(), self.automatic())
    }

    pub(crate) fn find_policy(self, atmos: bool) -> hires::FindPolicy {
        windows_find_policy(atmos, self.atmos_fallback_allowed())
    }
}

/// Whether the current stream could be improved for this Windows preference.
/// Lossless under a lossless preference and Atmos under an Atmos preference are
/// already settled, so route changes there must not start another lookup.
#[cfg(any(windows, test))]
fn windows_should_lookup(info: Option<&hires::Info>, prefer_atmos: bool) -> bool {
    match info {
        Some(info) => {
            if prefer_atmos {
                !info.atmos
            } else {
                info.atmos || !info.lossless()
            }
        }
        None => true,
    }
}

#[cfg(any(windows, test))]
fn windows_find_policy(atmos: bool, fallback_allowed: bool) -> hires::FindPolicy {
    hires::FindPolicy { lossless_first: !atmos, skip_atmos: !fallback_allowed }
}

#[cfg(any(windows, test))]
type WindowsPolicyKey = (bool, bool, bool);

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowsApplied {
    generation: u64,
    video_id: String,
    policy: WindowsPolicyKey,
    revision: u64,
    /// The lookup for this policy was cancelled by a temporary route/policy
    /// change; returning to the same policy is owed one re-evaluation.
    retry: bool,
    /// How many prepared handoffs for this policy the engine has rejected
    /// without a publish in between. The first arms the retry a transient
    /// route flip needs; a persistent one (an output that will not open)
    /// must not re-arm every re-evaluation. A committed publish clears it,
    /// and a forced observation starts a fresh record.
    rejections: u8,
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct WindowsState {
    quality: std::sync::atomic::AtomicU8,
    /// Last (generation, video id, effective policy key) evaluated for playback.
    applied: std::sync::Mutex<Option<WindowsApplied>>,
}

#[cfg(any(windows, test))]
impl WindowsState {
    /// Record the playback start and invalidate queued lookups for a following
    /// song. The generation check shares the applied record's lock so a stale
    /// callback cannot bump the revision or replace the newer play's policy.
    fn note_playback(
        &self,
        wanted_gen: &std::sync::atomic::AtomicU64,
        revision: &std::sync::atomic::AtomicU64,
        generation: u64,
        video_id: &str,
        policy: WindowsPolicyKey,
        follow: bool,
    ) -> bool {
        let mut applied = self.applied.lock().unwrap();
        if wanted_gen.load(Ordering::Acquire) != generation {
            return false;
        }
        let revision = if follow { revision.fetch_add(1, Ordering::AcqRel) + 1 } else { revision.load(Ordering::Acquire) };
        *applied = Some(WindowsApplied { generation, video_id: video_id.to_owned(), policy, revision, retry: false, rejections: 0 });
        true
    }

    /// True once per new generation/video/effective policy, once more for a
    /// policy whose lookup was cancelled while returning to it, and whenever a
    /// committed upgrade needs the final policy re-evaluated (`force`). Repeated
    /// reports for the policy already evaluated do not start another lookup.
    fn observe(
        &self,
        wanted_gen: &std::sync::atomic::AtomicU64,
        revision: &std::sync::atomic::AtomicU64,
        generation: u64,
        video_id: &str,
        policy: WindowsPolicyKey,
        force: bool,
    ) -> Option<u64> {
        let mut applied = self.applied.lock().unwrap();
        if wanted_gen.load(Ordering::Acquire) != generation {
            return None;
        }
        let same = applied.as_ref().is_some_and(|a| a.generation == generation && a.video_id == video_id && a.policy == policy);
        let retry = applied.as_ref().is_some_and(|a| a.retry);
        if !force && same && !retry {
            return None;
        }
        // The rejections carry over the retry's own re-evaluation — the count is
        // what bounds the loop a stubborn output would otherwise drive — and a
        // forced evaluation or a different policy starts from a clean slate.
        let rejections = if force || !same { 0 } else { applied.as_ref().map_or(0, |a| a.rejections) };
        let revision = revision.fetch_add(1, Ordering::AcqRel) + 1;
        *applied = Some(WindowsApplied { generation, video_id: video_id.to_owned(), policy, revision, retry: false, rejections });
        Some(revision)
    }

    /// Remember that a lookup was aborted by a temporary route/policy change.
    /// The applied policy is retryable when it is either the policy that was
    /// cancelled or the policy now in effect. A newer applied evaluation owns
    /// its own lookup and an explicit song choice clears the retry separately.
    fn mark_cancelled(
        &self,
        wanted_gen: &std::sync::atomic::AtomicU64,
        generation: u64,
        video_id: &str,
        lookup_policy: WindowsPolicyKey,
        current_policy: WindowsPolicyKey,
        lookup_revision: u64,
    ) -> bool {
        let mut applied = self.applied.lock().unwrap();
        if wanted_gen.load(Ordering::Acquire) != generation {
            return false;
        }
        let Some(applied) = applied.as_mut() else { return false };
        if applied.generation != generation
            || applied.video_id != video_id
            || applied.revision > lookup_revision
            || (applied.policy != lookup_policy && applied.policy != current_policy)
        {
            return false;
        }
        applied.retry = true;
        true
    }

    /// A revision-keyed lookup (a following song's choice) was cancelled by a
    /// newer revision before it started; let its applied policy retry once.
    fn mark_cancelled_applied(
        &self,
        wanted_gen: &std::sync::atomic::AtomicU64,
        generation: u64,
        video_id: &str,
        lookup_revision: u64,
    ) -> bool {
        let mut applied = self.applied.lock().unwrap();
        if wanted_gen.load(Ordering::Acquire) != generation {
            return false;
        }
        let Some(applied) = applied.as_mut() else { return false };
        if applied.generation != generation || applied.video_id != video_id || applied.revision > lookup_revision {
            return false;
        }
        applied.retry = true;
        true
    }

    /// The engine refused a prepared handoff — most tellingly an output that
    /// would not open. The first refusal for an applied policy arms the one
    /// settled re-evaluation a transient route flip needs; further ones must
    /// not re-arm it, or the UI's retry re-arm would drive an endless reopen
    /// loop on a stubborn output. The counter clears when an upgrade
    /// publishes, on a forced observation, and with a new policy.
    fn mark_engine_rejected(
        &self,
        wanted_gen: &std::sync::atomic::AtomicU64,
        generation: u64,
        video_id: &str,
        lookup_policy: WindowsPolicyKey,
        current_policy: WindowsPolicyKey,
        lookup_revision: u64,
    ) -> bool {
        let mut applied = self.applied.lock().unwrap();
        if wanted_gen.load(Ordering::Acquire) != generation {
            return false;
        }
        let Some(applied) = applied.as_mut() else { return false };
        if applied.generation != generation
            || applied.video_id != video_id
            || applied.revision > lookup_revision
            || (applied.policy != lookup_policy && applied.policy != current_policy)
        {
            return false;
        }
        applied.rejections = applied.rejections.saturating_add(1);
        // An outstanding retry — this refusal's own or a policy change's — is
        // observe's to consume; a later refusal counts, but neither re-arms
        // nor clears it.
        applied.retry = applied.retry || applied.rejections <= 1;
        true
    }

    /// A handoff was committed and published: the engine and its output are
    /// demonstrably accepting them, so any earlier refusal was transient and
    /// the count starts fresh.
    fn clear_rejections(&self, generation: u64, video_id: &str) {
        let mut applied = self.applied.lock().unwrap();
        if let Some(applied) = applied.as_mut().filter(|a| a.generation == generation && a.video_id == video_id) {
            applied.rejections = 0;
        }
    }

    fn note_revision(&self, revision: u64) {
        let mut applied = self.applied.lock().unwrap();
        if let Some(applied) = applied.as_mut() {
            applied.revision = revision;
            applied.retry = false;
        }
    }

    fn retry_pending(&self, generation: u64) -> bool {
        self.applied.lock().unwrap().as_ref().is_some_and(|applied| applied.generation == generation && applied.retry)
    }

    fn clear_retry_for(&self, video_id: &str) {
        let mut applied = self.applied.lock().unwrap();
        if let Some(applied) = applied.as_mut().filter(|applied| applied.video_id == video_id) {
            applied.retry = false;
        }
    }

    fn policy_matches(&self, generation: u64, video_id: &str, policy: WindowsPolicyKey) -> bool {
        self.applied.lock().unwrap().as_ref().is_some_and(|applied| {
            applied.generation == generation && applied.video_id == video_id && applied.policy == policy && !applied.retry
        })
    }
}

#[cfg(any(windows, test))]
fn windows_policy_key(mode: UpgradeMode) -> Option<WindowsPolicyKey> {
    match mode {
        UpgradeMode::Windows { prefer_atmos, allow_atmos_fallback, automatic } => Some((prefer_atmos, allow_atmos_fallback, automatic)),
        _ => None,
    }
}

#[cfg(any(windows, test))]
fn windows_policy_or_revision_changed(mode: UpgradeMode, policy: WindowsPolicy, revision: u64, current_revision: u64) -> bool {
    let Some(mode_policy) = windows_policy_key(mode) else { return false };
    policy.key() != mode_policy || revision != current_revision
}

/// How long the prepared upgrade waits for the audio engine to say it committed.
/// Past it the command is left to see a dropped acknowledgement and stand down.
const UPGRADE_ACCEPT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

fn finish_upgrade_wait(rx: &mut tokio::sync::oneshot::Receiver<Option<u64>>) -> Option<u64> {
    // Close first: a send that won the race remains readable, and a later
    // one must fail before we cancel the prepared decoder.
    rx.close();
    rx.try_recv().ok().flatten()
}

/// The playlists made lately, and when.
type NewPlaylists = std::sync::Mutex<Vec<(String, std::time::Instant)>>;
/// How long a playlist counts as just made: its loads are tried again until then.
const NEW_PLAYLIST_FOR: std::time::Duration = std::time::Duration::from_secs(10);

fn note_new_playlist(made: &NewPlaylists, id: &str) {
    let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
    made.retain(|(_, at)| at.elapsed() < NEW_PLAYLIST_FOR);
    made.push((id.to_owned(), std::time::Instant::now()));
}

/// A playlist made a moment ago reads as missing now and then for a few seconds:
/// YouTube's servers learn of it one by one, and one that has it can be followed by one
/// that doesn't yet (#641). While it's new, a load answered that way asks again, `wait`
/// apart; other errors fail at once.
async fn load_new_playlist<T, F: std::future::Future<Output = anyhow::Result<T>>>(made: &NewPlaylists, id: &str, wait: std::time::Duration, clock: impl Fn() -> std::time::Instant, mut load: impl FnMut() -> F) -> anyhow::Result<T> {
    loop {
        match load().await {
            Err(e) if e.downcast_ref::<ytm::NoPlaylist>().is_some() && made.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(m, at)| m == id && clock().saturating_duration_since(*at) < NEW_PLAYLIST_FOR) => {
                log::debug!("new playlist {id} not there yet: {e:#}");
                tokio::time::sleep(wait).await;
            }
            r => return r,
        }
    }
}

#[derive(Clone)]
pub struct Backend {
    rt: Arc<Runtime>,
    api: Arc<ytmapi::Api>,
    tx: Sender<Resp>,
    audio: AudioHandle,
    wake: Arc<dyn Fn() + Send + Sync>,
    data_dir: PathBuf,
    lyrics: Arc<lyrics::Client>,
    translate: Arc<crate::translate::Client>,
    /// The upcoming track, resolved and downloading ahead of time.
    prefetched: PrefetchSlot,
    /// A track staged into the audio engine for gapless handoff.
    staged: StagedSlot,
    /// The stream most recently started, kept so a replay of a fully downloaded song
    /// (repeat one, restart) doesn't download it again.
    current: StreamSlot,
    jsc: Arc<jsc::Solver>,
    /// Whether the signed-in account has Premium; checked once per sign-in. A failed
    /// check is retried no sooner than `PREMIUM_RETRY` later.
    premium: Arc<tokio::sync::Mutex<Result<bool, Option<std::time::Instant>>>>,
    /// High quality: with Premium, every song goes through the signed-in web player
    /// for its 256 kbps stream instead of the anonymous 128 kbps one.
    hq: Arc<std::sync::atomic::AtomicBool>,
    /// Settings › Storage › Keep played songs on disk: the size kept to, in bytes; 0 when off.
    audio_cache: Arc<std::sync::atomic::AtomicU64>,
    /// Songs written to it this session, to trim it every so often.
    audio_cache_writes: Arc<std::sync::atomic::AtomicUsize>,
    /// The backup stream is on: a bot-check refusal offers Safari's HLS (Settings › Network).
    backup_stream: Arc<std::sync::atomic::AtomicBool>,
    backup_stream_revision: Arc<std::sync::atomic::AtomicU64>,
    /// Explicit songs are hidden: a music video's song version has to be clean.
    clean: Arc<std::sync::atomic::AtomicBool>,
    /// The visionOS player's file URLs were refused past 1 MiB this session (YouTube
    /// wants a PO token for them on this network): songs play from its HLS segments.
    visionos_hls: Arc<std::sync::atomic::AtomicBool>,
    /// The listener's hi-res addons, in the order their links were given.
    hires: Arc<std::sync::RwLock<Vec<Arc<hires::Client>>>>,
    /// Which upgrade attempts hold the "Upgrading quality" indicator: aggregate, so
    /// an overlapping attempt (a manual ask during the automatic one) ending can't
    /// clear the one still preparing.
    upgrading: Arc<std::sync::Mutex<UpgradeProgress>>,
    /// The last upgrade published for its generation, by the engine's commit order:
    /// a publication older than it is refused, so a task acknowledged late cannot
    /// overwrite a later commit (an Atmos answer losing to a lossless choice that
    /// already replaced it).
    published: Arc<std::sync::Mutex<Option<(u64, u64)>>>,
    /// Upgrades that may still take over the playing stream: (generation, conflicts
    /// with a stereo Lossless shortcut). A marker is placed before the engine command
    /// is sent and cleared only once the engine rejects it or the commit publishes.
    pending_commit: Arc<std::sync::Mutex<PendingCommits>>,
    /// Wakes a Lossless choice waiting for a conflicting pending upgrade to settle.
    pending_changed: Arc<tokio::sync::Notify>,
    /// Music providers, ported from Mochy-Music: JioSaavn's AAC.
    jiosaavn: Arc<providers::JioSaavn>,
    /// The sources before YouTube, in the order Settings › Music sources lists them,
    /// with each one's switch: the first one that has the song plays its copy.
    sources: Arc<std::sync::RwLock<Vec<(MusicSource, bool)>>>,
    /// Ask the addons for Dolby Atmos renditions when they offer one.
    atmos: Arc<std::sync::atomic::AtomicBool>,
    /// Windows route-aware source preference.
    #[cfg(windows)]
    windows: Arc<WindowsState>,
    song_quality: Arc<std::sync::Mutex<SongQuality>>,
    /// Play YouTube first and upgrade to hi-res in the background (see
    /// `set_disable_direct_stream`): the addons are still asked, but only once the
    /// song is already playing, and their copy takes over in place when one answers.
    disable_direct: Arc<std::sync::atomic::AtomicBool>,
    /// Songs the listener sent back to YouTube audio: no addon copy until they leave.
    reverted: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// Song versions of music videos looked up this session (`None`: there's none), by
    /// video and whether the account has Premium (which gets YouTube's own pairs). One
    /// cell each, so a prefetch and the play of the same video share a lookup.
    songs: Arc<std::sync::Mutex<std::collections::HashMap<String, SongCell>>>,
    /// Albums and playlists being downloaded.
    batch: Arc<std::sync::Mutex<DownloadQueue>>,
    new_playlists: Arc<NewPlaylists>,
    /// Spotify's web-player client for canvas lookups, kept for the sign-in it was built
    /// with: its tokens and query hashes cost several round trips.
    canvas_spotify: Arc<tokio::sync::Mutex<Option<(String, Arc<crate::transfer::spotify::Client>)>>>,
    /// Canvas answers per song (`None`: Spotify has none, or nobody's signed in),
    /// shedding the oldest when full rather than everything at once.
    canvas_cache: Arc<tokio::sync::Mutex<CanvasCache>>,
}

/// Spotify canvas answers by song, remembering arrival order so a full cache sheds its
/// oldest entries (a clear-all refetched the whole recent room's worth at once).
#[derive(Default)]
struct CanvasCache {
    answers: std::collections::HashMap<String, (Option<String>, std::time::Instant)>,
    order: std::collections::VecDeque<String>,
}

const CANVAS_CACHE: usize = 128;

impl CanvasCache {
    fn get(&self, key: &str) -> Option<&Option<String>> {
        self.answers.get(key).filter(|(url, at)| url.is_some() || at.elapsed() < std::time::Duration::from_secs(120)).map(|(url, _)| url)
    }

    fn insert(&mut self, key: &str, answer: Option<String>) {
        if !self.answers.contains_key(key) {
            self.order.push_back(key.to_owned());
            while self.order.len() > CANVAS_CACHE {
                if let Some(oldest) = self.order.pop_front() {
                    self.answers.remove(&oldest);
                }
            }
        }
        self.answers.insert(key.to_owned(), (answer, std::time::Instant::now()));
    }
}

impl Backend {
    pub fn new(
        storage: PathBuf,
        tx: Sender<Resp>,
        audio: AudioHandle,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> anyhow::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("net")
            .enable_all()
            .build()?;
        std::fs::create_dir_all(&storage)?;
        let data_dir = storage;
        let http = crate::proxy::http();
        let lyrics = Arc::new(lyrics::Client::new(http.clone(), &data_dir));
        let translate = Arc::new(crate::translate::Client::new(http, &data_dir));
        let jsc = Arc::new(jsc::Solver::new(&data_dir));
        let api = Arc::new(ytmapi::Api::new(&data_dir));
        if crate::proxy::needs_relay()
            && let Err(e) = rt.block_on(crate::proxy::start_relay())
        {
            log::warn!("proxy relay: {e:#}");
        }
        let backend = Self { rt: Arc::new(rt), api, tx, audio, wake, prefetched: Default::default(), staged: Default::default(), current: Default::default(), data_dir, lyrics, translate, jsc, premium: Arc::new(tokio::sync::Mutex::new(Err(None))), hq: Default::default(), backup_stream: Default::default(), backup_stream_revision: Default::default(), clean: Default::default(), visionos_hls: Default::default(), hires: Default::default(), upgrading: Default::default(), published: Default::default(), pending_commit: Default::default(), pending_changed: Arc::new(tokio::sync::Notify::new()), jiosaavn: Arc::new(providers::JioSaavn::new()), sources: Arc::new(std::sync::RwLock::new(DEFAULT_SOURCES.to_vec())), atmos: Default::default(), #[cfg(windows)] windows: Default::default(), song_quality: Default::default(), disable_direct: Default::default(), reverted: Default::default(), songs: Default::default(), batch: Default::default(), new_playlists: Default::default(), canvas_spotify: Default::default(), canvas_cache: Default::default(), audio_cache: Default::default(), audio_cache_writes: Default::default() };
        backend.keep_signed_in();
        Ok(backend)
    }

    /// Refresh the session's cookies every few minutes, as an open YouTube tab does:
    /// Google signs out a copy that stops taking new ones.
    fn keep_signed_in(&self) {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);
        let this = self.clone();
        self.rt.spawn(async move {
            loop {
                if this.api.account().is_some() {
                    this.api.ensure_visitor().await;
                    match this.api.rotate().await {
                        Ok(()) => log::debug!("session cookies refreshed"),
                        Err(e) if e.is::<webmusic::Revoked>() => this.check_session().await,
                        Err(e) => log::info!("refreshing session cookies failed: {e:#}"),
                    }
                }
                tokio::time::sleep(EVERY).await;
            }
        });
    }

    /// Something suggested Google signed the session out. When YouTube confirms it no
    /// longer knows the session, sign out here too and say so, rather than every
    /// signed-in page failing on its own.
    async fn check_session(&self) {
        // Several requests answered at once ask together; one check is enough.
        static CHECKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one = CHECKING.lock().await;
        let Some(first) = self.api.account() else {
            return;
        };
        // Signing out deletes the session, so only once youtube.com shows it signed out
        // twice, a minute apart (each after a rotation, which can bring it back). One
        // signed-out answer can be a hiccup (throttling, a consent or "unusual traffic"
        // page), and a refused rotation alone isn't proof either: the clients whose
        // sessions last never sign out on their own.
        for attempt in 0..2 {
            if !self.api.account().is_some_and(|a| a.same_login(&first)) {
                return;
            }
            if let Err(e) = self.api.rotate().await {
                log::info!("rotating cookies while checking the session: {e:#}");
            }
            let Some(account) = self.api.account().filter(|a| a.same_login(&first)) else { return };
            match self.api.session_from_cookie(&account.cookie).await {
                Ok(_) => return,
                Err(e) if e.is::<ytmapi::NotSignedIn>() => {
                    log::warn!("signed-in session looks signed out ({}): {e:#}", if attempt == 0 { "checking again in a minute" } else { "twice" });
                    if attempt == 0 {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    }
                }
                // Offline, throttled or similar: nothing learned.
                Err(e) => {
                    log::info!("couldn't check the session: {e:#}");
                    return;
                }
            }
        }
        // The user may have signed out and pasted new cookies while this check was sleeping:
        // only this sign-in is signed out, checked under the session's lock.
        if !self.api.sign_out_of(&first) {
            return;
        }
        log::warn!("signed-in session no longer valid");
        // Said at once: the cleanup can take seconds, and a sign-in may land meanwhile.
        let _ = self.tx.send(Resp::LoggedIn(false));
        let _ = self.tx.send(Resp::Error("Your YouTube sign-in expired. Sign in again to get your library back".into()));
        self.wake();
        self.forget_signed_in().await;
    }

    /// Act as another of the account's channels. Not while likes of a selection or a
    /// transfer are running: they'd go on as the new channel.
    async fn switch_channel(&self, page_id: Option<String>, epoch: u64) -> anyhow::Result<u64> {
        let _likes = LIKES.try_lock().map_err(|_| anyhow::anyhow!(tr!("backend-channel-wait-likes")))?;
        // A Premium check running now is for the old channel: let it finish, then forget it.
        let mut premium = self.premium.lock().await;
        let epoch = self.api.switch_channel(page_id, epoch)?;
        *premium = Err(None);
        drop(premium);
        self.warm_signed_in();
        log::info!("switched channel");
        Ok(epoch)
    }

    async fn forget_session(&self) {
        self.api.sign_out();
        self.forget_signed_in().await;
    }

    /// After a sign-out: the Premium check, and the sign-in window's copy of the session.
    async fn forget_signed_in(&self) {
        *self.premium.lock().await = Err(None);
        let profile = self.login_profile();
        let _ = tokio::task::spawn_blocking(move || crate::login::forget(&profile)).await;
    }

    /// Spotify's web-player client for canvas lookups, rebuilt when the sign-in changed.
    async fn canvas_client(&self) -> anyhow::Result<Arc<crate::transfer::spotify::Client>> {
        let sp_dc = crate::transfer::vault_cookie(&self.data_dir).context("not signed in to Spotify")?;
        let mut held = self.canvas_spotify.lock().await;
        if let Some((cookie, client)) = held.as_ref()
            && *cookie == sp_dc
        {
            return Ok(client.clone());
        }
        let client = Arc::new(crate::transfer::spotify::Client::connect(Some(&sp_dc), &self.data_dir).await?);
        *held = Some((sp_dc, client.clone()));
        Ok(client)
    }

    /// The playing song's canvas (Spotify's own looping cover video), the way the web
    /// player looks it up: search the song, take the best match, ask for its clip.
    /// Answered once per song; asked again only after the cache is dropped. A miss
    /// is an answer the cache may hold; a failed attempt is not — the sleeve, the
    /// lyrics backdrop and Discord share this cache, and one consumer's broken
    /// sign-in or flaky search must not tell the others the song has no canvas.
    /// The Err goes to the caller to tell apart from a miss.
    pub(crate) async fn spotify_canvas(&self, key: &str, title: &str, artist: &str, duration_ms: Option<u64>) -> anyhow::Result<Option<String>> {
        // Player and Discord may ask about the same song on the same frame.
        let mut cache = self.canvas_cache.lock().await;
        if let Some(hit) = cache.get(key) {
            return Ok(hit.clone());
        }
        match self.spotify_canvas_inner(title, artist, duration_ms).await {
            Ok(hit) => {
                cache.insert(key, hit.clone());
                Ok(hit)
            }
            Err(e) => {
                log::info!("canvas: {e:#}");
                Err(e)
            }
        }
    }

    async fn spotify_canvas_inner(&self, title: &str, artist: &str, duration_ms: Option<u64>) -> anyhow::Result<Option<String>> {
        let client = self.canvas_client().await?;
        let hits = client.search_tracks(&format!("{title} {artist}")).await?;
        let query = crate::providers::Query {
            title,
            artists: artist.split(',').map(str::trim).filter(|a| !a.is_empty()).map(str::to_owned).collect(),
            duration_ms,
        };
        let candidates = hits
            .into_iter()
            .map(|h| crate::providers::Catalog {
                id: h.id,
                artist: h.track.artist_line(),
                title: h.track.name,
                album: None,
                duration_ms: h.track.duration.map(|s| s as u64 * 1000),
            })
            .collect();
        // No match at all is a miss — an answer — not a failure
        let Some(best) = crate::providers::ranked(&query, candidates).into_iter().next() else {
            return Ok(None);
        };
        Ok(client.canvas(&best.id).await?)
    }

    pub fn api(&self) -> Arc<ytmapi::Api> {
        self.api.clone()
    }

    /// The shared client (see `proxy::http`).
    pub fn http(&self) -> reqwest::Client {
        crate::proxy::http()
    }

    pub fn spawn<F: Future<Output = ()> + Send + 'static>(&self, f: F) {
        self.rt.spawn(f);
    }

    /// Like `spawn`, but hands the task's handle back, so it can be aborted later
    /// (Discord's idle close, a party leaving).
    pub fn spawn_handle<F: Future<Output = ()> + Send + 'static>(&self, f: F) -> tokio::task::JoinHandle<()> {
        self.rt.spawn(f)
    }

    pub fn wake(&self) {
        (self.wake)()
    }

    pub fn wake_arc(&self) -> Arc<dyn Fn() + Send + Sync> {
        Arc::clone(&self.wake)
    }

    pub fn request(&self, req: Req) {
        self.send(req, None, None);
    }

    /// A request a page waits for: should it fail, the answer says it was for `load`.
    pub fn request_load(&self, req: Req, load: u64) {
        self.send(req, None, Some(load));
    }

    pub fn request_scoped(&self, req: Req, scope: Option<Option<String>>) {
        self.send(req, scope, None);
    }

    fn send(&self, req: Req, scope: Option<Option<String>>, load: Option<u64>) {
        let (what, quiet) = (req.name(), req.quiet());
        let play_gen = match &req {
            Req::Play { generation, .. } => Some(*generation),
            _ => None,
        };
        let collection = match &req {
            Req::Album { id, load } | Req::Playlist { id, load, .. } => Some((id.clone(), *load)),
            _ => None,
        };
        // A collection asked to play or queue: a failed ask ends its intent too (a
        // pending one would answer a later ask for the same collection instead).
        let collection_ask = match &req {
            Req::PlayCollection { ask, .. } => Some(*ask),
            _ => None,
        };
        // A subscribe always answers as `Resp::Subscribed`, which lets the next one go.
        let subscribe = match &req {
            Req::Subscribe { channel_id, on } => Some((channel_id.clone(), *on)),
            _ => None,
        };
        // A search's next page always answers as `Resp::SearchMore`, so its list stops waiting.
        let search_more = match &req {
            Req::SearchMore { query, scope, section, token } => Some((query.clone(), *scope, *section, token.clone())),
            _ => None,
        };
        let this = self.clone();
        let t0 = std::time::Instant::now();
        let epoch = self.api.epoch();
        // The sign-in and channel asking now, for edits that may wait on a playlist lock:
        // they must run as this one, not as whatever channel is picked later.
        let account = self.api.account();
        if scope.as_ref().is_some_and(|s| *s != self.listening_scope()) {
            return;
        }
        let library_order = ytm::library_request_order();
        let task = self.rt.spawn(ytm::REQUEST_EPOCH.scope(epoch, ytm::REQUEST_ORDER.scope(library_order, async move {
            let r = this.handle(req, account, epoch).await;
            log::debug!("{what}: done in {:?}", t0.elapsed());
            r
        })));
        let this = self.clone();
        self.rt.spawn(async move {
            // A panic in a handler (or a library it calls) fails just this request,
            // reported like any other error.
            let resp = match task.await {
                Ok(resp) => resp,
                Err(e) if e.is_panic() => {
                    log::error!("{what}: request panicked");
                    match (play_gen, subscribe) {
                        (Some(generation), _) => Some(Resp::PlayError { generation, msg: tr!("backend-unexpected-reply").into(), offer_backup_at: None, without_premium: false }),
                        (_, Some((channel_id, on))) => Some(Resp::Subscribed { channel_id, on, ok: false }),
                        _ => (!quiet).then(|| Resp::Error(format!("{what} failed: YouTube didn't respond properly"))),
                    }
                }
                Err(_) => None,
            };
            // An album or playlist load that failed ends too, so its page stops waiting.
            if let Some((id, load)) = collection
                && !matches!(resp, Some(Resp::Collection { .. } | Resp::CollectionMore { .. }))
            {
                let _ = this.tx.send(Resp::ended(id, load));
            }
            let resp = match (load, resp) {
                (Some(load), Some(failed @ Resp::Error(_))) => Some(Resp::LoadFailed { load, failed: Box::new(failed) }),
                (_, resp) => resp,
            };
            // A play or queue collection ask that failed (or was dropped) ends its
            // intent too, so only the ask whose answer came keeps one.
            if let Some(ask) = collection_ask
                && !matches!(resp, Some(Resp::PlayQueue { .. }))
            {
                let _ = this.tx.send(Resp::PlayAskFailed { ask });
            }
            // Asked as another sign-in or channel than the one now used: it isn't this one's.
            let resp = resp.filter(|r| {
                let stale = this.api.epoch() != epoch && r.is_account_scoped();
                if stale {
                    log::debug!("{what}: answer for the previous account or channel dropped");
                }
                !stale
            });
            // One that failed (or was dropped as the previous account's) ends that list
            // where it is, rather than asking again while its end is in view; refreshing the
            // search starts it over.
            if let Some((query, scope, section, token)) = search_more
                && !matches!(resp, Some(Resp::SearchMore { .. }))
            {
                let _ = this.tx.send(Resp::SearchMore { query, scope, section, token, tracks: Vec::new(), continuation: None });
            }
            if let Some(resp) = resp {
                let resp = match scope {
                    Some(scope) => Resp::ForListening(scope, Box::new(resp)),
                    None => resp,
                };
                let _ = this.tx.send(resp);
                this.wake();
            }
            if this.api.take_signed_out() {
                this.check_session().await;
            }
        });
    }

    /// The name of what's asked to play, and its songs.
    async fn tracks_of(&self, target: &Target, me: bool) -> anyhow::Result<(String, Vec<Track>)> {
        let api = &*self.api;
        Ok(match target {
            Target::Album(id) => ytm::album(api, id).await.map(|c| (c.title, c.tracks))?,
            Target::Playlist(id) => ytm::playlist(api, id, me, None).await.map(|c| (c.title, c.tracks))?,
            Target::Artist(id) => ytm::artist(api, id, false).await.map(|a| (a.name, a.top))?,
            Target::Song(t) => (t.title.clone(), vec![t.clone()]),
        })
    }

    async fn follow(&self, link: &Link, to: LinkUse, me: bool) -> anyhow::Result<Option<LinkTo>> {
        let api = &*self.api;
        match link {
            Link::Song { id, list, .. } => {
                if let Some(list) = list.as_ref().filter(|_| to == LinkUse::Open) {
                    let target = match crate::link::playlist(list) {
                        Link::Resolve(url) => ytm::resolve(api, &url).await.ok().flatten(),
                        Link::Page(target) => Some(target),
                        _ => None,
                    };
                    // A list that's gone or private, or without the song: the song alone.
                    if let Some(target) = target
                        && let Ok((_, tracks)) = self.tracks_of(&target, me).await
                        && let Some(i) = tracks.iter().position(|t| t.id == *id)
                    {
                        return Ok(Some(LinkTo::InList(target, tracks, i)));
                    }
                }
                Ok(ytm::song(api, id, me).await?.map(LinkTo::Song))
            }
            Link::Resolve(url) => Ok(ytm::resolve(api, url).await?.map(LinkTo::Page)),
            Link::Page(_) | Link::Jam(_, _) => Ok(None),
        }
    }

    /// A request answered before this returns (or given up on after a few seconds), its
    /// answer dropped: for the app closing, which can't wait for one.
    pub fn request_now(&self, req: Req) {
        let what = req.name();
        // In the runtime: a timeout made outside it panics.
        let account = self.api.account();
        let epoch = self.api.epoch();
        if self.rt.block_on(async { tokio::time::timeout(std::time::Duration::from_secs(3), self.handle(req, account, epoch)).await }).is_err() {
            log::warn!("{what}: no answer before closing");
        }
    }

    async fn handle(&self, req: Req, account: Option<Arc<webmusic::Session>>, epoch: u64) -> Option<Resp> {
        let api = &*self.api;
        // Personalised pages ask as the account when signed in, like music.youtube.com.
        let me = self.is_logged_in();
        let (what, quiet) = (req.name(), req.quiet());
        let res: anyhow::Result<Option<Resp>> = async {
            Ok(Some(match req {
                Req::Home(params, videos) => Resp::Home(ytm::home(api, params.as_deref(), me, videos).await?),
                Req::HomeMore(token, videos, generation) => Resp::HomeMore { generation, page: ytm::home_more(api, &token, me, videos).await? },
                Req::MoreQuickPicks(seed) => {
                    let tracks = ytm::radio(api, &seed, me, 0).await?;
                    Resp::QuickPicksMore { seed, tracks }
                }
                Req::Explore(preferred_artists) => self.explore(&preferred_artists, me).await?,
                Req::Mood(params) => Resp::Mood(ytm::mood(api, &params, me).await?),
                Req::Search { query, ask } => self.search(query, me, ask).await?,
                Req::SearchSignedOut { query, ask } => self.search(query, false, ask).await?,
                Req::SearchIn { query, scope, ask } => Resp::SearchIn(Self::search_in(ytm::search_in(api, &query, scope).await?, query, scope, ask)),
                Req::SearchMore { query, scope, section, token } => {
                    let page = ytm::search_more(api, &token, me).await?;
                    Resp::SearchMore { query, scope, section, token, tracks: page.tracks, continuation: page.continuation }
                }
                Req::Suggest { query, round } => {
                    let (terms, hits) = ytm::suggestions(api, &query, me).await?;
                    Resp::Suggest { query, round, terms: terms.into_iter().take(8).collect(), hits }
                }
                Req::ForgetSearch(token) => {
                    ytm::forget_search(api, &token).await?;
                    Resp::SearchForgotten
                }
                Req::Album { id, load } => Resp::Collection { load, c: ytm::album(api, &id).await?, more: false },
                Req::Playlist { id, load, stream: false } => {
                    let c = load_new_playlist(&self.new_playlists, &id, std::time::Duration::from_millis(500), std::time::Instant::now, || ytm::playlist(api, &id, me, None)).await?;
                    Resp::Collection { load, c, more: false }
                }
                Req::Playlist { id, load, stream: true } => self.stream_playlist(id, load, me).await?,
                Req::Artist(id) => Resp::Artist(ytm::artist(api, &id, me).await?),
                Req::ArtistShelf { browse_id, params, artist, title } => Resp::ArtistShelf { artist, title, cards: ytm::discography(api, &browse_id, &params).await? },
                Req::Library => self.library().await?,
                Req::History => Resp::History(ytm::history(api).await?),
                Req::SeedTaste => {
                    // A miss on the likes seeds the history alone; a miss on the history
                    // fails the request, so the next launch tries again.
                    let (history, liked) = tokio::join!(ytm::history(api), ytm::playlist(api, "LM", true, Some(50)));
                    Resp::SeedTaste { history: history?, liked: liked.map(|c| c.tracks).unwrap_or_default() }
                }
                Req::BecauseYouLike { seeds, taste } => {
                    let hide = taste.hide_explicit;
                    let taste = crate::recommend::Taste::from_parts(&taste);
                    // one row per seed; a seed that fails leaves its row out, not the lot
                    let rows = futures_util::future::join_all(seeds.iter().map(|seed| {
                        let taste = &taste;
                        async move {
                            let queue = ytm::radio(api, &seed.id, me, 25).await.ok()?;
                            let tracks = crate::recommend::pick(queue, taste, hide, 10, 2, &mut crate::recommend::Rng::new());
                            if tracks.is_empty() {
                                return None;
                            }
                            // the row's garnish: the playlists the seed's Related page
                            // lists (Mochy's rows carry up to three beside their songs)
                            let shelves = ytm::related(api, &seed.id, me).await.unwrap_or_default();
                            let playlists = related_playlists(&shelves, 3);
                            Some(crate::recommend::Row {
                                kind: crate::recommend::Kind::BecauseYouLike,
                                title: seed.title.clone(),
                                thumb: model::pick(&seed.thumbs, 544).map(str::to_owned),
                                tracks,
                                playlists,
                                endpoint: None,
                            })
                        }
                    }))
                    .await
                    .into_iter()
                    .flatten()
                    .collect();
                    Resp::RecoRows(rows)
                }
                Req::MoreLike { artists, taste } => {
                    let hide = taste.hide_explicit;
                    let taste = crate::recommend::Taste::from_parts(&taste);
                    let rows = futures_util::future::join_all(artists.iter().map(|(id, name)| {
                        let taste = &taste;
                        let (id, name) = (id.as_str(), name.as_str());
                        async move {
                            let page = ytm::artist(api, id, me).await.ok()?;
                            // the artist's radio, minus the artist themselves
                            let queue = ytm::radio_playlist(api, &format!("RDATAR{id}"), me, 40).await.ok()?;
                            let others: Vec<Track> = queue.into_iter().filter(|song| song.artists.iter().all(|a| a.id.as_deref() != Some(id) && !a.name.eq_ignore_ascii_case(name))).collect();
                            let tracks = crate::recommend::pick(others, taste, hide, 12, 1, &mut crate::recommend::Rng::new());
                            if tracks.is_empty() {
                                return None;
                            }
                            // the playlists their page lists ("Featured on", "Playlists by"):
                            // two, the way Mochy's artist rows carry them
                            let playlists = page.playlists.iter().take(2).cloned().collect();
                            Some(crate::recommend::Row {
                                kind: crate::recommend::Kind::MoreLike,
                                title: name.to_owned(),
                                thumb: model::pick(&page.banner, 120).map(str::to_owned),
                                tracks,
                                playlists,
                                endpoint: Some(crate::recommend::Endpoint::Artist(id.to_owned())),
                            })
                        }
                    }))
                    .await
                    .into_iter()
                    .flatten()
                    .collect();
                    Resp::RecoRows(rows)
                }
                Req::GenreRows { artists, taste } => self.genre_rows(&artists, &taste, me).await?,
                Req::NewFromArtists(ids) => match self.new_from_artists(&ids, me).await? {
                    Some(cards) => Resp::NewFromArtists(cards),
                    None => return Ok(None),
                },
                Req::DailyDiscover { seeds, taste } => {
                    // anything already heard isn't much of a discovery: the first unheard
                    // shuffled song off each seed's radio, else any of them
                    let heard: std::collections::HashSet<&str> = taste.heard.iter().map(String::as_str).collect();
                    let hidden = &taste.avoid_songs;
                    let hide = taste.hide_explicit;
                    let discoveries = futures_util::future::join_all(seeds.iter().map(|seed| {
                        let heard = &heard;
                        let hidden = hidden;
                        async move {
                            let queue = ytm::radio(api, &seed.id, me, 25).await.ok()?;
                            let candidates: Vec<&Track> = queue
                                .iter()
                                .filter(|t| t.id != seed.id && !hidden.contains(&t.id) && !(hide && t.explicit) && !t.has_video())
                                .collect();
                            let unseen = candidates.iter().filter(|t| !heard.contains(t.id.as_str())).cloned().collect::<Vec<_>>();
                            let pool = if unseen.is_empty() { candidates } else { unseen };
                            let found = crate::recommend::Rng::new().unit();
                            pool.get((found * pool.len() as f64) as usize).map(|t| Discovery {
                                seed: seed.clone(),
                                found: (*t).clone(),
                                // the pool's rest minus the pick, unseen-first order kept:
                                // it reads as more discoveries off the same seed
                                more: pool.iter().filter(|more| more.id != t.id).take(8).map(|more| (*more).clone()).collect(),
                            })
                        }
                    }))
                    .await
                    .into_iter()
                    .flatten()
                    .collect();
                    Resp::DailyDiscover(discoveries)
                }
                Req::AllTimeHits => {
                    let charts = ytm::charts(api).await?;
                    let hits: Vec<Card> = charts
                        .top
                        .iter()
                        .take(20)
                        .map(|t| Card {
                            title: t.title.clone(),
                            subtitle: t.artist_line(),
                            thumbs: t.thumbs.clone(),
                            target: Target::Song(t.clone()),
                            round: false,
                            links: t.artists.clone(),
                            album: None,
                        })
                        .collect();
                    Resp::AllTimeHits(hits)
                }
                Req::CommunityPlaylists(artists) => {
                    // playlists off their pages that aren't YouTube's own mixes and
                    // albums, or the seed artist's
                    let pages = futures_util::future::join_all(artists.iter().map(|(id, _)| async move { ytm::artist(api, id, me).await.ok() })).await;
                    let mut candidates: Vec<Card> = pages
                        .iter()
                        .flatten()
                        .flat_map(|p| p.playlists.clone())
                        .filter(|c| {
                            let author = c.subtitle.split('•').last().map(str::trim).unwrap_or_default();
                            let a = author.to_lowercase();
                            !a.is_empty()
                                && a != "youtube music"
                                && a != "youtube"
                                && a != "playlist"
                                && !authors_matches(&artists, author)
                        })
                        .filter(|c| {
                            !matches!(&c.target, Target::Playlist(id) if id.starts_with("RD") || id.starts_with("OLAK"))
                        })
                        .collect();
                    let mut seen = std::collections::HashSet::new();
                    candidates.retain(|c| seen.insert(c.title.clone()));
                    let mut rng = crate::recommend::Rng::new();
                    rng.shuffle(&mut candidates);
                    candidates.truncate(5);
                    Resp::CommunityPlaylists(candidates)
                }
                Req::ArtistVideos(artists) => {
                    // a few of each artist's videos and live performances, dealt out
                    // one artist at a time
                    let pages = futures_util::future::join_all(artists.iter().map(|(id, _)| async move { ytm::artist(api, id, me).await.ok() })).await;
                    let mut per_artist: Vec<(Vec<Card>, Vec<Card>)> = Vec::new();
                    for page in pages.iter().flatten() {
                        let mut live: Vec<Card> = Vec::new();
                        let mut videos: Vec<Card> = Vec::new();
                        // Only what plays as one: `page.videos` also holds song cards
                        // (a user channel's covers), which these rows aren't for.
                        let mut pool: Vec<Card> = page.videos.iter().filter(|c| matches!(&c.target, Target::Song(t) if t.has_video())).cloned().collect();
                        crate::recommend::Rng::new().shuffle(&mut pool);
                        for c in pool.into_iter().take(6) {
                            if c.title.to_lowercase().contains("live") {
                                live.push(c);
                            } else {
                                videos.push(c);
                            }
                        }
                        per_artist.push((live.into_iter().take(3).collect(), videos.into_iter().take(3).collect()));
                    }
                    let dealt = interleave(
                        per_artist.iter().map(|(l, _)| l.iter().cloned()).collect(),
                        12,
                    );
                    let live_ids: std::collections::HashSet<&str> = dealt.iter().filter_map(|c| match &c.target { Target::Song(t) => Some(t.id.as_str()), _ => None }).collect();
                    let videos = interleave(
                        per_artist.iter().map(|(_, v)| v.iter().filter(|c| !live_ids.contains(match &c.target { Target::Song(t) => t.id.as_str(), _ => "" })).cloned()).collect(),
                        12,
                    );
                    Resp::ArtistVideos { live: dealt, videos }
                }
                Req::Uploads => Resp::Uploads(ytm::uploads(api).await?),
                Req::Account => {
                    let (name, photo) = ytm::account(api).await?;
                    Resp::Account { name, photo }
                }
                Req::Channels => {
                    let epoch = api.epoch();
                    let list = ytm::channels(api).await?;
                    Resp::Channels(Channels { list, current: api.account().and_then(|a| a.channel().map(str::to_owned)), epoch })
                }
                Req::SwitchChannel { page_id, epoch } => match self.switch_channel(page_id.clone(), epoch).await {
                    Ok(epoch) => Resp::SwitchedChannel { page_id, epoch, error: None },
                    Err(e) => {
                        log::warn!("switching channel failed: {e:#}");
                        Resp::SwitchedChannel { page_id, epoch, error: Some(e.to_string()) }
                    }
                },
                Req::ServerQueue => match ytm::server_queue(api).await? {
                    Some(q) => Resp::ServerQueue(q),
                    None => return Ok(None),
                },
                Req::SongRating { video_id, round } => {
                    let rating = match tokio::time::timeout(std::time::Duration::from_secs(10), ytm::song_rating(api, &video_id)).await {
                        Ok(result) => result.map_err(|e| log::debug!("song rating of {video_id}: {e:#}")),
                        Err(_) => Err(()),
                    };
                    Resp::SongRating { video_id, round, rating }
                }
                Req::Upload(files) => self.upload(&files).await?,
                Req::Lyrics { track, edit } => {
                    let video_id = track.id.clone();
                    let (lyrics, custom) = self.lyrics_for(&track).await;
                    Resp::Lyrics { lyrics, video_id, custom, edit }
                }
                Req::ManualLyricsSearch { video_id, title, artist, album, duration, generation } => {
                    let results = self.lyrics.search_manual(&video_id, &title, &artist, album.as_deref(), duration).await.map_err(|e| {
                        log::warn!("manual lyrics search for {video_id}: {e:#}");
                        crate::tr!("dialog-lyrics-search-failed").to_owned()
                    });
                    Resp::ManualLyricsSearch { video_id, generation, results }
                }
                Req::SaveCustomLyrics { video_id, lyrics, edit } => {
                    let set = std::sync::Arc::new(LyricsSet { sources: vec![lyrics] });
                    let (store, id, keep) = (self.lyrics.clone(), video_id.clone(), set.clone());
                    let saved = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                        // Held to the end, so a reset or save after it waits its turn.
                        let mut edits = lyrics_edits();
                        if !newest_edit(&mut edits, &id, edit) {
                            return Ok(());
                        }
                        store.save_custom(&id, &keep)?;
                        store.invalidate_recent(&id);
                        Ok(())
                    })
                    .await
                    .unwrap_or_else(|e| Err(anyhow::Error::new(std::io::Error::other(e))));
                    match saved {
                        Ok(()) => Resp::CustomLyricsSaved { video_id, lyrics: set, edit },
                        Err(e) => {
                            log::warn!("couldn't save the custom lyrics of {video_id}: {e}");
                            Resp::CustomLyricsSaveFailed { video_id, edit }
                        }
                    }
                }
                Req::ClearCustomLyrics { track, edit } => {
                    let (store, id) = (self.lyrics.clone(), track.id.clone());
                    let cleared = tokio::task::spawn_blocking(move || {
                        let mut edits = lyrics_edits();
                        if !newest_edit(&mut edits, &id, edit) {
                            return Ok(false);
                        }
                        store.clear_custom(&id)?;
                        store.invalidate_recent(&id);
                        Ok(true)
                    })
                    .await
                    .unwrap_or_else(|e| Err(std::io::Error::other(e)));
                    match cleared {
                        // A newer save or reset came first: this one's answer is out of date.
                        Ok(false) => Resp::Lyrics { video_id: track.id, lyrics: Default::default(), custom: false, edit },
                        Err(e) => {
                            log::warn!("couldn't clear the custom lyrics of {}: {e}", track.id);
                            let _ = self.tx.send(Resp::Error(crate::tr!("toast-lyrics-reset-failed").to_owned()));
                            let (lyrics, custom) = self.lyrics_for(&track).await;
                            Resp::Lyrics { video_id: track.id, lyrics, custom, edit }
                        }
                        Ok(true) => {
                            let set = self.fetch_lyrics_fresh(&track).await;
                            Resp::Lyrics { video_id: track.id, lyrics: set, custom: false, edit }
                        }
                    }
                }
                Req::Comments { video_id } => {
                    let page = ytm::comments(api, &video_id, me).await.map(|p| p.unwrap_or_else(|| serde_json::json!({ "commentsOff": true })));
                    if let Err(e) = &page {
                        log::warn!("comments for {video_id}: {e:#}");
                    }
                    Resp::CommentsPage { token: format!("video:{video_id}"), page: page.ok() }
                }
                Req::CommentAction { endpoint, body, tag } => {
                    // As the account: only ever from a click (Comment, Reply, the thumb).
                    let page = api.call_signed_in(&endpoint, body).await;
                    if let Err(e) = &page {
                        log::warn!("comments {endpoint}: {e:#}");
                    }
                    Resp::CommentsPage { token: tag, page: page.ok() }
                }
                Req::CommentsPage { token } => {
                    let page = api.call("next", serde_json::json!({ "continuation": token }), me).await;
                    if let Err(e) = &page {
                        log::warn!("comments page: {e:#}");
                    }
                    Resp::CommentsPage { token, page: page.ok() }
                }
                Req::Segments { video_id } => {
                    let segments = crate::sponsorblock::segments(&self.http(), &video_id).await?;
                    Resp::Segments { video_id, segments }
                }
                Req::Heatmap { video_id } => {
                    let heatmap = crate::heatmap::fetch(&self.http(), &video_id).await.map_err(|e| format!("{e:#}"));
                    Resp::Heatmap { video_id, heatmap }
                }
                Req::LyricsExtras { video_id, source, lines, lang, target, translate, generation } => {
                    let key = format!("{video_id}_{source}");
                    let Some(extras) = self.translate.extras(&key, &lines, lang.as_deref(), &target, translate).await else { return Ok(None) };
                    Resp::LyricsExtras { video_id, source, target, extras, generation }
                }
                Req::Art { key, url } => {
                    // Kept for the answer: a page caching its colours needs to know
                    // which cover they came from.
                    let source = url.clone();
                    // A local song's cover is a file, not a fetch (see `local.rs`).
                    let art = if let Some(path) = url.as_deref().and_then(|url| url.strip_prefix(crate::local::COVER)).and_then(|name| crate::local::cover_in(&self.data_dir.join("local-covers"), name)) {
                        let bytes = tokio::task::spawn_blocking(move || std::fs::read(path)).await??;
                        Some(tokio::task::spawn_blocking(move || crate::art::process(&bytes)).await??)
                    } else {
                        let fetched = async {
                            let Some(url) = url else { return Ok(None) };
                            // The backdrop is a 64 px blur; fetch near that, not the 544 px art.
                            let url = model::sized(&url, 2 * crate::art::SIZE);
                            let bytes = self.http().get(&url).send().await?.error_for_status()?.bytes().await?;
                            anyhow::Ok(Some(tokio::task::spawn_blocking(move || crate::art::process(&bytes)).await??))
                        };
                        match fetched.await {
                            Ok(art) => Ok(art),
                            // Offline, or what came wasn't an image: a downloaded song still has
                            // its cover, in its file.
                            Err(e) => {
                                let id = key.clone();
                                async {
                                    let saved = tokio::task::spawn_blocking(move || crate::downloads::cover(&id)).await?.ok_or(e)?;
                                    anyhow::Ok(Some(tokio::task::spawn_blocking(move || crate::art::process(&saved)).await??))
                                }
                                .await
                            }
                        }
                        // Failed, it's answered all the same: without an answer the colours
                        // would stay the song before's.
                        .unwrap_or_else(|e| {
                            log::warn!("{what} failed: {e:#}");
                            None
                        })
                    };
                    Resp::Art { key, url: source, art }
                }
                Req::Canvas { track } => {
                    let url = crate::canvas::find(&self.http(), &self.data_dir, &track).await;
                    Resp::CanvasUrl { id: track.id, url }
                }
                Req::SpotifyCanvas { key, title, artist, duration_ms, lyrics } => {
                    // A failure is not a miss: the reply carries which it was, so the
                    // listener's side backs off briefly instead of holding the song
                    // absent for ten minutes while whatever broke heals
                    let (url, failed) = match self.spotify_canvas(&key, &title, &artist, duration_ms).await {
                        Ok(url) => (url, false),
                        Err(_) => (None, true),
                    };
                    if url.is_none() && !failed {
                        log::debug!("canvas: none for '{title}' by '{artist}'");
                    }
                    Resp::SpotifyCanvas { key, url, lyrics, failed }
                }
                Req::ArtistSignature { key, endpoint, name } => {
                    let signature = crate::artist_signature::lookup(&self.http(), &endpoint, &name).await;
                    log::info!("artist signature: {}", match &signature {
                        Some(s) => format!("found one for '{name}' ({}x{})", s.width, s.height),
                        None => format!("none for '{name}'"),
                    });
                    Resp::ArtistSignature { key, signature }
                }
                Req::Radio { seed, song_of, taste } => self.radio(seed, song_of, taste, false).await?,
                Req::Link { link, to } => {
                    let found = match self.follow(&link, to, me).await {
                        Ok(Some(to)) => Ok(to),
                        Ok(None) => Err(tr!("link-not-found").to_owned()),
                        Err(e) => {
                            log::warn!("Open link failed: {e:#}");
                            Err(format!("Open link failed: {e}"))
                        }
                    };
                    Resp::Link { link, to, found }
                }
                Req::AutoRadio { seed, song_of, taste } => self.radio(seed, song_of, taste, true).await?,
                Req::PlayCollection { target, ask } => {
                    let (title, tracks) = self.tracks_of(&target, me).await?;
                    Resp::PlayQueue { ask, target, title, tracks }
                }
                Req::Delete { track: t } => {
                    let id = t.id.clone();
                    let path = tokio::task::spawn_blocking(move || crate::downloads::delete(&id)).await??;
                    Resp::Deleted { id: t.id, title: t.title, path }
                }
                Req::Download { track: t, for_video } => {
                    let (path, _) = self.download(&t, for_video, false).await?;
                    Resp::Downloaded { title: t.title, path }
                }
                Req::DownloadMany { target, title, tracks, confirmed } => match self.queue_downloads(target, title, tracks, confirmed, me).await? {
                    Some(r) => r,
                    None => return Ok(None),
                },
                Req::ExportPlaylist { id, title, format } => {
                    let name = title.clone();
                    let picked = tokio::task::spawn_blocking(move || format.pick_path(&name)).await?;
                    if api.epoch() != epoch {
                        return Ok(None);
                    }
                    let Some(path) = picked? else {
                        return Ok(None);
                    };
                    // Fetch the whole list even when the page is still filling or hiding rows.
                    // Signed in as someone else meanwhile: neither this account's list nor
                    // its error, nor the toast once saved, belongs to the other one. The
                    // account rides `handle`, taken when the request was sent.
                    let playlist = crate::playlist_export::fetch(api, &id, account.as_deref(), me, epoch).await;
                    if api.epoch() != epoch {
                        return Ok(None);
                    }
                    let mut playlist = playlist?;
                    if playlist.title.is_empty() {
                        playlist.title = title;
                    }
                    let saved = tokio::task::spawn_blocking(move || {
                        format.save(&path, &playlist)?;
                        Ok::<_, anyhow::Error>((playlist.title, path))
                    }).await?;
                    if api.epoch() != epoch {
                        return Ok(None);
                    }
                    let (title, path) = saved?;
                    Resp::PlaylistExported { title, path }
                }
                Req::Play { video_id, generation, at, report, song_of, song, track } => match self.start_playback(&video_id, song_of.as_ref(), song, track.as_ref(), generation, at, report).await {
                    Ok(()) => return Ok(None),
                    Err(e) => {
                        log::warn!("play {video_id}: {e:#}");
                        // Only YouTube's "not available" answer, and only as the account that
                        // asked: a switch since then has its own Premium, if any.
                        let without_premium = gone(&e) && self.api.account().is_some() && self.not_premium_as_of(epoch);
                        Resp::PlayError { generation, msg: format!("{e:#}"), offer_backup_at: None, without_premium }
                    }
                },
                Req::Prefetch { video_id, song_of, track } => {
                    self.prefetch(video_id, song_of, track).await?;
                    return Ok(None);
                }
                Req::StageNext { video_id, after, generation, song_of, fallback_duration_ms, track } => {
                    self.stage_next(&video_id, after, generation, song_of.as_ref(), fallback_duration_ms, track.as_ref()).await?;
                    return Ok(None);
                }
                Req::GaplessStarted { track, generation } => {
                    if generation != self.audio.status.wanted_gen.load(Ordering::Acquire) { return Ok(None); }
                    self.gapless_started(track.id.clone(), generation);
                    if !crate::local::is_local(&track.id) {
                        self.upgrade_after_start(track.id.clone(), generation, track).await;
                    }
                    return Ok(None);
                }
                Req::VideoStream { video_id, max_height } => {
                    let found = async { innertube::video_stream(&self.http(), &video_id, &api.visitor_data(false).await?, max_height.into()).await }.await;
                    if let Err(e) = &found {
                        log::warn!("video of {video_id}: {e:#}");
                    }
                    Resp::VideoStream { video_id, max_height, stream: found.ok() }
                }
                Req::Like { video_id, like } => self.set_like(video_id, like).await,
                Req::Unlike(video_id) => self.set_like(video_id, false).await,
                Req::LikeMany { video_ids, like } => self.like_many(video_ids, like).await?,
                Req::CreatePlaylist { title, video_ids } => {
                    let id = match video_ids.as_slice() {
                        [] => ytm::create_playlist(api, &title, None).await?,
                        [one] => ytm::create_playlist(api, &title, Some(one)).await?,
                        many => ytm::create_playlist_with(api, &title, many).await?,
                    };
                    // Signed in as someone else while it was made: the playlist, its
                    // card and its page are the old account's, not this one's to show.
                    if api.epoch() != epoch {
                        return Ok(None);
                    }
                    note_new_playlist(&self.new_playlists, &id);
                    Resp::PlaylistCreated { id, title, songs: video_ids.len() }
                }
                Req::EditPlaylist { id, title, description, privacy, cover } => {
                    ytm::edit_playlist(api, &id, &title, &description, privacy.as_deref()).await?;
                    // The name and description are saved by now: a picture that fails says
                    // so after the playlist reloads with them, so "updated" doesn't hide it.
                    if let Some(cover) = cover {
                        let changed = async {
                            match cover {
                                CoverChange::Set(jpeg) => {
                                    let session = api.account().ok_or_else(|| anyhow::anyhow!("sign in to change the picture"))?;
                                    let blob = session.upload_playlist_cover(&self.http(), &id, jpeg).await?;
                                    ytm::set_playlist_cover(api, &id, &blob).await
                                }
                                CoverChange::Remove => ytm::remove_playlist_cover(api, &id).await,
                            }
                        };
                        if let Err(e) = changed.await {
                            log::warn!("playlist picture failed: {e:#}");
                            let _ = self.tx.send(Resp::PlaylistChanged { id, message: "status-playlist-updated", seq: None });
                            return Ok(Some(Resp::Error(format!("Change picture failed: {e}"))));
                        }
                    }
                    Resp::PlaylistChanged { id, message: "status-playlist-updated", seq: None }
                }
                Req::AddToPlaylist { playlist_id, tracks, duplicates, done } => {
                    // One at a time with the removals: this completing first is what keeps
                    // an untick behind it from landing before it. The request runs as the
                    // sign-in and channel that asked, not one picked while it waited.
                    let _edits = playlist_edits(&playlist_id).lock_owned().await;
                    let video_ids: Vec<String> = tracks.iter().map(|t| t.id.clone()).collect();
                    let Some(account) = account else {
                        return Ok(Some(Resp::AddFailed { id: playlist_id, video_ids, error: tr!("status-playlist-add-failed", error = "sign in first".to_owned()), done }));
                    };
                    match ytm::add_videos_as(api, &account, &playlist_id, &video_ids, duplicates).await {
                        Ok(true) => Resp::PlaylistChanged { id: playlist_id, message: "status-playlist-added", seq: None },
                        Ok(false) => Resp::AlreadyInPlaylist { id: playlist_id, tracks, done },
                        Err(e) => {
                            log::warn!("adding to playlist {playlist_id}: {e:#}");
                            Resp::AddFailed { id: playlist_id, video_ids, error: tr!("status-playlist-add-failed", error = e.to_string()), done }
                        }
                    }
                }
                Req::PlaylistsWith(video_id) => {
                    let ids = ytm::playlists_with(api, &video_id).await.inspect_err(|e| log::warn!("playlists with {video_id}: {e:#}")).ok();
                    Resp::PlaylistsWith { video_id, ids }
                }
                Req::Suggestions { playlist_id, token, refresh, generation, epoch } => {
                    // Asked as an account signed out of since: not asked as this one.
                    if api.epoch() != epoch {
                        return Ok(None);
                    }
                    let batch = ytm::playlist_suggestions(api, &token, refresh).await;
                    if let Err(e) = &batch {
                        log::warn!("suggestions for {playlist_id}: {e:#}");
                    }
                    Resp::Suggestions { id: playlist_id, generation, epoch, batch: batch.ok() }
                }
                Req::RemoveFromPlaylist { playlist_id, items, seq } => {
                    // One at a time with the adds: behind one, this waits for it to land.
                    // The request runs as the sign-in and channel that asked.
                    let _edits = playlist_edits(&playlist_id).lock_owned().await;
                    let video_ids = items.iter().map(|(v, _)| v.clone()).collect();
                    // The entries, for only their hiding to be given up: a song taken
                    // out by the song has no row to hide.
                    let set_ids = items.iter().map(|(_, s)| s.clone()).filter(|s| !s.is_empty()).collect();
                    let Some(account) = account else {
                        return Ok(Some(Resp::RemoveFailed { id: playlist_id, video_ids, set_ids, error: tr!("status-playlist-remove-failed", error = "sign in first".to_owned()), seq }));
                    };
                    match ytm::remove_videos_as(api, &account, &playlist_id, &items).await {
                        Ok(_) => Resp::PlaylistChanged { id: playlist_id, message: "status-removed-playlist", seq: Some(seq) },
                        Err(e) => {
                            log::warn!("removing from playlist {playlist_id}: {e:#}");
                            Resp::RemoveFailed { id: playlist_id, video_ids, set_ids, error: tr!("status-playlist-remove-failed", error = e.to_string()), seq }
                        }
                    }
                }
                Req::DeletePlaylist(id) => match ytm::delete_playlist(api, &id).await {
                    Ok(_) => Resp::PlaylistChanged { id, message: "status-playlist-deleted", seq: None },
                    Err(e) => {
                        log::warn!("deleting playlist {id}: {e:#}");
                        Resp::DeleteFailed { error: format!("Couldn't delete the playlist: {e}") }
                    }
                },
                Req::Collaboration(id) => Resp::Collaboration(ytm::collaboration(api, &id).await?),
                Req::SetCollaboration { info, change } => {
                    ytm::set_collaboration(api, &info, change).await?;
                    Resp::Collaboration(ytm::collaboration(api, &info.playlist_id).await?)
                }
                Req::SaveToLibrary { target, save } => {
                    // `message:` stays on this line: the i18n test's walk reads the ids
                    // PlaylistChanged carries from it.
                    let message: &str = if save { "status-library-saved" } else { "status-library-removed" };
                    let changed = async {
                        match &target {
                            Target::Song(t) => {
                                let account = account.clone().ok_or_else(|| anyhow::anyhow!("sign in first"))?;
                                ytm::save_song(api, &account, epoch, &t.id, save).await?;
                                Ok(ytm::LIBRARY_SONGS.to_owned())
                            }
                            Target::Album(id) => {
                                let account = account.clone().ok_or_else(|| anyhow::anyhow!("sign in first"))?;
                                let list = ytm::album_playlist(api, id).await?;
                                ytm::save_collection(api, &account, &list, save).await?;
                                Ok(list)
                            }
                            Target::Playlist(id) => {
                                let account = account.clone().ok_or_else(|| anyhow::anyhow!("sign in first"))?;
                                ytm::save_collection(api, &account, id, save).await?;
                                Ok(id.clone())
                            }
                            Target::Artist(_) => anyhow::bail!("an artist isn't saved to the library"),
                        }
                    }
                    .await;
                    match (save, changed) {
                        (true, changed) => Resp::PlaylistChanged { id: changed?, message, seq: None },
                        // Taken out here already: the app puts back what YouTube Music still has.
                        (false, result) => Resp::RemovedFromLibrary {
                            target,
                            result: result.map_err(|e| {
                                log::warn!("{what} failed: {e:#}");
                                format!("{what} failed: {e}")
                            }),
                        },
                    }
                }
                Req::SpeedDial { target, pin } => {
                    ytm::set_speed_dial(api, &target, pin).await?;
                    Resp::SpeedDialChanged { pinned: pin }
                }
                // A failure is answered too, so the Sort button comes back.
                Req::SortPlaylist { id, actions } => match ytm::sort_playlist(api, &id, actions).await {
                    Ok(()) => Resp::PlaylistChanged { id, message: "status-playlist-sorted", seq: None },
                    Err(e) => {
                        log::warn!("sort playlist failed: {e:#}");
                        Resp::PlaylistChanged { id, message: "status-playlist-sort-failed", seq: None }
                    }
                },
                Req::MusicVideo(song) => Resp::MusicVideo { video: self.music_video(&song).await?, song: song.id },
                Req::SongAlbum(video_id) => match ytm::song(api, &video_id, me).await?.and_then(|t| t.album).filter(|a| !a.name.trim().is_empty()) {
                    Some(album) => Resp::SongAlbum { video_id, album },
                    None => return Ok(None),
                },
                Req::Subscribe { channel_id, on } => {
                    let result = ytm::set_subscribed(api, &channel_id, on).await;
                    if let Err(e) = &result {
                        log::warn!("subscribe={on} {channel_id}: {e:#}");
                    }
                    Resp::Subscribed { channel_id, on, ok: result.is_ok() }
                }
                Req::SetCookie(input) => {
                    self.set_cookie(&input).await?;
                    *self.premium.lock().await = Err(None);
                    self.warm_signed_in();
                    log::info!("signed in");
                    Resp::LoggedIn(true)
                }
                Req::Logout => {
                    self.forget_session().await;
                    Resp::LoggedIn(false)
                }
            }))
        }
        .await;
        res.unwrap_or_else(|e| {
            log::warn!("{what} failed: {e:#}");
            (!quiet).then(|| Resp::Error(format!("{what} failed: {e}")))
        })
    }

    /// Explore: the charts, new albums by charting artists or the listener's own, and
    /// Moods & genres.
    async fn explore(&self, preferred_artists: &[String], me: bool) -> anyhow::Result<Resp> {
        let api = &*self.api;
        let (charts, new, moods) = tokio::join!(ytm::charts(api), ytm::new_albums(api, me), ytm::moods(api, me));
        let charts = charts?;
        let new = distinct_releases(new.unwrap_or_default());
        Ok(Resp::Explore(Explore {
            new_albums: popular_new_albums(&new, &charts.artists, preferred_artists),
            new_all: new,
            charts: charts.playlists,
            top: charts.top,
            moods: moods.unwrap_or_default(),
        }))
    }

    /// A radio for `seed`, asked by the listener (`autoplay` false) or by the queue
    /// topping itself up: the sources Mochy's infinite queue falls through — the
    /// song's radio, the watch page's own up-next mix, the artist's songs — first
    /// one that isn't thin wins, and nothing the taste has ruled out survives any
    /// of them. The listener's keeps YouTube's order; the queue's is picked the way
    /// Home's rows are; the artist's own catalog plays as it lies (a spread of one
    /// song per act would gut it, and its order is its own curation).
    async fn radio(&self, seed: String, song_of: Option<Track>, taste: crate::recommend::TasteLite, autoplay: bool) -> anyhow::Result<Resp> {
        // A music video's radio is music videos; its song's is songs, as from the
        // song itself. The lookup is shared with its play's (one per video).
        let song = self.song_version(&seed, song_of.as_ref(), PREFETCH_SONG_WAIT).await;
        let from = song.as_ref().map_or(seed.as_str(), |s| &s.id);
        let artist = song.as_ref().or(song_of.as_ref()).and_then(|t| t.artists.iter().find_map(|a| a.id.clone()));
        let api = &*self.api;
        let mut best: Vec<Track> = Vec::new();
        let mut failure = None;
        for source in 0..3 {
            let fetched: anyhow::Result<Vec<Track>> = match source {
                0 => ytm::radio(api, from, false, RADIO_FETCH).await,
                1 => ytm::up_next(api, from, false, RADIO_FETCH).await,
                _ => match artist.as_deref() {
                    Some(id) => ytm::artist(api, id, false).await.map(|p| p.top),
                    None => Ok(Vec::new()),
                },
            };
            let mut tracks = match fetched {
                Ok(tracks) => tracks,
                Err(e) => {
                    failure.get_or_insert(e);
                    Vec::new()
                }
            };
            // the seed is playing already, or about to
            tracks.retain(|t| t.id != from && t.id != seed);
            tracks = if source == 2 || !autoplay {
                crate::recommend::user_radio(tracks, &taste)
            } else {
                crate::recommend::queue_radio(tracks, &taste, 2, &mut crate::recommend::Rng::new())
            };
            if tracks.len() > best.len() {
                best = tracks;
            }
            if best.len() >= RADIO_MIN {
                break;
            }
        }
        if best.is_empty() {
            // every source failed, or nothing survived the taste's rulings
            let e = failure.take().unwrap_or_else(|| anyhow::anyhow!("nothing to line up after {seed}"));
            return Err(e);
        }
        Ok(Resp::Radio { seed, tracks: best, autoplay })
    }

    /// Home's genre rows: up to three genres your top artists are filed under,
    /// weighted by listening, and the rest ones you don't play yet, each with nine
    /// songs off its page. The taste parts pick them; the artists' genres come from
    /// iTunes, which knows one where YouTube only names tiles.
    async fn genre_rows(&self, artists: &[(String, u64)], taste: &crate::recommend::TasteLite, me: bool) -> anyhow::Result<Resp> {
        let api = &*self.api;
        let hide = taste.hide_explicit;
        let groups = ytm::moods(api, me).await?;
        // the grid whose titles read as genres; the other one is moods
        let genres: Vec<(String, String)> = groups
            .iter()
            .max_by_key(|g| crate::recommend::genre_score(&g.moods.iter().map(|m| m.title.clone()).collect::<Vec<_>>()))
            .map(|g| g.moods.iter().map(|m| (m.title.clone(), m.params.clone())).collect())
            .filter(|g: &Vec<_>| !g.is_empty())
            .ok_or_else(|| anyhow::anyhow!("no genre grid"))?;
        let titles: Vec<String> = genres.iter().map(|(t, _)| t.clone()).collect();

        let http = self.http();
        let found = futures_util::future::join_all(artists.iter().map(|(name, secs)| {
            let http = &http;
            async move { (itunes_genre(http, name).await, *secs) }
        }))
        .await;
        let mut weights: std::collections::HashMap<usize, u64> = Default::default();
        for (genre, secs) in found {
            let Some(genre) = genre else { continue };
            let Some(i) = crate::recommend::match_genre(&genre, &titles) else { continue };
            *weights.entry(i).or_default() += secs.max(1);
        }
        let mut top: Vec<(usize, u64)> = weights.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1));
        let yours: Vec<usize> = top.into_iter().take(3).map(|(i, _)| i).collect();
        let mut fresh: Vec<usize> = (0..genres.len()).filter(|i| !yours.contains(i) && crate::recommend::is_genre(&titles[*i])).collect();
        crate::recommend::Rng::new().shuffle(&mut fresh);
        fresh.truncate(5usize.saturating_sub(yours.len()));

        let picks: Vec<(usize, crate::recommend::Kind)> = yours
            .iter()
            .map(|i| (*i, crate::recommend::Kind::YourGenre))
            .chain(fresh.iter().map(|i| (*i, crate::recommend::Kind::NewGenre)))
            .collect();
        let taste = crate::recommend::Taste::from_parts(taste);
        let rows = futures_util::future::join_all(picks.iter().map(|(i, kind)| {
            let taste = &taste;
            let params = genres[*i].1.clone();
            async move {
                let page = ytm::mood(api, &params, me).await.ok()?;
                // every song the page lists, a shuffle of it, then the pick
                let mut songs: Vec<Track> = Vec::new();
                for s in &page.shelves {
                    if let crate::model::ShelfKind::Songs { tracks, .. } = &s.kind {
                        songs.extend(tracks.iter().cloned());
                    }
                }
                songs.truncate(40);
                crate::recommend::Rng::new().shuffle(&mut songs);
                let tracks = crate::recommend::pick(songs, taste, hide, 9, 2, &mut crate::recommend::Rng::new());
                // the page's playlist shelf, shuffled, three of them — Mochy's genre
                // rows carry theirs the same way
                let mut playlists = shelf_playlists(&page.shelves);
                crate::recommend::Rng::new().shuffle(&mut playlists);
                playlists.truncate(3);
                let title = page.title;
                (!tracks.is_empty()).then(|| crate::recommend::Row { kind: *kind, title, tracks, playlists, thumb: None, endpoint: Some(crate::recommend::Endpoint::Mood(params)) })
            }
        }))
        .await
        .into_iter()
        .flatten()
        .collect();
        Ok(Resp::RecoRows(rows))
    }

    /// "New from your artists": the newest album and single off each of the top
    /// artists' pages, this year's and last's, at least three of them.
    async fn new_from_artists(&self, ids: &[String], me: bool) -> anyhow::Result<Option<Vec<Card>>> {
        let api = &*self.api;
        let pages = futures_util::future::join_all(ids.iter().map(|id| async move { ytm::artist(api, id, me).await.ok() })).await;
        let last_year = crate::unix_secs() / 31_557_600 + 1970 - 1;
        let mut releases: Vec<Card> = pages
            .iter()
            .flatten()
            // "Albums" and "Singles & EPs" list the newest first
            .flat_map(|page| page.albums.iter().chain(&page.singles).take(2))
            .filter(|c| card_year(c).is_some_and(|y| y >= last_year))
            .cloned()
            .collect();
        let mut seen = std::collections::HashSet::new();
        releases.retain(|c| {
            let id = match &c.target {
                Target::Album(id) | Target::Playlist(id) | Target::Artist(id) => Some(id.as_str()),
                Target::Song(_) => None,
            };
            id.map(|id| seen.insert(id.to_owned())).unwrap_or(true)
        });
        releases.sort_by(|a, b| card_year(b).cmp(&card_year(a)));
        releases.truncate(12);
        Ok((releases.len() >= 3).then_some(releases))
    }

    /// Songs, videos, albums, artists and playlists for a search, asked at once (podcast
    /// shows and episodes too when those are shown), with the Top result and spelling of
    /// the search's own answer. Only the songs must arrive.
    async fn search(&self, query: String, me: bool, ask: u64) -> anyhow::Result<Resp> {
        let api = &*self.api;
        let podcasts = async {
            if !ytm::podcasts() {
                return (Vec::new(), Vec::new());
            }
            let (shows, episodes) = tokio::join!(ytm::search_cards(api, &query, ytm::Filter::Podcasts, me), ytm::search_episodes(api, &query, me));
            (shows.unwrap_or_default(), episodes.unwrap_or_default())
        };
        let (lead, t, v, al, ar, pl, cm, (podcasts, episodes)) = tokio::join!(
            ytm::search_lead(api, &query, me),
            ytm::search_songs_page(api, &query, me),
            ytm::search_videos_page(api, &query, me),
            ytm::search_cards(api, &query, ytm::Filter::Albums, me),
            ytm::search_cards(api, &query, ytm::Filter::Artists, me),
            ytm::search_cards(api, &query, ytm::Filter::Playlists, me),
            ytm::search_cards(api, &query, ytm::Filter::Community, me),
            podcasts,
        );
        let (t, v) = (t?, v.unwrap_or_default());
        let (albums, artists, playlists) = (al.unwrap_or_default(), ar.unwrap_or_default(), pl.unwrap_or_default());
        // Only playlists, should the reply carry another kind of shelf too.
        let community: Vec<Card> = cm.unwrap_or_default().into_iter().filter(|c| matches!(c.target, Target::Playlist(_))).collect();
        let lead = lead.inspect_err(|e| log::warn!("the search's own answer didn't load: {e:#}")).unwrap_or_default();
        // A shelf is what the search's own answer ranked of its kind, and the search of
        // that kind alone fills its Show all. Where the answer ranked none, the shelf is
        // that search, as the whole page is without the answer.
        let ranked = |picks: Vec<Card>, found: Vec<Card>| if picks.is_empty() { (found, Vec::new()) } else { (picks, found) };
        let (albums, all_albums) = ranked(lead.albums, albums);
        let (artists, all_artists) = ranked(lead.artists, artists);
        let (playlists, community, all_playlists) = if lead.playlists.is_empty() {
            (playlists, community, Vec::new())
        } else {
            (lead.playlists, Vec::new(), playlists.into_iter().chain(community).collect())
        };
        Ok(Resp::Search(SearchResults {
            ask,
            scope: ytm::Scope::Everywhere,
            top: lead.top,
            spelling: lead.spelling,
            tracks: t.tracks,
            tracks_more: t.continuation,
            tracks_more_loading: false,
            videos: v.tracks,
            videos_more: v.continuation,
            videos_more_loading: false,
            albums,
            artists,
            playlists,
            community,
            all_albums,
            all_artists,
            all_playlists,
            podcasts,
            episodes,
            query,
        }))
    }

    /// A search of your library or uploads, laid out as the search page shows any search:
    /// songs apart from videos, and the pages it found by kind.
    fn search_in(found: ytm::ScopedResults, query: String, scope: ytm::Scope, ask: u64) -> SearchResults {
        let (videos, tracks) = found.tracks.into_iter().partition(|t| t.video);
        let mut r = SearchResults {
            query,
            ask,
            scope,
            top: None,
            spelling: None,
            all_artists: Vec::new(),
            all_albums: Vec::new(),
            all_playlists: Vec::new(),
            tracks,
            tracks_more: None,
            tracks_more_loading: false,
            videos,
            videos_more: None,
            videos_more_loading: false,
            albums: Vec::new(),
            artists: Vec::new(),
            playlists: Vec::new(),
            community: Vec::new(),
            podcasts: Vec::new(),
            episodes: found.episodes,
        };
        for c in found.cards {
            match &c.target {
                Target::Artist(_) => r.artists.push(c),
                Target::Album(_) => r.albums.push(c),
                Target::Playlist(id) if ytm::list_id(id) != id => r.podcasts.push(c),
                Target::Playlist(_) => r.playlists.push(c),
                Target::Song(_) => {}
            }
        }
        r
    }

    /// Saved playlists and albums.
    async fn library(&self) -> anyhow::Result<Resp> {
        let api = &*self.api;
        // Liked songs are Liked Music, loaded like any playlist. Each half shows
        // without the other; it only fails when both do.
        let podcasts = async {
            if !ytm::podcasts() {
                return Vec::new();
            }
            ytm::saved_podcasts(api).await.unwrap_or_else(|e| {
                log::warn!("saved podcasts didn't load: {e:#}");
                Vec::new()
            })
        };
        let artists = async {
            ytm::subscribed_artists(api).await.inspect_err(|e| log::warn!("subscribed artists didn't load: {e:#}"))
        };
        let (pls, albums, podcasts, artists) = tokio::join!(ytm::saved_playlists(api), ytm::saved_albums(api), podcasts, artists);
        let pls = match (pls, &albums) {
            (Err(e), Err(_)) => return Err(e),
            (pls, _) => pls,
        };
        if let Err(e) = &pls {
            log::warn!("saved playlists didn't load: {e:#}");
        }
        if let Err(e) = &albums {
            log::warn!("saved albums didn't load: {e:#}");
        }
        Ok(Resp::Library(Library {
            playlists_failed: pls.is_err(),
            albums_failed: albums.is_err(),
            artists_failed: artists.is_err(),
            playlists: pls.map(|p| p.into_iter().filter(saved_playlist_visible).collect()).unwrap_or_default(),
            albums: albums.unwrap_or_default(),
            podcasts,
            artists: artists.unwrap_or_default(),
        }))
    }

    /// Upload songs, then refresh the uploads while YouTube Music processes them.
    async fn upload(&self, files: &[PathBuf]) -> anyhow::Result<Resp> {
        let api = &*self.api;
        let session = api.account().ok_or_else(|| anyhow::anyhow!("sign in to upload music"))?;
        let (mut done, mut failed) = (0, Vec::new());
        for f in files {
            let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match session.upload(&self.http(), f).await {
                Ok(()) => done += 1,
                Err(e) => {
                    log::warn!("upload {name}: {e:#}");
                    failed.push(name);
                }
            }
        }
        if done > 0 {
            // YouTube Music needs a little while to process new uploads.
            let this = self.clone();
            self.rt.spawn(async move {
                for wait in [20, 40, 60] {
                    tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                    if let Ok(t) = ytm::uploads(&this.api).await {
                        let _ = this.tx.send(Resp::Uploads(t));
                        this.wake();
                    }
                }
            });
        }
        Ok(Resp::Uploaded { done, failed })
    }

    /// Open the next song's stream ahead of time, once the playing one has downloaded.
    /// `song_of`: the music video it stands for, whose song version is what will play.
    /// `track`: the song as listed, for a hi-res source's search.
    async fn prefetch(&self, video_id: String, song_of: Option<Track>, track: Option<Track>) -> anyhow::Result<()> {
        // For the play it was asked during: a skip in the meantime makes it moot, and so
        // does a later prefetch (the queue changed: another song is next now).
        static LATEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let ticket = LATEST.fetch_add(1, Ordering::Relaxed) + 1;
        let backup_stream_revision = self.backup_stream_revision.load(Ordering::Relaxed);
        let generation = self.audio.status.wanted_gen.load(Ordering::Relaxed);
        // Looked up now, so the play doesn't wait for it.
        let song = self.song_version(&video_id, song_of.as_ref(), PREFETCH_SONG_WAIT).await;
        let meta = song.clone().or_else(|| song_of.clone()).or_else(|| track);
        let video_id = song.map_or(video_id, |s| s.id);
        let moot = || {
            self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation
                || LATEST.load(Ordering::Relaxed) != ticket
                || self.prefetched.lock().unwrap().as_ref().is_some_and(|(id, _)| *id == video_id)
        };
        if moot() {
            return Ok(());
        }
        // The URL is looked up meanwhile, but the playing song finishes downloading
        // first: it gets the whole bandwidth.
        let playing = self.current.lock().unwrap().as_ref().map(|(_, s)| s.clone());
        let (found, ()) = tokio::join!(self.find_stream(&video_id, meta.as_ref(), true), async {
            if let Some(s) = playing {
                s.finished().await;
            }
        });
        if moot() {
            return Ok(());
        }
        let mut prefetched = self.prefetched.lock().unwrap();
        // Even a switch back to the original setting can leave a stream from the other mode.
        if self.backup_stream_revision.load(Ordering::Relaxed) != backup_stream_revision {
            return Ok(());
        }
        log::debug!("prefetch {video_id}");
        let (found, deferred_addons) = found?;
        let opened = self.start_stream(&video_id, found, true, deferred_addons);
        if let Some((_, (old, ..))) = prefetched.replace((video_id, opened)) {
            old.cancel();
        }
        Ok(())
    }

    /// A song's lyrics and whether they are user-saved custom lyrics. Custom lyrics come
    /// back as they were saved; otherwise every source's lyrics are looked up.
    async fn lyrics_for(&self, t: &Track) -> (std::sync::Arc<LyricsSet>, bool) {
        let custom = tokio::task::spawn_blocking({
            let store = self.lyrics.clone();
            let id = t.id.clone();
            move || store.load_custom(&id)
        })
        .await
        .ok()
        .flatten();
        if let Some(custom) = custom.filter(|s| !s.sources.is_empty()) {
            return (std::sync::Arc::new(custom), true);
        }
        (self.fetch_lyrics_fresh(t).await, false)
    }

    /// Every source's lyrics for a song: the outside providers and the playing video's
    /// own sources, looked up fresh.
    async fn fetch_lyrics_fresh(&self, t: &Track) -> std::sync::Arc<LyricsSet> {
        let artist = t.artist_line();
        let (bare_song, main_artist) = crate::ytm::lyrics_names(t);
        // The playing video's own sources, alongside the outside ones: its captions
        // and its Lyrics tab, straight from YouTube (ForkChord's YouTubeLyrics.kt).
        // A replay's cached copy already carries them (they're folded in below), so
        // the two API calls are skipped.
        let cached = self.lyrics.cached_for(&t.id);
        let have_ytm = cached.as_ref().is_some_and(|s| s.sources.iter().any(|l| matches!(l.provider, lyrics::Provider::YoutubeCaptions | lyrics::Provider::YoutubePlain)));
        let query = lyrics::Query {
            video_id: &t.id,
            song: &t.title,
            artist: &artist,
            album: t.album.as_ref().map(|a| a.name.as_str()),
            duration: match t.duration {
                Some(d) => Some(d),
                None => self.stream_duration(&t.id).await,
            },
            bare_song: &bare_song,
            main_artist: &main_artist,
        };
        let (res, caps, tab) = if have_ytm {
            (self.lyrics.fetch(&query).await, Vec::new(), Vec::new())
        } else {
            tokio::join!(self.lyrics.fetch(&query), crate::ytm::captions(&self.api, &t.id), crate::ytm::lyrics_tab(&self.api, &t.id))
        };
        let set = res.unwrap_or_else(|e| {
            log::warn!("lyrics failed: {e:#}");
            std::sync::Arc::new(LyricsSet::default())
        });
        let mut extra = caps;
        extra.extend(tab);
        extra.retain(|l| !set.sources.iter().any(|s| s.provider == l.provider));
        let mut set = if extra.is_empty() {
            set
        } else {
            // YouTube's sources arrived after `fetch` cached the song: the grown set
            // replaces the cached one, so replays keep them.
            let mut sources = set.sources.clone();
            sources.extend(extra.iter().cloned());
            sources.sort_by_key(|l| lyrics::Provider::ALL.iter().position(|p| *p == l.provider));
            let grown = std::sync::Arc::new(LyricsSet { sources });
            self.lyrics.replace_cached(&t.id, grown.clone());
            grown
        };
        // Dev hook: YTM_LYRICS_FAIL=<source key>[,<key>…] makes those sources come back empty.
        if let Ok(fail) = std::env::var("YTM_LYRICS_FAIL") {
            let mut filtered = (*set).clone();
            filtered.sources.retain(|l| !fail.split(',').any(|k| k.trim() == l.provider.key()));
            set = std::sync::Arc::new(filtered);
        }
        set
    }

    /// The song's length from its stream, for a track listed without one (some home,
    /// radio and queue rows). Without a duration Better Lyrics only finds plain lyrics,
    /// so wait for playback to resolve the stream, up to 15 s. The player's own duration
    /// counts too: starting a song clears it, and a restored session sets it.
    async fn stream_duration(&self, video_id: &str) -> Option<u32> {
        for _ in 0..150 {
            let ms = self.current.lock().unwrap().as_ref().filter(|(id, _)| id == video_id).map(|(_, s)| s.duration_ms);
            let ms = ms.filter(|ms| *ms > 0).or_else(|| self.audio.status.duration().map(|d| d.as_millis() as u64));
            if let Some(ms) = ms.filter(|ms| *ms > 0) {
                return Some((ms / 1000) as u32);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        log::info!("lyrics: no duration for {video_id}");
        None
    }

    /// Cookie names safe to log: only recognised Google auth names from `name=value` pairs.
    fn cookie_names_for_log(cookie: &str) -> Vec<&str> {
        const KNOWN: &[&str] = &[
            "SAPISID", "__Secure-3PAPISID", "SID", "__Secure-1PSID", "__Secure-3PSID",
            "__Secure-1PSIDTS", "__Secure-3PSIDTS", "HSID", "SSID", "APISID", "LOGIN_INFO",
            "SAPISIDHASH", "SIDCC", "__Secure-1PSIDCC", "__Secure-3PSIDCC", "PREF", "AEC",
            "NID", "SOCS", "__Secure-ENID", "CONSENT",
        ];
        cookie
            .split(';')
            .filter_map(|kv| {
                let (name, value) = kv.trim().split_once('=')?;
                let (name, value) = (name.trim(), value.trim());
                (!name.is_empty() && !value.is_empty() && KNOWN.contains(&name)).then_some(name)
            })
            .take(40)
            .collect()
    }

    /// Sign in with the youtube.com cookies the Google sign-in window hands over.
    async fn set_cookie(&self, cookie: &str) -> anyhow::Result<()> {
        let cookie = cookie.trim();
        anyhow::ensure!(!cookie.is_empty(), "no youtube.com cookies found");
        let session = self.api.session_from_cookie(cookie).await.inspect_err(|e| {
            // Names only, never values: enough to see whether SAPISID etc. arrived.
            let names = Self::cookie_names_for_log(cookie);
            log::warn!("cookie sign-in rejected: {e:#}; cookie names: {names:?}");
        })?;
        self.api.sign_in(session);
        // The sign-in window's copy of the session would go stale as the app takes new
        // cookies, and opening it again would show Google the old ones, which it treats
        // as stolen and signs the session out. Keep only the app's copy.
        let profile = self.login_profile();
        let _ = tokio::task::spawn_blocking(move || crate::login::forget(&profile)).await;
        Ok(())
    }

    async fn start_playback(&self, listed: &str, song_of: Option<&Track>, carried: Option<Track>, track: Option<&Track>, generation: u64, at: std::time::Duration, report: bool) -> anyhow::Result<()> {
        let t0 = std::time::Instant::now();
        // A music video plays as its song when one is found in time (or goes on as the
        // one it was). From here on, everything (prefetch, replay, history) goes by what
        // actually plays.
        let was_carried = carried.is_some();
        let mut early = EarlyVideo(None);
        let mut song = match carried {
            Some(song) => Some(song),
            None => {
                let lookup = self.song_version(listed, song_of, PLAY_SONG_WAIT);
                tokio::pin!(lookup);
                match tokio::time::timeout(EARLY_VIDEO_AFTER, &mut lookup).await {
                    Ok(song) => song,
                    Err(_) => {
                        // Just its start, until it turns out to be the one that plays.
                        let (this, id) = (self.clone(), listed.to_owned());
                        let meta = song_of.cloned().or_else(|| track.cloned());
                        early.0 = Some(tokio::spawn(async move { this.open_stream(&id, true, meta.as_ref()).await }));
                        lookup.await
                    }
                }
            }
        };
        // What a hi-res source is asked for: the song that will play, or the video itself.
        let mut meta = song.clone().or_else(|| song_of.cloned()).or_else(|| track.cloned());
        if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
            return Ok(());
        }
        let mut video_id = song.as_ref().map_or(listed, |s| s.id.as_str()).to_owned();
        // A reverted song must not replay its buffered hi-res copy: it re-resolves to YouTube.
        let reverted = self.reverted.lock().unwrap().contains(&video_id);
        // Skipped to while lined up for gapless (its prefetch went into that): play from it.
        let staged = self.staged.lock().unwrap().take();
        let staged = staged.filter(|s| {
            if !reverted && self.staged_usable(s, &video_id) {
                return true;
            }
            self.cancel_if_not_current(&s.shared);
            false
        });
        let replay = self.current.lock().unwrap().take().filter(|(id, s)| !reverted && *id == video_id && s.is_complete()).map(|(_, s)| s);
        let ready = {
            let mut prefetched = self.prefetched.lock().unwrap();
            match prefetched.take() {
                // Not one whose download failed (refused, say): that opens afresh.
                // Nor a file stream fetched before file streams turned out to be cut off.
                Some((id, (s, source, deferred, fallback))) if id == video_id && self.stream_usable(&s) && (!reverted || source.music_source().is_none()) => Some((s, source, deferred, fallback)),
                // Replaying the current song keeps the next one's prefetch.
                other if replay.is_some() => {
                    *prefetched = other;
                    replay.map(|s| (s, Source::Feed, None, None))
                }
                // Playback went elsewhere: that prefetch is moot.
                other => {
                    if let Some((_, (s, ..))) = other {
                        s.cancel();
                    }
                    None
                }
            }
        };
        // The staged stream, for the same song and only if nothing fresher came in.
        let (ready, staged_reader) = match (ready, staged) {
            (Some((r, d, f, fb)), Some(st)) if !Arc::ptr_eq(&r, &st.shared) => {
                self.cancel_if_not_current(&st.shared);
                (Some((r, d, f, fb)), None)
            }
            (Some(r), st) => (Some(r), st.map(|s| s.reader)),
            (None, Some(st)) => (Some((st.shared, Source::Feed, None, None)), Some(st.reader)),
            (None, None) => (None, None),
        };
        let (shared, stream_source, mut deferred_addons, mut addon_fallback) = match ready {
            Some(opened) => {
                log::debug!("play {video_id} (gen {generation}): using buffered stream");
                opened
            }
            None => {
                if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
                    return Ok(());
                }
                // Taken only for the video; otherwise dropping `early` stops it.
                let opened = match early.0.take_if(|_| song.is_none()) {
                    Some(open) => {
                        log::debug!("play {video_id} (gen {generation}): stream opened during the song lookup");
                        open.await.map_err(anyhow::Error::from).flatten()
                    }
                    None => self.open_stream(&video_id, false, meta.as_ref()).await,
                };
                match opened {
                    Ok(opened) => opened,
                    // The song won't play: the music video still does.
                    Err(e) if song.is_some() => {
                        log::warn!("{listed}'s song {video_id} won't play ({e:#}); playing the music video");
                        (song, video_id) = (None, listed.to_owned());
                        // Retries and upgrades now follow the video itself, not the song
                        // version that wouldn't open: a provider matched against the song
                        // would hand back its audio under the video's id.
                        meta = track.cloned();
                        // The UI took the song as playing already.
                        if was_carried {
                            let _ = self.tx.send(Resp::PlayingAs { generation, listed: listed.to_owned(), song: None });
                        }
                        let opened = match early.0.take() {
                            Some(open) => open.await.ok().and_then(Result::ok),
                            None => None,
                        };
                        match opened {
                            Some(opened) => opened,
                            None => self.open_stream(listed, false, None).await?,
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        // If the song's audio won't start after all, the music video plays instead.
        let fallback = song.is_some().then(|| (self.clone(), listed.to_owned(), report));
        if let Some(song) = song {
            log::info!("play {listed} as its {} {video_id}", if song.has_video() { "music video" } else { "song" });
            // Carried over, the UI has it already.
            if !was_carried {
                let _ = self.tx.send(Resp::PlayingAs { generation, listed: listed.to_owned(), song: Some(song) });
                (self.wake)();
            }
        } else if song_of.is_some() && !was_carried {
            // Looked up and not found (or it wouldn't open): the music video plays, and the
            // UI, which waited to know, may ask SponsorBlock about it now.
            let _ = self.tx.send(Resp::PlayingAs { generation, listed: listed.to_owned(), song: None });
            (self.wake)();
        }
        *self.current.lock().unwrap() = Some((video_id.clone(), shared.clone()));
        log::debug!("play {video_id} (gen {generation}): stream open in {:?}", t0.elapsed());
        if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
            shared.cancel();
            return Ok(());
        }

        let audio = self.audio.clone();
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        // A local play is the listener's own file: nothing to report to YouTube, and no
        // addon is asked to better the copy they picked.
        let local = crate::local::is_local(listed);
        let report = (report && !local && self.is_logged_in() && reports_plays()).then(|| (self.clone(), video_id.clone()));
        // The background swap is gated on a strictly higher tier.
        let upgrade = (!local).then(|| (self.clone(), video_id.clone(), meta.clone()));
        // What a hi-res source would be re-asked for, should the copy it gave fail to play.
        let re_resolve = (!local).then(|| meta.clone()).flatten();
        let this = self.clone();
        self.rt.spawn(async move {
            let mut shared2 = shared;
            let mut source2 = stream_source;
            let mut decoded = playback_decoder(shared2.clone(), at).await;
            // The new decoder has taken over as a reader; dropping the staged reader is safe.
            drop(staged_reader);
            // Keep decode failures local to this playback attempt. A broken copy
            // should let the other sources play and still allow a later upgrade.
            let mut failed = Vec::new();
            while decoded.is_err()
                && audio.status.wanted_gen.load(Ordering::Relaxed) == generation
                && !this.reverted.lock().unwrap().contains(&video_id)
            {
                let (retry, source, deferred, next_fallback) = if let Some(stream) = addon_fallback.take() {
                    // `find` preferred a higher-rung copy over one it held during the
                    // Atmos grace; if that replacement won't decode, retry the copy it
                    // replaced before writing the addon off for this play.
                    log::warn!("{video_id}: the {:?} stream it opened won't play; trying the lower-rung addon copy", source2);
                    let (retry, _, deferred, next_fallback) = this.start_stream(&video_id, Found::Url(Source::HiRes, *stream), false, deferred_addons.take());
                    (retry, Source::HiRes, deferred, next_fallback)
                } else if fallback.is_none() && let Some(kind) = source2.music_source() {
                    failed.push(kind);
                    log::warn!("{video_id}: the {} stream it opened won't play; trying the remaining sources", kind.label());
                    let Ok(found) = this.resolve(
                        &video_id, false, re_resolve.as_ref(), this.allow_direct(),
                        false, &failed, &mut deferred_addons,
                    ).await else { break };
                    let (retry, source, deferred, next_fallback) = this.start_stream(&video_id, found, false, deferred_addons);
                    (retry, source, deferred, next_fallback)
                } else {
                    break;
                };
                shared2.cancel();
                {
                    let mut current = this.current.lock().unwrap();
                    if audio.status.wanted_gen.load(Ordering::Relaxed) != generation
                        || !current.as_ref().is_some_and(|(_, active)| Arc::ptr_eq(active, &shared2))
                    {
                        retry.cancel();
                        return;
                    }
                    *current = Some((video_id.clone(), retry.clone()));
                }
                shared2 = retry;
                source2 = source;
                deferred_addons = deferred;
                addon_fallback = next_fallback;
                decoded = playback_decoder(shared2.clone(), at).await;
            }
            // A deferred DASH rendition is the last copy worth trying after the
            // other sources fail to resolve or decode.
            if decoded.is_err()
                && fallback.is_none()
                && audio.status.wanted_gen.load(Ordering::Relaxed) == generation
                && let Some(deferred) = deferred_addons.take()
                && !failed.contains(&MusicSource::Addons)
            {
                shared2.cancel();
                if let Some(found) = this.startup_addon(&video_id, &deferred).await {
                    let (retry, _, _, _) = this.start_stream(&video_id, found, false, None);
                    {
                        let mut current = this.current.lock().unwrap();
                        if audio.status.wanted_gen.load(Ordering::Relaxed) != generation
                            || !current.as_ref().is_some_and(|(_, active)| Arc::ptr_eq(active, &shared2))
                        {
                            retry.cancel();
                            return;
                        }
                        *current = Some((video_id.clone(), retry.clone()));
                    }
                    shared2 = retry;
                    decoded = playback_decoder(shared2.clone(), at).await;
                }
            }
            if audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
                shared2.cancel();
                return;
            }
            match decoded {
                Ok(decoder) => {
                    log::debug!("play gen {generation}: decoder ready at {at:?} in {:?}", t0.elapsed());
                    let _ = tx.send(Resp::StreamStats { generation, stats: stream::Stats::of(&shared2, &decoder) });
                    // What a hi-res stream is, as the decoder actually reads it.
                    if let Some(mut info) = shared2.info.clone() {
                        info.sample_rate = Some(rodio::Source::sample_rate(&decoder).get());
                        // Atmos keeps its coded layout: AVPlayer plays the original stream,
                        // while the decoder is only the stereo transport fallback.
                        if !info.atmos {
                            info.channels = Some(rodio::Source::channels(&decoder).get() as u8);
                        }
                        let _ = tx.send(Resp::AudioInfo { generation, info });
                    }
                    wake();
                    audio.send(AudioCmd::Start { generation, decoder, shared: shared2, at });
                    // Skipped past before it started: that one doesn't count.
                    if let Some((this, id)) = report.filter(|_| audio.status.wanted_gen.load(Ordering::Relaxed) == generation) {
                        this.spawn_report_play(id, generation);
                    }
                    // Started from YouTube: look for a hi-res copy in the background, and
                    // swap it in place if one answers while the song is still the one wanted.
                    if let Some((this, id, Some(track))) = upgrade.filter(|_| audio.status.wanted_gen.load(Ordering::Relaxed) == generation) {
                        let rt = this.rt.clone();
                        rt.spawn(async move {
                            this.upgrade_after_start(id, generation, track).await;
                        });
                    }
                }
                Err(e) => match fallback {
                    Some((this, listed, report)) => {
                        log::warn!("{listed}'s song won't start ({e}); playing the music video");
                        let _ = tx.send(Resp::PlayingAs { generation, listed: listed.clone(), song: None });
                        this.request(Req::Play { video_id: listed, generation, at, report, song_of: None, song: None, track: None });
                        wake();
                    }
                    None => {
                        let (msg, offer_backup_at) = match shared2.failure() {
                            Some(failure) => (failure.reason, failure.offer_backup.then_some(at)),
                            None => (format!("decode: {e}"), None),
                        };
                        let _ = tx.send(Resp::PlayError { generation, msg, offer_backup_at, without_premium: false });
                        wake();
                    }
                },
            }
        });
        Ok(())
    }

    fn stream_usable(&self, s: &Arc<Shared>) -> bool {
        !s.is_stopped() && !(self.visionos_hls.load(Ordering::Relaxed) && s.segments.is_none() && !s.is_complete())
    }

    fn staged_usable(&self, s: &StagedTrack, video_id: &str) -> bool {
        s.video_id == video_id && s.backup_revision == self.backup_stream_revision.load(Ordering::Relaxed) && self.stream_usable(&s.shared)
    }

    fn cancel_if_not_current(&self, s: &Arc<Shared>) {
        let staged = self.staged.lock().unwrap();
        let current = self.current.lock().unwrap();
        if staged.as_ref().is_none_or(|c| !Arc::ptr_eq(&c.shared, s))
            && current.as_ref().is_none_or(|(_, c)| !Arc::ptr_eq(c, s)) {
            s.cancel();
        }
    }

    /// Open the next song's decoder ahead of the current track's end and queue it for
    /// gapless handoff. Errors fail quietly so normal end-of-track advance still runs.
    async fn stage_next(&self, listed: &str, after: u64, generation: u64, song_of: Option<&Track>, fallback_duration_ms: u64, track: Option<&Track>) -> anyhow::Result<()> {
        let still_staged = || {
            self.audio.status.wanted_gen.load(Ordering::Relaxed) == after
                && self.audio.status.staged_gen.load(Ordering::Acquire) == generation
        };
        if !still_staged() {
            return Ok(());
        }
        let backup_revision = self.backup_stream_revision.load(Ordering::Relaxed);
        let mut song = self.song_version(listed, song_of, PREFETCH_SONG_WAIT).await;
        if !still_staged() {
            return Ok(());
        }
        let mut video_id = song.as_ref().map_or(listed, |s| s.id.as_str()).to_owned();
        let buffered = {
            let mut slot = self.prefetched.lock().unwrap();
            // Taking the prefetch also takes its deferred addons with it: a song the
            // gapless handoff plays straight from the buffer doesn't get that fallback,
            // and a failed stage leaves the normal play path to open the stream afresh.
            slot.as_ref().is_some_and(|(id, (s, ..))| *id == video_id && self.stream_usable(s)).then(|| slot.take().map(|(_, (s, ..))| s)).flatten()
        }
        .or_else(|| self.current.lock().unwrap().as_ref().filter(|(id, s)| *id == video_id && s.is_complete()).map(|(_, s)| s.clone()))
        // Staged before a pause or seek near the end let it go: the same stream again.
        .or_else(|| self.staged.lock().unwrap().as_ref().filter(|s| self.staged_usable(s, &video_id)).map(|s| s.shared.clone()));
        let meta = song.clone().or_else(|| song_of.cloned()).or_else(|| track.cloned());
        let shared = match buffered {
            Some(s) => s,
            None => match self.open_stream(&video_id, false, meta.as_ref()).await {
                Ok(s) => s.0,
                Err(e) if song.is_some() => {
                    log::warn!("stage: {listed}'s song {video_id} failed ({e:#}); falling back to music video");
                    (song, video_id) = (None, listed.to_owned());
                    self.open_stream(listed, false, track.or(song_of)).await?.0
                }
                Err(e) => return Err(e),
            },
        };
        if !still_staged() {
            self.cancel_if_not_current(&shared);
            return Ok(());
        }
        let old = {
            let mut slot = self.staged.lock().unwrap();
            if !still_staged() {
                return Ok(());
            }
            slot.replace(StagedTrack::new(generation, video_id, shared.clone(), backup_revision))
        };
        if let Some(old) = old
            && !Arc::ptr_eq(&old.shared, &shared)
        {
            self.cancel_if_not_current(&old.shared);
        }
        let (this, shared2) = (self.clone(), shared.clone());
        tokio::task::spawn_blocking(move || {
            let valid = || {
                this.audio.status.wanted_gen.load(Ordering::Relaxed) == after
                    && this.audio.status.staged_gen.load(Ordering::Acquire) == generation
            };
            let drop_if_stale = || {
                // A skip or newer stage may already own this stream.
                let old = this.staged.lock().unwrap().take_if(|s| s.generation == generation);
                if let Some(old) = old {
                    this.cancel_if_not_current(&old.shared);
                }
            };
            match stream::decoder(shared, false) {
                Ok(decoder) => {
                    if !valid() {
                        drop_if_stale();
                        return;
                    }
                    // Pre-decode the first Tempo block and warm head blocks off the audio thread
                    // so the real-time callback never stalls on the network at handoff.
                    let song_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let stats = stream::Stats::of(&shared2, &decoder);
                    let info = shared2.info.clone().map(|mut info| {
                        info.sample_rate = Some(stats.sample_rate);
                        if !info.atmos {
                            info.channels = Some(stats.channels as u8);
                        }
                        info
                    });
                    let metadata = Box::new(crate::audio::GaplessMetadata { song, stats, info });
                    let tempo = Box::new(crate::audio::tempo::Tempo::new(decoder, this.audio.status.speed_arc(), std::time::Duration::ZERO, song_ms.clone()));
                    if shared2.warm_head(std::time::Duration::from_secs(1)) && valid() {
                        this.audio.send(AudioCmd::QueueNext { after, generation, tempo, song_ms, shared: shared2, fallback_duration_ms, metadata });
                    } else {
                        drop_if_stale();
                    }
                }
                Err(e) => {
                    log::debug!("stage gen {generation}: decoder failed ({e:#}); will fall back at end");
                    drop_if_stale();
                }
            }
        });
        Ok(())
    }

    fn gapless_started(&self, video_id: String, generation: u64) {
        {
            let mut slot = self.staged.lock().unwrap();
            if let Some(staged) = slot.take_if(|s| s.generation == generation) {
                *self.current.lock().unwrap() = Some((staged.video_id, staged.shared));
            }
        }
        if !crate::local::is_local(&video_id) && self.is_logged_in() && reports_plays() {
            self.spawn_report_play(video_id, generation);
        }
    }

    fn spawn_report_play(&self, id: String, generation: u64) {
        let this = self.clone();
        self.rt.spawn(async move {
            // The player request needs the current signatureTimestamp, or YouTube
            // leaves out the stats URL. Without a solver, try anyway as before.
            let sts = match this.jsc.player(&this.http()).await {
                Ok(p) => Some(p.sts),
                Err(e) => {
                    log::debug!("report play of {id} without signatureTimestamp: {e:#}");
                    None
                }
            };
            match ytm::report_play(&this.api, &id, sts).await {
                Ok(w) => {
                    log::debug!("reported play of {id}");
                    this.report_watchtime(&id, generation, w).await;
                }
                Err(e) => log::warn!("couldn't report play of {id}: {e:#}"),
            }
        });
    }

    /// Report how much of play `generation` is heard, on the web player's schedule
    /// (10, 20 and 30 s in, then every 40 s), with a last report once it ends or is left.
    /// Each covers the stretch played since the one before; time paused doesn't count.
    async fn report_watchtime(&self, id: &str, generation: u64, w: ytm::Watchtime) {
        // Reported as the sign-in and channel that started it, or not at all.
        let epoch = self.api.epoch();
        let status = &self.audio.status;
        let started = std::time::Instant::now();
        let mut flush = w.flush_at.iter().copied();
        let mut due = flush.next().unwrap_or(w.flush_every);
        // The stretch not yet reported, and where the song was at the last check.
        let pos = || status.position().as_secs_f64();
        let (mut from, mut at) = (pos(), pos());
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let gone = status.wanted_gen.load(Ordering::Relaxed) != generation;
            if !gone {
                let now = pos();
                // A seek starts a new stretch.
                if now < at || now > at + 5.0 {
                    from = now;
                }
                at = now;
            }
            let elapsed = started.elapsed().as_secs();
            if !gone && elapsed < due {
                continue;
            }
            if self.api.epoch() != epoch {
                log::debug!("stopped reporting listening time of {id}: the account or channel changed");
                return;
            }
            if at > from || gone {
                if let Err(e) = ytm::report_watchtime(&self.api, &w, from, at, started.elapsed().as_secs_f64(), gone).await {
                    log::warn!("couldn't report listening time of {id}: {e:#}");
                }
                from = at;
            }
            if gone {
                log::debug!("reported listening time of {id}");
                return;
            }
            due = flush.next().unwrap_or(due + w.flush_every);
        }
    }

    /// Resolve a stream URL and start downloading it into a new buffer (just its start,
    /// for a prefetch, until playback opens it).
    /// A downloaded song opens from its file.
    /// The song version of the music video `listed`, when `song_of` asks for one: from
    /// this session's lookups, YouTube's own pair (Premium), or a sure signed-out search
    /// match. `None` when there's none, it isn't found within `wait`, or the music video
    /// is downloaded (that file plays, offline too). A failed lookup isn't remembered,
    /// so the next play tries again.
    async fn song_version(&self, listed: &str, song_of: Option<&Track>, wait: std::time::Duration) -> Option<Track> {
        // A local song is never a music video: there's nothing to look up.
        if crate::local::is_local(listed) {
            return None;
        }
        let video = song_of.filter(|t| t.id == listed && t.music_video)?;
        if crate::downloads::path(listed).is_some() {
            return None;
        }
        // Its song version downloaded from Now playing: from the file, no lookup (offline too).
        let clean = self.clean.load(Ordering::Relaxed);
        if let Some(song) = crate::downloads::song_for(listed).filter(|s| !(clean && s.explicit)) {
            return Some(song);
        }
        let start = std::time::Instant::now();
        // Premium gets YouTube's own pair; a search needs the video's length to be sure.
        // The check counts toward the wait (the first one after launch asks YouTube): not
        // back in time, this lookup searches. It finishes anyway, for the next song.
        let premium = match self.api.account() {
            Some(session) => {
                let this = self.clone();
                let check = tokio::spawn(async move { this.is_premium(&session).await });
                tokio::time::timeout(wait, check).await.is_ok_and(|p| p.unwrap_or(false))
            }
            None => false,
        };
        if !premium && (video.duration.is_none() || video.artists.is_empty()) {
            return None;
        }
        let cell = {
            let mut songs = self.songs.lock().unwrap();
            let key = format!("{listed} {premium} {clean}");
            match songs.get(&key) {
                Some(cell) => cell.clone(),
                None => {
                    if songs.len() >= 1000 {
                        // Keeps the lookups still running.
                        songs.retain(|_, c| !c.initialized());
                    }
                    songs.entry(key).or_default().clone()
                }
            }
        };
        // Its own task: when the wait runs out the lookup still finishes, so the next play
        // of this video finds the song in the cell.
        let (this, video) = (self.clone(), video.clone());
        let lookup = tokio::spawn(async move {
            cell.get_or_try_init(|| async {
                let found = this.look_up_song(&video, premium, clean).await?;
                match &found {
                    Some(s) => log::info!("song version of {} \"{}\": {} \"{}\"", video.id, video.title, s.id, s.title),
                    None => log::info!("song version of {} \"{}\": none found", video.id, video.title),
                }
                anyhow::Ok(found)
            })
            .await
            .cloned()
        });
        match tokio::time::timeout(wait.saturating_sub(start.elapsed()), lookup).await {
            Ok(Ok(Ok(found))) => found,
            Ok(Ok(Err(e))) => {
                log::debug!("song version of {listed}: {e:#}");
                None
            }
            Ok(Err(e)) => {
                log::debug!("song version of {listed}: lookup stopped: {e}");
                None
            }
            Err(_) => {
                log::debug!("song version of {listed}: not found in {wait:?}, playing the music video");
                None
            }
        }
    }

    /// clean: only a song that isn't explicit.
    async fn look_up_song(&self, video: &Track, premium: bool, clean: bool) -> anyhow::Result<Option<Track>> {
        if premium {
            match ytm::paired_song(&self.api, &video.id).await {
                // YouTube pairs every music video that has a song; trust it when it says none.
                Ok(found) if !(clean && found.as_ref().is_some_and(|s| s.explicit)) => return Ok(found),
                // Paired with its explicit version: a search may find the clean one.
                Ok(_) => {}
                Err(e) => log::debug!("song pair of {}: {e:#}; searching instead", video.id),
            }
        }
        ytm::searched_song(&self.api, video, clean).await
    }

    async fn open_stream(&self, video_id: &str, prefetch: bool, track: Option<&Track>) -> anyhow::Result<Opened> {
        let (found, deferred) = self.find_stream(video_id, track, prefetch).await?;
        Ok(self.start_stream(video_id, found, prefetch, deferred))
    }

    /// The saved download, a file of this computer's, or a stream URL to download from.
    /// `prefetch`: only somewhere to start is needed, so an addon rendition that has to
    /// be fetched and decoded whole is left for the play.
    async fn find_stream(&self, video_id: &str, track: Option<&Track>, prefetch: bool) -> anyhow::Result<(Found, DeferredAddons)> {
        let id = video_id.to_owned();
        if let Some(shared) = tokio::task::spawn_blocking(move || crate::downloads::open(&id).or_else(|| crate::local::open(&id))).await? {
            return Ok((Found::Saved(shared), None));
        }
        // With "play YouTube first" on, the addons are left to the background upgrade
        // instead of the play path — unless YouTube itself is turned off, in which case
        // pre-YouTube sources are the only way to play the track. The kept copy of a
        // played song is read inside resolve's YouTube arm: it's YouTube's own, so a
        // source above with the song still plays its copy first.
        let allow_hires = self.allow_direct();
        let mut deferred = None;
        let found = self.resolve(video_id, false, track, allow_hires, prefetch, &[], &mut deferred).await?;
        Ok((found, deferred))
    }

    /// The kept copy of a played song (Settings › Storage › Keep played songs on disk),
    /// when the setting is on and the copy is of the quality the play wants.
    async fn kept_copy(&self, video_id: &str) -> anyhow::Result<Option<Arc<Shared>>> {
        if self.audio_cache.load(Ordering::Relaxed) == 0 {
            return Ok(None);
        }
        // High quality with Premium plays the web player's stream: a standard copy isn't it.
        let want_premium = self.hq.load(Ordering::Relaxed) && !self.known_not_premium() && matches!(self.api.account(), Some(session) if self.is_premium(&session).await);
        let (dir, id) = (self.data_dir.clone(), video_id.to_owned());
        tokio::task::spawn_blocking(move || crate::audio_cache::open(&dir, &id, want_premium)).await.map_err(anyhow::Error::from)
    }

    async fn startup_addon(&self, video_id: &str, deferred: &(Vec<Arc<hires::Client>>, Track)) -> Option<Found> {
        if !self.allow_direct() || !self.source_on(MusicSource::Addons) || self.reverted.lock().unwrap().contains(video_id) {
            return None;
        }
        let (sources, track) = deferred;
        self.lookup_hires(sources, track, hires::Lookup::Startup).await.map(|s| Found::Url(Source::HiRes, s))
    }

    fn start_stream(&self, video_id: &str, found: Found, prefetch: bool, deferred: DeferredAddons) -> Opened {
        let (source, s) = match found {
            Found::Saved(shared) => return (shared, Source::Feed, None, None),
            Found::Url(source, s) => (source, s),
        };
        // Atmos arrives already decoded: a complete buffer, no download to run.
        if let Some(data) = s.data {
            return (Shared::from_rendition(data, s.loudness_db, s.format, s.info), source, deferred, None);
        }
        match (&s.starts, &s.media) {
            (Some(starts), _) => log::info!("stream {video_id}: {} segments from {source:?}", starts.len()),
            (None, _) => log::info!("stream {video_id}: {} bytes {} from {source:?}", s.size, s.kind()),
        }
        let shared = s.buffer(prefetch);
        if source == Source::YtDlpAfterBotCheck {
            shared.mark_after_bot_check();
        }
        let refresh = Some(self.refresher(source, video_id, &s));
        let fallback = s.fallback;
        let (this, buffer, id) = (self.clone(), shared.clone(), video_id.to_owned());
        // A Clear cache from here on means this stream isn't kept.
        let epoch = crate::audio_cache::epoch(&self.data_dir);
        // The fork's own sources (an addon's, JioSaavn's, a podcast's) aren't kept: their
        // copy would stand in for their source's own serving, before the priority that
        // picks it. The web player's stream is Premium's, which a copy read back says.
        let premium = source == Source::WebMusic;
        let keepable = matches!(source, Source::WebMusic | Source::VisionOs | Source::YtDlp | Source::YtDlpAfterBotCheck);
        self.rt.spawn(async move {
            stream::download(this.http(), s.media, s.user_agent, buffer.clone(), refresh, s.ranging).await;
            if keepable {
                this.keep_on_disk(id, buffer.clone(), epoch, premium);
            }
            // Fresh visionOS file URLs refused too: YouTube wants a PO token for them
            // here, past the first MiB. Its HLS segments play without one; the song
            // reopens where it stopped, and the rest of the session goes that way.
            if source == Source::VisionOs && buffer.refused() && !this.visionos_hls.swap(true, Ordering::Relaxed) {
                log::warn!("visionOS file streams are refused here past 1 MiB; playing HLS from now on");
            }
        });
        (shared, source, deferred, fallback)
    }

    /// Settings â€º Storage â€º Keep played songs on disk: keep `buffer`, `video_id`'s stream
    /// that's done downloading, if it's on and the stream came whole (`audio_cache::store`).
    /// `premium`: the signed-in web player's stream.
    fn keep_on_disk(&self, video_id: String, buffer: Arc<Shared>, epoch: u64, premium: bool) {
        let cap = self.audio_cache.load(Ordering::Relaxed);
        if cap == 0 {
            return;
        }
        let (dir, writes) = (self.data_dir.clone(), self.audio_cache_writes.clone());
        self.rt.spawn_blocking(move || {
            match crate::audio_cache::store(&dir, &video_id, &buffer, epoch, premium, || crate::downloads::path(&video_id).is_some()) {
                Ok(()) => {
                    if (writes.fetch_add(1, Ordering::Relaxed) + 1).is_multiple_of(crate::audio_cache::TRIM_EVERY) {
                        let (evicted, left) = crate::audio_cache::trim(&dir, cap);
                        log::info!("songs kept on disk: {evicted} trimmed, {left} bytes kept");
                    }
                }
                Err(why) => log::debug!("{video_id}: not kept on disk ({why:?})"),
            }
        });
    }

    /// Resolves a fresh URL from the same source and format, for a download that got a 403.
    fn refresher(&self, source: Source, video_id: &str, stream: &ResolvedStream) -> stream::Refresh {
        let (this, id) = (self.clone(), video_id.to_owned());
        let (format, size, selection) = (stream.format.clone(), stream.size, stream.selection.clone());
        let starts = stream.starts.as_deref().map(Arc::<[f64]>::from);
        let once = matches!(&selection, Some(RefreshSelection::Addon(_)));
        stream::Refresh { once, callback: Arc::new(move || {
            let (this, id, format, selection, starts) = (this.clone(), id.clone(), format.clone(), selection.clone(), starts.clone());
            Box::pin(async move {
                let (media, refreshed_format, refreshed_size) = match selection {
                    Some(RefreshSelection::Provider(provider)) => {
                        let (url, format, size) = provider.refresh(&this.http()).await?;
                        (stream::Media::File(url), format, size)
                    }
                    Some(RefreshSelection::Addon(addon)) => {
                        let s = tokio::time::timeout(HIRES_WAIT, addon.refresh(&this.http())).await
                            .map_err(|_| anyhow::anyhow!("addon playback refresh timed out"))??;
                        let media = match s.segments {
                            Some((urls, fresh_starts)) => {
                                anyhow::ensure!(starts.as_deref() == Some(fresh_starts.as_slice()), "the DASH timeline changed");
                                stream::Media::Segments(urls)
                            }
                            None => stream::Media::File(s.url),
                        };
                        (media, s.format, s.size)
                    }
                    None => {
                        let s = this.resolve_from(source, &id, format.clone()).await?;
                        anyhow::ensure!(same_segments(source, starts.as_deref(), s.starts.as_deref()), "the stream changed segment boundaries");
                        (s.media, s.format, s.size)
                    }
                };
                // The buffer is laid out for the format it started with.
                anyhow::ensure!(refreshed_format == format, "the stream changed format");
                // A podcast host may put other ads in, which makes another file.
                anyhow::ensure!(refreshed_size == size, "the stream changed size");
                Ok(media)
            })
        }) }
    }

    /// Download a song into the downloads folder, at the best quality the account gets.
    /// `behind_player`: each part waits while the playing song still needs some of its own.
    /// Returns the file, and whether this saved it (false: it was there already).
    async fn download(&self, t: &Track, for_video: Option<String>, behind_player: bool) -> anyhow::Result<(PathBuf, bool)> {
        // One save of a song at a time: one on its way already, this waits and takes its file.
        let _saving = loop {
            if self.batch.lock().unwrap().saving.insert(t.id.clone()) {
                break Saving(self.batch.clone(), t.id.clone());
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        };
        if let Some(path) = reuse_download(&t.id, for_video.clone()).await {
            crate::audio_cache::remove(&self.data_dir, &t.id);
            return Ok((path, false));
        }
        // As the setting is now: a change while this one downloads is for the next.
        let format = crate::downloads::format();
        let found = self.resolve(&t.id, true, Some(t), false, false, &[], &mut None).await?;
        // `best` never reads the kept copy, so this is always the network's own stream.
        let (source, s) = match found {
            Found::Url(source, s) => (source, s),
            Found::Saved(_) => unreachable!("a download never takes the kept copy"),
        };
        log::info!("download {}: {} bytes from {source:?}", t.id, s.size);
        // Downloads stay on the file stream: they're saved as the .m4a it is, or
        // converted to an .mp3.
        anyhow::ensure!(s.starts.is_none(), "downloads need the file stream");
        // Saved as a tagged .m4a or .mp3, which a feed's MP3 isn't.
        anyhow::ensure!(!matches!(s.media, stream::Media::Feed(_)), "episodes of podcasts added by RSS can't be downloaded");
        let shared = s.buffer(false);
        let ahead: Option<stream::Ahead> = behind_player.then(|| {
            let current = self.current.clone();
            Arc::new(move || current.lock().unwrap().as_ref().map(|(_, s)| s.clone())) as stream::Ahead
        });
        let refresh = Some(self.refresher(source, &t.id, &s));
        stream::download_behind(self.http(), s.media, s.user_agent, shared.clone(), refresh, s.ranging, ahead).await;
        if let Some(e) = shared.error() {
            anyhow::bail!("{e}");
        }
        let mut audio = shared.bytes().ok_or_else(|| anyhow::anyhow!("the download stopped early"))?;
        if format == crate::downloads::FileFormat::Mp3 {
            // Encoding takes a core for a second or two a song: an album's worth at once
            // would take them all, playback's too.
            static ENCODING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
            let _turn = ENCODING.acquire().await?;
            let started = std::time::Instant::now();
            audio = tokio::task::spawn_blocking(move || crate::mp3::encode_mp3(audio)).await??;
            log::info!("download {}: converted to MP3 in {:.1?}", t.id, started.elapsed());
        }
        let cover = match model::pick(&t.thumbs, 120).map(|u| sized(u, 1200)) {
            Some(url) => async { self.http().get(url).send().await?.error_for_status()?.bytes().await }.await.ok().map(|b| b.to_vec()),
            None => None,
        };
        let (t, duration_ms, loudness) = (t.clone(), shared.duration_ms, shared.loudness_db);
        let id = t.id.clone();
        let path = tokio::task::spawn_blocking(move || crate::downloads::save(&t, &audio, duration_ms, loudness, cover, for_video)).await??;
        // Downloaded now: that's what plays, and a copy kept on disk would only take room.
        crate::audio_cache::remove(&self.data_dir, &id);
        Ok((path, true))
    }

    /// Queue the songs of an album, playlist or selection that aren't downloaded yet (see
    /// `Req::DownloadMany`) and start downloading them. Every run as it stands goes to the
    /// UI from here, in order with the workers' updates; a large one is asked about first.
    async fn queue_downloads(&self, target: Option<Target>, title: String, tracks: Option<Vec<Track>>, confirmed: bool, me: bool) -> anyhow::Result<Option<Resp>> {
        let (title, tracks) = match (tracks, &target) {
            (Some(tracks), _) => (title, tracks),
            (None, Some(Target::Album(id))) => ytm::album(&self.api, id).await.map(|c| (c.title, c.tracks))?,
            (None, Some(Target::Playlist(id))) => ytm::playlist(&self.api, id, me, None).await.map(|c| (c.title, c.tracks))?,
            (None, _) => anyhow::bail!("nothing to download"),
        };
        // An empty playlist (from its card, which can't tell): nothing to run.
        if tracks.is_empty() {
            let _ = self.tx.send(Resp::Error(format!("\u{201c}{title}\u{201d} has no songs to download")));
            return Ok(None);
        }
        let key = match &target {
            Some(Target::Album(id) | Target::Playlist(id)) => Some(id.clone()),
            _ => None,
        };
        // Each song once. Looking for their files is disk work.
        let (listed, todo) = tokio::task::spawn_blocking(move || {
            let mut seen = std::collections::HashSet::new();
            let listed: Vec<Track> = tracks.into_iter().filter(|t| seen.insert(t.id.clone())).collect();
            let todo: Vec<Track> = listed.iter().filter(|t| !is_downloaded(t)).cloned().collect();
            (listed, todo)
        })
        .await?;
        if !confirmed {
            // Those on their way for this run already aren't asked about again.
            let new = {
                let q = self.batch.lock().unwrap();
                todo.iter().filter(|t| key.as_ref().is_none_or(|k| !q.wanted.get(&t.id).is_some_and(|ks| ks.contains(k)))).count()
            };
            if new > LARGE_DOWNLOAD {
                return Ok(Some(Resp::ConfirmDownload { target, title, count: new, tracks: listed }));
            }
        }
        let skipped = listed.len() - todo.len();
        let mut q = self.batch.lock().unwrap();
        let (key, queued) = q.add(key, title, listed.len(), todo);
        log::info!("download {key}: {queued} songs queued, {skipped} downloaded already");
        for _ in 0..q.more_workers() {
            let this = self.clone();
            tokio::spawn(async move { this.download_worker().await });
        }
        let _ = self.tx.send(q.snapshot());
        drop(q);
        self.wake();
        Ok(None)
    }

    /// Download queued songs, one after another, until none are left.
    async fn download_worker(&self) {
        loop {
            let next = self.batch.lock().unwrap().next();
            let Some(t) = next else { return };
            // On a task of its own, so a panic in it fails this song, not the whole queue.
            let (this, song) = (self.clone(), t.clone());
            let result = tokio::spawn(async move { this.download_listed(&song).await }).await.unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
            if let Err(e) = &result {
                log::warn!("download {}: {e:#}", t.id);
            }
            {
                let mut q = self.batch.lock().unwrap();
                q.finish(&t, &result);
                let _ = self.tx.send(q.snapshot());
            }
            self.wake();
        }
    }

    /// One song of a run, behind the playing song, unless it's downloaded by now. A music
    /// video saves its song version (with none found it isn't downloaded). True once saved.
    async fn download_listed(&self, t: &Track) -> anyhow::Result<bool> {
        let (song, for_video) = match t.music_video {
            true => (self.song_version(&t.id, Some(t), PREFETCH_SONG_WAIT).await.ok_or_else(|| anyhow::anyhow!("no song version of this music video"))?, Some(t.id.clone())),
            false => (t.clone(), None),
        };
        // Its song is downloaded already: the video plays that file too.
        if reuse_download(&song.id, for_video.clone()).await.is_some() {
            return Ok(false);
        }
        if !self.download(&song, for_video, true).await?.1 {
            // Saved meanwhile by another download, lyrics and all.
            return Ok(false);
        }
        // Its lyrics too, for offline: before the next song, so a long run doesn't pile them up.
        let found = self.lyrics_for(&song).await.0.sources.len();
        log::info!("download {}: lyrics from {found} source(s) kept", song.id);
        Ok(true)
    }

    /// Stop downloading the run `key`: its waiting songs are dropped (unless another run
    /// wants them too), and the ones downloading now finish.
    pub fn cancel_downloads(&self, key: &str) {
        {
            let mut q = self.batch.lock().unwrap();
            if !q.cancel(key) {
                return;
            }
            let _ = self.tx.send(q.snapshot());
        }
        log::info!("download {key}: cancelled");
        self.wake();
    }

    /// Find a stream URL, trying the sources in the order Settings › Music sources
    /// lists them: the first one that has the song plays its copy, and when none does
    /// (or the song was sent back to YouTube audio), YouTube plays. `best` (downloads)
    /// takes the high quality stream whatever the setting, and waits for the solver it
    /// needs, and downloads always come from YouTube. Playback takes Opus where there
    /// is one (Premium's 774 at ~256 kbps, else 251); downloads stay AAC, which saves
    /// as a tagged .m4a.
    /// `allow_hires`: the sources before YouTube are tried (playback only).
    /// `failed`: sources whose streams already failed to decode on this play.
    async fn resolve(&self, video_id: &str, best: bool, track: Option<&Track>, allow_hires: bool, prefetch: bool, failed: &[MusicSource], deferred_addons: &mut DeferredAddons) -> anyhow::Result<Found> {
        let youtube = best || self.source_on(MusicSource::Youtube);
        let reverted = self.reverted.lock().unwrap().contains(video_id);
        if allow_hires
            && !reverted
            && let Some(track) = track
        {
            // Snapshotted first: the read guard must not live across the awaits below.
            let sources = self.sources.read().unwrap().clone();
            let has_addons = !self.hires.read().unwrap().is_empty();
            let has_fallback = youtube || sources.iter().any(|&(kind, on)| on && !matches!(kind, MusicSource::Addons | MusicSource::Youtube));
            let lookup = if prefetch { hires::Lookup::Prefetch } else if has_fallback || !failed.is_empty() { hires::Lookup::Playback } else { hires::Lookup::Startup };
            for (i, &(kind, on)) in sources.iter().enumerate() {
                if !on || kind == MusicSource::Youtube || failed.contains(&kind) {
                    continue;
                }
                let has_fallback_after = has_runnable_fallback_after(youtube, &sources[i + 1..], failed, has_addons);
                let provider_wait = if has_fallback_after { DIRECT_PROVIDER_WAIT } else { UPGRADE_WAIT };
                let started = std::time::Instant::now();
                let found = match kind {
                    MusicSource::Addons if deferred_addons.is_some() => continue,
                    MusicSource::Addons => {
                        let sources = self.hires.read().unwrap().clone();
                        if sources.is_empty() {
                            continue;
                        }
                        let found = self.lookup_hires(&sources, track, lookup).await.map(|s| (Source::HiRes, s));
                        if found.is_none() && matches!(lookup, hires::Lookup::Playback | hires::Lookup::Prefetch) {
                            *deferred_addons = Some((sources, track.clone()));
                        }
                        found
                    }
                    MusicSource::JioSaavn => tokio::time::timeout(provider_wait, self.from_jiosaavn(track)).await.ok().flatten().map(|s| (Source::Provider(kind), s)),
                    MusicSource::Youtube => continue,
                };
                if let Some((source, s)) = found {
                    match s.info.as_ref() {
                        Some(info) => log::info!("{video_id}: {} audio from {}", info.badge(), info.source),
                        None => log::info!("{video_id}: played from {} ({:.1}s)", kind.label(), started.elapsed().as_secs_f32()),
                    }
                    return Ok(Found::Url(source, s));
                }
                log::info!("{video_id}: {} had nothing ({:.1}s)", kind.label(), started.elapsed().as_secs_f32());
            }
        }
        // Downloads always come from YouTube. For playback, try it if enabled
        // before going back to any addons whose manifest renditions were deferred.
        // The kept copy answers in the YouTube stream's place — it is YouTube's own,
        // never a stand-in for the sources above it (the priority list is Settings'
        // promise) — and only for playback: a download saves its own file.
        let result = if youtube {
            if !best && let Some(shared) = self.kept_copy(video_id).await? {
                Ok(Found::Saved(shared))
            } else {
                self.resolve_youtube(video_id, best).await.map(|(source, s)| Found::Url(source, s))
            }
        } else {
            Err(anyhow::anyhow!("YouTube Music is switched off in Settings \u{203a} Music sources, and no source before it has the song"))
        };
        if result.is_err()
            && !prefetch
            && failed.is_empty()
            && let Some((sources, track)) = deferred_addons.take()
            && let Some(stream) = self.lookup_hires(&sources, &track, hires::Lookup::Startup).await
        {
            return Ok(Found::Url(Source::HiRes, stream));
        }
        result
    }

    async fn resolve_youtube(&self, video_id: &str, best: bool) -> anyhow::Result<(Source, ResolvedStream)> {
        let hq = best || self.hq.load(Ordering::Relaxed);
        if best
            && !self.jsc.ready()
            && let Some(session) = self.api.account()
            && self.is_premium(&session).await
            && let Err(e) = self.jsc.warm(&self.http()).await
        {
            log::warn!("solver warm-up failed: {e:#}");
        }
        // High quality needs the signed-in player's solver. Until it's prepared (a new
        // install, a new player version: ~5 s or more), play standard quality at once.
        // Without Premium it's never prepared, and standard quality is all there is.
        let solver_ready = self.jsc.ready();
        // The signed-in web player's own refusal, when it already answered for this song:
        // it isn't asked again below.
        let mut web_refused = false;
        if hq && !solver_ready && self.api.account().is_some() && !self.known_not_premium() {
            log::info!("{video_id}: solver not ready yet, standard quality for now");
            self.warm_signed_in();
        }
        if hq
            && solver_ready
            && let Some(session) = self.api.account()
            && self.is_premium(&session).await
        {
            // Premium plays Opus (774, ~256 kbps) where there is one; downloads stay AAC,
            // which saves as a tagged .m4a.
            match self.resolve_from(Source::WebMusic, video_id, if best { stream::Format::Aac } else { stream::Format::Opus }).await {
                Ok(s) => return Ok((Source::WebMusic, s)),
                // Not fatal: the usual 128 kbps stream still plays. The player's own
                // refusal means it isn't asked again below (web_refused).
                Err(e) => {
                    web_refused = e.downcast_ref::<innertube::Refused>().is_some();
                    log::warn!("high quality stream failed for {video_id} ({e:#}); using standard quality");
                }
            }
        }
        let opus = if best { stream::Format::Aac } else { stream::Format::Opus };
        // Downloads stay on the file stream: they're saved as the .m4a it is.
        if !best && self.visionos_hls.load(Ordering::Relaxed) {
            match self.resolve_from(Source::VisionOsHls, video_id, stream::Format::Aac).await {
                Ok(s) => return Ok((Source::VisionOsHls, s)),
                // The signed-in paths below take it.
                Err(e) if needs_account(&e) => {}
                Err(e) => log::warn!("HLS stream failed for {video_id} ({e:#}); trying the file stream"),
            }
        }
        match self.resolve_from(Source::VisionOs, video_id, opus).await {
            Ok(s) => Ok((Source::VisionOs, s)),
            // Age-restricted or Premium-only songs need the signed-in players; any other
            // failure gets the same cascade, so one player's answer failing doesn't skip
            // a song another can still serve. (The addons were asked before this: their
            // miss fell through to here.)
            Err(e) => {
                let restricted = needs_account(&e);
                if restricted {
                    log::info!("{video_id} needs a signed-in player ({e:#})");
                } else {
                    log::info!("{video_id}: the public player failed ({e:#}); trying the signed-in players");
                }
                let Some(session) = self.api.account() else {
                    // Nothing signed in to fall back on: the public player's answer stands.
                    return Err(if restricted { anyhow::anyhow!("sign in to play this song") } else { e });
                };
                if self.is_premium(&session).await && !web_refused {
                    match self.resolve_from(Source::WebMusic, video_id, if best { stream::Format::Aac } else { stream::Format::Opus }).await {
                        Ok(s) => return Ok((Source::WebMusic, s)),
                        Err(e) => log::warn!("web music player failed ({e:#}); using yt-dlp"),
                    }
                }
                // An episode of a podcast added by RSS: YouTube doesn't have its audio,
                // and visionOS answers as for a video that's gone. The web player has
                // its file, signed in, Premium or not.
                if let Some(s) = self.rss_episode(&session, video_id).await? {
                    return Ok((Source::Feed, s));
                }
                // The bot check the backup stream is for: Safari's HLS plays it through.
                let blocked = bot_check(&e);
                if !best && self.backup_stream.load(Ordering::Relaxed) && blocked {
                    match self.resolve_from(Source::SafariHls, video_id, stream::Format::Aac).await {
                        Ok(s) => return Ok((Source::SafariHls, s)),
                        Err(e) => log::warn!("Safari HLS failed for {video_id} ({e:#}); trying the file stream"),
                    }
                }
                let source = if blocked { Source::YtDlpAfterBotCheck } else { Source::YtDlp };
                Ok((source, self.resolve_from(source, video_id, stream::Format::Aac).await?))
            }
        }
    }

    /// The feed's file when `video_id` is an episode of a podcast added by RSS, `None`
    /// for anything else. The web player's refusal is only logged: the caller has its own
    /// error to give.
    async fn rss_episode(&self, session: &webmusic::Session, video_id: &str) -> anyhow::Result<Option<ResolvedStream>> {
        match session.feed(&self.http(), &self.jsc, video_id).await {
            Ok(Some(feed)) => self.feed_stream(feed).await.map(Some),
            Ok(None) => Ok(None),
            Err(e) => {
                log::info!("{video_id}: web player: {e:#}");
                Ok(None)
            }
        }
    }

    /// `format`: the container the caller needs (the visionOS player picks Opus or AAC
    /// from it; Premium's web player takes Opus to mean its 774, ~256 kbps, where there
    /// is one). The hi-res source re-resolves by searching for `track` again.
    async fn resolve_from(&self, source: Source, video_id: &str, format: stream::Format) -> anyhow::Result<ResolvedStream> {
        let plain = |s: innertube::Stream, ua: &str| ResolvedStream {
            media: stream::Media::File(s.url),
            starts: None,
            size: s.size,
            duration_ms: s.duration_ms,
            user_agent: ua.to_owned(),
            loudness_db: s.loudness_db,
            format: stream::Format::from_opus(s.opus),
            info: None,
            ranging: stream::Ranging::Query,
            data: None,
            selection: None,
            fallback: None,
        };
        Ok(match source {
            Source::VisionOs => plain(self.visionos_stream(video_id, format == stream::Format::Opus).await?, innertube::UA),
            Source::VisionOsHls => {
                let s = self.visionos_hls(video_id).await?;
                let (starts, urls) = s.segments.into_iter().unzip();
                ResolvedStream { media: stream::Media::Segments(urls), starts: Some(starts), size: 0, duration_ms: s.duration_ms, user_agent: innertube::UA.to_owned(), loudness_db: s.loudness_db, format: stream::Format::Aac, info: None, ranging: stream::Ranging::Query, data: None, selection: None, fallback: None }
            }
            Source::WebMusic => {
                let session = self.api.account().ok_or_else(|| anyhow::anyhow!("signed out"))?;
                match session.audio_stream(&self.http(), &self.jsc, video_id, format == stream::Format::Opus).await? {
                    webmusic::Audio::YouTube(s) => plain(s, webmusic::UA),
                    webmusic::Audio::Feed(feed) => self.feed_stream(feed).await?,
                }
            }
            Source::Feed => {
                let session = self.api.account().ok_or_else(|| anyhow::anyhow!("signed out"))?;
                let feed = session.feed(&self.http(), &self.jsc, video_id).await?.ok_or_else(|| anyhow::anyhow!("not an RSS podcast episode"))?;
                self.feed_stream(feed).await?
            }
            Source::YtDlp | Source::YtDlpAfterBotCheck | Source::SafariHls => {
                let session = self.api.account().ok_or_else(|| anyhow::anyhow!("sign in to play this song"))?;
                let format = if source == Source::SafariHls { ytdlp::Format::SafariHls } else { ytdlp::Format::File };
                let s = ytdlp::resolve(&self.http(), &self.data_dir, &session.cookie, video_id, format).await?;
                // Cookies Google replaced while yt-dlp used the session.
                self.api.keep(&session, s.replaced.iter().map(String::as_str));
                if format == ytdlp::Format::SafariHls {
                    let (segments, duration_ms) = crate::hls::safari_playlist(&self.http(), &s.url, &s.user_agent).await?;
                    let (starts, urls) = segments.into_iter().unzip();
                    ResolvedStream { media: stream::Media::TransportStream(urls), starts: Some(starts), size: 0, duration_ms, user_agent: s.user_agent, loudness_db: None, format: stream::Format::Aac, info: None, ranging: stream::Ranging::Query, data: None, selection: None, fallback: None }
                } else {
                    // yt-dlp's JSON doesn't carry YouTube's loudness figure.
                    ResolvedStream { media: stream::Media::File(s.url), starts: None, size: s.size, duration_ms: s.duration_ms, user_agent: s.user_agent, loudness_db: None, format: stream::Format::Aac, info: None, ranging: stream::Ranging::Query, data: None, selection: None, fallback: None }
                }
            }
            Source::HiRes | Source::Provider(_) => anyhow::bail!("no source selection to refresh"),
        })
    }

    /// An RSS podcast episode's file, fetched from where its redirects (trackers, mostly)
    /// end, so they aren't followed again for every range.
    async fn feed_stream(&self, feed: webmusic::Feed) -> anyhow::Result<ResolvedStream> {
        let (url, size) = stream::probe_feed(&self.http(), &feed.url, webmusic::UA).await?;
        log::info!("podcast feed file on {}", reqwest::Url::parse(&url).ok().as_ref().and_then(reqwest::Url::host_str).unwrap_or("?"));
        Ok(ResolvedStream {
            media: stream::Media::Feed(url),
            starts: None,
            size,
            duration_ms: feed.duration_ms,
            user_agent: webmusic::UA.to_owned(),
            loudness_db: None,
            format: stream::Format::File { hint: "mp3", mime: None },
            info: None,
            ranging: stream::Ranging::Header,
            data: None,
            selection: None,
            fallback: None,
        })
    }

    /// The listener's addons, searched together. Atmos leads when the preference is on,
    /// then hi-res/lossless; `None` when none of them has a copy (a miss, not a fault).
    async fn lookup_hires(&self, sources: &[Arc<hires::Client>], track: &Track, lookup: hires::Lookup) -> Option<ResolvedStream> {
        let enabled;
        let sources = if matches!(lookup, hires::Lookup::Startup) {
            if !self.source_on(MusicSource::Addons) || !self.allow_direct() {
                return None;
            }
            // Settings recreate clients when links change. Match the full link,
            // and use only clients from the current configuration.
            enabled = self.hires.read().unwrap().iter()
                .filter(|current| sources.iter().any(|captured| current.same_link(captured)))
                .cloned().collect::<Vec<_>>();
            enabled.as_slice()
        } else {
            sources
        };
        // Startup and prefetch are for a new play. Never carry a one-play
        // override into a queued repeat of the same song.
        let prefer_atmos = self.effective_prefer_atmos();
        let atmos = prefer_atmos && !self.song_quality.lock().unwrap().saved.contains_key(&track.id);
        let http = self.http();
        let budget = if matches!(lookup, hires::Lookup::Upgrade { .. } | hires::Lookup::AtmosRecheck) { UPGRADE_ADDON_WAIT } else { HIRES_WAIT };
        let deadline = tokio::time::Instant::now() + budget;
        // On Windows without an Atmos ask (non-immersive Auto, Stereo, or a saved
        // Lossless override), a verified Atmos copy an addon returns unsolicited
        // is a fallback behind lossless, not the winner by default.
        let policy = self.hires_policy(atmos);
        let mut found = hires::find_with_policy(&http, sources, track, atmos, deadline, lookup, policy).await;
        // Startup is the last source before a playback error. A saved preference
        // shouldn't make a Dolby-only song unplayable. Only an effective Atmos
        // preference asks for a Dolby-only fallback; Auto on a non-immersive
        // route must not send a new explicit Atmos search after a miss.
        if found.is_none() && prefer_atmos && !atmos && matches!(lookup, hires::Lookup::Startup) {
            // The stereo pass can spend its whole window waiting on one slow addon,
            // so the retry needs a budget of its own: an inherited deadline would
            // already be past, and a Dolby-only song would stay unplayable.
            let deadline = tokio::time::Instant::now() + budget;
            found = hires::find_with_policy(&http, sources, track, true, deadline, lookup, self.hires_policy(true)).await;
        }
        let Some(found) = found else {
            log::info!("hi-res: no copy of \"{}\" on {} source(s)", track.title, sources.len());
            return None;
        };
        Some(Self::addon_stream(found))
    }

    fn addon_stream(found: hires::Stream) -> ResolvedStream {
        let fallback = found.fallback.map(|s| Box::new(Self::addon_stream(*s)));
        let (media, starts) = match found.segments {
            Some((urls, starts)) => (stream::Media::Segments(urls), Some(starts)),
            None => (stream::Media::File(found.url), None),
        };
        ResolvedStream {
            media,
            starts,
            size: found.size,
            duration_ms: found.duration_ms,
            user_agent: hires::agent().to_owned(),
            loudness_db: None,
            format: found.format,
            info: Some(found.info),
            ranging: stream::Ranging::Header,
            data: found.data,
            selection: Some(RefreshSelection::Addon(found.selection)),
            fallback,
        }
    }

    /// JioSaavn's copy of `track`, `None` when it has none (a miss, not a fault).
    async fn from_jiosaavn(&self, track: &Track) -> Option<ResolvedStream> {
        let http = self.http();
        self.jiosaavn.find(&http, &providers::Query::of(track)).await.ok().flatten().map(provider_stream)
    }

    /// A song's music video: YouTube's own pair (Premium), or a sure signed-out search
    /// match, which doesn't know how the two line up.
    async fn music_video(&self, song: &Track) -> anyhow::Result<Option<ytm::MusicVideo>> {
        let premium = match self.api.account() {
            Some(session) => self.is_premium(&session).await,
            None => false,
        };
        if premium {
            match ytm::paired_video(&self.api, &song.id).await {
                // YouTube pairs every song that has a music video; trust it when it says none.
                Ok(found) => return Ok(found),
                Err(e) => log::debug!("video pair of {}: {e:#}; searching instead", song.id),
            }
        }
        let found = ytm::searched_video(&self.api, song).await?;
        match &found {
            Some(v) => log::info!("music video of {} \"{}\": {} \"{}\"", song.id, song.title, v.id, v.title),
            None => log::info!("music video of {} \"{}\": none found", song.id, song.title),
        }
        Ok(found.map(|video| ytm::MusicVideo { video, offset_ms: 0 }))
    }

    /// Get the signed-in playback path ready in the background, so the first Premium-only
    /// or age-restricted song doesn't wait for the Premium check or the solver setup that
    /// each new YouTube player version needs (~5 s, every few days).
    pub fn warm_signed_in(&self) {
        let this = self.clone();
        self.rt.spawn(async move {
            let Some(session) = this.api.account() else { return };
            if this.is_premium(&session).await
                && let Err(e) = this.jsc.warm(&this.http()).await
            {
                log::warn!("solver warm-up failed: {e:#}");
            }
        });
    }

    /// The Premium check has answered, and the account doesn't have it. Doesn't ask or
    /// wait: while a check is running, it's not known yet.
    fn known_not_premium(&self) -> bool {
        self.premium.try_lock().is_ok_and(|p| matches!(*p, Ok(false)))
    }

    /// [`Self::known_not_premium`], for the sign-in and channel of `epoch` only. A switch
    /// changes the epoch before it forgets the old account's answer.
    fn not_premium_as_of(&self, epoch: u64) -> bool {
        self.premium.try_lock().is_ok_and(|p| matches!(*p, Ok(false)) && self.api.epoch() == epoch)
    }

    /// Premium accounts can stream signed-in web player URLs without a PO token.
    async fn is_premium(&self, session: &webmusic::Session) -> bool {
        const PREMIUM_RETRY: std::time::Duration = std::time::Duration::from_secs(300);
        let mut premium = self.premium.lock().await;
        match *premium {
            Ok(p) => return p,
            Err(Some(at)) if at.elapsed() < PREMIUM_RETRY => return false,
            Err(_) => {}
        }
        match session.is_premium(&self.http()).await {
            Ok(p) => {
                log::info!("account has Premium: {p}");
                *premium = Ok(p);
                p
            }
            Err(e) => {
                log::warn!("Premium check failed: {e:#}");
                *premium = Err(Some(std::time::Instant::now()));
                false
            }
        }
    }

    async fn visionos_hls(&self, video_id: &str) -> anyhow::Result<innertube::HlsStream> {
        let vd = self.api.visitor_data(false).await?;
        match innertube::hls_audio(&self.http(), video_id, &vd).await {
            Ok(s) => Ok(s),
            Err(e) if needs_account(&e) => Err(e),
            Err(e) => {
                log::info!("visionOS player (HLS): {e:#}; retrying with new visitor data");
                let vd = self.api.visitor_data(true).await?;
                innertube::hls_audio(&self.http(), video_id, &vd).await
            }
        }
    }

    async fn visionos_stream(&self, video_id: &str, opus: bool) -> anyhow::Result<innertube::Stream> {
        let vd = self.api.visitor_data(false).await?;
        match innertube::audio_stream(&self.http(), video_id, &vd, opus).await {
            Ok(s) => Ok(s),
            Err(e) if needs_account(&e) => Err(e),
            Err(e) => {
                // A stale/flagged visitor ID is the usual cause; retry once with a fresh one.
                log::info!("visionOS player: {e:#}; retrying with new visitor data");
                let vd = self.api.visitor_data(true).await?;
                innertube::audio_stream(&self.http(), video_id, &vd, opus).await
            }
        }
    }

    /// Webview profile used by the sign-in window.
    pub fn login_profile(&self) -> PathBuf {
        self.data_dir.join("webview")
    }

    /// Report an error from outside the request flow (e.g. the sign-in window).
    pub fn report_error(&self, msg: String) {
        let _ = self.tx.send(Resp::Error(msg));
        self.wake();
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    pub fn set_high_quality(&self, on: bool) {
        let mut prefetched = self.prefetched.lock().unwrap();
        if self.hq.swap(on, Ordering::Relaxed) != on {
            // The next song, fetched ahead in the old quality, is fetched again in the new
            // one. The revision is the fork's staleness guard for the backup stream;
            // High quality is a stream setting the same way, so it bumps it too.
            self.backup_stream_revision.fetch_add(1, Ordering::Relaxed);
            if let Some((_, (stream, ..))) = prefetched.take() {
                stream.cancel();
            }
            drop(prefetched);
            self.audio.status.staged_gen.store(0, Ordering::Release);
            self.audio.send(AudioCmd::ClearNext);
        }
    }

    /// The backup stream on or off. Off: a prefetch already opened with it is dropped,
    /// so it doesn't hand a song a stream the setting now refuses.
    pub fn set_backup_stream(&self, on: bool) {
        let mut prefetched = self.prefetched.lock().unwrap();
        if self.backup_stream.swap(on, Ordering::Relaxed) != on {
            self.backup_stream_revision.fetch_add(1, Ordering::Relaxed);
            if let Some((_, (stream, ..))) = prefetched.take() {
                stream.cancel();
            }
            drop(prefetched);
            self.audio.status.staged_gen.store(0, Ordering::Release);
            self.audio.send(AudioCmd::ClearNext);
            // The revision prevents reuse; keep the record for a racing promotion.
        }
    }

    /// Settings › Storage › Keep played songs on disk: `cap` bytes, 0 when off. Turned on or
    /// resized (and at startup), it's trimmed to fit, off the UI thread.
    pub fn set_audio_cache(&self, cap: u64) {
        let was = self.audio_cache.swap(cap, Ordering::Relaxed);
        if was == cap {
            return;
        }
        if cap == 0 {
            // A writer already queued read the old cap before this switch: bump the epoch,
            // so its `store` is dropped the way a Clear cache drops it. What's already on
            // disk stays — turning the setting off never deletes.
            crate::audio_cache::bump_epoch(&self.data_dir);
            return;
        }
        let dir = self.data_dir.clone();
        std::thread::spawn(move || {
            let (evicted, left) = crate::audio_cache::trim(&dir, cap);
            log::info!("songs kept on disk: {evicted} trimmed to fit {cap} bytes, {left} bytes kept");
        });
    }

    /// Explicit songs hidden, and whether YouTube's Restricted Mode is asked for as well.
    pub fn set_hide_explicit(&self, on: bool, restricted: bool) {
        self.clean.store(on, Ordering::Relaxed);
        self.api.set_restricted(on && restricted);
    }

    /// Prefer a Dolby Atmos rendition from the hi-res sources when they offer one.
    pub fn set_prefer_atmos(&self, on: bool) {
        self.atmos.store(on, Ordering::Relaxed);
    }

    /// The preference used by automatic lookups and upgrades. Windows follows
    /// the route in Auto mode; every other platform keeps the boolean setting.
    fn effective_prefer_atmos(&self) -> bool {
        #[cfg(windows)]
        {
            self.windows_policy().prefer_atmos()
        }
        #[cfg(not(windows))]
        {
            self.atmos.load(Ordering::Relaxed)
        }
    }

    /// The addon lookup preference for this request. Non-Windows platforms keep
    /// the ordinary policy; Windows holds unsolicited Atmos behind lossless when
    /// not asking for it, and skips it altogether under Stereo.
    fn hires_policy(&self, atmos: bool) -> hires::FindPolicy {
        #[cfg(windows)]
        {
            self.windows_policy().find_policy(atmos)
        }
        #[cfg(not(windows))]
        {
            let _ = atmos;
            hires::FindPolicy::default()
        }
    }

    /// The mode for an automatic or manual upgrade with no per-song override.
    fn automatic_upgrade_mode(&self) -> UpgradeMode {
        #[cfg(windows)]
        {
            self.windows_policy().upgrade_mode()
        }
        #[cfg(not(windows))]
        {
            UpgradeMode::Better
        }
    }

    /// Whether an in-flight upgrade still matches the current source policy.
    fn upgrade_mode_current(&self, mode: UpgradeMode) -> bool {
        match mode {
            UpgradeMode::Better | UpgradeMode::Lossless => true,
            UpgradeMode::DolbyFallback => self.effective_prefer_atmos(),
            UpgradeMode::Windows { prefer_atmos, allow_atmos_fallback, automatic } => {
                #[cfg(windows)]
                {
                    let policy = self.windows_policy();
                    policy.key() == (prefer_atmos, allow_atmos_fallback, automatic)
                        && mode.windows_route_matches(self.audio.status.windows_immersive())
                }
                #[cfg(not(windows))]
                {
                    let _ = (prefer_atmos, allow_atmos_fallback, automatic);
                    false
                }
            }
        }
    }

    #[cfg(windows)]
    fn windows_quality(&self) -> WindowsQuality {
        WindowsQuality::from_u8(self.windows.quality.load(Ordering::Acquire))
    }

    #[cfg(windows)]
    fn windows_policy(&self) -> WindowsPolicy {
        WindowsPolicy::new(
            self.windows_quality(),
            self.audio.status.windows_immersive(),
            self.audio.status.windows_dolby_decoders(),
        )
    }

    #[cfg(windows)]
    fn windows_note_playback(&self, generation: u64, video_id: &str) -> bool {
        // A route report that raced the start must not run a second lookup next
        // to the automatic upgrade that follows. Explicit song overrides keep
        // their own revision untouched. A stale callback leaves both the
        // revision and the applied policy of the newer play alone.
        let policy = self.windows_policy().key();
        let prefs = self.song_quality.lock().unwrap();
        let follow = prefs.choice(generation, video_id) == SongChoice::Follow;
        let status = &self.audio.status;
        self.windows.note_playback(&status.wanted_gen, &status.quality_revision, generation, video_id, policy, follow)
    }

    /// Choose how Windows picks between verified Atmos and lossless copies.
    /// The UI reports settled route/quality changes after its own debounce; an
    /// actual effective-policy change immediately invalidates queued upgrades
    /// for a current song following the default, while per-song overrides keep
    /// their own revision.
    #[cfg(windows)]
    pub fn set_windows_quality(&self, quality: WindowsQuality) {
        let before = self.windows_policy().key();
        let previous = self.windows.quality.swap(quality.as_u8(), Ordering::AcqRel);
        if previous == quality.as_u8() {
            return;
        }
        log::info!("windows audio quality: {quality:?}");
        if before == self.windows_policy().key() {
            return;
        }
        let generation = self.audio.status.wanted_gen.load(Ordering::Acquire);
        let current_id = {
            let current = self.current.lock().unwrap();
            match current.as_ref() {
                Some((id, stream)) if !stream.is_stopped() => Some(id.clone()),
                _ => None,
            }
        };
        let prefs = self.song_quality.lock().unwrap();
        if current_id.is_some_and(|id| prefs.choice(generation, &id) == SongChoice::Follow)
            && self.audio.status.wanted_gen.load(Ordering::Acquire) == generation
        {
            self.audio.status.quality_revision.fetch_add(1, Ordering::AcqRel);
        }
        drop(prefs);
        // The revision covers only the current song: a copy prefetched or staged
        // for the next one was prepared under the policy just rejected, so it
        // plays there only after a fresh fetch, like a high-quality toggle.
        let mut prefetched = self.prefetched.lock().unwrap();
        if let Some((_, (stream, ..))) = prefetched.take() {
            stream.cancel();
        }
        drop(prefetched);
        self.audio.status.staged_gen.store(0, Ordering::Release);
        self.audio.send(AudioCmd::ClearNext);
    }

    #[cfg(windows)]
    pub fn windows_route_policy_matches(&self, generation: u64, video_id: &str) -> bool {
        self.audio.status.wanted_gen.load(Ordering::Acquire) == generation
            && self.windows.policy_matches(generation, video_id, self.windows_policy().key())
    }

    #[cfg(windows)]
    pub fn windows_route_retry_pending(&self, generation: u64) -> bool {
        self.audio.status.wanted_gen.load(Ordering::Acquire) == generation && self.windows.retry_pending(generation)
    }

    /// A settled Windows route/capability/quality change during playback. The
    /// UI has already debounced the change; re-evaluate immediately once per new
    /// generation, track and effective policy, skipping local, reverted and
    /// per-song-overridden plays.
    #[cfg(windows)]
    pub fn windows_route_changed(&self, generation: u64, track: &crate::model::Track) {
        self.windows_route_evaluate(generation, track, false);
    }

    #[cfg(windows)]
    fn windows_route_evaluate(&self, generation: u64, track: &crate::model::Track, force: bool) {
        if crate::local::is_local(&track.id) || self.audio.status.wanted_gen.load(Ordering::Acquire) != generation {
            return;
        }
        let policy = self.windows_policy();
        let should_lookup = {
            let current = self.current.lock().unwrap();
            let Some((id, stream)) = current.as_ref() else { return };
            if id != &track.id || stream.is_stopped() {
                return;
            }
            windows_should_lookup(stream.info.as_ref(), policy.prefer_atmos())
        };
        let prefs = self.song_quality.lock().unwrap();
        if self.reverted.lock().unwrap().contains(&track.id) || prefs.choice(generation, &track.id) != SongChoice::Follow {
            return;
        }
        // A prepared or in-flight upgrade built for the old policy must not land
        // after the route changes. The engine checks this revision as well as
        // the backend's own checks, so no stale Atmos/lossless handoff survives.
        let status = &self.audio.status;
        let Some(revision) = self.windows.observe(&status.wanted_gen, &status.quality_revision, generation, &track.id, policy.key(), force) else {
            return;
        };
        drop(prefs);
        if !should_lookup {
            return;
        }
        let this = self.clone();
        let track = track.clone();
        self.rt.spawn(async move {
            // The route/quality may change again before this task runs: the
            // newer report bumped the revision or changed the policy key.
            if this.audio.status.wanted_gen.load(Ordering::Acquire) != generation
                || this.audio.status.quality_revision.load(Ordering::Acquire) != revision
                || this.windows_policy().key() != policy.key()
                || this.reverted.lock().unwrap().contains(&track.id)
                || this.song_choice(generation, &track.id) != SongChoice::Follow
            {
                this.windows_note_cancelled_policy(generation, &track.id, policy.key(), revision);
                return;
            }
            let playing = {
                let current = this.current.lock().unwrap();
                current.as_ref().is_some_and(|(id, stream)| id == &track.id && !stream.is_stopped())
            };
            if !playing {
                return;
            }
            this.try_upgrade_hires(&track.id, generation, &track, UpgradeRequest::WindowsRoute).await;
        });
    }

    /// After an accepted upgrade publishes, a route/quality change that arrived
    /// while it waited for the engine has left `current` describing the old copy.
    /// Re-evaluate the final policy against the copy now playing; an explicit
    /// per-song choice keeps owning its own lookup.
    #[cfg(windows)]
    fn windows_after_publish(&self, generation: u64, track: &crate::model::Track, mode: UpgradeMode, revision: u64) {
        if self.audio.status.wanted_gen.load(Ordering::Acquire) != generation {
            return;
        }
        let policy = self.windows_policy();
        let current_revision = self.audio.status.quality_revision.load(Ordering::Acquire);
        if !windows_policy_or_revision_changed(mode, policy, revision, current_revision) {
            return;
        }
        let should_lookup = {
            let current = self.current.lock().unwrap();
            let Some((id, stream)) = current.as_ref() else { return };
            if id != &track.id || stream.is_stopped() {
                return;
            }
            windows_should_lookup(stream.info.as_ref(), policy.prefer_atmos())
        };
        if !should_lookup {
            return;
        }
        if self.reverted.lock().unwrap().contains(&track.id) || self.song_choice(generation, &track.id) != SongChoice::Follow {
            return;
        }
        self.windows_route_evaluate(generation, track, true);
    }

    #[cfg(windows)]
    fn windows_note_cancelled_policy(&self, generation: u64, video_id: &str, lookup_policy: WindowsPolicyKey, revision: u64) {
        let current_policy = self.windows_policy().key();
        let prefs = self.song_quality.lock().unwrap();
        if prefs.choice(generation, video_id) != SongChoice::Follow || self.reverted.lock().unwrap().contains(video_id) {
            return;
        }
        let status = &self.audio.status;
        self.windows.mark_cancelled(&status.wanted_gen, generation, video_id, lookup_policy, current_policy, revision);
    }

    #[cfg(windows)]
    fn windows_note_cancelled(&self, generation: u64, video_id: &str, mode: UpgradeMode, revision: u64) {
        let Some(policy) = windows_policy_key(mode) else { return };
        self.windows_note_cancelled_policy(generation, video_id, policy, revision);
    }

    #[cfg(windows)]
    fn windows_note_cancelled_applied(&self, generation: u64, video_id: &str, revision: u64) {
        let prefs = self.song_quality.lock().unwrap();
        if prefs.choice(generation, video_id) != SongChoice::Follow || self.reverted.lock().unwrap().contains(video_id) {
            return;
        }
        let status = &self.audio.status;
        self.windows.mark_cancelled_applied(&status.wanted_gen, generation, video_id, revision);
    }

    /// The engine refused a handoff the policy had prepared: bounded, so a
    /// persistent open failure re-arms one settled re-evaluation, not one per
    /// refusal.
    #[cfg(windows)]
    fn windows_note_engine_rejected(&self, generation: u64, video_id: &str, mode: UpgradeMode, revision: u64) {
        let Some(policy) = windows_policy_key(mode) else { return };
        let current_policy = self.windows_policy().key();
        let prefs = self.song_quality.lock().unwrap();
        if prefs.choice(generation, video_id) != SongChoice::Follow || self.reverted.lock().unwrap().contains(video_id) {
            return;
        }
        let status = &self.audio.status;
        self.windows.mark_engine_rejected(&status.wanted_gen, generation, video_id, policy, current_policy, revision);
    }

    pub fn load_lossless_songs(&self, saved: &str) {
        *self.song_quality.lock().unwrap() = SongQuality::load(saved);
    }

    pub fn lossless_songs(&self) -> String {
        self.song_quality.lock().unwrap().encode()
    }

    pub fn song_choice(&self, generation: u64, id: &str) -> SongChoice {
        self.song_quality.lock().unwrap().choice(generation, id)
    }

    fn song_notice(&self, generation: u64, revision: u64, message: &str) {
        let _ = self.tx.send(Resp::SongQualityNotice { generation, revision, message: message.to_owned() });
        self.wake();
    }

    fn playing_lossless(&self, id: &str) -> bool {
        self.current.lock().unwrap().as_ref().is_some_and(|(current, stream)| current == id && lossless_stereo(stream.info.as_ref()))
    }

    fn begin_pending_commit(&self, generation: u64, conflicts: bool) -> u64 {
        self.pending_commit.lock().unwrap().begin(generation, conflicts)
    }

    fn end_pending_commit(&self, id: u64) {
        if self.pending_commit.lock().unwrap().end(id) {
            self.pending_changed.notify_waiters();
        }
    }

    fn has_pending_conflict(&self, generation: u64) -> bool {
        self.pending_commit.lock().unwrap().conflicts(generation)
    }

    async fn wait_for_pending_conflicts(&self, generation: u64) {
        loop {
            let notified = self.pending_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.has_pending_conflict(generation) {
                return;
            }
            notified.await;
        }
    }

    /// Whether resetting a per-song override to the default should look again
    /// for the stream the default policy prefers.
    fn follow_upgrade_wanted(&self, id: &str) -> bool {
        #[cfg(windows)]
        {
            let prefer_atmos = self.effective_prefer_atmos();
            let current = self.current.lock().unwrap();
            current.as_ref().is_none_or(|(current_id, stream)| current_id != id || windows_should_lookup(stream.info.as_ref(), prefer_atmos))
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            self.atmos.load(Ordering::Relaxed)
        }
    }

    pub fn choose_song_quality(&self, generation: u64, track: &Track, listed: &str, choice: SongChoice) {
        if self.audio.status.wanted_gen.load(Ordering::Acquire) != generation {
            return;
        }
        let revision = {
            let mut prefs = self.song_quality.lock().unwrap();
            prefs.choose(generation, &track.id, listed, choice);
            let revision = self.audio.status.quality_revision.fetch_add(1, Ordering::AcqRel) + 1;
            #[cfg(windows)]
            self.windows.note_revision(revision);
            revision
        };
        let want_lossless = choice != SongChoice::Follow;
        let done = match choice {
            SongChoice::Follow => tr!("player-format-reset"),
            SongChoice::Once => tr!("player-format-playing"),
            SongChoice::Always => tr!("player-format-saved"),
        };
        // A conflicting handoff (an Atmos upgrade, or any upgrade whose copy isn't
        // stereo lossless) may still be in flight or accepted but not yet published,
        // leaving the previous FLAC stream in `current`. Confirming Lossless against
        // that stale metadata would let the handoff take over after the choice. Fall
        // through so the lookup waits for it to settle and restores Lossless against
        // the copy actually playing. Preserve the shortcut when no such handoff exists.
        let pending_conflict = self.has_pending_conflict(generation);
        if want_lossless && self.playing_lossless(&track.id) && !pending_conflict {
            self.song_notice(generation, revision, done);
            return;
        }
        if !want_lossless {
            self.song_notice(generation, revision, done);
            if !self.follow_upgrade_wanted(&track.id) {
                return;
            }
        } else {
            self.upgrade_quality(&track.id);
            self.upgrade_quality(listed);
            self.song_notice(generation, revision, tr!("player-format-looking"));
        }
        let (this, track) = (self.clone(), track.clone());
        self.rt.spawn(async move {
            if want_lossless {
                // Wait for a conflicting handoff to publish or be rejected first:
                // otherwise the lookup can compare candidates with the stale FLAC
                // and finish just before the accepted Atmos commit lands.
                this.wait_for_pending_conflicts(generation).await;
                if this.audio.status.wanted_gen.load(Ordering::Acquire) != generation
                    || this.audio.status.quality_revision.load(Ordering::Acquire) != revision
                    || this.reverted.lock().unwrap().contains(&track.id)
                {
                    return;
                }
                if this.playing_lossless(&track.id) {
                    this.song_notice(generation, revision, done);
                    return;
                }
            }
            this.try_upgrade_hires(&track.id, generation, &track, UpgradeRequest::Song(revision)).await;
            if want_lossless && !this.reverted.lock().unwrap().contains(&track.id) {
                let switched = this.playing_lossless(&track.id);
                // A failed one-play request shouldn't stay checked or block
                // default upgrades. A saved preference still applies next time.
                let revision = if !switched && choice == SongChoice::Once {
                    let mut prefs = this.song_quality.lock().unwrap();
                    let status = &this.audio.status;
                    if status.wanted_gen.load(Ordering::Acquire) != generation
                        || status.quality_revision.load(Ordering::Acquire) != revision
                    {
                        return;
                    }
                    prefs.once = None;
                    let revision = status.quality_revision.fetch_add(1, Ordering::AcqRel) + 1;
                    #[cfg(windows)]
                    this.windows.note_revision(revision);
                    revision
                } else {
                    revision
                };
                this.song_notice(generation, revision, if switched { done } else { tr!("player-format-unavailable") });
                // The failed lossless search never asked about Atmos, and the recheck
                // loop stood down while the one-play override held. Give the restored
                // default its Dolby lookup — a saved preference already had its lossless
                // answer — unless a newer choice or skip moved past this revision.
                if !switched && choice == SongChoice::Once
                    && this.effective_prefer_atmos()
                    && this.song_quality.lock().unwrap().choice(generation, &track.id) == SongChoice::Follow
                    && this.audio.status.wanted_gen.load(Ordering::Acquire) == generation
                    && this.audio.status.quality_revision.load(Ordering::Acquire) == revision
                {
                    this.try_upgrade_hires(&track.id, generation, &track, UpgradeRequest::Song(revision)).await;
                }
            }
        });
    }

    /// Send a song back to YouTube audio: later plays of it skip the hi-res sources.
    pub fn revert_quality(&self, video_id: &str) {
        {
            let mut reverted = self.reverted.lock().unwrap();
            // One id per user action; a session that long has forgotten songs worth
            // re-asking the sources about anyway.
            if reverted.len() >= 512 {
                reverted.clear();
            }
            reverted.insert(video_id.to_owned());
        }
        #[cfg(windows)]
        self.windows.clear_retry_for(video_id);
    }

    /// Allow hi-res sources again for a song that was sent back to YouTube audio.
    pub fn upgrade_quality(&self, video_id: &str) {
        self.reverted.lock().unwrap().remove(video_id);
    }

    /// Play YouTube immediately and upgrade to hi-res in the background: the play path
    /// leaves the addons alone, and a copy that answers takes over in place.
    pub fn set_disable_direct_stream(&self, on: bool) {
        self.disable_direct.store(on, Ordering::Relaxed);
    }

    async fn upgrade_after_start(&self, video_id: String, generation: u64, track: Track) {
        #[cfg(windows)]
        if !self.windows_note_playback(generation, &video_id) {
            return;
        }
        #[cfg(not(windows))]
        if self.audio.status.wanted_gen.load(Ordering::Acquire) != generation {
            return;
        }
        let revision = self.audio.status.quality_revision.load(Ordering::Acquire);
        let saved = self.song_choice(generation, &video_id) == SongChoice::Always;
        self.try_upgrade_hires(&video_id, generation, &track, UpgradeRequest::Automatic).await;
        if saved && revision == self.audio.status.quality_revision.load(Ordering::Acquire)
            && generation == self.audio.status.wanted_gen.load(Ordering::Acquire)
            && !self.reverted.lock().unwrap().contains(&video_id)
            && !self.playing_lossless(&video_id)
        {
            // With YouTube-first enabled, a saved preference can miss before
            // Dolby has even been requested. Never displace a lossless stream.
            self.try_upgrade_hires(&video_id, generation, &track, UpgradeRequest::SavedFallback(revision)).await;
            if !self.playing_lossless(&video_id) {
                self.song_notice(generation, revision, tr!("player-format-unavailable"));
            }
        }
        // An addon can start offering Atmos after a stereo copy has taken over.
        // Only look in the held library and only for the song still playing.
        for _ in 0..ATMOS_RECHECKS {
            if !self.can_recheck_atmos(&video_id, generation) {
                break;
            }
            tokio::time::sleep(ATMOS_RECHECK_INTERVAL).await;
            if !self.can_recheck_atmos(&video_id, generation) {
                break;
            }
            self.try_upgrade_hires(&video_id, generation, &track, UpgradeRequest::AtmosRecheck).await;
        }
    }

    fn can_recheck_atmos(&self, video_id: &str, generation: u64) -> bool {
        if generation != self.audio.status.wanted_gen.load(Ordering::Relaxed)
            || !self.effective_prefer_atmos()
            || self.song_choice(generation, video_id) != SongChoice::Follow
            || !self.source_on(MusicSource::Addons)
        {
            return false;
        }
        let current = self.current.lock().unwrap();
        current.as_ref().is_some_and(|(id, stream)| {
            id == video_id && !stream.is_stopped()
                && stream.info.as_ref().is_some_and(|info| !info.atmos && info.lossless())
        })
    }

    /// After playback starts, opportunistically look for a finer copy from the
    /// configured music sources (addons or JioSaavn) and upgrade the playing stream in
    /// place. Prepare useful answers as they arrive. A cold addon can still
    /// improve the copy later if it offers a higher quality tier.
    async fn try_upgrade_hires(&self, video_id: &str, generation: u64, track: &Track, request: UpgradeRequest) -> bool {
        let mut upgraded = false;
        let recheck = matches!(request, UpgradeRequest::AtmosRecheck);
        let (revision, choice) = {
            let prefs = self.song_quality.lock().unwrap();
            (self.audio.status.quality_revision.load(Ordering::Acquire), prefs.choice(generation, video_id))
        };
        let fallback = matches!(request, UpgradeRequest::SavedFallback(_));
        #[cfg(windows)]
        let windows_route = matches!(request, UpgradeRequest::WindowsRoute);
        #[cfg(not(windows))]
        let windows_route = false;
        if matches!(request, UpgradeRequest::Song(r) | UpgradeRequest::SavedFallback(r) if r != revision) {
            #[cfg(windows)]
            if let UpgradeRequest::Song(r) = request {
                self.windows_note_cancelled_applied(generation, video_id, r);
            }
            return false;
        }
        if ((recheck || windows_route) && choice != SongChoice::Follow)
            || (fallback && (choice != SongChoice::Always || !self.effective_prefer_atmos()))
            || (recheck && !self.effective_prefer_atmos())
        {
            return false;
        }
        let mode = if fallback {
            UpgradeMode::DolbyFallback
        } else if choice != SongChoice::Follow {
            UpgradeMode::Lossless
        } else {
            self.automatic_upgrade_mode()
        };
        let lossless = mode == UpgradeMode::Lossless;
        if !self.upgrade_mode_current(mode) {
            #[cfg(windows)]
            self.windows_note_cancelled(generation, video_id, mode, revision);
            return false;
        }
        let prefer_atmos = self.effective_prefer_atmos();
        if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
            return false;
        }
        if self.reverted.lock().unwrap().contains(video_id) {
            return false;
        }
        // Snapshot the configured sources together: the upgrade can come from any of
        // them. YouTube is the fallback the user is already playing, so it's skipped.
        let mut sources = self.sources.read().unwrap().clone();
        if recheck || fallback {
            sources.retain(|(kind, _)| *kind == MusicSource::Addons);
        }
        let has_upgrade_path = sources.iter().any(|(kind, on)| *on && *kind != MusicSource::Youtube);
        if !has_upgrade_path {
            return false;
        }

        // Only a song override (or a Windows route that prefers lossless) can
        // replace Atmos (tier 4) with stereo.
        let (playing_tier, playing_atmos) = self.current.lock().unwrap().as_ref().filter(|(id, _)| id == video_id)
            .map_or((0, false), |(_, s)| (stream::upgrade_tier(s.info.as_ref()), s.info.as_ref().is_some_and(|i| i.atmos)));
        let atmos_is_top = match mode {
            UpgradeMode::Windows { prefer_atmos, .. } => prefer_atmos,
            _ => true,
        };
        if (playing_atmos && playing_tier == 4 && !lossless && atmos_is_top) || (fallback && playing_tier > 1) {
            return false;
        }

        let started = std::time::Instant::now();
        // Open each useful answer as it comes in, but keep each source's place in
        // Settings' priority order: a lower-priority copy (JioSaavn's 320 kbps AAC)
        // is held while a higher-priority source (the addons) is still looking, so
        // it neither preempts that source nor holds up its swap. The addons' own
        // answers are never held, whatever the order — and a provider install
        // already preparing is cut short for one, so it never delays their swap.
        let (send, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let mut asks = tokio::task::JoinSet::new();
        let lookup = match request {
            // Only the periodic recheck is library-only: a saved preference's fallback
            // is the song's first Atmos ask, and on addons without library-only search
            // a recheck never even looks.
            UpgradeRequest::AtmosRecheck => hires::Lookup::AtmosRecheck,
            // A settled route change re-evaluates against cached answers first.
            #[cfg(windows)]
            UpgradeRequest::WindowsRoute => hires::Lookup::Upgrade { fresh: false },
            _ => hires::Lookup::Upgrade { fresh: matches!(request, UpgradeRequest::Manual | UpgradeRequest::Song(_)) },
        };
        let ask_atmos = !lossless && prefer_atmos;
        let find_policy = self.hires_policy(ask_atmos);
        let mut ranks = 0usize;
        for (kind, on) in sources {
            if !on || kind == MusicSource::Youtube || (lossless && kind == MusicSource::JioSaavn) {
                continue;
            }
            let rank = ranks;
            ranks += 1;
            let (this, track) = (self.clone(), track.clone());
            let send = send.clone();
            asks.spawn(async move {
                if kind == MusicSource::Addons {
                    let clients = this.hires.read().unwrap().clone();
                    let deadline = tokio::time::Instant::now() + UPGRADE_ADDON_WAIT;
                    let (_tasks, mut found) = hires::lookup_tasks_with_policy(&this.http(), &clients, &track, ask_atmos, deadline, lookup, find_policy);
                    let mut until = deadline;
                    while let Ok(Some(event)) = tokio::time::timeout_at(until, found.recv()).await {
                        let stream = match event {
                            hires::FindEvent::Ready(stream) => *stream,
                            hires::FindEvent::Preparing(next) => {
                                until = until.max(next);
                                continue;
                            }
                        };
                        if send.send(UpgradeAnswer::Candidate { rank, source: Source::HiRes, stream: Self::addon_stream(stream), at: tokio::time::Instant::now() }).is_err() {
                            break;
                        }
                    }
                } else {
                    let found = match kind {
                        MusicSource::JioSaavn => tokio::time::timeout(UPGRADE_WAIT, this.from_jiosaavn(&track)).await.ok().flatten().map(|s| (Source::Provider(kind), s)),
                        MusicSource::Youtube | MusicSource::Addons => None,
                    };
                    if let Some((source, stream)) = found {
                        let _ = send.send(UpgradeAnswer::Candidate { rank, source, stream, at: tokio::time::Instant::now() });
                    }
                }
                let _ = send.send(UpgradeAnswer::Done { rank });
            });
        }
        drop(send);
        let mut finished = vec![false; ranks];
        let mut pending: Vec<PendingUpgrade> = Vec::new();
        let mut channel_open = true;
        // The one install allowed in flight (see `FlyingInstall`), collected
        // once it finishes so the next candidate can go.
        let mut install: Option<FlyingInstall> = None;
        // A held answer is re-checked against what is playing before it installs,
        // so a copy that aged out while waiting never replaces a finer one.
        let worth = |stream: &ResolvedStream| self.current.lock().unwrap().as_ref().is_some_and(|(id, playing)| {
            id == video_id && playing.accepts(stream.info.as_ref(), mode)
        });
        loop {
            let policy_ok = self.upgrade_mode_current(mode)
                && (!recheck || self.effective_prefer_atmos())
                && (!fallback || self.effective_prefer_atmos());
            if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation
                || self.audio.status.quality_revision.load(Ordering::Acquire) != revision
                || !policy_ok
                || self.reverted.lock().unwrap().contains(video_id)
            {
                asks.abort_all();
                #[cfg(windows)]
                self.windows_note_cancelled(generation, video_id, mode, revision);
                if let Some(flying) = install.take() {
                    // An install the engine may already have taken finishes its
                    // publication; its own checks drop it if the song moved on.
                    let published = matches!(flying.task.await, Ok(InstallOutcome::Finished(true)));
                    upgraded |= published;
                    #[cfg(windows)]
                    if published {
                        self.windows_after_publish(generation, track, mode, revision);
                    }
                }
                log::debug!("hi-res upgrade for {video_id} cancelled while waiting");
                return upgraded;
            }
            if install.as_ref().is_some_and(|flying| flying.task.is_finished()) {
                let flying = install.take().unwrap();
                match flying.task.await {
                    // The worthier addon answer gets its install; the spared copy
                    // goes back in line behind it, retried against whatever is
                    // playing once that install is done.
                    Ok(InstallOutcome::Cut) => {
                        if let Some(spare) = flying.spare {
                            pending.push(spare);
                        }
                    }
                    Ok(InstallOutcome::Finished(done)) => {
                        upgraded |= done;
                        #[cfg(windows)]
                        if done {
                            self.windows_after_publish(generation, track, mode, revision);
                        }
                    }
                    Err(_) => {}
                }
                if matches!(request, UpgradeRequest::Song(_)) && lossless && self.playing_lossless(video_id) {
                    return upgraded;
                }
                log::debug!("hi-res upgrade candidate handled after {:?}", started.elapsed());
            }
            // Drain what has already arrived before picking: an answer from a
            // higher-priority source queued behind a lower-priority one wins.
            while channel_open {
                match answers.try_recv() {
                    Ok(UpgradeAnswer::Candidate { rank, source, stream, at }) => pending.push(PendingUpgrade { rank, source, stream, at }),
                    Ok(UpgradeAnswer::Done { rank }) => finished[rank] = true,
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        channel_open = false;
                        finished.fill(true);
                        break;
                    }
                }
            }
            // A provider copy preparing while a worthier addon answer waits is cut
            // short: the addon installs over whatever is playing instead, and
            // waiting out the lesser copy's preparation only delays that swap.
            if let Some(flying) = install.as_ref()
                && !matches!(flying.source, Source::HiRes)
                && let Some(i) = ready_upgrade(&pending, &finished, tokio::time::Instant::now())
                && pending[i].source == Source::HiRes
                && worth(&pending[i].stream)
            {
                flying.cut.store(true, Ordering::Relaxed);
            }
            if install.is_none() {
                if let Some(i) = ready_upgrade(&pending, &finished, tokio::time::Instant::now()) {
                    let PendingUpgrade { rank, source, stream: stream_res, at } = pending.remove(i);
                    if worth(&stream_res) {
                        // A provider install can be cut short for a worthier addon
                        // answer; a spare copy keeps its candidate retryable, back
                        // in line below every source — the addon that cut it has
                        // taken its place at the front.
                        let spare = if matches!(source, Source::HiRes) { None } else {
                            stream_res.retriable().map(|stream| PendingUpgrade { rank: ranks, source, stream, at })
                        };
                        let (this, id) = (self.clone(), video_id.to_owned());
                        let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
                        let flown = cut.clone();
                        let task = self.rt.spawn(async move {
                            this.install_upgrade(&id, generation, (source, stream_res), recheck, revision, mode, &flown).await
                        });
                        install = Some(FlyingInstall { task, cut, source, spare });
                    }
                    continue;
                }
                if finished.iter().all(|&done| done) {
                    break;
                }
            }
            // Matured answers need no wake-up: a deadline already in the past
            // would pin the wait at zero, spinning the loop while an install
            // keeps every candidate unpickable.
            let now = tokio::time::Instant::now();
            let next_mature = pending.iter().map(|p| p.at + UPGRADE_WAIT).filter(|at| *at > now).min();
            let wait = next_mature
                .map_or(std::time::Duration::from_millis(250), |at| at.saturating_duration_since(now).min(std::time::Duration::from_millis(250)));
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                answer = answers.recv(), if channel_open => match answer {
                    Some(UpgradeAnswer::Candidate { rank, source, stream, at }) => pending.push(PendingUpgrade { rank, source, stream, at }),
                    Some(UpgradeAnswer::Done { rank }) => finished[rank] = true,
                    None => {
                        channel_open = false;
                        finished.fill(true);
                    }
                },
            }
        }
        upgraded
    }

    /// Prepare one answer (download and decode) and hand it to the engine, publishing
    /// only once the engine says it committed. `cut` ends the preparation early: the
    /// loop sets it when a worthier addon answer arrived while a provider copy
    /// prepared — past the handoff the install always runs to its publication.
    async fn install_upgrade(&self, video_id: &str, generation: u64, (source, s): (Source, ResolvedStream), recheck: bool, revision: u64, mode: UpgradeMode, cut: &std::sync::atomic::AtomicBool) -> InstallOutcome {
        if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation {
            log::debug!("hi-res upgrade for {video_id} dropped: generation changed");
            return InstallOutcome::Finished(false);
        }
        let reverted = self.reverted.lock().unwrap().contains(video_id);
        let policy_stale = (recheck && !self.effective_prefer_atmos()) || !self.upgrade_mode_current(mode);
        if reverted || policy_stale {
            #[cfg(windows)]
            if policy_stale {
                self.windows_note_cancelled(generation, video_id, mode, revision);
            }
            log::debug!("hi-res upgrade for {video_id} dropped: reverted to YouTube or source policy changed");
            return InstallOutcome::Finished(false);
        }

        if let Some(info) = s.info.as_ref() {
            log::info!("{video_id}: upgrading to {} audio from {}", info.badge(), info.source);
        } else {
            log::info!("{video_id}: upgrading from {:?}", source);
        }

        let mut progress = begin_upgrade(&self.upgrading, &self.tx, &self.wake, generation);
        let shared = if let Some(data) = s.data {
            Shared::from_rendition(data, s.loudness_db, s.format.clone(), s.info.clone())
        } else {
            let shared = s.buffer(false);
            let refresh = Some(self.refresher(source, video_id, &s));
            self.rt.spawn(stream::download(
                self.http(),
                s.media,
                s.user_agent,
                shared.clone(),
                refresh,
                s.ranging,
            ));
            shared
        };
        let status = self.audio.status.clone();
        let start_revision = status.seek_revision.load(Ordering::Acquire);
        let seekable = matches!(shared.format, stream::Format::DashFlac { .. }) || !status.position().is_zero();
        let shared_decode = shared.clone();
        let mut prepare = tokio::task::spawn_blocking(move || {
            let mut decoder = stream::decoder(shared_decode, seekable)?;
            if let stream::TrackDecoder::DashFlac(source) = &mut decoder {
                // Buffer the next fragment, then follow any seek or playback advance.
                for _ in 0..3 {
                    let (at, revision) = sample_playhead(&status);
                    rodio::Source::try_seek(source.as_mut(), at).map_err(|e| anyhow::anyhow!("seek: {e}"))?;
                    source.warm_next()?;
                    let (live, now) = sample_playhead(&status);
                    if now == revision && live.abs_diff(at) <= std::time::Duration::from_millis(100) {
                        return Ok((decoder, at, seekable, revision));
                    }
                }
                anyhow::bail!("the DASH buffer could not catch up to playback");
            }
            let (at, revision) = position_handoff(&status, seekable, start_revision, &mut |at| {
                rodio::Source::try_seek(&mut decoder, at).map_err(|e| anyhow::anyhow!("seek: {e}"))
            })?;
            Ok::<_, anyhow::Error>((decoder, at, seekable, revision))
        });
        let deadline = tokio::time::Instant::now() + UPGRADE_ADDON_WAIT;
        let res = loop {
            tokio::select! {
                result = &mut prepare => break result,
                _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
                    // A worthier addon answer arrived while this provider copy
                    // prepared: it installs over whatever is playing instead, so
                    // the lesser preparation stops rather than delaying its swap.
                    if cut.load(Ordering::Relaxed) {
                        shared.cancel();
                        return InstallOutcome::Cut;
                    }
                    if self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation
                        || self.audio.status.quality_revision.load(Ordering::Acquire) != revision
                        || tokio::time::Instant::now() >= deadline
                    {
                        shared.cancel();
                        return InstallOutcome::Finished(false);
                    }
                }
            }
        };

        let (decoder, actual_pos, seekable, seek) = match res {
            Ok(Ok(tuple)) => tuple,
            Ok(Err(e)) => {
                shared.cancel();
                log::warn!("failed to decode hi-res stream for {video_id} ({e:#}); continuing with standard quality");
                return InstallOutcome::Finished(false);
            }
            Err(e) => {
                shared.cancel();
                log::warn!("hi-res decoder task failed for {video_id} ({e:#}); continuing with standard quality");
                return InstallOutcome::Finished(false);
            }
        };

        // Preparation can finish between supervision ticks, after a worthier
        // addon answer raised the flag: the cut still wins before the handoff,
        // the point past which the engine's commit must run to its publication.
        if cut.load(Ordering::Relaxed) {
            shared.cancel();
            return InstallOutcome::Cut;
        }

        let windows_lossless = matches!(mode, UpgradeMode::Windows { prefer_atmos: false, .. })
            && shared.info.as_ref().is_some_and(|i| !i.atmos && i.lossless());
        if mode == UpgradeMode::Lossless || windows_lossless {
            let spec = decoder.source_spec(&shared);
            if !spec.lossless || spec.atmos || spec.downmixed {
                shared.cancel();
                return InstallOutcome::Finished(false);
            }
        }
        // What the badge will say, and the stats, read while the decoder is ours.
        let mut published_info = shared.info.clone();
        if let Some(info) = published_info.as_mut() {
            info.sample_rate = Some(rodio::Source::sample_rate(&decoder).get());
            if !info.atmos {
                info.channels = Some(rodio::Source::channels(&decoder).get() as u8);
            }
        }
        let stats = stream::Stats::of(&shared, &decoder);

        let policy_stale = !self.upgrade_mode_current(mode) || (recheck && !self.effective_prefer_atmos());
        if (recheck && !self.can_recheck_atmos(video_id, generation))
            || policy_stale
            || self.reverted.lock().unwrap().contains(video_id)
        {
            #[cfg(windows)]
            if policy_stale {
                self.windows_note_cancelled(generation, video_id, mode, revision);
            }
            shared.cancel();
            return InstallOutcome::Finished(false);
        }
        // The engine is the one that can still reject (a seek landed, a gapless
        // track is queued, a better copy got there first); publish only once it
        // says it committed. Reserve the pending marker before sending the command
        // so a quality choice can see the handoff even before the acknowledgement
        // is recorded, and keep it until the engine rejects or the commit publishes.
        let pending = self.begin_pending_commit(generation, !lossless_stereo(shared.info.as_ref()));
        let (accepted_tx, mut accepted_rx) = tokio::sync::oneshot::channel();
        self.audio.send(AudioCmd::Upgrade { generation, decoder, shared: shared.clone(), at: actual_pos, seekable, seek, accepted: Some(accepted_tx), revision, mode });
        let accept_deadline = tokio::time::Instant::now() + UPGRADE_ACCEPT_WAIT;
        let accepted = loop {
            tokio::select! {
                result = &mut accepted_rx => break result.ok().flatten(),
                _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
                    if tokio::time::Instant::now() >= accept_deadline {
                        // The engine may have answered just as the wait expired.
                        break finish_upgrade_wait(&mut accepted_rx);
                    }
                }
            }
        };
        let Some(order) = accepted else {
            self.end_pending_commit(pending);
            shared.cancel();
            // The engine can reject for a route flip it saw at command time that
            // reverted before this check, leaving every policy signal unchanged,
            // so a rejection asks for one settled re-evaluation even when the
            // signals catch nothing. The note is bounded per applied policy, so
            // a persistent open failure cannot re-arm an endless reopen loop,
            // and non-Windows modes no-op through the mode's policy key.
            #[cfg(windows)]
            self.windows_note_engine_rejected(generation, video_id, mode, revision);
            log::info!("{video_id}: the audio engine didn't take the upgrade, or couldn't open its output; keeping the playing copy");
            return InstallOutcome::Finished(false);
        };

        let mut current = self.current.lock().unwrap();
        let reverted = self.reverted.lock().unwrap();
        let mut published = self.published.lock().unwrap();
        // The engine accepted this commit in its own order, so publish it even if
        // `current` still describes an older stream or a quality choice arrived
        // after acceptance; re-ranking against stale metadata could reject a newer
        // commit, leave its order unrecorded, and let an older one overwrite it.
        if !publish_upgrade(*published, generation, order)
            || self.audio.status.wanted_gen.load(Ordering::Relaxed) != generation
            || reverted.contains(video_id)
        {
            log::debug!("hi-res upgrade for {video_id} dropped after the engine took it: a better copy or another song won");
            self.end_pending_commit(pending);
            return InstallOutcome::Finished(false);
        }
        *published = Some((generation, order));
        *current = Some((video_id.to_owned(), shared.clone()));
        // Published: no longer pending. Update `current` first so a waiting choice
        // sees the copy that actually took over.
        self.end_pending_commit(pending);
        // Committed and published: the indicator's end may now say an upgrade happened.
        progress.succeed();
        // The engine and its output demonstrably accepted a handoff: any earlier
        // refusal was transient, so the Windows route retry's refusal count
        // starts fresh rather than suppressing the next settled re-evaluation.
        #[cfg(windows)]
        self.windows.clear_rejections(generation, video_id);
        if let Some(info) = published_info {
            let _ = self.tx.send(Resp::AudioInfo { generation, info });
        }
        let _ = self.tx.send(Resp::StreamStats { generation, stats });
        drop(reverted);
        drop(current);
        self.wake();
        InstallOutcome::Finished(true)
    }

    /// Upgrade the active song if it isn't reverted: the swap is worth it only when
    /// some source answers with a strictly finer tier than the one playing, which
    /// `try_upgrade_hires` decides.
    pub fn try_upgrade_active(&self, generation: u64, track: Option<Track>, ask: u64) {
        let video_id = {
            let current = self.current.lock().unwrap();
            let Some((id, _)) = current.as_ref() else { return };
            id.clone()
        };
        let Some(track) = track else { return };
        let this = self.clone();
        self.rt.spawn(async move {
            // The listener asked by hand, so cached search and stream answers are
            // skipped: a retry must be able to recover from an addon that answered
            // while one of its backends was unavailable (the Android app's
            // `clearCompletedTrackCalls` for its manual upgrade).
            let upgraded = this.try_upgrade_hires(&video_id, generation, &track, UpgradeRequest::Manual).await;
            // The ask's own close, with its own result: only it may say the ask
            // found nothing, wherever the aggregate indicator stands.
            let _ = this.tx.send(Resp::UpgradeAskClosed { generation, ask, upgraded });
            this.wake();
            // The aggregate keeps its own say: hide when nothing else holds it.
            transition(&this.upgrading, &this.tx, &this.wake, generation, |state| state.hint(generation));
        });
    }

    /// Turn JioSaavn's stream quality to what its Settings row picked; its switch
    /// lives in the sources list (`set_sources`).
    pub fn set_saavn_quality(&self, quality: providers::SaavnQuality) {
        self.jiosaavn.set_quality(quality);
    }

    /// The sources before YouTube, in the order their Settings rows list them, each with
    /// its switch. Replaces whatever was set before.
    pub fn set_sources(&self, sources: &[(MusicSource, bool)]) {
        let known = |k: &MusicSource| sources.iter().any(|(kind, _)| kind == k);
        // Every source gets a row, even if the list came in short of one.
        let mut cfg: Vec<(MusicSource, bool)> = sources.to_vec();
        for (kind, on) in DEFAULT_SOURCES {
            if !known(&kind) {
                cfg.push((kind, on));
            }
        }
        cfg.retain(|(kind, _)| MusicSource::ALL.contains(kind));
        let set: Vec<String> = cfg.iter().map(|(k, on)| format!("{}={}", k.label(), if *on { "on" } else { "off" })).collect();
        log::info!("music sources: {}", set.join(", "));
        *self.sources.write().unwrap() = cfg;
    }

    /// Whether a source's row is on, as the last `set_sources` set it. YouTube counts as
    /// on while nothing has been set (a fresh backend, before its Settings arrive).
    fn source_on(&self, kind: MusicSource) -> bool {
        let cfg = self.sources.read().unwrap();
        if cfg.is_empty() {
            return kind == MusicSource::Youtube || matches!(kind, MusicSource::Addons);
        }
        cfg.iter().find(|(k, _)| *k == kind).is_some_and(|(_, on)| *on)
    }

    /// Point the hi-res sources at the links in `links`, one per line (empty: none). The
    /// links themselves aren't logged: they can carry a token.
    pub fn set_hires_source(&self, links: &str) {
        let mut clients: Vec<Arc<hires::Client>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut rejected = 0;
        for line in links.lines() {
            let line = line.trim();
            // One client per distinct link. An exact repeat is skipped (it would fire
            // duplicate searches and streams at one server, which is how a working
            // source starts answering 502); a different link on the same host is a
            // separate source the user asked for and is kept.
            if line.is_empty() || !seen.insert(line.to_owned()) {
                continue;
            }
            match hires::Client::new(line) {
                Some(client) => clients.push(Arc::new(client)),
                None => rejected += 1,
            }
        }
        let hosts: Vec<String> = clients.iter().map(|c| c.host()).collect();
        match clients.len() {
            0 if rejected == 0 => log::info!("hi-res sources: none"),
            0 => log::warn!("hi-res sources: none usable ({rejected} not an http(s) link)"),
            1 => log::info!("hi-res source set: {}", hosts[0]),
            n => log::info!("{n} hi-res sources set: {}", hosts.join(", ")),
        }
        if rejected > 0 && !clients.is_empty() {
            log::warn!("hi-res sources: {rejected} entry(s) aren't http(s) links and were skipped");
        }
        *self.hires.write().unwrap() = clients;
    }

    async fn set_like(&self, video_id: String, like: bool) -> Resp {
        match ytm::set_like(&self.api, &video_id, like).await {
            Ok(()) => Resp::Liked { video_id, like },
            Err(e) => {
                log::warn!("like={like} for {video_id}: {e:#}");
                Resp::LikedMany { video_ids: Vec::new(), failed: vec![video_id], like }
            }
        }
    }

    /// Like or unlike a selection, one at a time, then check Liked Music and try again
    /// what didn't take. Unlikes still listed after that count as refused; likes aren't
    /// counted so (songs that can't be played are liked but not listed).
    async fn like_many(&self, ids: Vec<String>, like: bool) -> anyhow::Result<Resp> {
        let total = ids.len();
        let (done, failed) = like_many(&self.api, ids, like, |_, n| {
            let _ = self.tx.send(Resp::LikeProgress { done: n, total, like });
            self.wake();
        })
        .await;
        // Even when all were refused: the app stops waiting on them and shows them as they are.
        Ok(Resp::LikedMany { video_ids: done, failed, like })
    }

    /// Send a playlist's first page right away, then each next page as it arrives
    /// (YouTube takes about half a second per page of 100). The last one is returned.
    async fn stream_playlist(&self, id: String, load: u64, me: bool) -> anyhow::Result<Resp> {
        let (c, mut token, limit) = load_new_playlist(&self.new_playlists, &id, std::time::Duration::from_millis(500), std::time::Instant::now, || ytm::playlist_start(&self.api, &id, me, None)).await?;
        let mut have = c.tracks.len();
        let mut resp = Resp::Collection { load, c, more: token.is_some() && have < limit };
        // A page can come back only greyed-out rows and still go on (ytm::playlist
        // follows it the same way), so a repeated token — not an empty page — is what
        // ends this, or a token leading nowhere could loop.
        let mut seen = HashSet::new();
        while let Some(t) = token.take().filter(|_| have < limit) {
            if !seen.insert(t.clone()) {
                break;
            }
            let _ = self.tx.send(resp);
            self.wake();
            // Failing here, the page keeps what came.
            let (mut tracks, mut set_ids, next) = ytm::playlist_more(&self.api, &t, me).await?;
            tracks.truncate(limit - have);
            set_ids.truncate(limit - have);
            have += tracks.len();
            token = next;
            resp = Resp::CollectionMore { id: id.clone(), load, more: token.is_some() && have < limit, tracks, set_ids };
        }
        Ok(resp)
    }

    pub fn is_logged_in(&self) -> bool {
        self.api.account().is_some()
    }

    /// Which signed-in Google account the listening store belongs to — the one-way
    /// key of the session's SAPISID cookie, `None` signed out: what was listened to
    /// is kept per account, and signed out has its own store (see `listening.rs`).
    pub fn listening_scope(&self) -> Option<String> {
        self.api.account().and_then(|a| a.scope_key())
    }
}

/// Test instances (`YTM_BACKGROUND`) keep plays out of the account's history unless
/// `YTM_REPORT_PLAYS` is set.
fn reports_plays() -> bool {
    std::env::var_os("YTM_BACKGROUND").is_none() || std::env::var_os("YTM_REPORT_PLAYS").is_some()
}

/// How far a prepared, non-seekable decoder may be behind the playhead: Tempo
/// discards that much from the start, which is cheap; more means a seek or a stall,
/// and the handoff is rejected instead.
const MAX_HANDOFF_SKIP: std::time::Duration = std::time::Duration::from_secs(5);

/// Where a ready decoder should start. The playhead is read *after* the decoder is
/// ready, so a seek or pause during preparation is seen; a seek that lands while we
/// position the decoder is followed up to three times, then the handoff is rejected
/// rather than fighting the listener. A decoder that can't seek rejects a landed
/// seek instead of decoding from the start to reach it.
fn position_handoff(
    status: &crate::audio::AudioStatus,
    seekable: bool,
    start_revision: u64,
    seek: &mut dyn FnMut(std::time::Duration) -> anyhow::Result<()>,
) -> anyhow::Result<(std::time::Duration, u64)> {
    let (mut target, mut expected) = sample_playhead(status);
    if !seekable {
        // A non-seekable decoder starts at the song's beginning: a landed seek is
        // the listener's and is rejected, and a large natural advance is not worth
        // decoding from the start to reach.
        anyhow::ensure!(expected == start_revision, "the listener seeked while the upgrade was prepared");
        anyhow::ensure!(target <= MAX_HANDOFF_SKIP, "the upgrade was prepared too late to hand off");
        return Ok((target, expected));
    }
    // Once the decoder has moved, a retry must move it again even back to zero:
    // skipping the seek would leave it at the old spot while reporting the new one.
    let mut moved = false;
    for _ in 0..3 {
        if moved || !target.is_zero() {
            seek(target)?;
            moved = true;
        }
        let (now, landed) = sample_playhead(status);
        if landed == expected {
            return Ok((target, expected));
        }
        expected = landed;
        target = now;
    }
    anyhow::bail!("the listener kept seeking while the upgrade was prepared")
}

/// The playhead and the revision it belongs to, sampled coherently: the audio
/// thread writes the position before it bumps the revision (Release), so the
/// revision is read first (Acquire) and confirmed after the position. If seeks
/// keep landing, the last sample is revision-first, which can only pair a new
/// position with an old revision, never the reverse: the engine rejects it.
fn sample_playhead(status: &crate::audio::AudioStatus) -> (std::time::Duration, u64) {
    for _ in 0..3 {
        let before = status.seek_revision.load(Ordering::Acquire);
        let pos = status.position_smooth();
        let after = status.seek_revision.load(Ordering::Acquire);
        if before == after {
            return (pos, after);
        }
    }
    let revision = status.seek_revision.load(Ordering::Acquire);
    (status.position_smooth(), revision)
}

/// The upgrade indicator's aggregate state: every attempt holding it, so an
/// overlapping attempt ending can't clear one still preparing.
#[derive(Default)]
struct UpgradeProgress {
    generation: u64,
    attempts: std::collections::HashSet<u64>,
    next: u64,
    upgraded: bool,
}

enum UpgradeEvent {
    Show,
    Hide { upgraded: bool },
}

impl UpgradeProgress {
    /// Hold the indicator for one attempt; `Some(Show)` when it wasn't shown.
    /// A late attempt from the song before never resets the newer song's state.
    fn begin(&mut self, generation: u64) -> (u64, Option<UpgradeEvent>) {
        let id = self.next;
        self.next += 1;
        if generation < self.generation {
            return (id, None);
        }
        if generation > self.generation {
            self.generation = generation;
            self.attempts.clear();
            self.upgraded = false;
        }
        let show = self.attempts.is_empty();
        self.attempts.insert(id);
        (id, show.then_some(UpgradeEvent::Show))
    }

    /// Release one attempt; `Some(Hide)` when none is left. An attempt from an
    /// older generation is ignored: the song changed and the UI reset already.
    fn end(&mut self, generation: u64, id: u64, upgraded: bool) -> Option<UpgradeEvent> {
        if self.generation != generation {
            return None;
        }
        self.upgraded |= upgraded;
        self.attempts.remove(&id);
        if !self.attempts.is_empty() {
            return None;
        }
        Some(UpgradeEvent::Hide { upgraded: std::mem::take(&mut self.upgraded) })
    }

    /// A manual ask that never reached a verified copy still ends its feedback:
    /// hide when nothing else holds the indicator. A duplicate hide is harmless,
    /// the UI takes the ask once.
    fn hint(&mut self, generation: u64) -> Option<UpgradeEvent> {
        // A late ask from the song before answers nothing and touches nothing.
        if generation < self.generation {
            return None;
        }
        // A manual ask on a new song isn't held up by the last song's slow attempt.
        if generation > self.generation {
            self.generation = generation;
            self.attempts.clear();
            self.upgraded = false;
        }
        self.attempts.is_empty().then_some(UpgradeEvent::Hide { upgraded: false })
    }
}

/// One attempt's hold on the indicator; dropping it releases the hold.
struct UpgradeAttempt {
    state: Arc<std::sync::Mutex<UpgradeProgress>>,
    tx: Sender<Resp>,
    wake: Arc<dyn Fn() + Send + Sync>,
    generation: u64,
    id: u64,
    upgraded: bool,
}

impl UpgradeAttempt {
    /// The copy actually handed off: the indicator's end may say so.
    fn succeed(&mut self) {
        self.upgraded = true;
    }
}

impl UpgradeEvent {
    fn resp(self, generation: u64) -> Resp {
        match self {
            Self::Show => Resp::UpgradingQuality { generation, active: true, upgraded: false },
            Self::Hide { upgraded } => Resp::UpgradingQuality { generation, active: false, upgraded },
        }
    }
}

impl Drop for UpgradeAttempt {
    fn drop(&mut self) {
        transition(&self.state, &self.tx, &self.wake, self.generation, |state| state.end(self.generation, self.id, self.upgraded));
    }
}

/// Run one transition and enqueue its event while the state stays locked, so two
/// attempts on different threads can't enqueue their Show/Hide out of order. The
/// wake runs after the lock is released.
fn transition(state: &Arc<std::sync::Mutex<UpgradeProgress>>, tx: &Sender<Resp>, wake: &Arc<dyn Fn() + Send + Sync>, generation: u64, change: impl FnOnce(&mut UpgradeProgress) -> Option<UpgradeEvent>) {
    let wake = wake.clone();
    let announced = {
        let mut state = state.lock().unwrap();
        let Some(event) = change(&mut state) else { return };
        let _ = tx.send(event.resp(generation));
        true
    };
    if announced {
        wake();
    }
}

/// Hold the "Upgrading quality" indicator for one attempt. The event goes out only
/// when the aggregate becomes visible, so an overlapping attempt can't clear one
/// that is still preparing.
fn begin_upgrade(state: &Arc<std::sync::Mutex<UpgradeProgress>>, tx: &Sender<Resp>, wake: &Arc<dyn Fn() + Send + Sync>, generation: u64) -> UpgradeAttempt {
    let mut id = 0;
    transition(state, tx, wake, generation, |progress| {
        let (begun, event) = progress.begin(generation);
        id = begun;
        event
    });
    UpgradeAttempt { state: state.clone(), tx: tx.clone(), wake: wake.clone(), generation, id, upgraded: false }
}

/// Whether a committed upgrade may be published: it was taken after the last one
/// published for the song. The engine's commit order is the ordering authority;
/// the backend's `current` can be older than what the engine accepted, so it must
/// not re-rank the accepted stream against it.
fn publish_upgrade(last: Option<(u64, u64)>, generation: u64, order: u64) -> bool {
    !last.is_some_and(|(last_gen, was)| last_gen == generation && was >= order)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    VisionOs,
    /// The visionOS player's HLS segments: where its file URLs are cut off at 1 MiB.
    VisionOsHls,
    WebMusic,
    /// An RSS podcast episode's file, which the web player finds without Premium.
    Feed,
    YtDlp,
    /// The file stream behind a bot-check refusal: its 403s are the backup stream's cue.
    YtDlpAfterBotCheck,
    /// Safari's HLS, the backup stream: AAC in MPEG-TS video segments.
    SafariHls,
    /// The listener's own addon server (see `hires`).
    HiRes,
    /// A music provider (see `providers`): JioSaavn.
    Provider(MusicSource),
}

impl Source {
    fn music_source(self) -> Option<MusicSource> {
        match self {
            Self::HiRes => Some(MusicSource::Addons),
            Self::Provider(kind) => Some(kind),
            _ => None,
        }
    }
}

async fn playback_decoder(shared: Arc<Shared>, at: std::time::Duration) -> anyhow::Result<crate::audio::TrackDecoder> {
    // Reading the container header blocks on the download. Mid-song starts
    // also need the seekable decoder, which waits for every fragment header.
    tokio::task::spawn_blocking(move || {
        let seek = !at.is_zero();
        let mut decoder = stream::decoder(shared, seek)?;
        if seek {
            rodio::Source::try_seek(&mut decoder, at).map_err(|e| anyhow::anyhow!("seek: {e}"))?;
        }
        Ok(decoder)
    }).await?
}

enum Found {
    Saved(Arc<Shared>),
    Url(Source, ResolvedStream),
}

/// The music sources a song can play from before YouTube, as Settings › Music sources
/// orders them. The first one that has the song plays its own copy; when none does,
/// YouTube plays as usual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicSource {
    /// The listener's Bitchord addon servers, shared as links (see `hires`).
    Addons,
    /// JioSaavn's catalog, AAC up to 320 kbps.
    JioSaavn,
    /// YouTube Music itself: the fallback everything ends at.
    Youtube,
}

impl MusicSource {
    pub const ALL: [MusicSource; 3] = [Self::Addons, Self::JioSaavn, Self::Youtube];

    /// The row's saved key.
    pub fn key(self) -> &'static str {
        match self {
            Self::Addons => "addons",
            Self::JioSaavn => "jiosaavn",
            Self::Youtube => "youtube",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == key)
    }

    /// The row's name, as Settings shows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Addons => "Bitchord addons",
            Self::JioSaavn => "JioSaavn",
            Self::Youtube => "YouTube Music",
        }
    }
}

/// Pre-YouTube sources are asked before resolving YouTube whenever direct playback is
/// enabled, or whenever YouTube Music itself is turned off (there is no YouTube stream to
/// play first and upgrade after).
fn allow_direct_sources(disable_direct: bool, youtube_on: bool) -> bool {
    !disable_direct || !youtube_on
}

fn can_run_source(kind: MusicSource, has_addons: bool) -> bool {
    match kind {
        MusicSource::Addons => has_addons,
        MusicSource::JioSaavn => true,
        MusicSource::Youtube => false,
    }
}

/// Only count later enabled sources that actually have configured targets to run, so
/// an unconfigured Addons row doesn't truncate the active provider's wait budget.
fn has_runnable_fallback_after(
    youtube: bool,
    rest: &[(MusicSource, bool)],
    failed: &[MusicSource],
    has_addons: bool,
) -> bool {
    youtube
        || rest.iter().any(|&(k, later_on)| {
            later_on && !failed.contains(&k) && can_run_source(k, has_addons)
        })
}

impl Backend {
    fn allow_direct(&self) -> bool {
        allow_direct_sources(
            self.disable_direct.load(Ordering::Relaxed),
            self.source_on(MusicSource::Youtube),
        )
    }
}

/// The order and switches a fresh install starts with: the addons on, JioSaavn off
/// until it's wanted, YouTube under everything.
pub const DEFAULT_SOURCES: [(MusicSource, bool); 3] =
    [(MusicSource::Addons, true), (MusicSource::JioSaavn, false), (MusicSource::Youtube, true)];

/// A provider's answer, as the playback pipeline takes it: their CDN takes byte ranges
/// by header, and the quality the player shows comes from the `Info` they build.
fn provider_stream(found: providers::Found) -> ResolvedStream {
    ResolvedStream {
        media: stream::Media::File(found.url),
        starts: None,
        size: found.size,
        duration_ms: found.duration_ms,
        user_agent: found.user_agent.to_owned(),
        loudness_db: None,
        format: found.format,
        info: Some(found.info),
        ranging: stream::Ranging::Header,
        data: None,
        selection: Some(RefreshSelection::Provider(found.selection)),
        fallback: None,
    }
}

#[derive(Clone)]
enum RefreshSelection {
    Provider(providers::Selection),
    Addon(hires::Selection),
}

struct ResolvedStream {
    media: stream::Media,
    /// HLS: each segment's start (s).
    starts: Option<Vec<f64>>,
    /// Bytes (a file; 0 for segments).
    size: u64,
    duration_ms: u64,
    user_agent: String,
    loudness_db: Option<f32>,
    format: stream::Format,
    /// What the player can say about a hi-res stream (codec, rate, depth, size).
    info: Option<hires::Info>,
    /// How this source takes byte ranges.
    ranging: stream::Ranging,
    /// Already-decoded audio (Dolby Atmos out of DASH): no download to run.
    data: Option<crate::dash::Audio>,
    selection: Option<RefreshSelection>,
    /// The lower-rung addon copy this stream replaced, retried if it won't decode.
    fallback: Option<Box<ResolvedStream>>,
}

impl ResolvedStream {
    /// A buffer laid out for this stream. `head_only`: a prefetch's.
    fn buffer(&self, head_only: bool) -> Arc<Shared> {
        match (&self.starts, &self.media) {
            (Some(starts), _) if matches!(self.format, stream::Format::DashFlac { .. }) => Shared::dash(starts.clone(), self.duration_ms, self.format.clone(), self.info.clone(), head_only),
            (Some(starts), _) => Shared::segmented(starts.clone(), self.duration_ms, self.loudness_db, head_only),
            (None, stream::Media::Feed(_)) => Shared::feed(self.size, self.duration_ms, head_only),
            (None, _) => Shared::new(self.size, self.duration_ms, self.loudness_db, self.format.clone(), self.info.clone(), head_only),
        }
    }

    /// A copy for holding a provider answer back while a worthier addon answer
    /// installs over it: provider answers never carry pre-decoded audio or an
    /// addon fallback — the parts too heavy to duplicate — so those answers are
    /// exactly the ones that can be spared.
    fn retriable(&self) -> Option<ResolvedStream> {
        if self.data.is_some() || self.fallback.is_some() {
            return None;
        }
        Some(ResolvedStream {
            media: self.media.clone(),
            starts: self.starts.clone(),
            size: self.size,
            duration_ms: self.duration_ms,
            user_agent: self.user_agent.clone(),
            loudness_db: self.loudness_db,
            format: self.format.clone(),
            info: self.info.clone(),
            ranging: self.ranging,
            data: None,
            selection: self.selection.clone(),
            fallback: None,
        })
    }

    /// For the log.
    fn kind(&self) -> &'static str {
        match (&self.media, &self.format) {
            (stream::Media::Feed(_), _) => "podcast feed file",
            (_, stream::Format::Opus) => "Opus",
            _ => "AAC",
        }
    }
}

/// The anonymous visionOS player refused because the song needs an account:
/// age-restricted (LOGIN_REQUIRED) or Music Premium only.
fn needs_account(e: &anyhow::Error) -> bool {
    let msg = e.to_string();
    msg.contains("LOGIN_REQUIRED") || msg.contains("Premium")
}

/// Whether YouTube's answer is the bot check the backup stream is for.
fn bot_check(e: &anyhow::Error) -> bool {
    e.downcast_ref::<innertube::Refused>().is_some_and(|r| {
        r.status == "LOGIN_REQUIRED" && r.reason.to_ascii_lowercase().contains("not a bot")
    })
}

/// Whether a refreshed stream's segments fit the buffer. The download checks their
/// count. A Safari playlist can be cut differently each time, and each block holds
/// one segment's audio, so its start times must match too.
fn same_segments(source: Source, old: Option<&[f64]>, new: Option<&[f64]>) -> bool {
    source != Source::SafariHls || old == new
}

/// The anonymous visionOS player says the video isn't there ("ERROR: This video is not
/// available"), which is also its answer for an episode of a podcast added by RSS.
/// Nothing in that answer tells the two apart.
fn not_available(e: &anyhow::Error) -> bool {
    e.downcast_ref::<innertube::Refused>().is_some_and(|r| matches!(r.status.as_str(), "ERROR" | "UNPLAYABLE"))
}

/// YouTube said the video isn't there: the player's own "not available" refusal, or
/// yt-dlp's "Video unavailable". Without Premium, the account's uploads get this answer
/// (#455). Not a timeout, a rate limit, a proxy or any other failure.
fn gone(e: &anyhow::Error) -> bool {
    not_available(e)
        || e.chain().any(|c| {
            let m = c.to_string();
            m.contains("Video unavailable") || m.contains("This video is not available") || m.contains("This video is unavailable")
        })
}

/// The release feed without its repeats, in its own order.
fn distinct_releases(albums: Vec<Card>) -> Vec<Card> {
    let mut seen = std::collections::HashSet::new();
    albums
        .into_iter()
        .filter(|album| seen.insert(match &album.target {
            Target::Album(id) => id.clone(),
            _ => album.title.clone(),
        }))
        .collect()
}

/// Keep the signed-in release feed's order, using US charts and the user's home artists.
fn popular_new_albums(albums: &[Card], ranked_artists: &[String], preferred_artists: &[String]) -> Vec<Card> {
    let chart_ids: std::collections::HashSet<&str> = ranked_artists.iter().chain(preferred_artists).map(String::as_str).collect();
    let mut seen = std::collections::HashSet::new();
    albums
        .iter()
        .filter(|album| album.links.iter().any(|a| a.id.as_deref().is_some_and(|id| chart_ids.contains(id))))
        .filter(|album| seen.insert(match &album.target {
            Target::Album(id) => id.as_str(),
            _ => album.title.as_str(),
        }))
        .take(16)
        .cloned()
        .collect()
}

/// iTunes' main genre for an artist, the way Mochy's `ListeningGenres` finds it:
/// the same name first, otherwise the top hit. YouTube never says what genre
/// anything is; Apple does.
async fn itunes_genre(http: &reqwest::Client, name: &str) -> Option<String> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("term", name.trim())
        .append_pair("media", "music")
        .append_pair("entity", "musicArtist")
        .append_pair("limit", "5")
        .finish();
    let body: serde_json::Value = http
        .get(format!("https://itunes.apple.com/search?{query}"))
        .header("User-Agent", "Mozilla/5.0")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let results = body["results"].as_array()?;
    if results.is_empty() {
        return None;
    }
    let found = results
        .iter()
        .find(|r| r["artistName"].as_str().is_some_and(|a| a.trim().eq_ignore_ascii_case(name.trim())))
        .unwrap_or(&results[0]);
    found["primaryGenreName"].as_str().map(str::trim).filter(|g| !g.is_empty()).map(str::to_owned)
}

/// A release card's year, as its subtitle spells it out ("Album • Artist • 2024").
fn card_year(c: &Card) -> Option<u64> {
    c.subtitle.split([' ', '•', ',']).find_map(|t| t.trim().parse::<u64>().ok().filter(|y| (1950..=2100).contains(y)))
}

/// The playlist cards among a Related page's shelves, up to `limit` of them — a
/// "Because you like" row's garnish.
fn related_playlists(shelves: &[crate::model::Shelf], limit: usize) -> Vec<Card> {
    let mut out: Vec<Card> = Vec::new();
    for s in shelves {
        if let crate::model::ShelfKind::Cards(cards) = &s.kind {
            out.extend(cards.iter().filter(|c| matches!(c.target, Target::Playlist(_))).cloned());
        }
        out.truncate(limit);
        if out.len() == limit {
            break;
        }
    }
    out
}

/// The cards of the first shelf that lists playlists only — a genre page's playlist
/// shelf, whose cards a genre row carries beside its songs.
fn shelf_playlists(shelves: &[crate::model::Shelf]) -> Vec<Card> {
    shelves
        .iter()
        .find_map(|s| match &s.kind {
            crate::model::ShelfKind::Cards(cards) if !cards.is_empty() && cards.iter().all(|c| matches!(c.target, Target::Playlist(_))) => Some(cards.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Whether `author` names one of the seed artists.
fn authors_matches(artists: &[(String, String)], author: &str) -> bool {
    artists.iter().any(|(_, name)| name.eq_ignore_ascii_case(author))
}

/// Lists dealt out one item at a time — an artist at a time — up to `limit`, with
/// no doubles. Mochy's `ArtistVideos.interleave`.
fn interleave<I: Iterator<Item = Card>>(lists: Vec<I>, limit: usize) -> Vec<Card> {
    let mut rows: Vec<std::collections::VecDeque<Card>> = lists.into_iter().map(|l| l.collect()).collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    while out.len() < limit && rows.iter().any(|r| !r.is_empty()) {
        for row in &mut rows {
            if out.len() >= limit {
                break;
            }
            if let Some(c) = row.pop_front() {
                let id = match &c.target {
                    Target::Album(i) | Target::Playlist(i) | Target::Artist(i) => Some(i.clone()),
                    Target::Song(t) => Some(t.id.clone()),
                };
                if id.map_or(true, |id| seen.insert(id)) {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// "Episodes for later" is listed even when empty; hide it then.
fn saved_playlist_visible(card: &Card) -> bool {
    card.target != Target::Playlist("SE".into()) || card.subtitle.split_whitespace().any(|w| w.parse::<u64>().is_ok_and(|n| n > 0))
}

// Larger art URL for the background / now-playing view. Only what can be fetched:
// Discord and the OS's own fetchers take a URL, and a local song's cover isn't one.
pub fn art_url(t: &Track) -> Option<String> {
    let u = model::pick(&t.thumbs, 120)?;
    (u.starts_with("https://") || u.starts_with("http://")).then(|| sized(u, 544))
}

/// The art for the background and the accent, wherever it comes from: a fetch, or a
/// local song's cover file (see `local.rs`).
pub fn art_uri(t: &Track) -> Option<String> {
    model::pick(&t.thumbs, 120).map(|u| sized(u, 544))
}

#[cfg(test)]
mod playback_tests {
    use super::*;

    #[test]
    fn staged_download_survives_decoder_drop_and_handoff() {
        let shared = Shared::new(16, 0, None, stream::Format::Pcm { rate: 48_000, channels: 2 }, None, false);
        let staged = StagedTrack::new(2, "next".into(), shared.clone(), 0);
        let queued = stream::decoder(shared.clone(), false).unwrap();
        drop(queued);
        assert!(shared.filling(), "clearing the queued decoder must leave the download active");

        let playing = stream::decoder(staged.shared, false).unwrap();
        drop(staged.reader);
        assert!(shared.filling(), "the playback decoder now keeps the download active");

        drop(playing);
        assert!(shared.is_stopped(), "the download stops when its last reader goes away");
    }
}

#[cfg(test)]
mod explore_tests {
    use super::*;

    fn card(title: &str, target: Target, artist_id: Option<&str>, subtitle: &str) -> Card {
        Card {
            title: title.into(),
            subtitle: subtitle.into(),
            thumbs: vec![],
            target,
            round: false,
            links: artist_id.map(|id| model::Link { name: "Artist".into(), id: Some(id.into()) }).into_iter().collect(),
            album: None,
        }
    }

    #[test]
    fn show_all_lists_every_new_release_once_in_the_feeds_order() {
        let album = |title: &str, id: &str| card(title, Target::Album(id.into()), None, "");
        let found = distinct_releases(vec![album("One", "a"), album("Two", "b"), album("One again", "a"), album("Three", "c")]);
        assert_eq!(found.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["One", "Two", "Three"]);
    }

    #[test]
    fn new_releases_only_include_charting_artists_and_deduplicate() {
        let album = |id: &str, artist_id: &str| card(id, Target::Album(id.into()), Some(artist_id), "Album");
        let albums = vec![album("obscure", "other"), album("favorite-release", "favorite"), album("first-release", "popular"), album("second-release", "popular"), album("first-release", "popular")];
        let found = popular_new_albums(&albums, &["popular".into(), "popular".into()], &["favorite".into()]);
        assert_eq!(found.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["favorite-release", "first-release", "second-release"]);
    }

    #[test]
    fn empty_episodes_for_later_is_hidden() {
        let item = |id: &str, subtitle: &str| card("Episodes for later", Target::Playlist(id.into()), None, subtitle);
        assert!(!saved_playlist_visible(&item("SE", "Auto playlist")));
        assert!(!saved_playlist_visible(&item("SE", "Auto playlist • 0 episodes")));
        assert!(saved_playlist_visible(&item("SE", "Auto playlist • 2 episodes")));
        assert!(saved_playlist_visible(&item("PLcustom", "Playlist")));
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    fn refused(status: &str, reason: &str) -> anyhow::Error {
        innertube::Refused { status: status.into(), reason: reason.into() }.into()
    }

    #[test]
    fn the_bot_check_and_the_backup_streams_terms() {
        assert!(!bot_check(&refused("LOGIN_REQUIRED", "Sign in to confirm your age")));
        assert!(bot_check(&refused("LOGIN_REQUIRED", "Sign in to confirm you're not a bot")));
        let (old, moved) = ([0.0, 7.0, 14.0], [0.0, 6.9, 14.0]);
        // visionOS HLS: the download only checks the count, as before.
        assert!(same_segments(Source::VisionOsHls, Some(&old), Some(&moved)));
        assert!(same_segments(Source::VisionOs, None, None));
        assert!(same_segments(Source::SafariHls, Some(&old), Some(&old)));
        assert!(!same_segments(Source::SafariHls, Some(&old), Some(&moved)));
    }

    #[test]
    fn a_video_visionos_says_isnt_there_may_be_an_rss_episode() {
        // What visionOS answers for an episode of a podcast added by RSS.
        assert!(not_available(&refused("ERROR", "This video is not available")));
        assert!(not_available(&refused("UNPLAYABLE", "This video is unavailable")));
        assert!(not_available(&refused("ERROR", "x").context("visionOS player")));
        // Those that need an account keep their own route.
        assert!(!not_available(&refused("LOGIN_REQUIRED", "Sign in to confirm your age")));
        assert!(needs_account(&refused("LOGIN_REQUIRED", "Sign in to confirm your age")));
        assert!(!needs_account(&refused("ERROR", "This video is not available")));
        // Blocked where the user is: the signed-in player gets a try too (#373).
        let region = refused("UNPLAYABLE", "The uploader has not made this video available in your country");
        assert!(not_available(&region) && !needs_account(&region));
        let premium = refused("UNPLAYABLE", "This video is only available to Music Premium members");
        assert!(needs_account(&premium));
        // Only the player's own answer, not an error that reads like one.
        assert!(!not_available(&anyhow::anyhow!("ERROR: This video is not available")));
    }

    #[test]
    fn only_youtubes_not_available_answer_counts_as_gone() {
        assert!(gone(&refused("ERROR", "This video is not available").context("visionOS player")));
        assert!(gone(&anyhow::anyhow!("ERROR: [youtube] cy5_wOUTsfU: Video unavailable. This video is not available")));
        // Other failures keep their own words, even for an upload without Premium.
        assert!(!gone(&refused("LOGIN_REQUIRED", "Sign in to confirm your age")));
        assert!(!gone(&anyhow::anyhow!("HTTP status client error (429 Too Many Requests)")));
        assert!(!gone(&anyhow::anyhow!("operation timed out")));
        assert!(!gone(&anyhow::anyhow!("tunnel error: proxy authorization required")));
        assert!(!gone(&anyhow::anyhow!("ERROR: [youtube] x: n challenge solving failed")));
    }

    /// Read-only, signed in to an account with a podcast added by RSS (NPR's Planet
    /// Money): visionOS says the episode isn't available, and the web player gives its
    /// feed's file, which is reachable.
    /// `YTM_DATA_DIR=<profile> cargo test --release -- --ignored rss_episode_live --nocapture`
    #[tokio::test]
    #[ignore]
    async fn rss_episode_live() {
        let dir = PathBuf::from(std::env::var("YTM_DATA_DIR").unwrap());
        let api = ytmapi::Api::new(&dir);
        let session = api.account().expect("no session in the vault");
        let (http, solver) = (reqwest::Client::new(), jsc::Solver::new(&dir));
        let id = std::env::var("YTM_RSS_EPISODE").unwrap_or_else(|_| "M77cW_SUPm4".into());
        let vd = api.visitor_data(false).await.unwrap();
        let Err(e) = innertube::audio_stream(&http, &id, &vd, false).await else { panic!("visionOS played {id}") };
        println!("visionOS: {e:#}");
        assert!(not_available(&e), "{e:#}");
        let t = std::time::Instant::now();
        let feed = session.feed(&http, &solver, &id).await.unwrap().expect("not an RSS episode");
        println!("web player: {} ms, {} (in {:?})", feed.duration_ms, feed.url, t.elapsed());
        assert!(feed.duration_ms > 0);
        let (file, size) = stream::probe_feed(&http, &feed.url, webmusic::UA).await.unwrap();
        println!("  -> {file}: {size} bytes");
        assert!(size > 0);
    }
}

#[cfg(test)]
mod cookie_log_tests {
    use super::Backend;

    #[test]
    fn cookie_log_names_omit_malformed_values() {
        assert!(Backend::cookie_names_for_log("rawsecretvaluewithoutanequals").is_empty());
        assert_eq!(
            Backend::cookie_names_for_log("SAPISID=abc; junk; SID=xyz; NOT_REAL=1"),
            vec!["SAPISID", "SID"]
        );
    }
}

#[cfg(test)]
mod new_playlist_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::time::Duration;

    /// Loads that fail `fails` times, then succeed, `wait` apart; how they ended and how
    /// many were made.
    fn load(made: &NewPlaylists, id: &str, fails: usize, wait: Duration) -> (anyhow::Result<()>, usize) {
        let calls = AtomicUsize::new(0);
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let r = rt.block_on(load_new_playlist(made, id, wait, std::time::Instant::now, || async {
            if calls.fetch_add(1, Relaxed) < fails { Err(ytm::NoPlaylist.into()) } else { Ok(()) }
        }));
        (r, calls.load(Relaxed))
    }

    fn made(lately: &[(&str, Duration)]) -> NewPlaylists {
        std::sync::Mutex::new(lately.iter().map(|(id, ago)| (id.to_string(), std::time::Instant::now() - *ago)).collect())
    }

    #[test]
    fn a_playlist_just_made_is_asked_for_again_until_it_is_there() {
        let (r, calls) = load(&made(&[("PLnew", Duration::ZERO)]), "PLnew", 2, Duration::ZERO);
        assert!(r.is_ok());
        assert_eq!(calls, 3);
    }

    #[test]
    fn a_playlist_that_never_comes_fails_once_it_is_no_longer_new() {
        let start = std::time::Instant::now();
        let made = made(&[("PLnew", Duration::ZERO)]);
        let calls = AtomicUsize::new(0);
        // A controlled clock advances 4 s per attempt: expiry happens after 3 tries.
        let clock = || start + Duration::from_secs(4 * calls.load(Relaxed) as u64);
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let r: anyhow::Result<()> = rt.block_on(load_new_playlist(&made, "PLnew", Duration::ZERO, clock, || async {
            calls.fetch_add(1, Relaxed);
            Err(ytm::NoPlaylist.into())
        }));
        assert!(r.is_err());
        assert_eq!(calls.load(Relaxed), 3);
    }

    #[test]
    fn two_made_in_a_row_are_both_asked_for_again() {
        let lately = NewPlaylists::default();
        note_new_playlist(&lately, "PLa");
        note_new_playlist(&lately, "PLb");
        for id in ["PLa", "PLb"] {
            assert_eq!(load(&lately, id, 1, Duration::ZERO).1, 2, "{id}");
        }
    }

    #[test]
    fn other_or_older_playlists_fail_at_once() {
        for (m, id) in [(made(&[("PLnew", Duration::ZERO)]), "PLother"), (made(&[("PLold", NEW_PLAYLIST_FOR)]), "PLold"), (NewPlaylists::default(), "PLany")] {
            let (r, calls) = load(&m, id, usize::MAX, Duration::ZERO);
            assert!(r.is_err());
            assert_eq!(calls, 1, "{id}");
        }
    }

    #[test]
    fn a_playlist_just_made_fails_at_once_on_any_other_error() {
        let calls = AtomicUsize::new(0);
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let r: anyhow::Result<()> = rt.block_on(load_new_playlist(&made(&[("PLnew", Duration::ZERO)]), "PLnew", Duration::ZERO, std::time::Instant::now, || async {
            calls.fetch_add(1, Relaxed);
            anyhow::bail!("Your YouTube sign-in has expired")
        }));
        assert_eq!(r.unwrap_err().to_string(), "Your YouTube sign-in has expired");
        assert_eq!(calls.load(Relaxed), 1);
    }
}

#[cfg(test)]
mod download_queue_tests {
    use super::*;

    fn song(id: &str) -> Track {
        Track { id: id.into(), title: id.to_uppercase(), ..Default::default() }
    }

    fn songs(ids: &[&str]) -> Vec<Track> {
        ids.iter().map(|id| song(id)).collect()
    }

    fn run<'a>(q: &'a DownloadQueue, key: &str) -> &'a DownloadRun {
        q.runs.iter().find(|r| r.key == key).unwrap()
    }

    fn waiting(q: &DownloadQueue) -> Vec<&str> {
        q.waiting.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn a_song_two_runs_want_downloads_once_for_both() {
        let mut q = DownloadQueue::default();
        assert_eq!(q.add(Some("A".into()), "A".into(), 3, songs(&["1", "2"])), ("A".to_owned(), 2));
        assert_eq!(q.add(Some("B".into()), "B".into(), 2, songs(&["2", "3"])), ("B".to_owned(), 2));
        assert_eq!(waiting(&q), ["1", "2", "3"]);
        let (a, b) = (run(&q, "A"), run(&q, "B"));
        assert_eq!((a.total, a.done, a.skipped), (3, 1, 1));
        assert_eq!((b.total, b.done), (2, 0));

        let two = q.waiting[1].clone();
        q.finish(&two, &Ok::<_, ()>(true));
        assert_eq!((run(&q, "A").done, run(&q, "A").saved), (2, 1));
        assert_eq!((run(&q, "B").done, run(&q, "B").saved), (1, 1));
    }

    #[test]
    fn queued_again_a_run_takes_on_only_what_it_lacks() {
        let mut q = DownloadQueue::default();
        q.add(Some("A".into()), "A".into(), 2, songs(&["1", "2"]));
        assert_eq!(q.add(Some("A".into()), "A".into(), 3, songs(&["1", "2", "3"])).1, 1);
        assert_eq!(waiting(&q), ["1", "2", "3"]);
        assert_eq!(run(&q, "A").total, 3);
    }

    #[test]
    fn queued_again_a_failed_song_is_retried_not_counted_twice() {
        let mut q = DownloadQueue::default();
        q.add(Some("A".into()), "A".into(), 3, songs(&["1", "2", "3"]));
        let one = q.next().unwrap();
        q.finish(&one, &Err::<bool, _>(()));
        assert_eq!((run(&q, "A").done, run(&q, "A").failed.clone()), (1, vec!["1".to_owned()]));

        // Queued again from the card's menu while 2 and 3 are still to go: 1 failed, so
        // it isn't downloaded and comes back; 2 and 3 are on their way already.
        assert_eq!(q.add(Some("A".into()), "A".into(), 3, songs(&["1", "2", "3"])).1, 1);
        let a = run(&q, "A");
        assert_eq!((a.total, a.done), (3, 0));
        assert!(a.failed.is_empty() && a.failed_ids.is_empty());
        assert_eq!(waiting(&q), ["2", "3", "1"]);

        // It fails again: listed once.
        for _ in 0..3 {
            let t = q.next().unwrap();
            let failed = t.id == "1";
            q.finish(&t, &if failed { Err(()) } else { Ok(true) });
        }
        let a = run(&q, "A");
        assert_eq!((a.total, a.done, a.saved), (3, 3, 2));
        assert_eq!(a.failed, ["1"]);
        assert!(a.finished());
    }

    #[test]
    fn cancelling_drops_only_the_songs_no_other_run_wants() {
        let mut q = DownloadQueue::default();
        q.add(Some("A".into()), "A".into(), 3, songs(&["1", "2", "3"]));
        q.add(Some("B".into()), "B".into(), 1, songs(&["3"]));
        // 1 is on its way: it finishes.
        let one = q.next().unwrap();
        assert!(q.cancel("A"));
        assert!(!q.cancel("nothing"));
        assert_eq!(waiting(&q), ["3"]);
        assert_eq!(q.wanted["3"], ["B"]);
        let a = run(&q, "A");
        assert_eq!((a.total, a.done, a.cancelled), (1, 0, true));
        q.finish(&one, &Ok::<_, ()>(true));
        assert!(run(&q, "A").finished());

        // A finished run is listed once more, then let go.
        let Resp::Downloads(runs) = q.snapshot() else { panic!() };
        assert_eq!(runs.len(), 2);
        assert_eq!(q.runs.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["B"]);
    }

    #[test]
    fn selections_get_keys_of_their_own_and_workers_are_capped() {
        let mut q = DownloadQueue::default();
        assert_eq!(q.add(None, String::new(), 1, songs(&["1"])).0, "selection-1");
        assert_eq!(q.add(None, String::new(), 2, songs(&["2", "3"])).0, "selection-2");
        assert_eq!(q.more_workers(), DOWNLOADS_AT_ONCE.min(3));
        assert_eq!(q.more_workers(), 0);
        while q.next().is_some() {}
        assert_eq!(q.workers, DOWNLOADS_AT_ONCE.min(3) - 1);
    }
}

#[cfg(test)]
mod upgrade_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn an_expired_handoff_cannot_be_committed_after_the_stream_is_cancelled() {
        let (send, mut wait) = tokio::sync::oneshot::channel::<Option<u64>>();
        assert_eq!(finish_upgrade_wait(&mut wait), None);
        assert!(send.send(None).is_err(), "engine still allowed to take the cancelled decoder");
        let (send, mut wait) = tokio::sync::oneshot::channel::<Option<u64>>();
        send.send(Some(1)).unwrap();
        assert_eq!(finish_upgrade_wait(&mut wait), Some(1), "an already committed handoff must stand");
    }

    #[test]
    fn lossless_choice_follows_the_play_or_saved_song_only() {
        use SongChoice::*;
        let mut prefs = SongQuality::default();
        prefs.choose(7, "song", "video", Once);
        assert_eq!(prefs.choice(7, "song"), Once);
        assert_eq!(prefs.choice(8, "song"), Follow);
        assert!(prefs.saved.is_empty());
        prefs.choose(7, "song", "video", Always);
        let mut restored = SongQuality::load(&prefs.encode());
        assert_eq!(restored.choice(9, "video"), Always);
        assert_eq!(restored.choice(10, "song"), Always);
        assert_eq!(restored.choice(11, "next"), Follow);
        restored.choose(10, "song", "video", Follow);
        assert!(restored.saved.is_empty());
        assert_eq!(restored.choice(10, "song"), Follow);
        // A one-play is this play only: the saved pair survives it — and a
        // failed one-play clearing the override — so the next generation
        // still plays it.
        restored.choose(11, "song", "video", Always);
        restored.choose(11, "song", "video", Once);
        assert_eq!(restored.choice(11, "song"), Once);
        restored.once = None; // the failure path clears the override, never the map
        assert_eq!(restored.choice(11, "song"), Always);
        assert_eq!(restored.choice(12, "song"), Always);
        assert_eq!(restored.choice(12, "video"), Always);
    }

    #[test]
    fn resetting_the_song_also_clears_its_saved_video_alias() {
        let mut prefs = SongQuality::default();
        prefs.choose(1, "song", "video", SongChoice::Always);
        prefs.choose(2, "other", "other", SongChoice::Always);
        let mut prefs = SongQuality::load(&prefs.encode());
        prefs.choose(3, "song", "song", SongChoice::Follow);
        assert_eq!(prefs.choice(4, "video"), SongChoice::Follow);
        assert_eq!(prefs.choice(4, "other"), SongChoice::Always);
    }

    #[test]
    fn only_lossless_can_replace_dolby_when_requested() {
        let mut joc = info("E-AC-3", Some(768));
        joc.atmos = true;
        let dolby = Shared::new(0, 0, None, stream::Format::Aac, Some(joc), false);
        let flac = playing("FLAC", None, 0, 0);
        let aac = playing("AAC", Some(320), 0, 0);
        let bed = playing("E-AC-3", Some(769), 0, 0);
        assert!(!bed.preferred_over(&aac, UpgradeMode::Better));
        assert!(!bed.preferred_over(&flac, UpgradeMode::Better));
        assert!(dolby.preferred_over(&bed, UpgradeMode::Better));
        assert!(!flac.preferred_over(&dolby, UpgradeMode::Better));
        assert!(flac.preferred_over(&dolby, UpgradeMode::Lossless));
        assert!(!aac.preferred_over(&dolby, UpgradeMode::Lossless));
        assert!(!dolby.preferred_over(&flac, UpgradeMode::Lossless));
        assert!(dolby.preferred_over(&flac, UpgradeMode::Better));
        assert!(!flac.preferred_over(&flac, UpgradeMode::Lossless));
        assert!(!publish_upgrade(Some((1, 2)), 1, 1));
        assert!(publish_upgrade(None, 1, 1));
        assert!(!dolby.preferred_over(&flac, UpgradeMode::DolbyFallback));
        assert!(dolby.preferred_over(&aac, UpgradeMode::DolbyFallback));
        assert!(!aac.preferred_over(&dolby, UpgradeMode::DolbyFallback));
    }

    fn info(codec: &str, bitrate_kbps: Option<u32>) -> hires::Info {
        hires::Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps,
            sample_rate: None,
            bit_depth: None,
            channels: None,
            atmos: false,
            size: 1,
            duration_ms: 1,
        }
    }

    fn playing(codec: &str, bitrate: Option<u32>, total: u64, duration_ms: u64) -> std::sync::Arc<Shared> {
        Shared::new(total, duration_ms, None, stream::Format::Aac, Some(info(codec, bitrate)), false)
    }

    #[test]
    fn windows_quality_follows_route_and_preserves_explicit_choices() {
        let auto = WindowsPolicy::new(WindowsQuality::Auto, true, true);
        assert!(auto.prefer_atmos());
        assert_eq!(auto.upgrade_mode(), UpgradeMode::Windows { prefer_atmos: true, allow_atmos_fallback: true, automatic: true });
        assert!(auto.atmos_fallback_allowed());
        assert_eq!(auto.key(), (true, true, true));

        let auto_stereo = WindowsPolicy::new(WindowsQuality::Auto, false, true);
        assert!(!auto_stereo.prefer_atmos());
        assert_eq!(auto_stereo.upgrade_mode(), UpgradeMode::Windows { prefer_atmos: false, allow_atmos_fallback: true, automatic: true });
        // A route without spatial audio still allows unsolicited Atmos as a fallback.
        assert!(auto_stereo.atmos_fallback_allowed());
        assert_eq!(auto_stereo.key(), (false, true, true));
        assert_eq!(auto_stereo.find_policy(false), hires::FindPolicy { lossless_first: true, skip_atmos: false });

        let auto_no_decoders = WindowsPolicy::new(WindowsQuality::Auto, false, false);
        assert!(!auto_no_decoders.prefer_atmos());
        assert!(!auto_no_decoders.atmos_fallback_allowed());
        assert_eq!(auto_no_decoders.upgrade_mode(), UpgradeMode::Windows { prefer_atmos: false, allow_atmos_fallback: false, automatic: true });
        assert_eq!(auto_no_decoders.key(), (false, false, true));
        assert_eq!(auto_no_decoders.find_policy(false), hires::FindPolicy { lossless_first: true, skip_atmos: true });

        let auto_passthrough = WindowsPolicy::new(WindowsQuality::Auto, true, false);
        assert!(auto_passthrough.prefer_atmos());
        assert!(auto_passthrough.atmos_fallback_allowed());
        assert_eq!(auto_passthrough.upgrade_mode(), UpgradeMode::Windows { prefer_atmos: true, allow_atmos_fallback: true, automatic: true });
        assert_eq!(auto_passthrough.find_policy(true), hires::FindPolicy { lossless_first: false, skip_atmos: false });

        let atmos = WindowsPolicy::new(WindowsQuality::Atmos, false, true);
        assert!(atmos.prefer_atmos());
        assert_eq!(atmos.upgrade_mode(), UpgradeMode::Windows { prefer_atmos: true, allow_atmos_fallback: true, automatic: false });
        assert!(atmos.atmos_fallback_allowed());
        assert_eq!(atmos.key(), (true, true, false));

        let stereo = WindowsPolicy::new(WindowsQuality::Stereo, true, true);
        assert!(!stereo.prefer_atmos());
        assert_eq!(stereo.upgrade_mode(), UpgradeMode::Windows { prefer_atmos: false, allow_atmos_fallback: false, automatic: false });
        assert!(!stereo.atmos_fallback_allowed());
        assert_eq!(stereo.key(), (false, false, false));

        // Only route-following Auto goes stale when the settled route flips;
        // forced Atmos/Stereo and ordinary modes stay valid.
        let auto = auto.upgrade_mode();
        assert!(auto.windows_route_matches(true));
        assert!(!auto.windows_route_matches(false));
        let auto_stereo = auto_stereo.upgrade_mode();
        assert!(auto_stereo.windows_route_matches(false));
        assert!(!auto_stereo.windows_route_matches(true));
        for forced in [atmos.upgrade_mode(), stereo.upgrade_mode(), UpgradeMode::Better, UpgradeMode::Lossless, UpgradeMode::DolbyFallback] {
            assert!(forced.windows_route_matches(false));
            assert!(forced.windows_route_matches(true));
        }

        assert_eq!(WindowsQuality::default(), WindowsQuality::Auto);
        assert_eq!(WindowsQuality::from_u8(WindowsQuality::Stereo.as_u8()), WindowsQuality::Stereo);
        // Non-immersive Auto keeps unsolicited Atmos as a fallback behind lossless;
        // Stereo skips it entirely.
        assert_eq!(windows_find_policy(false, true), hires::FindPolicy { lossless_first: true, skip_atmos: false });
        assert_eq!(windows_find_policy(false, false), hires::FindPolicy { lossless_first: true, skip_atmos: true });
        assert_eq!(windows_find_policy(true, true), hires::FindPolicy { lossless_first: false, skip_atmos: false });
    }

    #[test]
    fn windows_ladder_prefers_lossless_over_an_atmos_downmix_and_keeps_fallbacks() {
        let info = |codec: &str, bitrate: Option<u32>, rate: Option<u32>, bits: Option<u32>, atmos: bool| hires::Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps: bitrate,
            sample_rate: rate,
            bit_depth: bits,
            channels: None,
            atmos,
            size: 1,
            duration_ms: 1,
        };
        let low = info("AAC", Some(128), None, None, false);
        let high = info("AAC", Some(320), None, None, false);
        let flac = info("FLAC", None, Some(44_100), Some(16), false);
        let hires = info("FLAC", None, Some(96_000), Some(24), false);
        let atmos = info("E-AC-3", Some(768), Some(48_000), None, true);
        let shared = |i: Option<hires::Info>| Shared::new(0, 0, None, stream::Format::Aac, i, false);
        let (low, high, flac, hires, atmos) = (shared(Some(low)), shared(Some(high)), shared(Some(flac)), shared(Some(hires)), shared(Some(atmos)));

        let downmix_last = UpgradeMode::Windows { prefer_atmos: false, allow_atmos_fallback: true, automatic: true };
        // Lossless copies outrank an Atmos downmix; an Atmos fallback can still
        // replace lossy audio and a better lossless copy can replace it later.
        assert!(!flac.accepts(Some(&info("FLAC", None, Some(44_100), Some(16), false)), downmix_last));
        assert!(hires.preferred_over(&flac, downmix_last));
        assert!(flac.preferred_over(&atmos, downmix_last));
        assert!(hires.preferred_over(&atmos, downmix_last));
        assert!(!atmos.preferred_over(&flac, downmix_last));
        assert!(!atmos.preferred_over(&hires, downmix_last));
        assert!(atmos.preferred_over(&low, downmix_last));
        assert!(atmos.preferred_over(&high, downmix_last));
        assert!(flac.preferred_over(&high, downmix_last));
        assert!(high.preferred_over(&low, downmix_last), "the 256+ kbps lossy rung stays an upgrade");
        // An unverified/empty current copy is still a lossy starting point.
        let youtube = shared(None);
        assert!(atmos.preferred_over(&youtube, downmix_last));
        assert!(flac.preferred_over(&youtube, downmix_last));

        // Stereo skips Atmos copies altogether, while still replacing an Atmos
        // downmix that was already playing with a lossless copy.
        let stereo = UpgradeMode::Windows { prefer_atmos: false, allow_atmos_fallback: false, automatic: false };
        assert!(!atmos.preferred_over(&youtube, stereo));
        assert!(!atmos.preferred_over(&low, stereo));
        assert!(flac.preferred_over(&atmos, stereo));
        assert!(hires.preferred_over(&atmos, stereo));
        assert!(!atmos.preferred_over(&flac, stereo));

        let atmos_first = UpgradeMode::Windows { prefer_atmos: true, allow_atmos_fallback: true, automatic: true };
        assert!(atmos.preferred_over(&hires, atmos_first));
        assert!(atmos.preferred_over(&flac, atmos_first));
        assert!(hires.preferred_over(&flac, atmos_first));
        assert!(!flac.preferred_over(&atmos, atmos_first));
        assert!(!hires.preferred_over(&atmos, atmos_first));
        assert!(atmos.preferred_over(&low, UpgradeMode::DolbyFallback));
        assert!(atmos.preferred_over(&high, UpgradeMode::DolbyFallback));
        assert!(!atmos.preferred_over(&flac, UpgradeMode::DolbyFallback));
        assert!(flac.preferred_over(&atmos, UpgradeMode::Lossless));
    }

    #[test]
    fn windows_recheck_only_when_the_playing_copy_is_not_settled() {
        let info = |lossless: bool, atmos: bool| hires::Info {
            source: "Addon".into(),
            host: "example".into(),
            codec: if atmos { "E-AC-3" } else if lossless { "FLAC" } else { "AAC" }.into(),
            quality: String::new(),
            bitrate_kbps: None,
            sample_rate: None,
            bit_depth: None,
            channels: None,
            atmos,
            size: 1,
            duration_ms: 1,
        };
        let lossless = info(true, false);
        let atmos = info(false, true);
        let lossy = info(false, false);
        assert!(!windows_should_lookup(Some(&lossless), false));
        assert!(windows_should_lookup(Some(&lossless), true));
        assert!(windows_should_lookup(Some(&atmos), false));
        assert!(!windows_should_lookup(Some(&atmos), true));
        assert!(windows_should_lookup(Some(&lossy), false));
        assert!(windows_should_lookup(Some(&lossy), true));
        assert!(windows_should_lookup(None, false));
        assert!(windows_should_lookup(None, true));
    }

    #[test]
    fn windows_route_dedups_last_applied_policy() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let (immersive, stereo) = ((true, true, true), (false, false, false));
        let downmix = (false, true, true);
        assert!(state.note_playback(&wanted, &revision, 7, "song", immersive, true));
        assert_eq!(revision.load(Ordering::Acquire), 1);
        assert!(state.policy_matches(7, "song", immersive));
        assert_eq!(state.observe(&wanted, &revision, 7, "song", immersive, false), None);
        assert_eq!(revision.load(Ordering::Acquire), 1);
        assert!(state.observe(&wanted, &revision, 7, "song", downmix, false).is_some());
        assert_eq!(state.observe(&wanted, &revision, 7, "song", downmix, false), None, "same effective policy is a no-op");
        assert!(state.observe(&wanted, &revision, 7, "song", stereo, false).is_some(), "Stereo differs in the fallback policy");
        wanted.store(8, Ordering::Release);
        assert!(state.observe(&wanted, &revision, 8, "song", stereo, false).is_some(), "new generation");
        assert!(state.observe(&wanted, &revision, 8, "next", stereo, false).is_some(), "new track");
        wanted.store(9, Ordering::Release);
        assert!(state.note_playback(&wanted, &revision, 9, "later", immersive, true));
        assert_eq!(state.observe(&wanted, &revision, 9, "later", immersive, false), None);
        assert!(state.observe(&wanted, &revision, 9, "later", downmix, false).is_some());
    }

    #[test]
    fn windows_stale_playback_cannot_bump_or_replace_the_new_play() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let (old, new) = ((false, true, true), (true, true, true));
        assert!(state.note_playback(&wanted, &revision, 7, "old", old, true));
        assert_eq!(revision.load(Ordering::Acquire), 1);
        wanted.store(8, Ordering::Release);
        assert!(!state.note_playback(&wanted, &revision, 7, "old", old, true), "stale callback is rejected");
        assert_eq!(revision.load(Ordering::Acquire), 1);
        assert!(state.note_playback(&wanted, &revision, 8, "new", new, true));
        assert_eq!(revision.load(Ordering::Acquire), 2);
        assert!(!state.note_playback(&wanted, &revision, 7, "old", old, true));
        assert_eq!(revision.load(Ordering::Acquire), 2, "stale callback did not cancel the new lookup");
        assert!(state.policy_matches(8, "new", new));
        assert!(!state.policy_matches(8, "old", old));

        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(8);
        let revision = std::sync::atomic::AtomicU64::new(4);
        assert!(!state.note_playback(&wanted, &revision, 7, "old", old, true));
        assert_eq!(revision.load(Ordering::Acquire), 4);
        assert!(state.observe(&wanted, &revision, 8, "new", new, false).is_some(), "stale note left no applied record to suppress the new play");
    }

    #[test]
    fn windows_note_keeps_explicit_song_overrides_revision_free() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(3);
        let stereo = (false, false, false);
        assert!(state.note_playback(&wanted, &revision, 7, "song", stereo, false));
        assert_eq!(revision.load(Ordering::Acquire), 3, "explicit override keeps its own revision");
        assert!(state.policy_matches(7, "song", stereo));
    }

    #[test]
    fn windows_cancelled_lookup_rechecks_once_when_its_policy_returns() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let stereo = (false, false, false);
        let atmos = (true, true, true);
        assert!(state.note_playback(&wanted, &revision, 7, "song", stereo, true));
        let lookup_revision = revision.load(Ordering::Acquire);
        assert!(state.mark_cancelled(&wanted, 7, "song", stereo, stereo, lookup_revision));
        assert!(state.retry_pending(7));
        assert!(!state.policy_matches(7, "song", stereo), "a cancelled lookup must not look like a settled baseline");
        let recheck = state.observe(&wanted, &revision, 7, "song", stereo, false);
        assert_eq!(recheck, Some(2), "returning to the cancelled policy re-evaluates once");
        assert!(!state.retry_pending(7));
        assert_eq!(state.observe(&wanted, &revision, 7, "song", stereo, false), None, "the retry is consumed");
        assert!(!state.mark_cancelled(&wanted, 7, "song", stereo, stereo, lookup_revision), "an older revision cannot re-arm the retry");

        assert!(state.observe(&wanted, &revision, 7, "song", atmos, false).is_some());
        let atmos_revision = revision.load(Ordering::Acquire);
        assert!(state.mark_cancelled(&wanted, 7, "song", atmos, atmos, atmos_revision));
        assert!(!state.mark_cancelled(&wanted, 7, "song", stereo, stereo, atmos_revision), "another policy cannot consume the retry");
        assert!(state.observe(&wanted, &revision, 7, "song", stereo, false).is_some(), "a settled policy change takes its own lookup");
    }

    #[test]
    fn windows_cancelled_lookup_retries_the_policy_the_change_returned_to() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let stereo = (false, false, false);
        let atmos = (true, true, true);
        assert!(state.note_playback(&wanted, &revision, 7, "song", stereo, true));
        // A lookup prepared for Atmos aborts when the route returns to Stereo,
        // whose earlier lookup was replaced; Stereo is owed one retry.
        assert!(state.mark_cancelled(&wanted, 7, "song", atmos, stereo, 2));
        assert!(state.retry_pending(7));
        assert_eq!(state.observe(&wanted, &revision, 7, "song", stereo, false), Some(2), "the returned policy retries once");
        assert!(!state.retry_pending(7));
        // A newer applied evaluation owns the lookup even for the same policy.
        let newer = revision.load(Ordering::Acquire);
        assert!(state.observe(&wanted, &revision, 7, "song", stereo, true).is_some());
        assert!(!state.mark_cancelled(&wanted, 7, "song", stereo, stereo, newer), "an older lookup cannot cancel the newer evaluation");
    }

    #[test]
    fn windows_cancelled_lookup_accepts_a_bump_before_it_loaded_and_applied_retries() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let stereo = (false, false, false);
        assert!(state.note_playback(&wanted, &revision, 7, "song", stereo, true));
        // A quality change bumps the revision after playback was noted, without
        // rewriting the applied record; a lookup that loaded the newer revision
        // still belongs to this applied policy.
        let bumped = revision.fetch_add(1, Ordering::AcqRel) + 1;
        assert!(state.mark_cancelled(&wanted, 7, "song", stereo, stereo, bumped));
        assert!(state.retry_pending(7));
        assert!(!state.policy_matches(7, "song", stereo));
        // A following song's revision-keyed lookup cancelled before it starts
        // also keeps its applied policy retryable, unless a newer choice owns it.
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(9);
        assert!(state.note_playback(&wanted, &revision, 9, "song", stereo, true));
        let choice_rev = revision.fetch_add(1, Ordering::AcqRel) + 1;
        assert!(state.mark_cancelled_applied(&wanted, 9, "song", choice_rev));
        assert!(state.retry_pending(9));
        state.note_revision(choice_rev + 1);
        assert!(!state.mark_cancelled_applied(&wanted, 9, "song", choice_rev), "a newer revision owns the retry");
    }

    #[test]
    fn windows_engine_rejections_arm_one_retry_per_applied_policy() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let stereo = (false, false, false);
        assert!(state.note_playback(&wanted, &revision, 7, "song", stereo, true));
        // The engine refuses the first handoff — an output that never opened,
        // say. One retry is armed, and a second refusal while that retry is
        // still outstanding leaves it for observe to consume.
        let r = revision.load(Ordering::Acquire);
        assert!(state.mark_engine_rejected(&wanted, 7, "song", stereo, stereo, r));
        assert!(state.retry_pending(7));
        assert!(state.mark_engine_rejected(&wanted, 7, "song", stereo, stereo, r));
        assert!(state.retry_pending(7), "a later refusal neither clears nor re-arms an outstanding retry");
        // The retry's own re-evaluation carries the refusal forward.
        assert_eq!(state.observe(&wanted, &revision, 7, "song", stereo, false), Some(2));
        assert!(!state.retry_pending(7));
        // The engine refuses the retry too: no further retry is armed, so the
        // UI's re-arm cannot drive an endless reopen loop on it.
        let r2 = revision.load(Ordering::Acquire);
        assert!(state.mark_engine_rejected(&wanted, 7, "song", stereo, stereo, r2));
        assert!(!state.retry_pending(7), "a persistent open failure must not re-arm");
        // A committed publish clears the refusals: the output demonstrably
        // opened, so a later refusal is transient and arms again.
        state.clear_rejections(7, "song");
        assert!(state.mark_engine_rejected(&wanted, 7, "song", stereo, stereo, r2));
        assert!(state.retry_pending(7), "the cleared count arms the first retry again");
        // Another song's publish leaves this record alone, and its own clear
        // spares the armed retry — only observe consumes that.
        state.clear_rejections(7, "other");
        assert!(state.retry_pending(7));
        state.clear_rejections(7, "song");
        assert!(state.retry_pending(7), "clearing the count keeps the armed retry");
        // A forced re-evaluation starts from a clean slate as well.
        assert!(state.observe(&wanted, &revision, 7, "song", stereo, true).is_some());
        let r4 = revision.load(Ordering::Acquire);
        assert!(state.mark_engine_rejected(&wanted, 7, "song", stereo, stereo, r4));
        assert!(state.retry_pending(7), "the fresh record arms the first retry again");
        // A different policy starts its own count.
        let atmos = (true, true, true);
        assert!(state.observe(&wanted, &revision, 7, "song", atmos, false).is_some());
        let r5 = revision.load(Ordering::Acquire);
        assert!(state.mark_engine_rejected(&wanted, 7, "song", atmos, atmos, r5));
        assert!(state.retry_pending(7), "a new policy starts its own first refusal");
    }

    #[test]
    fn windows_post_accept_publication_evaluates_the_final_policy_once() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let atmos = (true, true, false);
        let stereo = (false, false, false);
        assert!(state.note_playback(&wanted, &revision, 7, "song", atmos, true));
        let accepted_revision = revision.load(Ordering::Acquire);
        // Stereo route change while the accepted Atmos commit waits: the backend
        // still describes FLAC, so this observes Stereo but does not look up yet.
        let observed = state.observe(&wanted, &revision, 7, "song", stereo, false);
        assert_eq!(observed, Some(2));
        let mode = UpgradeMode::Windows { prefer_atmos: true, allow_atmos_fallback: true, automatic: false };
        let policy = WindowsPolicy::new(WindowsQuality::Stereo, true, true);
        assert!(windows_policy_or_revision_changed(mode, policy, accepted_revision, revision.load(Ordering::Acquire)));
        // Publication keeps the accepted copy, then forces one evaluation for the
        // final policy even though that policy key was already observed.
        let final_revision = state.observe(&wanted, &revision, 7, "song", stereo, true);
        assert_eq!(final_revision, Some(3), "post-accept evaluation bypasses applied-key dedup once");
        assert_eq!(state.observe(&wanted, &revision, 7, "song", stereo, false), None, "and is bounded to that one check");
    }

    #[test]
    fn windows_post_accept_only_retries_windows_upgrades_whose_policy_or_revision_changed() {
        let stereo_policy = WindowsPolicy::new(WindowsQuality::Stereo, true, true);
        let auto_policy = WindowsPolicy::new(WindowsQuality::Auto, false, true);
        let stereo_mode = UpgradeMode::Windows { prefer_atmos: false, allow_atmos_fallback: false, automatic: false };
        let atmos_mode = UpgradeMode::Windows { prefer_atmos: true, allow_atmos_fallback: true, automatic: false };
        assert_eq!(windows_policy_key(stereo_mode), Some((false, false, false)));
        assert_eq!(windows_policy_key(atmos_mode), Some((true, true, false)));
        assert_eq!(windows_policy_key(UpgradeMode::Lossless), None);
        assert!(!windows_policy_or_revision_changed(stereo_mode, stereo_policy, 2, 2));
        assert!(windows_policy_or_revision_changed(stereo_mode, stereo_policy, 1, 2), "revision changed");
        assert!(windows_policy_or_revision_changed(stereo_mode, auto_policy, 2, 2), "policy changed");
        assert!(windows_policy_or_revision_changed(atmos_mode, stereo_policy, 2, 2), "policy changed from Atmos to Stereo");
        assert!(!windows_policy_or_revision_changed(UpgradeMode::Lossless, stereo_policy, 1, 2), "explicit lossless keeps its own lookup");
    }

    #[test]
    fn windows_note_revision_transfers_ownership_from_an_older_lookup() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let stereo = (false, false, false);
        assert!(state.note_playback(&wanted, &revision, 7, "song", stereo, true));
        let new_revision = revision.fetch_add(1, Ordering::AcqRel) + 1;
        state.note_revision(new_revision);
        assert!(!state.mark_cancelled(&wanted, 7, "song", stereo, stereo, 1), "the older lookup revision no longer owns the applied record");
        assert!(state.mark_cancelled(&wanted, 7, "song", stereo, stereo, new_revision));
        assert!(state.retry_pending(7));
        state.note_revision(new_revision + 1);
        assert!(!state.retry_pending(7), "a new song choice supersedes a pending route retry");
    }

    #[test]
    fn windows_explicit_retry_clears_are_scoped_to_the_song() {
        let state = WindowsState::default();
        let wanted = std::sync::atomic::AtomicU64::new(7);
        let revision = std::sync::atomic::AtomicU64::new(0);
        let stereo = (false, false, false);
        assert!(state.note_playback(&wanted, &revision, 7, "song", stereo, true));
        assert!(state.mark_cancelled(&wanted, 7, "song", stereo, stereo, 1));
        state.clear_retry_for("other");
        assert!(state.retry_pending(7), "another song's revert cannot clear this retry");
        state.clear_retry_for("song");
        assert!(!state.retry_pending(7), "reverting the song clears its pending retry");
    }

    #[test]
    fn overlapping_attempts_share_one_indicator_and_stale_ones_are_ignored() {
        let mut progress = UpgradeProgress::default();
        let (a, show) = progress.begin(7);
        assert!(matches!(show, Some(UpgradeEvent::Show)));
        let (b, show) = progress.begin(7);
        assert!(show.is_none());
        // a succeeded, but b still prepares: no hide yet, and the success is kept.
        assert!(progress.end(7, a, true).is_none());
        assert!(matches!(progress.end(7, b, false), Some(UpgradeEvent::Hide { upgraded: true })));
        // A new generation resets the aggregate; an old attempt's end is ignored.
        let (c, show) = progress.begin(8);
        assert!(matches!(show, Some(UpgradeEvent::Show)));
        assert!(progress.end(7, c, false).is_none());
        assert!(matches!(progress.end(8, c, false), Some(UpgradeEvent::Hide { upgraded: false })));
    }

    #[test]
    fn a_seek_landing_during_handoff_positioning_is_followed() {
        let status = crate::audio::AudioStatus::default();
        status.set_position(30_000);
        let mut seeks = Vec::new();
        let mut seek = |at| {
            seeks.push(at);
            if seeks.len() == 1 {
                // The listener seeks to 100 s while the first seek is in flight.
                status.set_position(100_000);
                status.seek_revision.fetch_add(1, Ordering::Release);
            }
            Ok(())
        };
        let (target, revision) = position_handoff(&status, true, 0, &mut seek).unwrap();
        assert_eq!(target, Duration::from_secs(100));
        assert_eq!(revision, 1);
        assert_eq!(seeks, [Duration::from_secs(30), Duration::from_secs(100)]);
    }

    #[test]
    fn a_rewind_to_zero_during_handoff_repositions_the_decoder() {
        let status = crate::audio::AudioStatus::default();
        status.set_position(30_000);
        let mut decoder_at = Duration::from_secs(30);
        let mut seeks = Vec::new();
        let mut seek = |at| {
            seeks.push(at);
            decoder_at = at;
            if seeks.len() == 1 {
                // The listener goes back to the start while the 30 s seek is in flight.
                status.set_position(0);
                status.seek_revision.fetch_add(1, Ordering::Release);
            }
            Ok(())
        };
        let (target, revision) = position_handoff(&status, true, 0, &mut seek).unwrap();
        // The retry seeks the already-moved decoder back to zero instead of skipping it.
        assert_eq!(seeks, [Duration::from_secs(30), Duration::ZERO]);
        assert_eq!(decoder_at, Duration::ZERO);
        assert_eq!(target, Duration::ZERO);
        assert_eq!(revision, 1);
    }

    #[test]
    fn a_listener_who_keeps_seeking_rejects_the_handoff_instead_of_looping() {
        let status = crate::audio::AudioStatus::default();
        status.set_position(10_000);
        let mut calls = 0;
        let mut seek = |_at| {
            calls += 1;
            status.set_position(status.position().as_millis() as u64 + 1_000);
            status.seek_revision.fetch_add(1, Ordering::Release);
            Ok(())
        };
        assert!(position_handoff(&status, true, 0, &mut seek).is_err());
        assert_eq!(calls, 3);
    }

    #[test]
    fn a_non_seekable_decoder_rejects_a_landed_seek_but_takes_natural_advance() {
        let status = crate::audio::AudioStatus::default();
        status.set_position(2_000);
        let (target, revision) = position_handoff(&status, false, 0, &mut |_| panic!("must not seek")).unwrap();
        assert_eq!(target, Duration::from_secs(2));
        assert_eq!(revision, 0);

        status.seek_revision.fetch_add(1, Ordering::Release);
        assert!(position_handoff(&status, false, 0, &mut |_| panic!("must not seek")).is_err());
    }

    #[test]
    fn a_paused_stream_hands_off_where_it_stopped() {
        let status = crate::audio::AudioStatus::default();
        status.set_position(42_000);
        let mut sought = None;
        let (target, _) = position_handoff(&status, true, 0, &mut |at| {
            sought = Some(at);
            Ok(())
        })
        .unwrap();
        assert_eq!(target, Duration::from_secs(42));
        assert_eq!(sought, Some(Duration::from_secs(42)));
    }

    #[test]
    fn a_manual_ask_without_a_verified_copy_still_closes_itself() {
        let mut progress = UpgradeProgress::default();
        let (a, _) = progress.begin(3);
        assert!(matches!(progress.end(3, a, false), Some(UpgradeEvent::Hide { upgraded: false })));
        // Nothing held: the hint closes a manual ask that never got that far.
        assert!(matches!(progress.hint(3), Some(UpgradeEvent::Hide { upgraded: false })));
        // A live attempt is not cleared by a stale manual ask.
        let (_b, _) = progress.begin(3);
        assert!(progress.hint(3).is_none());
    }

    #[test]
    fn a_committed_upgrade_publishes_by_engine_order() {
        // The engine already accepted the stream as better than what was playing;
        // publication only refuses commits older than the last published one.
        assert!(publish_upgrade(None, 1, 1));
        assert!(publish_upgrade(Some((1, 0)), 1, 1));
        // An order at or older than the last published one is refused.
        assert!(!publish_upgrade(Some((1, 2)), 1, 1));
        assert!(!publish_upgrade(Some((1, 1)), 1, 1));
        // A new generation starts its own ordering.
        assert!(publish_upgrade(Some((1, 2)), 2, 1));
    }

    #[test]
    fn an_older_commit_cannot_publish_over_a_newer_one() {
        // An earlier Atmos commit (order 1) after a later lossless publication (order 2):
        assert!(!publish_upgrade(Some((7, 2)), 7, 1));
        // A newer lossless selection (order 2) may replace a published Atmos (order 1):
        assert!(publish_upgrade(Some((7, 1)), 7, 2));
        // A new song's first commit is not held back by the previous song's order:
        assert!(publish_upgrade(Some((7, 5)), 8, 1));
        assert!(publish_upgrade(None, 7, 1));
    }

    #[test]
    fn pending_upgrade_markers_only_clear_their_own_attempt() {
        let mut pending = PendingCommits::default();
        let atmos = pending.begin(7, true);
        let flac = pending.begin(7, false);
        assert!(pending.conflicts(7));
        assert!(!pending.conflicts(8));
        // Clearing the Atmos marker leaves the unrelated lossless attempt alone,
        // and clearing an attempt twice cannot remove anything else.
        assert!(pending.end(atmos));
        assert!(!pending.conflicts(7));
        assert!(!pending.end(atmos));
        assert!(pending.end(flac));
        assert!(!pending.end(flac));
        assert!(!pending.conflicts(7));
    }

    #[test]
    fn progress_events_follow_the_aggregate_in_order() {
        let state = Arc::new(std::sync::Mutex::new(UpgradeProgress::default()));
        let (tx, rx) = crossbeam_channel::unbounded();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let a = begin_upgrade(&state, &tx, &wake, 4);
        assert!(matches!(rx.try_recv().unwrap(), Resp::UpgradingQuality { generation: 4, active: true, upgraded: false }));
        let b = begin_upgrade(&state, &tx, &wake, 4);
        // One attempt ending doesn't hide the indicator another still holds.
        assert!(rx.try_recv().is_err());
        drop(a);
        assert!(rx.try_recv().is_err());
        drop(b);
        assert!(matches!(rx.try_recv().unwrap(), Resp::UpgradingQuality { generation: 4, active: false, upgraded: false }));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_late_attempt_from_the_old_song_cannot_reset_the_new_one() {
        let mut progress = UpgradeProgress::default();
        // The new song begins.
        let (new, show) = progress.begin(9);
        assert!(matches!(show, Some(UpgradeEvent::Show)));
        // A late hint and begin from the old song change nothing.
        assert!(progress.hint(8).is_none());
        let (_old, show) = progress.begin(8);
        assert!(show.is_none());
        // The new attempt still completes into exactly one Hide.
        assert!(matches!(progress.end(9, new, true), Some(UpgradeEvent::Hide { upgraded: true })));
    }
}

#[cfg(test)]
mod source_upgrade_tests {
    use super::*;

    fn info(codec: &str, bitrate_kbps: Option<u32>, sample_rate: Option<u32>, bit_depth: Option<u32>, atmos: bool) -> hires::Info {
        hires::Info {
            source: "Test".into(),
            host: "example".into(),
            codec: codec.into(),
            quality: String::new(),
            bitrate_kbps,
            sample_rate,
            bit_depth,
            channels: None,
            atmos,
            size: 1,
            duration_ms: 1,
        }
    }

    #[test]
    fn upgrade_tier_allows_jiosaavn_320_over_youtube_and_keeps_hierarchy() {
        let saavn160 = info("AAC", Some(160), Some(44_100), None, false);
        let saavn320 = info("AAC", Some(320), Some(44_100), None, false);
        let flac = info("FLAC", None, Some(44_100), Some(16), false);
        let hires = info("FLAC", None, Some(96_000), Some(24), false);
        let atmos = info("EAC3", None, Some(48_000), None, true);

        assert_eq!(stream::upgrade_tier(None), 0);
        assert_eq!(stream::upgrade_tier(Some(&saavn160)), 0);
        assert!(stream::upgrade_tier(Some(&saavn320)) > stream::upgrade_tier(None));
        assert!(stream::upgrade_tier(Some(&flac)) > stream::upgrade_tier(Some(&saavn320)));
        assert!(stream::upgrade_tier(Some(&hires)) > stream::upgrade_tier(Some(&flac)));
        assert!(stream::upgrade_tier(Some(&atmos)) > stream::upgrade_tier(Some(&hires)));
    }

    fn resolved(info: hires::Info) -> ResolvedStream {
        ResolvedStream {
            media: stream::Media::File(String::new()),
            starts: None,
            size: 1,
            duration_ms: 1,
            user_agent: String::new(),
            loudness_db: None,
            format: stream::Format::Aac,
            info: Some(info),
            ranging: stream::Ranging::Query,
            data: None,
            selection: None,
            fallback: None,
        }
    }

    #[test]
    fn lower_priority_upgrade_waits_for_higher_priority_source() {
        let now = tokio::time::Instant::now();
        let saavn = info("AAC", Some(320), Some(44_100), None, false);
        let flac = info("FLAC", None, Some(44_100), Some(16), false);
        // JioSaavn (rank 1) answered while addons (rank 0) still look: held.
        let pending = vec![PendingUpgrade { rank: 1, source: Source::Provider(MusicSource::JioSaavn), stream: resolved(saavn), at: now }];
        assert_eq!(ready_upgrade(&pending, &[false, false], now), None);
        // Addons finished with no copy: JioSaavn may fill in.
        assert_eq!(ready_upgrade(&pending, &[true, false], now), Some(0));
        // Addons stuck past the provider window: the held copy still fills in.
        assert_eq!(ready_upgrade(&pending, &[false, false], now + UPGRADE_WAIT), Some(0));
        // The addons' own answer is never held.
        let pending = vec![PendingUpgrade { rank: 0, source: Source::HiRes, stream: resolved(flac), at: now }];
        assert_eq!(ready_upgrade(&pending, &[false, false], now), Some(0));
    }

    #[test]
    fn reversed_source_order_never_holds_the_addons_answer() {
        let now = tokio::time::Instant::now();
        let saavn = || info("AAC", Some(320), Some(44_100), None, false);
        let flac = || info("FLAC", None, Some(44_100), Some(16), false);
        // Settings lists JioSaavn above the addons: the addons' copy lands at
        // rank 1 while JioSaavn's lookup (rank 0) is still busy, and must not
        // be held behind it.
        let pending = vec![PendingUpgrade { rank: 1, source: Source::HiRes, stream: resolved(flac()), at: now }];
        assert_eq!(ready_upgrade(&pending, &[false, false], now), Some(0));
        // With both answered, Settings' order still picks first; the install
        // loop cuts that provider preparation short for the finer addon copy.
        let pending = vec![
            PendingUpgrade { rank: 1, source: Source::HiRes, stream: resolved(flac()), at: now },
            PendingUpgrade { rank: 0, source: Source::Provider(MusicSource::JioSaavn), stream: resolved(saavn()), at: now },
        ];
        assert_eq!(ready_upgrade(&pending, &[false, false], now), Some(1));
    }

    #[test]
    fn a_cut_provider_copy_retries_behind_the_addon_that_won() {
        let now = tokio::time::Instant::now();
        let saavn = || info("AAC", Some(320), Some(44_100), None, false);
        let flac = || info("FLAC", None, Some(44_100), Some(16), false);
        // The spared copy goes back in line below every source and keeps its age
        // (it already waited its window out once): the addon answer that cut its
        // install still goes first, whatever Settings' order was when it was
        // first picked.
        let pending = vec![
            PendingUpgrade { rank: 2, source: Source::Provider(MusicSource::JioSaavn), stream: resolved(saavn()), at: now - UPGRADE_WAIT },
            PendingUpgrade { rank: 1, source: Source::HiRes, stream: resolved(flac()), at: now },
        ];
        assert_eq!(ready_upgrade(&pending, &[false, false], now), Some(1));
        assert_eq!(ready_upgrade(&pending, &[true, true], now), Some(1));
    }

    #[test]
    fn a_provider_answer_can_be_spared_for_a_retry() {
        let mut stream = resolved(info("AAC", Some(320), Some(44_100), None, false));
        stream.media = stream::Media::File("https://saavn.example/stream".into());
        let spare = stream.retriable().expect("a provider answer spares a copy");
        assert!(matches!(spare.media, stream::Media::File(url) if url == "https://saavn.example/stream"));
        // An answer carrying an addon fallback (or pre-decoded audio) is too
        // heavy to duplicate — but only provider answers are ever spared.
        stream.fallback = Some(Box::new(resolved(info("FLAC", None, Some(44_100), Some(16), false))));
        assert!(stream.retriable().is_none());
    }

    #[test]
    fn upgrade_answers_follow_source_priority_then_quality() {
        let now = tokio::time::Instant::now();
        let saavn = || info("AAC", Some(320), Some(44_100), None, false);
        let flac = || info("FLAC", None, Some(44_100), Some(16), false);
        let hires = || info("FLAC", None, Some(96_000), Some(24), false);
        let pending = |rank, source, info| PendingUpgrade { rank, source, stream: resolved(info), at: now };
        // Both addon copies outrank the provider, and the finer addon copy goes first.
        let answers = vec![
            pending(1, Source::Provider(MusicSource::JioSaavn), saavn()),
            pending(0, Source::HiRes, flac()),
            pending(0, Source::HiRes, hires()),
        ];
        assert_eq!(ready_upgrade(&answers, &[false, false], now), Some(2));
        let answers = vec![pending(1, Source::Provider(MusicSource::JioSaavn), saavn()), pending(0, Source::HiRes, flac())];
        assert_eq!(ready_upgrade(&answers, &[false, false], now), Some(1));
    }

    #[test]
    fn allow_direct_sources_enabled_when_youtube_is_off() {
        assert!(allow_direct_sources(false, true));
        assert!(!allow_direct_sources(true, true));
        assert!(allow_direct_sources(true, false));
        assert!(allow_direct_sources(false, false));
    }

    #[test]
    fn fallback_after_ignores_unconfigured_addons() {
        let rest = [(MusicSource::Addons, true), (MusicSource::Youtube, false)];
        assert!(!has_runnable_fallback_after(false, &rest, &[], false));
        assert!(has_runnable_fallback_after(false, &rest, &[], true));
        assert!(has_runnable_fallback_after(true, &rest, &[], false));
        assert!(!has_runnable_fallback_after(false, &rest, &[MusicSource::Addons], true));
        // JioSaavn needs no setup, so its row is a runnable fallback on its own.
        let jiosaavn = [(MusicSource::JioSaavn, true), (MusicSource::Youtube, false)];
        assert!(has_runnable_fallback_after(false, &jiosaavn, &[], false));
    }
}

#[cfg(test)]
mod lyrics_edit_tests {
    use super::*;

    /// A background look started before a reset (or save) doesn't write after it.
    #[test]
    fn a_look_started_before_a_newer_edit_is_stale() {
        let mut edits = None;
        // A look starts with no edits yet, and finishes with none: it writes.
        let started = lyrics_edit_now(&edits, "v");
        assert_eq!(lyrics_edit_now(&edits, "v"), started);
        // Custom lyrics saved (1) and then cleared (2) while it looked: it doesn't.
        assert!(newest_edit(&mut edits, "v", 1));
        assert!(newest_edit(&mut edits, "v", 2));
        assert_ne!(lyrics_edit_now(&edits, "v"), started);
        // A look started after the reset writes, and another song's edits don't count.
        let started = lyrics_edit_now(&edits, "v");
        assert!(newest_edit(&mut edits, "w", 3));
        assert_eq!(lyrics_edit_now(&edits, "v"), started);
        // An older edit arriving late changes nothing.
        assert!(!newest_edit(&mut edits, "v", 1));
        assert_eq!(lyrics_edit_now(&edits, "v"), started);
    }
}
