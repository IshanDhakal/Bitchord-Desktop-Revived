//! BitChord LAN Connect host: Spotify Connect-style remote playback over local Wi-Fi or VPN.
//!
//! Speaks the exact same wire contract (`ConnectProtocol` v1) as BitChord Android and
//! BitChord Desktop:
//! - Advertises `_bitchord-connect._tcp.local.` over mDNS (`mdns-sd`, with service-name limit
//!   raised to 30 bytes so the 16-byte `_bitchord-connect` label registers reliably).
//! - Serves HTTP `GET /connect/info` and `POST /connect/pair` (PIN-authenticated, atomically
//!   rate-limited per IP).
//! - Upgrades `GET /connect/ws?token=...` (or `Authorization: Bearer ...`) to a persistent
//!   WebSocket carrying `welcome` / `state` / `queue` / `pong` / `control` JSON frames.
//! - Audio is never streamed from phone to PC; only metadata, queue order, and transport
//!   commands travel over the socket while this Rust app resolves and plays audio locally.
//!
//! v1's wire is plaintext HTTP/WebSocket: the pairing PIN, the bearer token and the
//! playback frames are readable by anyone on the path. The pairing card says as much
//! (pair on trusted Wi-Fi or a Tailscale-style tunnel, which encrypts by itself);
//! encrypting the protocol is a v2 contract change shared with the Android client,
//! not something this host can layer on top of v1 alone.

use std::collections::HashMap;
use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, bounded};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::model::{Link, Thumb, Track};

pub const PROTOCOL_VERSION: i32 = 1;
pub const DEFAULT_PORT: u16 = 17420;
pub const MDNS_SERVICE_TYPE: &str = "_bitchord-connect._tcp.local.";
pub const LINK_SCHEME: &str = "bitchord-connect";
pub const MAX_QUEUE_ITEMS: usize = 100;

pub const FRAME_WELCOME: &str = "welcome";
pub const FRAME_STATE: &str = "state";
pub const FRAME_QUEUE: &str = "queue";
pub const FRAME_PONG: &str = "pong";

pub const FRAME_PING: &str = "ping";
pub const FRAME_SYNC: &str = "sync";
pub const FRAME_CONTROL: &str = "control";

pub const ACTION_PLAY: &str = "play";
pub const ACTION_PAUSE: &str = "pause";
pub const ACTION_TOGGLE_PLAY_PAUSE: &str = "togglePlayPause";
pub const ACTION_SEEK: &str = "seek";
pub const ACTION_NEXT: &str = "next";
pub const ACTION_PREVIOUS: &str = "previous";
pub const ACTION_SET_VOLUME: &str = "setVolume";
pub const ACTION_SET_REPEAT: &str = "setRepeat";
pub const ACTION_SET_SHUFFLE: &str = "setShuffle";
pub const ACTION_LOAD_QUEUE: &str = "loadQueue";
pub const ACTION_UPDATE_UPCOMING: &str = "updateUpcoming";
pub const ACTION_JUMP_TO: &str = "jumpTo";
pub const ACTION_STOP: &str = "stop";

pub const REPEAT_OFF: &str = "OFF";
pub const REPEAT_ONE: &str = "ONE";
pub const REPEAT_ALL: &str = "ALL";

const MAX_PAIR_FAILURES: usize = 5;
const PAIR_WINDOW: Duration = Duration::from_secs(60);
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 16 * 1024;
/// One wall-clock budget for the headers and body of one HTTP request: every read in it
/// shares it, so a slow peer can't restart the clock a byte at a time.
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
/// How many connections that haven't proved a token may be in flight at once.
const MAX_PENDING_CONNECTIONS: usize = 16;
/// Ingress bound for the UI-bound command queue: past it a flooding peer's frames drop
/// rather than grow memory without limit; the UI drains a bounded slice every frame.
const COMMAND_QUEUE_CAP: usize = 512;
const CONFIG_FILE: &str = "connect.json";
const MDNS_SERVICE_NAME_LEN_MAX: u8 = 30;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectTrack {
    pub video_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album_name: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub is_video: bool,
    #[serde(default)]
    pub from_autoplay: bool,
}

impl ConnectTrack {
    pub fn from_track(track: &Track) -> Self {
        Self {
            video_id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist_line(),
            album_name: track.album.as_ref().map(|a| a.name.clone()),
            thumbnail_url: crate::model::pick(&track.thumbs, 400).map(str::to_owned),
            duration_ms: track.duration.map(|d| d as i64 * 1000),
            is_video: track.has_video(),
            from_autoplay: false,
        }
    }

