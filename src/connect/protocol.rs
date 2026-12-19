//! Wire protocol definitions for BitChord Connect v1.11.
//!
//! Kept field-for-field compatible with `ConnectProtocol.kt` (BitChord Android)
//! and `shared/src/connect/protocol.ts` (BitChord PC).

use serde::{Deserialize, Serialize};

use crate::model::{Link, Thumb, Track};

pub const CONNECT_VERSION: u32 = 1;
pub const CONNECT_SERVICE: &str = "_bitchord._tcp";
pub const CONNECT_DEFAULT_PORT: u16 = 47231;
pub const CONNECT_PATH: &str = "/connect";

pub const QUEUE_AHEAD: usize = 150;
pub const QUEUE_BEHIND: usize = 20;

pub const REPEAT_OFF: &str = "off";
pub const REPEAT_ALL: &str = "all";
pub const REPEAT_ONE: &str = "one";

/// Whether `id` is a portable YouTube video ID (11 URL-safe base64 characters).
pub fn is_portable(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    #[serde(default = "default_version")]
    pub v: u32,
    pub id: String,
    pub name: String,
    /// `android`, `windows`, `macos`, `linux`.
    pub platform: String,
    /// `phone`, `tablet`, `laptop`, `desktop`.
    pub form: String,
    #[serde(default)]
    pub app: String,
    /// Base64-encoded 16-byte nonce.
    pub nonce: String,
    /// Listener only: whether it holds a pairing key for the dialler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<bool>,
}

fn default_version() -> u32 {
    CONNECT_VERSION
}

/// Unsealed wire form of `HandshakeMessage` with exact `"pub"` field name.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum WireHandshake {
    #[serde(rename = "hello")]
    Hello(Hello),
    #[serde(rename = "pair")]
    PairOffer {
        #[serde(rename = "pub")]
        pub_key: String,
    },
    #[serde(rename = "error")]
    Error {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectTrack {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub explicit: bool,
    #[serde(default)]
    pub video: bool,
}

impl ConnectTrack {
    pub fn from_track(t: &Track) -> Self {
        let artist = t.artist_line();
        let artist_id = t.artists.first().and_then(|a| a.id.clone());
        let album = t.album.as_ref().map(|a| a.name.clone()).filter(|s| !s.is_empty());
        let album_id = t.album.as_ref().and_then(|a| a.id.clone());
        let duration_ms = t.duration.map(|s| s as i64 * 1000);
        let thumbnail = t
            .thumbs
            .iter()
            .max_by_key(|th| th.width)
            .map(|th| th.url.clone());
        Self {
            id: t.id.clone(),
            title: t.title.clone(),
            artist,
            artist_id,
            album,
            album_id,
            duration_ms,
            thumbnail,
            explicit: t.explicit,
            video: t.video,
        }
    }

    pub fn into_track(self) -> Track {
        let artists = if self.artist.trim().is_empty() {
            Vec::new()
        } else {
            vec![Link {
                name: self.artist,
                id: self.artist_id,
            }]
        };
        let album = self
            .album
            .filter(|s| !s.trim().is_empty())
            .map(|name| Link {
                name,
                id: self.album_id,
            });
        let thumbs = self
            .thumbnail
            .filter(|u| !u.trim().is_empty())
            .map(|url| vec![Thumb { url, width: 544, height: 544 }])
            .unwrap_or_default();
        let duration = self
            .duration_ms
            .and_then(|ms| if ms > 0 { Some((ms / 1000) as u32) } else { None });
        Track {
            id: self.id,
            title: self.title,
            artists,
            album,
            duration,
            thumbs,
            explicit: self.explicit,
            video: self.video,
            ..Track::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectState {
    pub active: bool,
    pub playing: bool,
    #[serde(default)]
    pub buffering: bool,
    #[serde(default)]
    pub ended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<ConnectTrack>,
    #[serde(default)]
    pub position_ms: i64,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default = "default_one")]
    pub volume: f32,
    #[serde(default = "default_repeat")]
    pub repeat: String,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default = "default_one")]
    pub rate: f32,
}

fn default_one() -> f32 {
    1.0
}

fn default_repeat() -> String {
    REPEAT_OFF.to_owned()
}

fn default_true() -> bool {
    true
}