    pub fn into_track(self) -> Track {
        let artists = self
            .artist
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|name| Link { name: name.to_owned(), id: None })
            .collect();
        let thumbs = self
            .thumbnail_url
            .filter(|u| !u.trim().is_empty())
            .map(|url| vec![Thumb { url, width: 544, height: 544 }])
            .unwrap_or_default();
        Track {
            id: self.video_id,
            title: self.title,
            artists,
            album: self.album_name.filter(|a| !a.trim().is_empty()).map(|name| Link { name, id: None }),
            duration: self.duration_ms.filter(|&ms| ms > 0).map(|ms| (ms / 1000) as u32),
            thumbs,
            video: self.is_video,
            music_video: self.is_video,
            ..Track::default()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectHostInfo {
    pub protocol_version: i32,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub app_version: String,
    pub port: u16,
    pub paired_clients_count: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectPairRequest {
    #[serde(default)]
    pin: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_name: String,
    #[serde(default = "default_android")]
    platform: String,
}

fn default_android() -> String {
    "android".to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectPairResponse {
    pub token: String,
    pub device_id: String,
    pub device_name: String,
    pub protocol_version: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectApiError {
    pub error: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectPlaybackState {
    pub seq: i64,
    pub queue_seq: i64,
    pub queue_index: i32,
    pub track: Option<ConnectTrack>,
    pub is_playing: bool,
    pub is_loading: bool,
    pub buffering: bool,
    pub position_ms: i64,
    pub anchor_ms: i64,
    pub duration_ms: i64,
    pub volume: f32,
    pub repeat_mode: String,
    pub shuffle: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectQueueState {
    pub seq: i64,
    pub index: i32,
    pub items: Vec<ConnectTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_rev: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectServerFrame {
    #[serde(rename = "type")]
    pub frame_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub server_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ConnectPlaybackState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<ConnectQueueState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectClientFrame {
    #[serde(rename = "type")]
    frame_type: String,
    #[serde(default)]
    client_ms: Option<i64>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    position_ms: Option<i64>,
    #[serde(default)]
    volume: Option<f32>,
    #[serde(default)]
    repeat_mode: Option<String>,
    #[serde(default)]
    shuffle: Option<bool>,
    #[serde(default)]
    tracks: Option<Vec<ConnectTrack>>,
    #[serde(default)]
    index: Option<i32>,
    #[serde(default)]
    video_id: Option<String>,
    #[serde(default)]
    play: Option<bool>,
    #[serde(default)]
    window_rev: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedClient {
    pub client_id: String,
    pub client_name: String,
    pub platform: String,
    pub token: String,
    pub paired_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectedClient {
    pub session_id: u64,
    pub client_id: String,
    pub client_name: String,
    pub platform: String,
    pub remote_address: String,
    pub connected_at_ms: i64,
}

/// Commands emitted by a paired phone to be executed on the UI/playback thread.
#[derive(Clone, Debug)]
pub enum ConnectCommand {
    Play,
    Pause,
    TogglePlayPause,
    Stop,
    Seek(i64),
    Next,
    Previous,
    SetVolume(f32),
    SetRepeat(String),
    SetShuffle(bool),
    LoadQueue {
        tracks: Vec<ConnectTrack>,
        index: usize,
        position_ms: i64,
        play: bool,
        repeat_mode: Option<String>,
    },
    UpdateUpcoming {
        tracks: Vec<ConnectTrack>,
        window_rev: Option<u64>,
    },
    JumpTo {
        video_id: String,
        /// Index in the published queue window (`ConnectQueueState.items`).
        index: Option<usize>,
        /// The revision of that window the jump was aimed at: an index-only jump is a
        /// position in the queue as that revision showed it.
        window_rev: Option<u64>,
        position_ms: i64,
        play: bool,
    },
}

/// Persistent configuration stored in `<data_dir>/connect.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectConfig {
    /// A profile that never chose is off: the listener binds every interface, so starting
    /// it on an upgrade would expose the desktop without a user action.
    #[serde(default)]
    pub enabled: bool,
    pub device_id: String,
    pub device_name: String,
    pub pin: String,
    #[serde(default)]
    pub paired_clients: Vec<PairedClient>,
}

impl ConnectConfig {
    /// Loads `connect.json`. A first run writes a ready-but-off configuration so flipping
    /// the toggle is all the opt-in takes; unreadable or malformed existing files stay
    /// untouched with Connect disabled so a user's opt-out is never silently reversed.
    pub fn load(data_dir: &Path) -> (Self, Option<String>) {
        let path = data_dir.join(CONFIG_FILE);
        match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(mut cfg) => {
                    let mut dirty = false;
                    if cfg.device_id.trim().is_empty() {
                        cfg.device_id = uuid::Uuid::new_v4().to_string();
                        dirty = true;
                    }
                    if cfg.device_name.trim().is_empty() {
                        cfg.device_name = default_device_name();
                        dirty = true;
                    }
                    if !is_valid_pin(&cfg.pin) {
                        match generate_pin() {
                            Ok(pin) => {
                                cfg.pin = pin;
                                dirty = true;
                            }
                            Err(err) => {
                                cfg.enabled = false;
                                cfg.pin.clear();
                                return (cfg, Some(err));
                            }
                        }
                    }
                    let err = if dirty { cfg.save(data_dir).err() } else { None };
                    (cfg, err)
                }
                Err(e) => (
                    Self {
                        enabled: false,
                        device_id: uuid::Uuid::new_v4().to_string(),
                        device_name: default_device_name(),
                        pin: String::new(),
                        paired_clients: Vec::new(),
                    },
                    Some(format!("Could not parse {CONFIG_FILE}: {e}. Connect kept off; file preserved.")),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match generate_pin() {
                Ok(pin) => {
                    // Off until the user opts in: the file only spares them the PIN setup.
                    let cfg = Self {
                        enabled: false,
                        device_id: uuid::Uuid::new_v4().to_string(),
                        device_name: default_device_name(),
                        pin,
                        paired_clients: Vec::new(),
                    };
                    let err = cfg.save(data_dir).err();
                    (cfg, err)
                }
                Err(err) => (
                    Self {
                        enabled: false,
                        device_id: uuid::Uuid::new_v4().to_string(),
                        device_name: default_device_name(),
                        pin: String::new(),
                        paired_clients: Vec::new(),
                    },
                    Some(err),
                ),
            },
            Err(e) => (
                Self {
                    enabled: false,
                    device_id: uuid::Uuid::new_v4().to_string(),
                    device_name: default_device_name(),
                    pin: String::new(),
                    paired_clients: Vec::new(),
                },
                Some(format!("Could not read {CONFIG_FILE}: {e}. Connect kept off; file preserved.")),
            ),
        }
    }

    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let path = data_dir.join(CONFIG_FILE);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create config directory: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| format!("Failed to serialize {CONFIG_FILE}: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &json).map_err(|e| format!("Failed to write temporary config: {e}"))?;
        // Atomic replace on both POSIX (rename) and Windows (MoveFileExW MOVEFILE_REPLACE_EXISTING).
        // On failure, leave both the existing connect.json and the complete temp copy untouched.
        std::fs::rename(&tmp, &path)
            .map_err(|e| format!("Failed to save {CONFIG_FILE}: {e}"))?;
        Ok(())
    }
}

/// Snapshot of host status read by the egui Settings/Output UI.
#[derive(Clone, Debug, Default)]
pub struct ConnectSnapshot {
    pub enabled: bool,
    pub running: bool,
    pub mdns_active: bool,
    pub port: u16,
    pub device_id: String,
    pub device_name: String,
    pub pin: String,
    pub addresses: Vec<String>,
    pub paired_clients: Vec<PairedClient>,
    pub connected_clients: Vec<ConnectedClient>,
    pub last_error: Option<String>,
}

impl ConnectSnapshot {
    pub fn primary_address(&self) -> Option<&str> {
        self.addresses.first().map(String::as_str)
    }

    pub fn pairing_link(&self) -> Option<String> {
        if !is_valid_pin(&self.pin) {
            return None;
        }
        let host = self.primary_address()?;
        Some(build_pairing_link(host, self.port, &self.pin, &self.device_id, &self.device_name))
    }
}

pub fn is_valid_pin(pin: &str) -> bool {
    (4..=6).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

pub fn normalize_custom_pin(raw: &str) -> Option<String> {
    let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
    is_valid_pin(&digits).then_some(digits)
}

pub fn generate_pin() -> Result<String, String> {
    let mut buf = [0u8; 4];
    getrandom::fill(&mut buf).map_err(|e| format!("System random generator failed: {e}"))?;
    let n = u32::from_le_bytes(buf) % 1_000_000;
    Ok(format!("{n:06}"))
}

fn generate_token() -> Result<String, String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| format!("System random generator failed: {e}"))?;
    let mut out = String::with_capacity(64);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

pub fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "BitChord PC".to_owned())
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn build_pairing_link(host: &str, port: u16, pin: &str, device_id: &str, device_name: &str) -> String {
    let mut out = format!("{LINK_SCHEME}://pair?host={}&port={port}", percent_encode(host));
    if !pin.is_empty() {
        out.push_str("&pin=");
        out.push_str(&percent_encode(pin));
    }
    if !device_id.is_empty() {
        out.push_str("&id=");
        out.push_str(&percent_encode(device_id));
    }
    if !device_name.is_empty() {
        out.push_str("&name=");
        out.push_str(&percent_encode(device_name));
    }
    out
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Discovers usable local IPv4 addresses without transmitting packets (UDP route probe).
/// Prioritizes local LAN (Wi-Fi/Ethernet) first, followed by Tailscale (100.64.0.0/10) if active.
pub fn discover_local_ipv4s() -> Vec<String> {
    let mut out = Vec::new();
    let probes = ["8.8.8.8:80", "1.1.1.1:80", "192.168.1.1:80", "10.0.0.1:80", "100.100.100.100:53"];
    for target in probes {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(target).is_ok()
            && let Ok(SocketAddr::V4(v4)) = sock.local_addr()
        {
            let ip = *v4.ip();
            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                let s = ip.to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    out.sort_by_key(|ip| {
        let parsed = ip.parse::<Ipv4Addr>().ok();
        match parsed {
            Some(v) if v.is_private() => 0u8,
            Some(v) if v.octets()[0] == 100 && (64..=127).contains(&v.octets()[1]) => 1u8,
            _ => 2u8,
        }
    });
    out
}

#[derive(Clone)]
enum ServerSignal {
    Broadcast(String),
    /// Disconnects only sessions authenticated with one of the exact tokens invalidated by a
    /// pairing replacement or Unpair transaction, so delayed cleanup never closes a newer token.
    DisconnectTokens(Vec<String>),
}

struct MdnsState {
    epoch: u64,
    active: bool,
}

struct ActiveSession {
    client: ConnectedClient,
    token: String,
}

struct QueuedCommand {
    run_id: u64,
    client_id: String,
    token: String,
    cmd: ConnectCommand,
}

struct SharedHost {
    data_dir: PathBuf,
    config: Mutex<ConnectConfig>,
    running: AtomicBool,
    run_id: AtomicU64,
    mdns_state: Mutex<MdnsState>,
    bound_port: Mutex<u16>,
    addresses: Mutex<Vec<String>>,
    last_error: Mutex<Option<String>>,
    connected: Mutex<Vec<ActiveSession>>,
    failures: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    latest_state: Mutex<ConnectPlaybackState>,
    latest_queue: Mutex<ConnectQueueState>,
    state_seq: AtomicU64,
    queue_seq: AtomicU64,
    next_session: AtomicU64,
    /// Connections past the accept loop still short of a proven token.
    pending: AtomicUsize,
    cmd_tx: Sender<QueuedCommand>,
    signal_tx: broadcast::Sender<ServerSignal>,
    revocation_tx: watch::Sender<u64>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl SharedHost {
    fn bump_revocation(&self) {
        let next = self.revocation_tx.borrow().wrapping_add(1);
        let _ = self.revocation_tx.send(next);
    }

    fn snapshot(&self) -> ConnectSnapshot {
        let cfg = self.config.lock().unwrap().clone();
        let mdns_active = self.mdns_state.lock().unwrap().active;
        let connected_clients = self
            .connected
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.client.clone())
            .collect();
        ConnectSnapshot {
            enabled: cfg.enabled,
            running: self.running.load(Ordering::Acquire),
            mdns_active,
            port: *self.bound_port.lock().unwrap(),
            device_id: cfg.device_id,
            device_name: cfg.device_name,
            pin: cfg.pin,
            addresses: self.addresses.lock().unwrap().clone(),
            paired_clients: cfg.paired_clients,
            connected_clients,
            last_error: self.last_error.lock().unwrap().clone(),
        }
    }

    fn host_info(&self) -> ConnectHostInfo {
        let cfg = self.config.lock().unwrap();
        ConnectHostInfo {
            protocol_version: PROTOCOL_VERSION,
            device_id: cfg.device_id.clone(),
            device_name: cfg.device_name.clone(),
            platform: "pc".to_owned(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            port: *self.bound_port.lock().unwrap(),
            paired_clients_count: cfg.paired_clients.len(),
        }
    }

    /// Atomically enforces per-IP rate limiting across concurrent requests and persists the
    /// newly minted bearer token before returning `200 OK`. A request that outlived a stop
    /// or disable — its task still draining while the host goes away — is refused instead
    /// of persisting a client the user never meant to admit.
    fn pair_client(&self, ip: IpAddr, req: ConnectPairRequest, run_id: u64) -> Result<ConnectPairResponse, (u16, ConnectApiError)> {
        let client_id = req.client_id.trim().to_owned();
        if client_id.is_empty() {
            return Err((
                400,
                ConnectApiError {
                    error: "invalid_request".to_owned(),
                    message: "Missing clientId.".to_owned(),
                },
            ));
        }

        // Strict lock order: `failures` -> `config` so concurrent requests from the same IP
        // cannot bypass the attempt cap.
        let mut failures = self.failures.lock().unwrap();
        let now = Instant::now();
        let attempts = failures.entry(ip).or_default();
        attempts.retain(|&t| now.saturating_duration_since(t) < PAIR_WINDOW);
        if attempts.len() >= MAX_PAIR_FAILURES {
            return Err((
                429,
                ConnectApiError {
                    error: "rate_limited".to_owned(),
                    message: "Too many failed PIN attempts. Wait a minute and try again.".to_owned(),
                },
            ));
        }

        let submitted_pin: String = req.pin.chars().filter(char::is_ascii_digit).collect();
        let mut cfg = self.config.lock().unwrap();
        // The disable path commits `enabled: false` under this same lock and then stops
        // the run: a pairing that read its request before either lands must not outlive them.
        if !cfg.enabled || !self.running.load(Ordering::Acquire) || self.run_id.load(Ordering::Acquire) != run_id {
            return Err((
                503,
                ConnectApiError {
                    error: "pairing_unavailable".to_owned(),
                    message: "Connect is not running.".to_owned(),
                },
            ));
        }
        if !is_valid_pin(&cfg.pin) {
            return Err((
                503,
                ConnectApiError {
                    error: "pairing_unavailable".to_owned(),
                    message: "Pairing PIN is not initialized.".to_owned(),
                },
            ));
        }
        if !constant_time_eq(&submitted_pin, &cfg.pin) {
            attempts.push(now);
            return Err((
                401,
                ConnectApiError {
                    error: "invalid_pin".to_owned(),
                    message: "Incorrect pairing PIN.".to_owned(),
                },
            ));
        }

        let token = generate_token().map_err(|msg| {
            (
                500,
                ConnectApiError {
                    error: "rng_error".to_owned(),
                    message: msg,
                },
            )
        })?;

        let client_name = {
            let trimmed = req.client_name.trim();
            if trimmed.is_empty() { "Android Phone".to_owned() } else { trimmed.chars().take(64).collect() }
        };
        let platform = {
            let trimmed = req.platform.trim();
            if trimmed.is_empty() { "android".to_owned() } else { trimmed.to_owned() }
        };
        let client = PairedClient {
            client_id: client_id.clone(),
            client_name,
            platform,
            token: token.clone(),
            paired_at_ms: now_unix_ms(),
        };

        let revoked_tokens: Vec<String> = cfg
            .paired_clients
            .iter()
            .filter(|c| c.client_id == client_id)
            .map(|c| c.token.clone())
            .collect();
        let mut next_cfg = cfg.clone();
        next_cfg.paired_clients.retain(|c| c.client_id != client_id);
        next_cfg.paired_clients.push(client);
        if let Err(err) = next_cfg.save(&self.data_dir) {
            return Err((
                500,
                ConnectApiError {
                    error: "storage_error".to_owned(),
                    message: err,
                },
            ));
        }

        *cfg = next_cfg;
        failures.remove(&ip);
        let resp = ConnectPairResponse {
            token,
            device_id: cfg.device_id.clone(),
            device_name: cfg.device_name.clone(),
            protocol_version: PROTOCOL_VERSION,
        };
        drop(cfg);
        drop(failures);
        if !revoked_tokens.is_empty() {
            self.connected.lock().unwrap().retain(|s| {
                !revoked_tokens.iter().any(|t| constant_time_eq(t, &s.token))
            });
            self.bump_revocation();
            let _ = self.signal_tx.send(ServerSignal::DisconnectTokens(revoked_tokens));
        }
        (self.wake)();
        Ok(resp)
    }

    fn verify_token(&self, token: &str) -> Option<PairedClient> {
        if token.is_empty() {
            return None;
        }
        let cfg = self.config.lock().unwrap();
        cfg.paired_clients.iter().find(|c| constant_time_eq(&c.token, token)).cloned()
    }

    fn is_credential_valid(&self, client_id: &str, token: &str) -> bool {
        if client_id.is_empty() || token.is_empty() {
            return false;
        }
        let cfg = self.config.lock().unwrap();
        cfg.paired_clients
            .iter()
            .any(|c| c.client_id == client_id && constant_time_eq(&c.token, token))
    }

    fn welcome_frame(&self) -> String {
        let cfg = self.config.lock().unwrap();
        let frame = ConnectServerFrame {
            frame_type: FRAME_WELCOME.to_owned(),
            device_id: Some(cfg.device_id.clone()),
            device_name: Some(cfg.device_name.clone()),
            server_ms: now_unix_ms(),
            client_ms: None,
            state: Some(self.latest_state.lock().unwrap().clone()),
            queue: Some(self.latest_queue.lock().unwrap().clone()),
            error: None,
            message: None,
        };
        serde_json::to_string(&frame).unwrap_or_default()
    }

    fn state_frame(&self) -> String {
        let frame = ConnectServerFrame {
            frame_type: FRAME_STATE.to_owned(),
            device_id: None,
            device_name: None,
            server_ms: now_unix_ms(),
            client_ms: None,
            state: Some(self.latest_state.lock().unwrap().clone()),
            queue: None,
            error: None,
            message: None,
        };
        serde_json::to_string(&frame).unwrap_or_default()
    }

    fn queue_frame(&self) -> String {
        let frame = ConnectServerFrame {
            frame_type: FRAME_QUEUE.to_owned(),
            device_id: None,
            device_name: None,
            server_ms: now_unix_ms(),
            client_ms: None,
            state: None,
            queue: Some(self.latest_queue.lock().unwrap().clone()),
            error: None,
            message: None,
        };
        serde_json::to_string(&frame).unwrap_or_default()
    }
}

/// Span of the desktop queue last advertised to connected phones in `ConnectQueueState`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedWindow {
    pub revision: u64,
    pub start: usize,
    pub len: usize,
    pub total_len: usize,
    pub current_index: Option<usize>,
    pub current_id: Option<String>,
    pub window_ids: Vec<String>,
}

/// Owns the running LAN Connect server, mDNS advertiser, and command channel.
pub struct ConnectHost {
    shared: Arc<SharedHost>,
    cmd_rx: Receiver<QueuedCommand>,
    shutdown_tx: Option<watch::Sender<bool>>,
    server_task: Option<JoinHandle<()>>,
    mdns: Option<mdns_sd::ServiceDaemon>,
    mdns_fullname: Option<String>,
    last_published_state: Option<PublishedFingerprint>,
    last_published_queue: Option<Vec<String>>,
    last_published_queue_index: i32,
    window_rev: u64,
    published_window: Option<PublishedWindow>,
    last_heartbeat: Instant,
}

#[derive(Clone, PartialEq)]
struct PublishedFingerprint {
    track_id: Option<String>,
    queue_index: i32,
    is_playing: bool,
    buffering: bool,
    duration_ms: i64,
    volume_pct: i32,
    repeat_mode: String,
    shuffle: bool,
    position_ms: i64,
    sampled_at: Instant,
}

impl ConnectHost {
    pub fn new(data_dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (config, load_err) = ConnectConfig::load(&data_dir);
        let (cmd_tx, cmd_rx) = bounded(COMMAND_QUEUE_CAP);
        let (signal_tx, _) = broadcast::channel(64);
        let (revocation_tx, _) = watch::channel(0u64);
        let shared = Arc::new(SharedHost {
            data_dir,
            config: Mutex::new(config),
            running: AtomicBool::new(false),
            run_id: AtomicU64::new(0),
            mdns_state: Mutex::new(MdnsState { epoch: 0, active: false }),
            bound_port: Mutex::new(DEFAULT_PORT),
            addresses: Mutex::new(discover_local_ipv4s()),
            last_error: Mutex::new(load_err),
            connected: Mutex::new(Vec::new()),
            failures: Mutex::new(HashMap::new()),
            latest_state: Mutex::new(ConnectPlaybackState {
                queue_index: -1,
                volume: 1.0,
                repeat_mode: REPEAT_OFF.to_owned(),
                ..ConnectPlaybackState::default()
            }),
            latest_queue: Mutex::new(ConnectQueueState {
                seq: 0,
                index: -1,
                items: Vec::new(),
                window_rev: None,
            }),
            state_seq: AtomicU64::new(0),
            queue_seq: AtomicU64::new(0),
            next_session: AtomicU64::new(1),
            pending: AtomicUsize::new(0),
            cmd_tx,
            signal_tx,
            revocation_tx,
            wake,
        });
        Self {
            shared,
            cmd_rx,
            shutdown_tx: None,
            server_task: None,
            mdns: None,
            mdns_fullname: None,
            last_published_state: None,
            last_published_queue: None,
            last_published_queue_index: -1,
            window_rev: 0,
            published_window: None,
            last_heartbeat: Instant::now(),
        }
    }

    pub fn snapshot(&self) -> ConnectSnapshot {
        self.shared.snapshot()
    }

    pub fn is_running(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }

    pub fn has_connected_clients(&self) -> bool {
        !self.shared.connected.lock().unwrap().is_empty()
    }

    /// Returns the desktop queue span corresponding to the `ConnectQueueState.items` last
    /// advertised to connected phones.
    pub fn published_window(&self) -> Option<&PublishedWindow> {
        self.published_window.as_ref()
    }

    /// Clears the advertised window metadata after a local or remote queue mutation so any
    /// subsequent stale queue edit in the same tick triggers a resync instead of guessing.
    pub fn invalidate_published_window(&mut self) {
        self.published_window = None;
    }

    /// Forces the next `publish_playback` call to broadcast fresh queue + state frames.
    pub fn force_resync(&mut self) {
        self.last_published_queue = None;
        self.last_published_state = None;
    }

    /// Drains commands belonging only to the currently active server run whose originating
    /// pairing credential is still valid; commands from stopped runs or revoked/replaced
    /// pairings are discarded.
    pub fn take_commands(&self) -> Vec<ConnectCommand> {
        let active = self.shared.running.load(Ordering::Acquire);
        let current_run = self.shared.run_id.load(Ordering::Acquire);
        let mut pending: Vec<QueuedCommand> = self.cmd_rx.try_iter().collect();
        if !active || pending.is_empty() {
            return Vec::new();
        }
        let cfg = self.shared.config.lock().unwrap();
        let mut out = Vec::with_capacity(pending.len());
        for item in pending.drain(..) {
            if item.run_id != current_run {
                continue;
            }
            let valid = cfg
                .paired_clients
                .iter()
                .any(|c| c.client_id == item.client_id && constant_time_eq(&c.token, &item.token));
            if valid {
                out.push(item.cmd);
            }
        }
        out
    }

    /// Same filtering as `take_commands`, but stops once `limit` commands have been
    /// accepted and leaves the rest in the channel: one frame of applying commands
    /// stays bounded no matter how deep the backlog is, and the caller schedules the
    /// follow-up frame when `has_pending_commands` says more remain.
    pub fn take_commands_bounded(&self, limit: usize) -> Vec<ConnectCommand> {
        let active = self.shared.running.load(Ordering::Acquire);
        let current_run = self.shared.run_id.load(Ordering::Acquire);
        if !active {
            return Vec::new();
        }
        let cfg = self.shared.config.lock().unwrap();
        let mut out = Vec::with_capacity(limit.min(16));
        loop {
            if out.len() >= limit {
                break;
            }
            let Ok(item) = self.cmd_rx.try_recv() else { break };
            if item.run_id != current_run {
                continue;
            }
            let valid = cfg
                .paired_clients
                .iter()
                .any(|c| c.client_id == item.client_id && constant_time_eq(&c.token, &item.token));
            if valid {
                out.push(item.cmd);
            }
        }
        out
    }

    /// Whether commands are still waiting in the channel for a later frame.
    pub fn has_pending_commands(&self) -> bool {
        !self.cmd_rx.is_empty()
    }

    pub fn start(&mut self, backend: &crate::backend::Backend) -> Result<(), String> {
        if self.server_task.is_some() {
            return Ok(());
        }
        // Ensure a valid PIN exists before accepting pairing requests (e.g. if recovering from
        // a malformed config file that was kept disabled at startup).
        {
            let mut cfg = self.shared.config.lock().unwrap();
            if !is_valid_pin(&cfg.pin) {
                match generate_pin() {
                    Ok(pin) => {
                        cfg.pin = pin;
                        if let Err(err) = cfg.save(&self.shared.data_dir) {
                            *self.shared.last_error.lock().unwrap() = Some(err.clone());
                            return Err(err);
                        }
                    }
                    Err(err) => {
                        *self.shared.last_error.lock().unwrap() = Some(err.clone());
                        return Err(err);
                    }
                }
            }
        }

        let shared = Arc::clone(&self.shared);
        let run_id = shared.run_id.fetch_add(1, Ordering::AcqRel) + 1;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        self.shutdown_tx = Some(shutdown_tx);
        *shared.last_error.lock().unwrap() = None;
        *shared.addresses.lock().unwrap() = discover_local_ipv4s();

        // Bind synchronously via std TcpListener so we immediately know the port for mDNS.
        let std_listener = std::net::TcpListener::bind(("0.0.0.0", DEFAULT_PORT))
            .or_else(|_| std::net::TcpListener::bind(("0.0.0.0", 0)));
        let std_listener = match std_listener {
            Ok(l) => {
                if let Err(e) = l.set_nonblocking(true) {
                    let msg = format!("Socket error: {e}");
                    *shared.last_error.lock().unwrap() = Some(msg.clone());
                    return Err(msg);
                }
                l
            }
            Err(e) => {
                let msg = format!("Failed to bind port {DEFAULT_PORT}: {e}");
                *shared.last_error.lock().unwrap() = Some(msg.clone());
                return Err(msg);
            }
        };
        let port = std_listener.local_addr().map_or(DEFAULT_PORT, |a| a.port());
        *shared.bound_port.lock().unwrap() = port;
        shared.running.store(true, Ordering::Release);

        self.start_mdns(port);

        let task = backend.spawn_handle(async move {
            run_server(std_listener, shared, run_id, shutdown_rx).await;
        });
        self.server_task = Some(task);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.shared.running.store(false, Ordering::Release);
        self.shared.run_id.fetch_add(1, Ordering::AcqRel);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.server_task.take() {
            task.abort();
        }
        self.stop_mdns();
        self.shared.connected.lock().unwrap().clear();
        self.last_published_state = None;
        self.last_published_queue = None;
        self.last_published_queue_index = -1;
        self.published_window = None;
        // Drain any commands already buffered from the stopped run.
        while self.cmd_rx.try_recv().is_ok() {}
    }

    pub fn set_enabled(&mut self, enabled: bool, backend: &crate::backend::Backend) -> Result<(), String> {
        // A save failure below takes down only a run this call brought up: one already
        // serving keeps listening, since the profile behind it still says on.
        let was_running = self.server_task.is_some();
        if enabled {
            // Up before saved, so a bind failure never leaves the toggle saved on with
            // nothing behind it: the error says what went wrong, and the next click on
            // is a retry, not a detour through off first. The fallback port still works.
            self.start(backend)?;
        }
        let saved = {
            let mut cfg = self.shared.config.lock().unwrap();
            let mut next_cfg = cfg.clone();
            next_cfg.enabled = enabled;
            let res = next_cfg.save(&self.shared.data_dir);
            if res.is_ok() {
                *cfg = next_cfg;
            }
            res
        };
        if let Err(err) = saved {
            // The fresh run must not keep listening behind a profile that still says
            // Connect is off: paired tokens would go on working after the toggle's
            // error said nothing started. The save-first order this replaced never could.
            if enabled && !was_running {
                self.stop();
            }
            return Err(err);
        }
        if !enabled {
            self.stop();
        }
        Ok(())
    }

    pub fn set_device_name(&mut self, name: &str) -> Result<String, String> {
        let trimmed = name.trim();
        let next = if trimmed.is_empty() { default_device_name() } else { trimmed.chars().take(64).collect() };
        let changed = {
            let mut cfg = self.shared.config.lock().unwrap();
            if cfg.device_name == next {
                false
            } else {
                let mut updated = cfg.clone();
                updated.device_name = next.clone();
                updated.save(&self.shared.data_dir)?;
                *cfg = updated;
                true
            }
        };
        if changed && self.is_running() {
            let port = *self.shared.bound_port.lock().unwrap();
            self.stop_mdns();
            self.start_mdns(port);
        }
        Ok(next)
    }

    pub fn set_custom_pin(&self, raw: &str) -> Result<String, String> {
        let Some(pin) = normalize_custom_pin(raw) else {
            return Err("PIN must be 4 to 6 digits (0-9).".to_owned());
        };
        let mut cfg = self.shared.config.lock().unwrap();
        let mut updated = cfg.clone();
        updated.pin = pin.clone();
        updated.save(&self.shared.data_dir)?;
        *cfg = updated;
        Ok(pin)
    }

    pub fn regenerate_pin(&self) -> Result<String, String> {
        let pin = generate_pin()?;
        let mut cfg = self.shared.config.lock().unwrap();
        let mut updated = cfg.clone();
        updated.pin = pin.clone();
        updated.save(&self.shared.data_dir)?;
        *cfg = updated;
        Ok(pin)
    }

    pub fn refresh_addresses(&self) {
        *self.shared.addresses.lock().unwrap() = discover_local_ipv4s();
    }

    /// Revokes `client_id` immediately for this run and persists the updated paired list.
    /// If saving to disk fails, the client remains blocked for the current run and the error
    /// is returned so the UI can alert the user.
    pub fn revoke_client(&self, client_id: &str) -> Result<(), String> {
        let (revoked_tokens, save_res) = {
            let mut cfg = self.shared.config.lock().unwrap();
            let revoked: Vec<String> = cfg
                .paired_clients
                .iter()
                .filter(|c| c.client_id == client_id)
                .map(|c| c.token.clone())
                .collect();
            cfg.paired_clients.retain(|c| c.client_id != client_id);
            let res = cfg.save(&self.shared.data_dir);
            (revoked, res)
        };
        if !revoked_tokens.is_empty() {
            self.shared.connected.lock().unwrap().retain(|s| {
                !revoked_tokens.iter().any(|t| constant_time_eq(t, &s.token))
            });
            self.shared.bump_revocation();
            let _ = self.shared.signal_tx.send(ServerSignal::DisconnectTokens(revoked_tokens));
        }
        save_res
    }

    /// Publishes current local playback & queue state to any connected phones when changed.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_playback(
        &mut self,
        tracks: &[Track],
        queue_index: Option<usize>,
        shown_track: Option<&Track>,
        is_playing: bool,
        buffering: bool,
        position_ms: i64,
        duration_ms: i64,
        volume: f32,
        repeat_mode: &str,
        shuffle: bool,
    ) {
        let (window_start, limited_tracks, adjusted_index) = if tracks.len() <= MAX_QUEUE_ITEMS {
            (0usize, tracks.iter().collect::<Vec<_>>(), queue_index.map_or(-1, |i| i as i32))
        } else {
            let cur = queue_index.unwrap_or(0);
            let start = cur.saturating_sub(15);
            let slice: Vec<&Track> = tracks.iter().skip(start).take(MAX_QUEUE_ITEMS).collect();
            let rel = queue_index.map_or(-1, |c| (c.saturating_sub(start)) as i32);
            (start, slice, rel)
        };
        let window_len = limited_tracks.len();
        let queue_ids: Vec<String> = limited_tracks.iter().map(|t| t.id.clone()).collect();
        let current_id = queue_index.and_then(|i| tracks.get(i)).map(|t| t.id.clone());
        let next_window = if window_len > 0 {
            let unchanged = self.published_window.as_ref().is_some_and(|prev| {
                prev.start == window_start
                    && prev.len == window_len
                    && prev.total_len == tracks.len()
                    && prev.current_index == queue_index
                    && prev.current_id == current_id
                    && prev.window_ids == queue_ids
            });
            if unchanged {
                self.published_window.clone()
            } else {
                self.window_rev += 1;
                Some(PublishedWindow {
                    revision: self.window_rev,
                    start: window_start,
                    len: window_len,
                    total_len: tracks.len(),
                    current_index: queue_index,
                    current_id,
                    window_ids: queue_ids.clone(),
                })
            }
        } else {
            None
        };
        let window_changed = next_window != self.published_window;
        self.published_window = next_window;
        let published_rev = self.published_window.as_ref().map(|w| w.revision);

        let queue_changed = window_changed
            || self.last_published_queue.as_ref() != Some(&queue_ids)
            || self.last_published_queue_index != adjusted_index;

        if queue_changed {
            let q_seq = self.shared.queue_seq.fetch_add(1, Ordering::Relaxed) as i64 + 1;
            let items = limited_tracks.into_iter().map(ConnectTrack::from_track).collect();
            *self.shared.latest_queue.lock().unwrap() = ConnectQueueState {
                seq: q_seq,
                index: adjusted_index,
                items,
                window_rev: published_rev,
            };
            self.last_published_queue = Some(queue_ids);
            self.last_published_queue_index = adjusted_index;
            if self.has_connected_clients() {
                let _ = self.shared.signal_tx.send(ServerSignal::Broadcast(self.shared.queue_frame()));
            }
        }

        let current_track_id = shown_track.map(|t| t.id.clone());
        let vol = volume.clamp(0.0, 1.0);
        let vol_pct = (vol * 100.0).round() as i32;
        let now = Instant::now();
        let pos_ms = position_ms.max(0);
        let dur_ms = duration_ms.max(0);

        let state_changed = match &self.last_published_state {
            None => true,
            Some(prev) => {
                let structural = prev.track_id != current_track_id
                    || prev.queue_index != adjusted_index
                    || prev.is_playing != is_playing
                    || prev.buffering != buffering
                    || (prev.duration_ms - dur_ms).abs() > 1500
                    || prev.volume_pct != vol_pct
                    || prev.repeat_mode != repeat_mode
                    || prev.shuffle != shuffle;
                if structural {
                    true
                } else if is_playing && !buffering {
                    let expected = prev.position_ms + prev.sampled_at.elapsed().as_millis() as i64;
                    let drifted = (pos_ms - expected).abs() > 900;
                    let heartbeat = self.last_heartbeat.elapsed() >= Duration::from_secs(10);
                    drifted || heartbeat
                } else {
                    (pos_ms - prev.position_ms).abs() > 400
                }
            }
        };

        if state_changed || queue_changed {
            let s_seq = self.shared.state_seq.fetch_add(1, Ordering::Relaxed) as i64 + 1;
            let q_seq = self.shared.queue_seq.load(Ordering::Relaxed) as i64;
            let state = ConnectPlaybackState {
                seq: s_seq,
                queue_seq: q_seq,
                queue_index: adjusted_index,
                track: shown_track.map(ConnectTrack::from_track),
                is_playing,
                is_loading: buffering,
                buffering,
                position_ms: pos_ms,
                anchor_ms: now_unix_ms(),
                duration_ms: dur_ms,
                volume: vol,
                repeat_mode: repeat_mode.to_owned(),
                shuffle,
            };
            *self.shared.latest_state.lock().unwrap() = state;
            self.last_published_state = Some(PublishedFingerprint {
                track_id: current_track_id,
                queue_index: adjusted_index,
                is_playing,
                buffering,
                duration_ms: dur_ms,
                volume_pct: vol_pct,
                repeat_mode: repeat_mode.to_owned(),
                shuffle,
                position_ms: pos_ms,
                sampled_at: now,
            });
            self.last_heartbeat = now;
            if self.has_connected_clients() {
                let _ = self.shared.signal_tx.send(ServerSignal::Broadcast(self.shared.state_frame()));
            }
        }
    }

    fn start_mdns(&mut self, port: u16) {
        let mdns_epoch = {
            let mut st = self.shared.mdns_state.lock().unwrap();
            st.epoch = st.epoch.wrapping_add(1);
            st.active = false;
            st.epoch
        };

        let cfg = self.shared.config.lock().unwrap().clone();
        let short_id: String = cfg.device_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(6).collect();
        let instance_name = format!("{} ({short_id})", cfg.device_name);
        let host_label: String = cfg
            .device_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(32)
            .collect();
        let host_name = format!(
            "{}.local.",
            if host_label.is_empty() { "bitchord-pc".to_owned() } else { host_label }
        );
        let mut props = HashMap::new();
        props.insert("id".to_owned(), cfg.device_id);
        props.insert("name".to_owned(), cfg.device_name);
        props.insert("v".to_owned(), PROTOCOL_VERSION.to_string());
        props.insert("platform".to_owned(), "pc".to_owned());
        props.insert("app".to_owned(), env!("CARGO_PKG_VERSION").to_owned());

        let result = mdns_sd::ServiceDaemon::new().and_then(|daemon| {
            // `_bitchord-connect` is 16 bytes, exceeding mdns-sd's 15-byte default cap.
            daemon.set_service_name_len_max(MDNS_SERVICE_NAME_LEN_MAX)?;
            // The HTTP/WebSocket listener binds IPv4 (`0.0.0.0`), so restrict mDNS to IPv4.
            // Advertising link-local IPv6 AAAA records (`fe80::...`) causes Android NSD to
            // resolve an unreachable scoped IPv6 address (`fe80::...%wlan0`) instead of the
            // PC's LAN IPv4 address.
            daemon.disable_interface(mdns_sd::IfKind::IPv6)?;
            let monitor = daemon.monitor()?;
            let mut service = mdns_sd::ServiceInfo::new(
                MDNS_SERVICE_TYPE,
                &instance_name,
                &host_name,
                "",
                port,
                Some(props),
            )?
            .enable_addr_auto();
            service.set_interfaces(vec![mdns_sd::IfKind::IPv4]);
            let fullname = service.get_fullname().to_owned();
            daemon.register(service)?;
            Ok((daemon, fullname, monitor))
        });

        match result {
            Ok((daemon, fullname, monitor)) => {
                self.mdns = Some(daemon);
                self.mdns_fullname = Some(fullname.clone());
                let shared = Arc::clone(&self.shared);
                let _ = std::thread::Builder::new()
                    .name("connect-mdns-monitor".into())
                    .spawn(move || {
                        while let Ok(ev) = monitor.recv() {
                            match ev {
                                mdns_sd::DaemonEvent::Announce(name, _)
                                    if name == fullname || name.ends_with(MDNS_SERVICE_TYPE) =>
                                {
                                    let (stale, became_active) = {
                                        let mut st = shared.mdns_state.lock().unwrap();
                                        if st.epoch != mdns_epoch {
                                            (true, false)
                                        } else {
                                            let prev = st.active;
                                            st.active = true;
                                            (false, !prev)
                                        }
                                    };
                                    if stale {
                                        break;
                                    }
                                    if became_active {
                                        log::info!("connect: mDNS announced {name} on port {port}");
                                        (shared.wake)();
                                    }
                                }
                                mdns_sd::DaemonEvent::Error(e) => {
                                    let stale = {
                                        let mut st = shared.mdns_state.lock().unwrap();
                                        if st.epoch != mdns_epoch {
                                            true
                                        } else {
                                            st.active = false;
                                            false
                                        }
                                    };
                                    if stale {
                                        break;
                                    }
                                    log::warn!("connect: mDNS daemon rejected registration: {e}");
                                    (shared.wake)();
                                }
                                _ => {
                                    if shared.mdns_state.lock().unwrap().epoch != mdns_epoch {
                                        break;
                                    }
                                }
                            }
                        }
                    });
            }
            Err(e) => {
                let mut st = self.shared.mdns_state.lock().unwrap();
                if st.epoch == mdns_epoch {
                    st.active = false;
                }
                log::warn!("connect: mDNS advertisement unavailable: {e}");
            }
        }
    }

    fn stop_mdns(&mut self) {
        {
            let mut st = self.shared.mdns_state.lock().unwrap();
            st.epoch = st.epoch.wrapping_add(1);
            st.active = false;
        }
        if let (Some(daemon), Some(fullname)) = (self.mdns.take(), self.mdns_fullname.take()) {
            let _ = daemon.unregister(&fullname);
            let _ = daemon.shutdown();
        }
    }
}

impl Drop for ConnectHost {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run_server(
    std_listener: std::net::TcpListener,
    shared: Arc<SharedHost>,
    run_id: u64,
    mut shutdown: watch::Receiver<bool>,
) {
    let listener = match TcpListener::from_std(std_listener) {
        Ok(l) => l,
        Err(e) => {
            *shared.last_error.lock().unwrap() = Some(format!("Async listener error: {e}"));
            shared.running.store(false, Ordering::Release);
            return;
        }
    };
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        let shared_conn = Arc::clone(&shared);
                        let conn_shutdown = shutdown.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, peer, shared_conn, run_id, conn_shutdown).await;
                        });
                    }
                    Err(e) => {
                        log::warn!("connect: accept error: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }
    if shared.run_id.load(Ordering::Acquire) == run_id {
        shared.running.store(false, Ordering::Release);
    }
}

/// One pending (not yet authenticated) connection's slot. Released on proof of a token,
/// and on any other way the connection ends, by drop.
struct UnauthedGuard {
    shared: Arc<SharedHost>,
    held: bool,
}

impl UnauthedGuard {
    fn try_admit(shared: &Arc<SharedHost>) -> Option<Self> {
        if shared.pending.fetch_add(1, Ordering::AcqRel) >= MAX_PENDING_CONNECTIONS {
            shared.pending.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self { shared: Arc::clone(shared), held: true })
    }

    fn release(&mut self) {
        if self.held {
            self.held = false;
            self.shared.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for UnauthedGuard {
    fn drop(&mut self) {
        self.release();
    }
}

async fn read_with_shutdown(
    stream: &mut TcpStream,
    buf: &mut [u8],
    shutdown: &mut watch::Receiver<bool>,
    deadline: Instant,
) -> Option<usize> {
    if *shutdown.borrow() {
        return None;
    }
    tokio::select! {
        _ = shutdown.changed() => None,
        // One deadline for the whole request, so a peer dripping a byte at a time
        // inside each per-read window cannot keep it open beyond it.
        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => None,
        res = stream.read(buf) => match res {
            Ok(n) if n > 0 => Some(n),
            _ => None,
        },
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    shared: Arc<SharedHost>,
    run_id: u64,
    mut shutdown: watch::Receiver<bool>,
) {
    // An unauthenticated connection holds a slot until it proves a token or ends, so
    // connection floods cannot stack unbounded tasks on the accept loop.
    let Some(mut unauthed) = UnauthedGuard::try_admit(&shared) else {
        let _ = tokio::time::timeout(Duration::from_secs(1), write_http_json(&mut stream, 429, &ConnectApiError {
            error: "too_many_connections".to_owned(),
            message: "Too many pending connections. Try again shortly.".to_owned(),
        })).await;
        return;
    };
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            let _ = write_http_json(&mut stream, 431, &ConnectApiError {
                error: "headers_too_large".to_owned(),
                message: "Request headers too large.".to_owned(),
            }).await;
            return;
        }
        let Some(n) = read_with_shutdown(&mut stream, &mut tmp, &mut shutdown, deadline).await else {
            return;
        };
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.split("\r\n");
    let Some(req_line) = lines.next() else { return };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(raw_target)) = (parts.next(), parts.next()) else { return };

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));

    match (method, path) {
        ("GET", "/connect/info") => {
            let info = shared.host_info();
            let _ = write_http_json(&mut stream, 200, &info).await;
        }
        ("POST", "/connect/pair") => {
            let content_len: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if content_len > MAX_HTTP_BODY_BYTES {
                let _ = write_http_json(&mut stream, 413, &ConnectApiError {
                    error: "payload_too_large".to_owned(),
                    message: "Pairing body too large.".to_owned(),
                }).await;
                return;
            }
            while buf.len() - header_end < content_len {
                let Some(n) = read_with_shutdown(&mut stream, &mut tmp, &mut shutdown, deadline).await else {
                    return;
                };
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = &buf[header_end..header_end + content_len];
            let req = match serde_json::from_slice::<ConnectPairRequest>(body) {
                Ok(r) => r,
                Err(_) => {
                    let _ = write_http_json(&mut stream, 400, &ConnectApiError {
                        error: "invalid_json".to_owned(),
                        message: "Malformed pairing request.".to_owned(),
                    }).await;
                    return;
                }
            };
            match shared.pair_client(peer.ip(), req, run_id) {
                Ok(resp) => {
                    let _ = write_http_json(&mut stream, 200, &resp).await;
                }
                Err((status, err)) => {
                    let _ = write_http_json(&mut stream, status, &err).await;
                }
            }
        }
        ("GET", "/connect/ws") => {
            let token = query_param(query, "token").or_else(|| {
                headers
                    .get("authorization")
                    .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
                    .map(|s| s.trim().to_owned())
            });
            let Some(paired) = token.as_deref().and_then(|t| shared.verify_token(t)) else {
                let _ = write_http_json(&mut stream, 401, &ConnectApiError {
                    error: "unauthorized".to_owned(),
                    message: "Pairing token is invalid or revoked.".to_owned(),
                }).await;
                return;
            };
            // Authenticated: the session no longer counts against the pending-connection cap.
            unauthed.release();
            // Subscribe before the async handshake so a concurrent Unpair, re-pair, or stop cannot be missed.
            let signal_rx = shared.signal_tx.subscribe();
            let revocation_rx = shared.revocation_tx.subscribe();
            if *shutdown.borrow() {
                return;
            }
            let prefixed = PrefixedStream { prefix: Cursor::new(buf), inner: stream };
            let ws = tokio::select! {
                _ = shutdown.changed() => return,
                res = tokio_tungstenite::accept_async(prefixed) => match res {
                    Ok(ws) => ws,
                    Err(e) => {
                        log::debug!("connect: websocket upgrade failed from {peer}: {e}");
                        return;
                    }
                }
            };
            handle_ws_session(ws, peer, paired, shared, run_id, signal_rx, revocation_rx, shutdown).await;
        }
        _ => {
            let _ = write_http_json(&mut stream, 404, &ConnectApiError {
                error: "not_found".to_owned(),
                message: "Unknown endpoint.".to_owned(),
            }).await;
        }
    }
}

type WsSink = futures_util::stream::SplitSink<tokio_tungstenite::WebSocketStream<PrefixedStream>, Message>;

const WS_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const WS_CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

/// Sends a WebSocket frame while racing against host shutdown, credential revocation, and a
/// bounded write timeout so a stalled peer cannot hold a session alive past stop or Unpair.
async fn send_ws_guarded(
    sink: &mut WsSink,
    msg: Message,
    shared: &SharedHost,
    run_id: u64,
    client_id: &str,
    client_token: &str,
    shutdown: &mut watch::Receiver<bool>,
    revocation: &mut watch::Receiver<u64>,
) -> bool {
    if *shutdown.borrow()
        || !shared.running.load(Ordering::Acquire)
        || shared.run_id.load(Ordering::Acquire) != run_id
        || !shared.is_credential_valid(client_id, client_token)
    {
        return false;
    }
    let send_fut = tokio::time::timeout(WS_SEND_TIMEOUT, sink.send(msg));
    tokio::pin!(send_fut);
    loop {
        tokio::select! {
            res = &mut send_fut => {
                return matches!(res, Ok(Ok(())));
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return false;
                }
            }
            changed = revocation.changed() => {
                if changed.is_err() || !shared.is_credential_valid(client_id, client_token) {
                    return false;
                }
            }
        }
    }
}

async fn close_ws_brief(sink: &mut WsSink) {
    let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, sink.send(Message::Close(None))).await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_ws_session(
    mut ws: tokio_tungstenite::WebSocketStream<PrefixedStream>,
    peer: SocketAddr,
    paired: PairedClient,
    shared: Arc<SharedHost>,
    run_id: u64,
    mut signal_rx: broadcast::Receiver<ServerSignal>,
    mut revocation_rx: watch::Receiver<u64>,
    mut shutdown: watch::Receiver<bool>,
) {
    // Re-check both server run liveness and credential validity after subscribing and upgrading,
    // closing any Unpair/re-pair/stop race window during the handshake.
    if *shutdown.borrow()
        || !shared.running.load(Ordering::Acquire)
        || shared.run_id.load(Ordering::Acquire) != run_id
        || !shared.is_credential_valid(&paired.client_id, &paired.token)
    {
        let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, ws.close(None)).await;
        return;
    }

    let session_id = shared.next_session.fetch_add(1, Ordering::Relaxed);
    let client_id = paired.client_id.clone();
    let client_token = paired.token.clone();
    {
        let mut list = shared.connected.lock().unwrap();
        if *shutdown.borrow()
            || !shared.running.load(Ordering::Acquire)
            || shared.run_id.load(Ordering::Acquire) != run_id
            || !shared.is_credential_valid(&client_id, &client_token)
        {
            drop(list);
            let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, ws.close(None)).await;
            return;
        }
        list.push(ActiveSession {
            client: ConnectedClient {
                session_id,
                client_id: paired.client_id.clone(),
                client_name: paired.client_name.clone(),
                platform: paired.platform.clone(),
                remote_address: peer.ip().to_string(),
                connected_at_ms: now_unix_ms(),
            },
            token: client_token.clone(),
        });
    }
    (shared.wake)();

    let (mut sink, mut stream) = ws.split();

    if !send_ws_guarded(
        &mut sink,
        Message::Text(shared.welcome_frame().into()),
        &shared,
        run_id,
        &client_id,
        &client_token,
        &mut shutdown,
        &mut revocation_rx,
    )
    .await
    {
        cleanup_session(&shared, session_id);
        return;
    }

    let mut ping_interval = tokio::time::interval(Duration::from_secs(20));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    close_ws_brief(&mut sink).await;
                    break;
                }
            }
            changed = revocation_rx.changed() => {
                if changed.is_err() || !shared.is_credential_valid(&client_id, &client_token) {
                    close_ws_brief(&mut sink).await;
                    break;
                }
            }
            _ = ping_interval.tick() => {
                if !shared.is_credential_valid(&client_id, &client_token) {
                    close_ws_brief(&mut sink).await;
                    break;
                }
                if !send_ws_guarded(
                    &mut sink,
                    Message::Ping(Vec::new().into()),
                    &shared,
                    run_id,
                    &client_id,
                    &client_token,
                    &mut shutdown,
                    &mut revocation_rx,
                ).await {
                    break;
                }
            }
            sig = signal_rx.recv() => {
                match sig {
                    Ok(ServerSignal::Broadcast(text)) => {
                        if !shared.is_credential_valid(&client_id, &client_token) {
                            close_ws_brief(&mut sink).await;
                            break;
                        }
                        if !send_ws_guarded(
                            &mut sink,
                            Message::Text(text.into()),
                            &shared,
                            run_id,
                            &client_id,
                            &client_token,
                            &mut shutdown,
                            &mut revocation_rx,
                        ).await {
                            break;
                        }
                    }
                    Ok(ServerSignal::DisconnectTokens(revoked_tokens))
                        if revoked_tokens.iter().any(|t| constant_time_eq(t, &client_token))
                            && !shared.is_credential_valid(&client_id, &client_token) =>
                    {
                        close_ws_brief(&mut sink).await;
                        break;
                    }
                    Ok(ServerSignal::DisconnectTokens(_)) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !shared.is_credential_valid(&client_id, &client_token) {
                            close_ws_brief(&mut sink).await;
                            break;
                        }
                        if !send_ws_guarded(
                            &mut sink,
                            Message::Text(shared.state_frame().into()),
                            &shared,
                            run_id,
                            &client_id,
                            &client_token,
                            &mut shutdown,
                            &mut revocation_rx,
                        ).await {
                            break;
                        }
                        if !send_ws_guarded(
                            &mut sink,
                            Message::Text(shared.queue_frame().into()),
                            &shared,
                            run_id,
                            &client_id,
                            &client_token,
                            &mut shutdown,
                            &mut revocation_rx,
                        ).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if !shared.running.load(Ordering::Acquire)
                            || shared.run_id.load(Ordering::Acquire) != run_id
                            || !shared.is_credential_valid(&client_id, &client_token)
                        {
                            close_ws_brief(&mut sink).await;
                            break;
                        }
                        if let Ok(frame) = serde_json::from_str::<ConnectClientFrame>(&text) {
                            match frame.frame_type.as_str() {
                                FRAME_PING => {
                                    let pong = ConnectServerFrame {
                                        frame_type: FRAME_PONG.to_owned(),
                                        device_id: None,
                                        device_name: None,
                                        server_ms: now_unix_ms(),
                                        client_ms: frame.client_ms,
                                        state: None,
                                        queue: None,
                                        error: None,
                                        message: None,
                                    };
                                    if let Ok(encoded) = serde_json::to_string(&pong)
                                        && !send_ws_guarded(
                                            &mut sink,
                                            Message::Text(encoded.into()),
                                            &shared,
                                            run_id,
                                            &client_id,
                                            &client_token,
                                            &mut shutdown,
                                            &mut revocation_rx,
                                        ).await
                                    {
                                        break;
                                    }
                                }
                                FRAME_SYNC => {
                                    if !send_ws_guarded(
                                        &mut sink,
                                        Message::Text(shared.state_frame().into()),
                                        &shared,
                                        run_id,
                                        &client_id,
                                        &client_token,
                                        &mut shutdown,
                                        &mut revocation_rx,
                                    ).await {
                                        break;
                                    }
                                    if !send_ws_guarded(
                                        &mut sink,
                                        Message::Text(shared.queue_frame().into()),
                                        &shared,
                                        run_id,
                                        &client_id,
                                        &client_token,
                                        &mut shutdown,
                                        &mut revocation_rx,
                                    ).await {
                                        break;
                                    }
                                }
                                FRAME_CONTROL => {
                                    if let Some(cmd) = parse_control_frame(frame) {
                                        // Ingress bound: a flooding peer's frames drop here
                                        // once the queue is full instead of stacking on the UI.
                                        if shared.cmd_tx.try_send(QueuedCommand {
                                            run_id,
                                            client_id: client_id.clone(),
                                            token: client_token.clone(),
                                            cmd,
                                        }).is_ok() {
                                            (shared.wake)();
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if !send_ws_guarded(
                            &mut sink,
                            Message::Pong(payload),
                            &shared,
                            run_id,
                            &client_id,
                            &client_token,
                            &mut shutdown,
                            &mut revocation_rx,
                        ).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }

    cleanup_session(&shared, session_id);
}

fn cleanup_session(shared: &SharedHost, session_id: u64) {
    shared.connected.lock().unwrap().retain(|s| s.client.session_id != session_id);
    (shared.wake)();
}

fn parse_control_frame(frame: ConnectClientFrame) -> Option<ConnectCommand> {
    match frame.action.as_deref()? {
        ACTION_PLAY => Some(ConnectCommand::Play),
        ACTION_PAUSE => Some(ConnectCommand::Pause),
        ACTION_TOGGLE_PLAY_PAUSE => Some(ConnectCommand::TogglePlayPause),
        ACTION_STOP => Some(ConnectCommand::Stop),
        ACTION_SEEK => Some(ConnectCommand::Seek(frame.position_ms.unwrap_or(0).max(0))),
        ACTION_NEXT => Some(ConnectCommand::Next),
        ACTION_PREVIOUS => Some(ConnectCommand::Previous),
        ACTION_SET_VOLUME => frame.volume.map(|v| ConnectCommand::SetVolume(v.clamp(0.0, 1.0))),
        ACTION_SET_REPEAT => frame.repeat_mode.map(ConnectCommand::SetRepeat),
        ACTION_SET_SHUFFLE => frame.shuffle.map(ConnectCommand::SetShuffle),
        ACTION_LOAD_QUEUE => {
            let tracks = frame.tracks.unwrap_or_default();
            if tracks.is_empty() {
                return None;
            }
            let index = frame.index.unwrap_or(0).max(0) as usize;
            Some(ConnectCommand::LoadQueue {
                tracks,
                index,
                position_ms: frame.position_ms.unwrap_or(0).max(0),
                play: frame.play.unwrap_or(true),
                repeat_mode: frame.repeat_mode,
            })
        }
        ACTION_UPDATE_UPCOMING => {
            // A missing `tracks` is an old client's or a bug's frame, not an order to
            // clear Up next: only an explicit empty list is.
            let tracks = frame.tracks?;
            Some(ConnectCommand::UpdateUpcoming {
                tracks,
                window_rev: frame.window_rev,
            })
        }
        ACTION_JUMP_TO => {
            let video_id = frame.video_id.unwrap_or_default();
            if video_id.is_empty() && frame.index.is_none() {
                return None;
            }
            Some(ConnectCommand::JumpTo {
                video_id,
                index: frame.index.filter(|&i| i >= 0).map(|i| i as usize),
                // The index alone is a position in the queue as the phone last saw it;
                // the revision says whether that still is the queue now.
                window_rev: frame.window_rev,
                position_ms: frame.position_ms.unwrap_or(0).max(0),
                play: frame.play.unwrap_or(true),
            })
        }
        _ => None,
    }
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for part in query.split('&') {
        if let Some((k, v)) = part.split_once('=')
            && percent_decode(k) == key
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

async fn write_http_json<T: Serialize>(stream: &mut TcpStream, status: u16, payload: &T) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await
}

/// Replays the already-read HTTP upgrade bytes before delegating to the underlying `TcpStream`.
struct PrefixedStream {
    prefix: Cursor<Vec<u8>>,
    inner: TcpStream,
}

impl AsyncRead for PrefixedStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let pos = self.prefix.position() as usize;
        let len = self.prefix.get_ref().len();
        if pos < len {
            let remaining = &self.prefix.get_ref()[pos..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.prefix.set_position((pos + to_copy) as u64);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_pin_validation_accepts_4_to_6_digits() {
        assert_eq!(normalize_custom_pin("1234"), Some("1234".to_owned()));
        assert_eq!(normalize_custom_pin(" 912 309 "), Some("912309".to_owned()));
        assert_eq!(normalize_custom_pin("123"), None);
        assert_eq!(normalize_custom_pin("1234567"), None);
        assert_eq!(normalize_custom_pin("abcd"), None);
    }

    #[test]
    fn pairing_link_matches_android_contract() {
        let link = build_pairing_link("192.168.1.9", 17420, "912309", "abc-123", "My PC");
        assert_eq!(link, "bitchord-connect://pair?host=192.168.1.9&port=17420&pin=912309&id=abc-123&name=My%20PC");
    }

    #[test]
    fn malformed_config_keeps_connect_disabled_and_preserves_file() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join(CONFIG_FILE);
        std::fs::write(&cfg_path, "{broken json").unwrap();

        let (cfg, err) = ConnectConfig::load(tmp.path());
        assert!(!cfg.enabled);
        assert!(err.is_some());
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), "{broken json");
    }

    #[test]
    fn connect_starts_off_and_only_an_explicit_opt_in_stays_on() {
        let tmp = tempfile::tempdir().unwrap();
        // A profile that never had a `connect.json` comes up off, though set up to opt in.
        let (cfg, err) = ConnectConfig::load(tmp.path());
        assert!(!cfg.enabled);
        assert!(err.is_none());
        assert!(tmp.path().join(CONFIG_FILE).exists());
        assert!(is_valid_pin(&cfg.pin));

        // An explicitly saved true is kept.
        let saved = ConnectConfig { enabled: true, ..cfg.clone() };
        saved.save(tmp.path()).unwrap();
        let (on, _) = ConnectConfig::load(tmp.path());
        assert!(on.enabled);

        // A file that predates the field — no `enabled` in it — stays off.
        let raw = std::fs::read_to_string(tmp.path().join(CONFIG_FILE)).unwrap();
        let mut json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        json.as_object_mut().unwrap().remove("enabled");
        std::fs::write(tmp.path().join(CONFIG_FILE), json.to_string()).unwrap();
        let (off, _) = ConnectConfig::load(tmp.path());
        assert!(!off.enabled);
    }

    #[test]
    fn track_roundtrip_preserves_fields() {
        let track = Track {
            id: "dQw4w9WgXcQ".to_owned(),
            title: "Never Gonna Give You Up".to_owned(),
            artists: vec![Link { name: "Rick Astley".to_owned(), id: None }],
            album: Some(Link { name: "Whenever You Need Somebody".to_owned(), id: None }),
            duration: Some(213),
            thumbs: vec![Thumb { url: "https://example.com/art.jpg".to_owned(), width: 544, height: 544 }],
            ..Track::default()
        };
        let wire = ConnectTrack::from_track(&track);
        assert_eq!(wire.video_id, "dQw4w9WgXcQ");
        assert_eq!(wire.duration_ms, Some(213_000));
        let back = wire.into_track();
        assert_eq!(back.id, "dQw4w9WgXcQ");
        assert_eq!(back.title, "Never Gonna Give You Up");
        assert_eq!(back.artist_line(), "Rick Astley");
        assert_eq!(back.duration, Some(213));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_info_pair_ws_control_and_stop_cancellation() {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = ConnectHost::new(tmp.path().to_path_buf(), Arc::new(|| {}));
        host.set_custom_pin("246810").unwrap();

        let std_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        *host.shared.bound_port.lock().unwrap() = port;
        let run_id = host.shared.run_id.fetch_add(1, Ordering::AcqRel) + 1;
        host.shared.running.store(true, Ordering::Release);
        host.shared.config.lock().unwrap().enabled = true;

        let (tx, rx) = watch::channel(false);
        host.shutdown_tx = Some(tx);
        let shared = Arc::clone(&host.shared);
        host.server_task = Some(tokio::spawn(async move {
            run_server(std_listener, shared, run_id, rx).await;
        }));

        let client = reqwest::Client::new();
        let info: ConnectHostInfo = client
            .get(format!("http://127.0.0.1:{port}/connect/info"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(info.protocol_version, 1);
        assert_eq!(info.platform, "pc");

        // Wrong PIN rejected with 401
        let bad = client
            .post(format!("http://127.0.0.1:{port}/connect/pair"))
            .json(&serde_json::json!({
                "pin": "000000",
                "clientId": "phone-1",
                "clientName": "Moto G45",
                "platform": "android"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 401);

        // Correct PIN returns token
        let pair: ConnectPairResponse = client
            .post(format!("http://127.0.0.1:{port}/connect/pair"))
            .json(&serde_json::json!({
                "pin": "246810",
                "clientId": "phone-1",
                "clientName": "Moto G45",
                "platform": "android"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!pair.token.is_empty());

        // WebSocket connects with token, receives welcome, and forwards control
        let (mut ws, _) = tokio_tungstenite::connect_async(format!(
            "ws://127.0.0.1:{port}/connect/ws?token={}",
            pair.token
        ))
        .await
        .unwrap();
        let welcome_msg = ws.next().await.unwrap().unwrap();
        let welcome: ConnectServerFrame = serde_json::from_str(welcome_msg.to_text().unwrap()).unwrap();
        assert_eq!(welcome.frame_type, FRAME_WELCOME);

        ws.send(Message::Text(
            serde_json::json!({ "type": "control", "action": "setVolume", "volume": 0.42 })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

        let mut received = None;
        for _ in 0..40 {
            let cmds = host.take_commands();
            if let Some(c) = cmds.into_iter().next() {
                received = Some(c);
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        match received.expect("expected SetVolume command") {
            ConnectCommand::SetVolume(v) => assert!((v - 0.42).abs() < 0.001),
            other => panic!("unexpected command: {other:?}"),
        }

        // Stopping host closes the active WebSocket and rejects further commands.
        host.stop();
        let closed = tokio::time::timeout(Duration::from_secs(2), ws.next()).await.unwrap();
        assert!(matches!(closed, None | Some(Ok(Message::Close(_))) | Some(Err(_))));
        assert!(host.take_commands().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_pair_requests_respect_rate_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let host = ConnectHost::new(tmp.path().to_path_buf(), Arc::new(|| {}));
        host.set_custom_pin("654321").unwrap();
        let run_id = host.shared.run_id.fetch_add(1, Ordering::AcqRel) + 1;
        host.shared.running.store(true, Ordering::Release);
        host.shared.config.lock().unwrap().enabled = true;

        let shared = Arc::clone(&host.shared);
        let ip: IpAddr = "192.168.1.50".parse().unwrap();
        let mut handles = Vec::new();
        for i in 0..12 {
            let s = Arc::clone(&shared);
            handles.push(tokio::spawn(async move {
                s.pair_client(
                    ip,
                    ConnectPairRequest {
                        pin: format!("{i:06}"),
                        client_id: format!("c-{i}"),
                        client_name: "Phone".to_owned(),
                        platform: "android".to_owned(),
                    },
                    run_id,
                )
            }));
        }
        let mut unauthorized = 0usize;
        let mut limited = 0usize;
        for h in handles {
            match h.await.unwrap() {
                Err((401, _)) => unauthorized += 1,
                Err((429, _)) => limited += 1,
                other => panic!("unexpected result: {other:?}"),
            }
        }
        assert_eq!(unauthorized, MAX_PAIR_FAILURES);
        assert_eq!(limited, 12 - MAX_PAIR_FAILURES);
    }

    #[test]
    fn take_commands_drops_revoked_client_but_keeps_other_paired_clients() {
        let tmp = tempfile::tempdir().unwrap();
        let host = ConnectHost::new(tmp.path().to_path_buf(), Arc::new(|| {}));
        host.set_custom_pin("112233").unwrap();
        let run_id = host.shared.run_id.fetch_add(1, Ordering::AcqRel) + 1;
        host.shared.running.store(true, Ordering::Release);
        host.shared.config.lock().unwrap().enabled = true;

        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let p1 = host
            .shared
            .pair_client(
                ip,
                ConnectPairRequest {
                    pin: "112233".to_owned(),
                    client_id: "phone-a".to_owned(),
                    client_name: "Phone A".to_owned(),
                    platform: "android".to_owned(),
                },
                run_id,
            )
            .unwrap();
        let p2 = host
            .shared
            .pair_client(
                ip,
                ConnectPairRequest {
                    pin: "112233".to_owned(),
                    client_id: "phone-b".to_owned(),
                    client_name: "Phone B".to_owned(),
                    platform: "android".to_owned(),
                },
                run_id,
            )
            .unwrap();

        let _ = host.shared.cmd_tx.send(QueuedCommand {
            run_id,
            client_id: "phone-a".to_owned(),
            token: p1.token.clone(),
            cmd: ConnectCommand::SetVolume(0.25),
        });
        let _ = host.shared.cmd_tx.send(QueuedCommand {
            run_id,
            client_id: "phone-b".to_owned(),
            token: p2.token.clone(),
            cmd: ConnectCommand::SetVolume(0.75),
        });

        // Unpair phone-a before UI drains the command channel.
        host.revoke_client("phone-a").unwrap();

        let cmds = host.take_commands();
        assert_eq!(cmds.len(), 1);
        match cmds[0] {
            ConnectCommand::SetVolume(v) => assert!((v - 0.75).abs() < 0.001),
            ref other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn pairing_from_a_stopped_run_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let host = ConnectHost::new(tmp.path().to_path_buf(), Arc::new(|| {}));
        host.set_custom_pin("102030").unwrap();
        let run_id = host.shared.run_id.fetch_add(1, Ordering::AcqRel) + 1;
        host.shared.running.store(true, Ordering::Release);
        host.shared.config.lock().unwrap().enabled = true;

        // The request was read while the run was live; its task drains after the run
        // ended (a disable). The pairing must not persist a client against the next run.
        host.shared.run_id.fetch_add(1, Ordering::AcqRel);
        host.shared.running.store(false, Ordering::Release);
        let err = host.shared.pair_client(
            "127.0.0.1".parse().unwrap(),
            ConnectPairRequest {
                pin: "102030".to_owned(),
                client_id: "phone-late".to_owned(),
                client_name: "Phone".to_owned(),
                platform: "android".to_owned(),
            },
            run_id,
        );
        assert!(matches!(err, Err((503, _))));
        assert!(host.shared.config.lock().unwrap().paired_clients.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repairing_same_client_id_closes_old_token_socket_and_keeps_new_socket() {
        let tmp = tempfile::tempdir().unwrap();
        let mut host = ConnectHost::new(tmp.path().to_path_buf(), Arc::new(|| {}));
        host.set_custom_pin("135790").unwrap();

        let std_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        *host.shared.bound_port.lock().unwrap() = port;
        let run_id = host.shared.run_id.fetch_add(1, Ordering::AcqRel) + 1;
        host.shared.running.store(true, Ordering::Release);
        host.shared.config.lock().unwrap().enabled = true;

        let (tx, rx) = watch::channel(false);
        host.shutdown_tx = Some(tx);
        let shared = Arc::clone(&host.shared);
        host.server_task = Some(tokio::spawn(async move {
            run_server(std_listener, shared, run_id, rx).await;
        }));

        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let pair1 = host
            .shared
            .pair_client(
                ip,
                ConnectPairRequest {
                    pin: "135790".to_owned(),
                    client_id: "phone-1".to_owned(),
                    client_name: "Phone 1".to_owned(),
                    platform: "android".to_owned(),
                },
                run_id,
            )
            .unwrap();

        let (mut ws_old, _) = tokio_tungstenite::connect_async(format!(
            "ws://127.0.0.1:{port}/connect/ws?token={}",
            pair1.token
        ))
        .await
        .unwrap();
        let _ = ws_old.next().await.unwrap().unwrap(); // welcome

        // Re-pair same clientId -> mints replacement token and closes old socket.
        let pair2 = host
            .shared
            .pair_client(
                ip,
                ConnectPairRequest {
                    pin: "135790".to_owned(),
                    client_id: "phone-1".to_owned(),
                    client_name: "Phone 1".to_owned(),
                    platform: "android".to_owned(),
                },
                run_id,
            )
            .unwrap();
        assert_ne!(pair1.token, pair2.token);

        let old_next = tokio::time::timeout(Duration::from_secs(2), ws_old.next()).await.unwrap();
        assert!(matches!(old_next, None | Some(Ok(Message::Close(_))) | Some(Err(_))));

        // New socket using replacement token connects and receives welcome cleanly.
        let (mut ws_new, _) = tokio_tungstenite::connect_async(format!(
            "ws://127.0.0.1:{port}/connect/ws?token={}",
            pair2.token
        ))
        .await
        .unwrap();
        let welcome_msg = ws_new.next().await.unwrap().unwrap();
        let welcome: ConnectServerFrame = serde_json::from_str(welcome_msg.to_text().unwrap()).unwrap();
        assert_eq!(welcome.frame_type, FRAME_WELCOME);

        host.stop();
    }
}