fn default_addon_kind() -> String {
    "addon".to_owned()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectQueue {
    pub tracks: Vec<ConnectTrack>,
    pub index: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectLoad {
    pub tracks: Vec<ConnectTrack>,
    pub index: i32,
    pub position_ms: i64,
    pub playing: bool,
    #[serde(default = "default_repeat")]
    pub repeat: String,
    #[serde(default)]
    pub shuffle: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectControl {
    /// `play`, `pause`, `seek`, `next`, `previous`, `jump`, `volume`, `repeat`, `shuffle`, `autoplay`, `stop`.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autoplay: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectAddon {
    pub url: String,
    pub name: String,
    #[serde(default = "default_addon_kind")]
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireSyllable {
    pub start_ms: i64,
    pub end_ms: i64,
    pub start_char: usize,
    pub end_char: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireLyricWord {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    #[serde(default)]
    pub syllables: Vec<WireSyllable>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireLyricLine {
    pub time_ms: i64,
    pub text: String,
    #[serde(default)]
    pub words: Vec<WireLyricWord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sung_until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<Box<WireLyricLine>>,
    #[serde(default = "default_alignment")]
    pub alignment: String,
}

fn default_alignment() -> String {
    "start".to_owned()
}

/// Encrypted session frames exchanged once the AES-256-GCM channel is established.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum SessionMessage {
    #[serde(rename = "ready")]
    Ready {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    #[serde(rename = "error")]
    Error {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    #[serde(rename = "ping")]
    Ping { at: i64 },
    #[serde(rename = "pong")]
    Pong { at: i64 },
    #[serde(rename = "state")]
    State(ConnectState),
    #[serde(rename = "queue")]
    Queue(ConnectQueue),
    #[serde(rename = "load")]
    Load(ConnectLoad),
    #[serde(rename = "control")]
    Control(ConnectControl),
    #[serde(rename = "release")]
    Release {
        #[serde(default = "default_true")]
        stop: bool,
    },
    #[serde(rename = "device")]
    Device { name: String },
    #[serde(rename = "addonsRequest")]
    AddonsRequest {},
    #[serde(rename = "addons")]
    Addons { addons: Vec<ConnectAddon> },
    #[serde(rename = "favorite")]
    Favorite { id: String, liked: bool },
    #[serde(rename = "lyricsRequest", rename_all = "camelCase")]
    LyricsRequest {
        id: String,
        title: String,
        artist: String,
        duration_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        album: Option<String>,
    },
    #[serde(rename = "lyrics")]
    Lyrics {
        id: String,
        found: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default)]
        lines: Vec<WireLyricLine>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_video_id_check() {
        assert!(is_portable("dQw4w9WgXcQ"));
        assert!(is_portable("ab_CD-01239"));
        assert!(!is_portable("local:12345"));
        assert!(!is_portable("short"));
        assert!(!is_portable("too_long_video_id"));
    }

    #[test]
    fn pair_offer_uses_pub_field() {
        let msg = WireHandshake::PairOffer { pub_key: "AAAA".to_owned() };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(json, r#"{"t":"pair","pub":"AAAA"}"#);
        let decoded: WireHandshake = serde_json::from_str(&json).unwrap();
        assert!(matches!(decoded, WireHandshake::PairOffer { pub_key } if pub_key == "AAAA"));
    }

    #[test]
    fn session_messages_round_trip() {
        let state = SessionMessage::State(ConnectState {
            active: true,
            playing: true,
            buffering: false,
            ended: false,
            track: Some(ConnectTrack {
                id: "dQw4w9WgXcQ".to_owned(),
                title: "Song".to_owned(),
                artist: "Artist".to_owned(),
                duration_ms: Some(180_000),
                ..ConnectTrack::default()
            }),
            position_ms: 42_000,
            duration_ms: 180_000,
            volume: 0.75,
            repeat: REPEAT_ALL.to_owned(),
            shuffle: true,
            rate: 1.0,
        });
        let raw = serde_json::to_string(&state).unwrap();
        assert!(raw.contains(r#""t":"state""#));
        assert!(raw.contains(r#""positionMs":42000"#));
        let back: SessionMessage = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, state);

        let req = serde_json::to_string(&SessionMessage::AddonsRequest {}).unwrap();
        assert_eq!(req, r#"{"t":"addonsRequest"}"#);
        let back_req: SessionMessage = serde_json::from_str(&req).unwrap();
        assert_eq!(back_req, SessionMessage::AddonsRequest {});
    }
}
