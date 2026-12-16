//! The Mochy Link protocol, ported from Mochy Desktop: this app speaks the
//! phone app's Wi-Fi language, so a phone and this computer can pair, steer
//! each other, swap likes and stream each other's song files.

pub mod auth;
pub mod follow;
pub mod http;
pub mod mdns;

use crate::connect::default_device_name;
use crate::model::Track;
use http::{Request, Response};
use mdns::{Mdns, Peer, PAIR_SERVICE, PHONE_SERVICE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

pub const LINK_PORT: u16 = 47801;
pub const PAIR_PORT: u16 = 47802;
// 2 signs every call and pairs without sending the key, the same as the phone since 2026-11-12
pub const PROTOCOL: i64 = 2;
pub const KIND: &str = "desktop";
// one press of a steering phone's volume key, the same step the phone takes for itself
pub const VOLUME_STEP: f32 = 0.1;
const MAX_DEVICES: usize = 10;
const MAX_WRONG_TRIES: u32 = 5;
/// What `signed` says when the system wouldn't give the bytes for a call's
/// nonce: the call never left, which a caller that records a delivery has to
/// tell apart from a phone that turned one away.
const SIGNING_FAILED: &str = "couldn't sign the call";
/// What publishing steering says when a newer choice took the handoff's turn
/// while its play was out: nothing was replaced and nothing is announced.
const SUPERSEDED: &str = "superseded";
// A device that hasn't said hello for this long is closed or gone.
const LIVE_FOR_MS: i64 = 70_000;
const HEARTBEAT: Duration = Duration::from_secs(20);
// The liked library is pushed again when it changed, but not more often than this.
const MIN_SYNC_GAP_MS: i64 = 90_000;
// And at least this often while both are around.
const AUTO_SYNC_GAP_MS: i64 = 15 * 60_000;
const CONTROLLER_QUIET_MS: i64 = 12_000;
// After a /settings call that didn't land, it isn't asked for again for this
// long: a phone with no /settings of its own (an older one) isn't worth asking
// every poll that follows, and one that was only unreachable keeps the set
// owed but is asked again sooner.
const SETTINGS_UNHEARD_MS: i64 = 10 * 60_000;
const SETTINGS_UNREACHED_MS: i64 = 30_000;
// A device too old to say why it refused a call is only taken as unlinked after
// this many refusals over this long.
const OLD_STRIKES: u32 = 3;
const OLD_STRIKE_SPAN_MS: i64 = 10 * 60_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

// What to do after a device turned a hello away.
enum Turned {
    Retry,
    Unlinked,
    Elsewhere,
}

/// A command a paired phone sent to steer this computer.
#[derive(Clone, Debug)]
pub enum LinkCommand {
    Play { songs: Vec<Track>, index: usize, position: f64, from: String },
    Next { songs: Vec<Track>, from: String },
    Queue { songs: Vec<Track>, from: String },
    Jump { index: Option<i64> },
    Remove { index: Option<i64> },
    Control { action: String, position: Option<f64>, value: Option<Value> },
}

/// What the link tells the app: commands to run and things that happened.
#[derive(Clone, Debug)]
pub enum LinkEvent {
    Command(LinkCommand),
    /// A phone's likes came over in a sync, to apply to the liked library.
    Likes { liked: Vec<Track>, unliked: Vec<String> },
    /// A controller's settings patch, the keys it moved with the values it
    /// moved them to, to apply — exactly those keys, so a key the patch
    /// didn't touch keeps whatever this side has it at.
    Settings(Map<String, Value>),
    Paired { name: String },
    Toast { message: String },
    /// A list offered to the steered phone was taken (`true`) or turned away
    /// (`false`), naming the offer it answers: the later pages of a playlist
    /// still loading here follow it only once the phone has the list they
    /// belong to, and an answer settles only the fill its own offer was made
    /// for — never the one a newer pick is waiting on.
    RemotePlay { offer: u64, phone: String, ok: bool },
    /// A paired phone answers this computer but hasn't called it in a while: on
    /// Windows that's the firewall turning its calls away, and the app checks
    /// and repairs it when this arrives.
    Unreachable,
    /// Anything about the link changed, so whatever shows it draws again.
    Changed,
}

/// A device this computer is paired with, and the key is what both sides show on
/// every call.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub key: String,
    pub kind: String,
    pub paired_at: i64,
    pub last_seen_at: i64,
    #[serde(default)]
    pub last_sync_at: i64,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: u16,
    /// It may play, skip and change settings here, and this computer may do the same there.
    #[serde(default = "yes")]
    pub remote_control: bool,
    /// Steering starts by itself as soon as the device turns up.
    #[serde(default)]
    pub auto_control: bool,
    /// It may stream this computer's song files.
    #[serde(default = "yes")]
    pub stream_local: bool,
    /// The two liked libraries are kept in step.
    #[serde(default = "yes")]
    pub mirror_library: bool,
    #[serde(default)]
    pub pushed_seq: u64,
    #[serde(default)]
    pub events_mark: i64,
}

fn yes() -> bool {
    true
}

impl Default for LinkStore {
    fn default() -> Self {
        Self {
            device_id: String::new(),
            device_name: String::new(),
            // The serde defaults only cover a field left out of a written file; a first
            // launch with no file at all lands here, and it shares like Mochy does.
            share_local_files: true,
            devices: Vec::new(),
            files: HashMap::new(),
        }
    }
}

/// The same device as the window sees it, without its key.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub paired_at: i64,
    pub last_seen_at: i64,
    pub last_sync_at: i64,
    pub host: Option<String>,
    pub live: bool,
    pub remote_control: bool,
    pub auto_control: bool,
    pub stream_local: bool,
    pub mirror_library: bool,
    pub file_count: usize,
    pub sync: Option<SyncStatus>,
    /// What the device said about itself on its last hello, whether it lets this computer pull or stream.
    pub they_mirror: Option<bool>,
    pub they_stream: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteFile {
    pub song: Track,
    pub bytes: u64,
    pub mime: String,
    pub local: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkStore {
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    device_name: String,
    /// This computer's song files are offered to paired phones.
    #[serde(default = "yes")]
    share_local_files: bool,
    #[serde(default)]
    devices: Vec<PairedDevice>,
    /// What each paired device can stream here, from its last sync.
    #[serde(default)]
    files: HashMap<String, Vec<RemoteFile>>,
}

#[derive(Clone, Debug)]
pub struct LiveDevice {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub key: String,
    pub seen_at: i64,
    pub mirror: Option<bool>,
    pub stream: Option<bool>,
    pub rev: Option<i64>,
    pub user: Option<String>,
    pub avatar: Option<String>,
}

impl LiveDevice {
    fn base(&self) -> String {
        base_url(&self.host, self.port)
    }
}

pub fn base_url(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("http://[{}]:{}", host, port)
    } else {
        format!("http://{}:{}", host, port)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    pub phase: String,
    pub at: i64,
    pub message: Option<String>,
}

/// What the window's player is doing as it last said, and the position runs on
/// from `read_at` while it plays.
#[derive(Clone, Debug, Default)]
pub struct PlayerMirror {
    pub song: Option<Track>,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    pub index: usize,
    pub up_next: Vec<Track>,
    pub liked: bool,
    pub shuffle: bool,
    /// The repeat mode as the wire says it: 0 off, 1 the one song, 2 the whole
    /// queue — carried through whole, not folded into a switch, so the phone
    /// hears back the mode it set.
    pub repeat: i64,
    /// This computer's own volume, 0 to 1, so a steering phone's slider starts where it really is.
    pub volume: f32,
}

/// The device this computer steers, and what it last said it plays.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub reachable: bool,
    pub song: Option<Track>,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    pub liked: bool,
    pub up_next: Vec<(i64, Track)>,
    pub read_at: i64,
    pub shuffle: bool,
    /// The phone's three modes, 0 is off, 1 the one song and 2 the whole queue.
    pub repeat: i64,
    /// The phone's media volume, 0 to 1, none from a phone too old to say.
    pub volume: Option<f32>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingView {
    pub code: String,
    pub name: String,
    pub address: Option<String>,
    pub port: u16,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkStateView {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub port: u16,
    pub address: Option<String>,
    pub gateway: Option<String>,
    pub devices: Vec<DeviceView>,
    pub nearby: Vec<Peer>,
    pub pairing: Option<PairingView>,
    pub remote: Option<RemoteView>,
    pub controller: Option<String>,
    pub shared_files: usize,
}

struct Pairing {
    code: String,
    wrong: u32,
    port: u16,
    _server: http::Server,
}

pub struct LinkHub {
    me: String,
    path: PathBuf,
    store: RwLock<LinkStore>,
    /// One save at a time, held from the snapshot to the rename: the temporary
    /// file is shared, and a second save writing it under the first's feet
    /// could leave the renamed store half of either.
    saving: Mutex<()>,
    live: RwLock<HashMap<String, LiveDevice>>,
    server: Mutex<Option<http::Server>>,
    pairing: Mutex<Option<Pairing>>,
    /// Names each opening of the pairing page: close_pairing moves it on, so work a
    /// closed opening started (a door still binding, an advert, a gateway probe) is
    /// stale when it lands and must not install anything.
    pairing_gen: AtomicI64,
    mdns: Mdns,
    mirror: RwLock<(PlayerMirror, i64)>,
    window_open: AtomicBool,
    remote: RwLock<Option<RemoteView>>,
    watchers: std::sync::atomic::AtomicI32,
    sync_status: RwLock<HashMap<String, SyncStatus>>,
    syncing: Mutex<HashSet<String>>,
    /// Devices that came back since the last heartbeat, synced at the next one.
    returned: Mutex<HashSet<String>>,
    revision: AtomicI64,
    controller: RwLock<Option<(String, i64)>>,
    /// The steered device and the settings of this computer it last took, so only changes go after the first time.
    followed: Mutex<Option<(String, Map<String, Value>)>>,
    /// When each phone may be asked for /settings again: a phone that turned
    /// a set away or couldn't be reached keeps the set owed, but not so owed
    /// that every answered poll asks for it again. Kept per phone, so one
    /// phone's wait never holds back another's first set — and a failure of
    /// one that lands late never writes another's.
    settings_quiet_until: Mutex<HashMap<String, i64>>,
    /// Names each steering choice, moved on by every publish and every end: a
    /// handoff in flight checks it before committing, so an older handoff can
    /// never overwrite a newer choice that arrived while its play was out.
    steer_gen: AtomicI64,
    /// Names each list offered to the steered phone, so a late answer settles
    /// only the pages of the pick it was the answer to.
    offers: AtomicU64,
    verifier: Mutex<auth::Verifier>,
    /// How far each device's clock runs ahead of this one's, learned when it turned a call away for the time.
    skews: Mutex<HashMap<String, i64>>,
    /// Turned away by a device too old to say why, how many times in a row and since when.
    strikes: Mutex<HashMap<String, (u32, i64)>>,
    settings: RwLock<follow::FollowSettings>,
    /// The liked library as it last left the app, served to a phone that mirrors and pushed to one that lets this computer steer it.
    library: RwLock<Vec<Track>>,
    /// The liked list each device already took, so only what changed goes again.
    pushed: RwLock<HashMap<String, Vec<String>>>,
    /// The device's revision at its last good sync, so a change there is worth a sync even without a library sum.
    synced_rev: RwLock<HashMap<String, i64>>,
    /// A device found by asking the hotspot's gateway directly, where mDNS often stays quiet.
    gateway_peer: RwLock<Option<Peer>>,
    /// When each paired device last called this computer, and whether "they can't reach us" was raised this run.
    inbound: Mutex<HashMap<String, i64>>,
    started_at: i64,
    unreachable_said: std::sync::atomic::AtomicBool,
    /// Who is signed in here, which the phone shows next to this computer's name.
    user: RwLock<Option<String>>,
    /// A single shared http client for LAN calls (uses connect timeouts per request).
    client: reqwest::Client,
    events: (crossbeam_channel::Sender<LinkEvent>, crossbeam_channel::Receiver<LinkEvent>),
    /// The app's own version, which the phone shows next to this computer's name.
    app_version: OnceLock<&'static str>,
    /// The runtime the servers and the calls run on, set once the link starts.
    runtime: OnceLock<tokio::runtime::Handle>,
    /// Wakes the window so a change that arrived draws at once.
    wake: OnceLock<Arc<dyn Fn() + Send + Sync>>,
}

fn random_hex(bytes: usize) -> String {
    let mut out = String::new();
    while out.len() < bytes * 2 {
        out.push_str(&uuid::Uuid::new_v4().simple().to_string());
    }
    out.truncate(bytes * 2);
    out
}

fn new_code() -> String {
    let raw = u32::from_str_radix(&random_hex(4), 16).unwrap_or(0);
    (raw % 900_000 + 100_000).to_string()
}

/// This computer's address on the Wi-Fi, for a network that hides devices from each other.
const VIRTUAL_IFACE_PREFIXES: &[&str] = &[
    "utun", "tun", "tap", "ppp", "wg", "docker", "veth", "br-", "vmnet", "vboxnet", "bridge", "awdl", "llw", "anpi", "zt", "tailscale",
    "virbr", "podman", "cni-", "flannel", "waydroid",
];

/// Real LAN IPv4 addresses on non-virtual interfaces, Tailscale's CGNAT left out
/// when a private LAN address exists.
pub fn lan_ipv4_addrs() -> Vec<std::net::Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else { return Vec::new() };
    let mut ranked: Vec<(u8, std::net::Ipv4Addr)> = ifaces
        .into_iter()
        .filter(|i| !i.is_loopback() && !VIRTUAL_IFACE_PREFIXES.iter().any(|v| i.name.starts_with(v)))
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(v4) => mdns::rank_ipv4(v4),
            _ => None,
        })
        .collect();
    ranked.sort();
    ranked.dedup();
    if ranked.iter().any(|(r, _)| *r <= 1) {
        ranked.retain(|(r, ip)| *r <= 2 && !mdns::is_cgnat_ipv4(*ip));
    }
    ranked.into_iter().map(|(_, ip)| ip).collect()
}

/// Linux's route table read for the default gateway: on a phone's hotspot that
/// address is the phone itself.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_net_route_gateway(route_table: &str) -> Option<std::net::Ipv4Addr> {
    let mut best: Option<(u8, std::net::Ipv4Addr)> = None;
    for line in route_table.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let (iface, dest, gw_hex, flags_hex) = (cols[0], cols[1], cols[2], cols[3]);
        if dest != "00000000" || VIRTUAL_IFACE_PREFIXES.iter().any(|v| iface.starts_with(v)) {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else { continue };
        // RTF_UP (0x1) | RTF_GATEWAY (0x2)
        if flags & 0x3 != 0x3 {
            continue;
        }
        let Ok(raw) = u32::from_str_radix(gw_hex, 16) else { continue };
        if raw == 0 {
            continue;
        }
        let ip = std::net::Ipv4Addr::from(raw.to_ne_bytes());
        if let Some((rank, ip)) = mdns::rank_ipv4(ip) {
            if rank <= 1 && best.is_none_or(|b| (rank, ip) < b) {
                best = Some((rank, ip));
            }
        }
    }
    best.map(|(_, ip)| ip)
}

/// The Wi-Fi or hotspot router's address, which on a hotspot is the phone.
pub fn gateway_address() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(table) = std::fs::read_to_string("/proc/net/route") {
            return parse_proc_net_route_gateway(&table).map(|ip| ip.to_string());
        }
    }
    None
}

pub fn local_address() -> Option<String> {
    lan_ipv4_addrs().into_iter().next().map(|ip| ip.to_string())
}

fn host_label(id: &str) -> String {
    format!("bitchord-{}", id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect::<String>())
}

/// Where a device loads this computer's covers from: each link signed for it,
/// since an image loader sends no headers of ours.
pub struct ArtLinks {
    base: String,
    device: String,
    key: String,
}

impl ArtLinks {
    fn link(&self, id: &str) -> String {
        let path = format!("/art/{}", id);
        let signed = auth::signed_query(&self.device, &self.key, &path, now_ms() + auth::LINK_GOOD_FOR_MS);
        format!("{}{}?{}", self.base, path, signed)
    }
}

/// A song as the phone hands it over, enough to show it and to find it on YouTube.
pub fn track_to_wire(track: &Track, art: Option<&ArtLinks>) -> Value {
    // the phone's picture of the song is the cover it can load, the smallest that isn't tiny
    let thumb = track
        .thumbs
        .iter()
        .filter(|t| t.width > 0 && t.height > 0)
        .max_by_key(|t| t.width.min(t.height))
        .or_else(|| track.thumbs.first())
        .map(|t| t.url.clone())
        .unwrap_or_default();
    let thumbnail = if thumb.starts_with(crate::local::COVER) {
        // a local song's cover is a file here, so the phone gets a signed link
        // to it; /art looks the song up by its id, so that's what the link
        // carries — the cover's own file name would only miss
        art.map(|a| Value::String(a.link(&track.id))).unwrap_or(Value::Null)
    } else if thumb.is_empty() {
        Value::Null
    } else {
        Value::String(thumb)
    };
    json!({
        "id": track.id,
        "title": track.title,
        "duration": track.duration.map(|d| d as i64).unwrap_or(-1),
        "thumbnailUrl": thumbnail,
        "explicit": track.explicit,
        "artists": track.artists.iter().map(|a| json!({ "id": a.id, "name": a.name })).collect::<Vec<_>>(),
        "album": track.album.as_ref().map(|a| json!({ "id": a.id, "title": a.name })),
    })
}

pub fn track_from_wire(value: &Value) -> Option<Track> {
    let id = value.get("id")?.as_str()?.to_string();
    if id.is_empty() {
        return None;
    }
    let text = |v: Option<&Value>| v.and_then(|v| v.as_str()).filter(|s| !s.is_empty() && *s != "null").map(str::to_string);
    let thumb = text(value.get("thumbnailUrl")).filter(|u| u.starts_with("http"));
    Some(Track {
        title: text(value.get("title")).unwrap_or_default(),
        artists: value
            .get("artists")
            .and_then(|a| a.as_array())
            .map(|list| {
                list.iter()
                    .map(|a| crate::model::Link { name: text(a.get("name")).unwrap_or_default(), id: text(a.get("id")) })
                    .collect()
            })
            .unwrap_or_default(),
        album: value.get("album").and_then(|a| Some(crate::model::Link { name: text(a.get("title"))?, id: text(a.get("id")) })),
        duration: value.get("duration").and_then(|d| d.as_i64()).filter(|d| *d > 0).map(|d| d as u32),
        thumbs: thumb.map(|url| vec![crate::model::Thumb { url, width: 0, height: 0 }]).unwrap_or_default(),
        explicit: value.get("explicit").and_then(|e| e.as_bool()).unwrap_or(false),
        id,
        ..Track::default()
    })
}

impl LinkHub {
    pub fn new(data_dir: &std::path::Path) -> Arc<Self> {
        let path = data_dir.join("Link.json");
        let mut store: LinkStore = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if store.device_id.is_empty() {
            store.device_id = uuid::Uuid::new_v4().to_string();
            if let Ok(json) = serde_json::to_string_pretty(&store) {
                let _ = std::fs::write(&path, json);
            }
        }
        if store.device_name.trim().is_empty() {
            store.device_name = default_device_name();
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .read_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(4)
            .no_proxy()
            .build()
            .unwrap_or_default();
        Arc::new(Self {
            me: store.device_id.clone(),
            path,
            store: RwLock::new(store),
            saving: Mutex::new(()),
            live: RwLock::new(HashMap::new()),
            server: Mutex::new(None),
            pairing: Mutex::new(None),
            pairing_gen: AtomicI64::new(0),
            mdns: Mdns::new(),
            mirror: RwLock::new((PlayerMirror::default(), 0)),
            window_open: AtomicBool::new(false),
            remote: RwLock::new(None),
            watchers: std::sync::atomic::AtomicI32::new(0),
            sync_status: RwLock::new(HashMap::new()),
            syncing: Mutex::new(HashSet::new()),
            returned: Mutex::new(HashSet::new()),
            revision: AtomicI64::new(now_ms()),
            controller: RwLock::new(None),
            followed: Mutex::new(None),
            settings_quiet_until: Mutex::new(HashMap::new()),
            steer_gen: AtomicI64::new(0),
            offers: AtomicU64::new(0),
            verifier: Mutex::new(auth::Verifier::default()),
            skews: Mutex::new(HashMap::new()),
            strikes: Mutex::new(HashMap::new()),
            settings: RwLock::new(follow::FollowSettings::default()),
            library: RwLock::new(Vec::new()),
            pushed: RwLock::new(HashMap::new()),
            synced_rev: RwLock::new(HashMap::new()),
            gateway_peer: RwLock::new(None),
            inbound: Mutex::new(HashMap::new()),
            started_at: now_ms(),
            unreachable_said: std::sync::atomic::AtomicBool::new(false),
            user: RwLock::new(None),
            client,
            events: crossbeam_channel::unbounded(),
            app_version: OnceLock::new(),
            runtime: OnceLock::new(),
            wake: OnceLock::new(),
        })
    }

    pub fn id(&self) -> &str {
        &self.me
    }

    /// The events the link produced, drained by the app once a frame.
    pub fn take_events(&self) -> Vec<LinkEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.events.1.try_recv() {
            out.push(event);
        }
        out
    }

    fn emit(&self, event: LinkEvent) {
        let _ = self.events.0.send(event);
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    fn changed(&self) {
        self.emit(LinkEvent::Changed);
    }

    /// A line for the app's log, as Mochy's link writes them.
    fn note(&self, line: impl Into<String>) {
        log::info!("[link] {}", line.into());
    }

    /// Brings the link up: the server, the Wi-Fi watch, the hello loop and the
    /// remote's poll. Call once at launch.
    pub fn start(self: &Arc<Self>, app_version: &'static str, wake: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.app_version.set(app_version);
        let _ = self.wake.set(wake);
        let hub = self.clone();
        std::thread::Builder::new()
            .name("mochy-link".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build() else {
                    log::warn!("[link] couldn't start the link runtime");
                    return;
                };
                let _ = hub.runtime.set(runtime.handle().clone());
                let watcher = hub.clone();
                hub.mdns.watch(PAIR_SERVICE, move || watcher.changed());
                let watcher = hub.clone();
                hub.mdns.watch(PHONE_SERVICE, move || watcher.changed());
                runtime.block_on(async move {
                    hub.ensure_server().await;
                    hub.refresh_advert();
                    let beat = hub.clone();
                    tokio::spawn(async move {
                        // A first look soon after launch, then on a steady beat.
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        loop {
                            beat.heartbeat().await;
                            tokio::time::sleep(HEARTBEAT).await;
                        }
                    });
                    let poll = hub.clone();
                    tokio::spawn(async move {
                        loop {
                            let fast = poll.watchers.load(Ordering::Relaxed) > 0;
                            let steering = poll.remote.read().unwrap().is_some();
                            if steering {
                                poll.poll_remote().await;
                            }
                            tokio::time::sleep(Duration::from_millis(if fast { 1000 } else { 5000 })).await;
                        }
                    });
                });
                // The runtime lives as long as the thread does: the servers, held by
                // the hub, keep serving until the app goes away.
                std::mem::forget(runtime);
            })
            .ok();
    }

    pub fn window_shown(&self) {
        self.window_open.store(true, Ordering::Relaxed);
    }

    fn save(&self) -> std::io::Result<()> {
        // From the snapshot to the rename under one lock: the temporary file
        // is shared, so a second save writing it under the first's feet could
        // leave the renamed store half of either, and an older snapshot naming
        // itself in later would quietly replace a newer one.
        let _saving = self.saving.lock().map_err(|_| std::io::Error::other("the link's save is wedged"))?;
        let json = serde_json::to_string_pretty(&*self.store.read().unwrap()).map_err(std::io::Error::other)?;
        // By way of a file beside the store: an interrupted write leaves the
        // last good one standing instead of half a file that loads as defaults.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)
    }

    /// The store written out where nothing rides on hearing about a failure;
    /// it only says so in the log, since nothing here can be done.
    fn save_quietly(&self) {
        if let Err(e) = self.save() {
            log::warn!("[link] couldn't write {}: {e}", self.path.display());
        }
    }

    /// The store written out where the change is confirmed to the user: a
    /// failure is said on the screen as well, since what only lives in memory
    /// is lost with the run. False when it didn't go.
    fn saved_or_say(&self) -> bool {
        match self.save() {
            Ok(()) => true,
            Err(e) => {
                log::warn!("[link] couldn't write {}: {e}", self.path.display());
                self.emit(LinkEvent::Toast { message: "This computer couldn't save the link's settings — the change won't outlast this run.".into() });
                false
            }
        }
    }

    fn port(&self) -> u16 {
        self.server.lock().unwrap().as_ref().map(|s| s.port).unwrap_or(0)
    }

    async fn ensure_server(self: &Arc<Self>) -> u16 {
        if let Some(port) = self.server.lock().unwrap().as_ref().map(|s| s.port) {
            return port;
        }
        let hub = self.clone();
        let handler: http::Handler = Arc::new(move |req| {
            let hub = hub.clone();
            Box::pin(async move { hub.route(req).await })
        });
        match http::Server::start(LINK_PORT, handler).await {
            Ok(server) => {
                let port = server.port;
                if port != LINK_PORT {
                    self.note(format!("port {LINK_PORT} was unavailable, link server on {port} instead"));
                } else {
                    self.note(format!("link server listening on 0.0.0.0:{port}, lan address {:?}", local_address()));
                }
                let mut slot = self.server.lock().unwrap();
                // Another start may have won the port while this one was binding.
                if let Some(there) = slot.as_ref() {
                    return there.port;
                }
                *slot = Some(server);
                port
            }
            Err(e) => {
                self.note(format!("couldn't start the link server: {e}"));
                0
            }
        }
    }

    /// The Wi-Fi advert is up while any device is paired, the same as the phone keeps its own.
    fn refresh_advert(&self) {
        let any = !self.store.read().unwrap().devices.is_empty();
        let port = self.port();
        if any && port > 0 {
            let name = self.name();
            let addrs = lan_ipv4_addrs();
            self.mdns.advertise(
                PHONE_SERVICE,
                &format!("Bitchord {}", name),
                &host_label(&self.me),
                port,
                &addrs,
                &[(mdns::ATTR_ID, &self.me), (mdns::ATTR_NAME, &name), (mdns::ATTR_KIND, KIND)],
            );
        } else {
            self.mdns.withdraw(PHONE_SERVICE);
        }
    }

    // state for the window

    pub fn name(&self) -> String {
        let custom = self.store.read().unwrap().device_name.clone();
        let trimmed = custom.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned()).unwrap_or_else(default_device_name)
    }

    pub fn state(&self) -> LinkStateView {
        let now = now_ms();
        let store = self.store.read().unwrap();
        let live = self.live.read().unwrap();
        let sync = self.sync_status.read().unwrap();
        let devices = store
            .devices
            .iter()
            .map(|d| {
                let l = live.get(&d.id).filter(|l| now - l.seen_at < LIVE_FOR_MS);
                DeviceView {
                    id: d.id.clone(),
                    name: d.name.clone(),
                    kind: d.kind.clone(),
                    paired_at: d.paired_at,
                    last_seen_at: d.last_seen_at,
                    last_sync_at: d.last_sync_at,
                    host: l.map(|l| l.host.clone()).or_else(|| d.host.clone()),
                    live: l.is_some(),
                    remote_control: d.remote_control,
                    auto_control: d.auto_control,
                    stream_local: d.stream_local,
                    mirror_library: d.mirror_library,
                    file_count: store.files.get(&d.id).map(|f| f.len()).unwrap_or(0),
                    sync: sync.get(&d.id).cloned(),
                    they_mirror: l.and_then(|l| l.mirror),
                    they_stream: l.and_then(|l| l.stream),
                }
            })
            .collect();
        let paired: HashSet<&str> = store.devices.iter().map(|d| d.id.as_str()).collect();
        let nearby = self
            .mdns
            .peers(PAIR_SERVICE)
            .into_iter()
            .filter(|p| p.id != self.me && !paired.contains(p.id.as_str()))
            .collect();
        let mut nearby: Vec<Peer> = nearby;
        if let Some(gw) = self.gateway_peer.read().unwrap().clone() {
            if !gw.id.is_empty() && gw.id != self.me && !paired.contains(gw.id.as_str()) && !nearby.iter().any(|p| p.id == gw.id) {
                nearby.push(gw);
            }
        }
        let pairing = self.pairing.lock().unwrap().as_ref().map(|p| (p.code.clone(), p.port));
        // Read out of the store guard state() already holds: taking the read lock
        // again is a second one, and a writer queued in between (an inbound
        // device's seen) can wedge the two against each other.
        let custom = store.device_name.trim();
        let name = (!custom.is_empty()).then(|| custom.to_owned()).unwrap_or_else(default_device_name);
        let pairing_name = name.clone();
        let controller = self
            .controller
            .read()
            .unwrap()
            .as_ref()
            .filter(|(_, at)| now - at < CONTROLLER_QUIET_MS)
            .map(|(n, _)| n.clone());
        LinkStateView {
            id: self.me.clone(),
            name,
            kind: KIND.into(),
            port: self.port(),
            address: local_address(),
            gateway: gateway_address(),
            devices,
            nearby,
            pairing: pairing.map(|(code, port)| PairingView { code, name: pairing_name, address: local_address(), port }),
            remote: self.remote.read().unwrap().clone(),
            controller,
            shared_files: crate::local::tracks().len(),
        }
    }

    // the player mirror

    /// The player's say of what's on, called whenever it changes.
    pub fn update_player(&self, mirror: PlayerMirror) {
        self.window_shown();
        *self.mirror.write().unwrap() = (mirror, now_ms());
    }

    /// The settings that follow onto whatever this computer steers, as the
    /// app's changes arrive: a whole snapshot from a frame that hasn't seen a
    /// phone's patch yet would write the old value of a key back over it, so
    /// only what moved since the last push goes. Keys this app doesn't have
    /// are let go, the same way a phone's extras are.
    pub fn update_settings_changed(&self, changed: &Map<String, Value>) {
        let mut settings = self.settings.write().unwrap();
        follow::apply(&mut settings, changed);
    }

    /// Who is signed in here (the phone shows it beside this computer's name); none
    /// signed out, pushed whenever it changes.
    pub fn update_user(&self, name: Option<String>) {
        *self.user.write().unwrap() = name;
    }

    /// The liked library, pushed whenever it changes; phones that mirror take it
    /// at each sync.
    pub fn update_library(&self, liked: Vec<Track>) {
        *self.library.write().unwrap() = liked;
    }

    async fn now_json(&self, art: Option<&ArtLinks>) -> Value {
        let (mirror, read_at) = self.mirror.read().unwrap().clone();
        let moved = if mirror.playing { (now_ms() - read_at) as f64 / 1000.0 } else { 0.0 };
        let position = if mirror.duration > 0.0 { (mirror.position + moved).min(mirror.duration) } else { mirror.position + moved };
        let up_next: Vec<Value> = mirror
            .up_next
            .iter()
            .take(25)
            .enumerate()
            .map(|(i, s)| json!({ "index": mirror.index + 1 + i, "song": track_to_wire(s, art) }))
            .collect();
        let mut out = json!({
            "playing": mirror.playing,
            "position": (position.max(0.0) * 1000.0) as i64,
            "duration": (mirror.duration.max(0.0) * 1000.0) as i64,
            "index": mirror.index,
            "upNext": up_next,
            "liked": mirror.liked,
            "shuffle": mirror.shuffle,
            "repeat": mirror.repeat,
            "volume": mirror.volume,
            "style": "FLAGSHIP",
            "styles": [],
        });
        if let Some(track) = &mirror.song {
            out["song"] = track_to_wire(track, art);
        }
        out
    }

    // the server

    /// The paired device that signed this call, none when the signature doesn't
    /// check out against any key.
    fn device_for(&self, req: &Request) -> Result<PairedDevice, auth::Refusal> {
        let store = self.store.read().unwrap();
        let key_of = |id: &str| store.devices.iter().find(|d| d.id == id).map(|d| d.key.clone());
        let id = self.verifier.lock().map_err(|_| auth::Refusal::Signature)?.verify(req, key_of)?;
        store.devices.iter().find(|d| d.id == id).cloned().ok_or(auth::Refusal::Unknown)
    }

    /// A call to a paired device signed with the key both sides worked out at
    /// pairing, on its clock; a post when there's a body. A call that can't be
    /// signed — the system wouldn't give random bytes — doesn't get one built,
    /// the error says why and the send never happens.
    fn signed(&self, client: &reqwest::Client, url: String, (id, key): (&str, &str), body: Option<&Value>) -> Result<reqwest::RequestBuilder, String> {
        let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        let method = if bytes.is_some() { "POST" } else { "GET" };
        let skew = self.skews.lock().ok().and_then(|s| s.get(id).copied()).unwrap_or(0);
        let header = auth::header(&self.me, key, method, &url, bytes.as_deref().unwrap_or_default(), skew)
            .map_err(|_| SIGNING_FAILED.to_string())?;
        let request = match bytes {
            Some(b) => client.post(url).header("Content-Type", "application/json; charset=utf-8").body(b),
            None => client.get(url),
        };
        Ok(request.header(auth::HEADER, header))
    }

    async fn route(self: Arc<Self>, req: Request) -> Response {
        // A device still on the old protocol sends its key in a header, and it's
        // told to update since unpairing made it forget this computer.
        if req.header(auth::OLD_KEY_HEADER).is_some() {
            return Response::status(426, "update mochy on that device");
        }
        let device = match self.device_for(&req) {
            Ok(device) => device,
            Err(refusal) => {
                let mut answer = Response::status(401, "not paired");
                answer.headers.push((auth::REFUSED_BY.into(), self.me.clone()));
                answer.headers.push((auth::REFUSED_FOR.into(), refusal.word().into()));
                answer.headers.push((auth::REFUSED_AT.into(), now_ms().to_string()));
                return answer;
            }
        };
        self.seen(&device.id);
        let path = req.path.clone();
        match path.as_str() {
            "/hello" => self.on_hello(&req, &device).await,
            "/library" | "/avatar" => Response::status(404, "not here"),
            "/library.json" => {
                if !device.mirror_library {
                    return Response::status(403, "library sharing is off");
                }
                Response::json(&self.library_json())
            }
            "/files" => {
                if !device.stream_local || !self.store.read().unwrap().share_local_files {
                    return Response::json(&json!([]));
                }
                let list: Vec<Value> = crate::local::tracks().iter().map(file_wire).collect();
                Response::json(&Value::Array(list))
            }
            p if p.starts_with("/file/") => {
                if !device.stream_local || !self.store.read().unwrap().share_local_files {
                    return Response::status(403, "streaming is off");
                }
                let id = &p["/file/".len()..];
                match crate::local::path(id).filter(|p| p.is_file()) {
                    Some(path) => {
                        let total = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                        let mime = mime_of(&path);
                        Response::ranged_file(req.header("range"), path, total, &mime)
                    }
                    None => Response::status(404, "no such file"),
                }
            }
            p if p.starts_with("/art/") => match crate::local::cover_bytes(&p["/art/".len()..]) {
                Some((bytes, mime)) => Response::bytes(bytes, mime).with_header("Cache-Control", "max-age=86400"),
                None => Response::status(404, ""),
            },
            "/changes" if req.method == "POST" => {
                // A device with mirroring off is told so, not left to answer yes:
                // the other side would count its likes as taken when they were
                // turned away, and never send them again.
                if !device.mirror_library {
                    return Response::status(403, "library sharing is off");
                }
                self.apply_incoming(&req.json()).await;
                Response::ok()
            }
            "/unlink" if req.method == "POST" => {
                self.forget(&device.id);
                Response::ok()
            }
            _ => self.controlled(&req, &device).await,
        }
    }

    /// A phone says where its own link server is, and this computer answers with
    /// what it is and what it allows.
    async fn on_hello(self: &Arc<Self>, req: &Request, device: &PairedDevice) -> Response {
        let port = req.query.get("port").or_else(|| req.query.get("tvPort")).and_then(|p| p.parse::<u16>().ok()).filter(|p| *p > 0);
        if let Some(port) = port {
            self.mark_live(&device.id, &req.remote_host(), port, None);
        }
        Response::json(&json!({
            "id": self.me,
            "name": self.name(),
            "kind": KIND,
            "user": self.user.read().unwrap().clone(),
            "protocol": PROTOCOL,
            "appVersion": self.app_version.get().copied().unwrap_or_default(),
            "rev": self.revision.load(Ordering::Relaxed),
            "mirror": device.mirror_library,
            "stream": device.stream_local && self.store.read().unwrap().share_local_files,
            "port": self.port(),
        }))
    }

    /// What a paired device may ask of the player here: what's on, play this,
    /// line that up, skip, and the settings it may change.
    async fn controlled(self: Arc<Self>, req: &Request, device: &PairedDevice) -> Response {
        if device.kind == "tv" {
            return Response::status(404, "");
        }
        if !device.remote_control {
            return Response::status(403, "remote control is off on this computer");
        }
        if !self.window_open.load(Ordering::Relaxed) {
            return Response::status(409, "bitchord isn't open on this computer");
        }
        self.note_controller(&device.name);
        let body = req.json();
        let art = self.art_links(device);
        match req.path.as_str() {
            "/now" => Response::json(&self.now_json(art.as_ref()).await),
            "/play" => {
                let placed = self.songs_for_placed(device, body.get("songs"));
                if placed.is_empty() {
                    return Response::status(400, "no songs");
                }
                let wanted = body.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let wire_len = body.get("songs").and_then(|v| v.as_array()).map_or(0, |a| a.len());
                // The index is a place in the wire's list, not in the songs that
                // made it past the phone-files filter: the row the phone picked
                // plays, not the one a dropped file slid onto it. Its own row
                // being dropped is a no, not a neighbour's song.
                let index = if wanted < wire_len {
                    let Some(index) = placed.iter().position(|(place, _)| *place == wanted) else {
                        return Response::status(400, "that song can't play here");
                    };
                    index
                } else {
                    placed.len() - 1
                };
                let songs: Vec<Track> = placed.into_iter().map(|(_, song)| song).collect();
                // A place in a song that can't be one — a finite but absurd
                // number — is turned away here, before the command is queued,
                // so the phone never hears a yes for a play that was dropped.
                let at = body.get("position").and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0) / 1000.0;
                let Ok(position) = Duration::try_from_secs_f64(at) else {
                    return Response::status(400, "that position can't be a place in a song");
                };
                self.emit(LinkEvent::Command(LinkCommand::Play {
                    songs,
                    index,
                    position: position.as_secs_f64(),
                    from: device.name.clone(),
                }));
                Response::ok()
            }
            "/next" | "/queue" => {
                let songs = self.songs_for(device, body.get("songs"));
                let from = device.name.clone();
                self.emit(LinkEvent::Command(if req.path == "/next" { LinkCommand::Next { songs, from } } else { LinkCommand::Queue { songs, from } }));
                Response::ok()
            }
            "/jump" | "/remove" => {
                self.emit(LinkEvent::Command(if req.path == "/jump" {
                    LinkCommand::Jump { index: body.get("index").and_then(|v| v.as_i64()) }
                } else {
                    LinkCommand::Remove { index: body.get("index").and_then(|v| v.as_i64()) }
                }));
                Response::ok()
            }
            "/control" => {
                let action = body.get("action").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                if action == "sync" {
                    let hub = self.clone();
                    let id = device.id.clone();
                    let runtime = self.runtime.get().cloned();
                    if let Some(runtime) = runtime {
                        runtime.spawn(async move {
                            let _ = hub.sync(&id).await;
                        });
                    }
                } else {
                    let position = body.get("position").and_then(|v| v.as_f64()).map(|ms| ms / 1000.0);
                    self.emit(LinkEvent::Command(LinkCommand::Control { action, position, value: body.get("value").cloned() }));
                }
                Response::ok()
            }
            "/style" => Response::ok(),
            "/settings" => {
                // A controller's settings land here as a whole set, one key at a time from an older phone.
                if req.method == "POST" {
                    // Patches are applied to the settings the hub keeps, in arrival
                    // order, and the merged set is what stays: two patches in
                    // before the UI's next tick must not have the second one carry
                    // an older copy of the key the first one just set. What goes
                    // out is only what this patch moved — a whole snapshot would
                    // carry the hub's older say of a key the desktop is still
                    // editing, and applying it would write that older say back
                    // over the newer local one.
                    let (took, moved) = {
                        let mut settings = self.settings.write().unwrap();
                        let before = follow::values(&settings);
                        let took = match body.get("values").and_then(|v| v.as_object()) {
                            Some(values) => follow::apply(&mut settings, values),
                            None => {
                                let key = body.get("key").and_then(|v| v.as_str()).unwrap_or_default();
                                follow::apply_one(&mut settings, key, body.get("value").unwrap_or(&Value::Null))
                            }
                        };
                        (took, follow::changed(&follow::values(&settings), &before))
                    };
                    // A whole-set patch with nothing this app takes is fine;
                    // one key nothing knows is refused, as before.
                    if !took && body.get("values").and_then(|v| v.as_object()).is_none() {
                        return Response::status(400, "unknown setting");
                    }
                    if !moved.is_empty() {
                        self.emit(LinkEvent::Settings(moved));
                    }
                }
                Response::json(&json!({ "settings": self.settings.read().unwrap().list() }))
            }
            _ => Response::status(404, ""),
        }
    }

    fn art_links(&self, device: &PairedDevice) -> Option<ArtLinks> {
        let address = local_address()?;
        let port = self.port();
        Some(ArtLinks { base: base_url(&address, port), device: device.id.clone(), key: device.key.clone() })
    }

    /// Songs sent over the wire. The ones that only live as files on the phone
    /// are left out — they can't play here — while a phone file that is a
    /// YouTube song keeps playing from YouTube.
    fn songs_for(&self, device: &PairedDevice, list: Option<&Value>) -> Vec<Track> {
        self.songs_for_placed(device, list).into_iter().map(|(_, song)| song).collect()
    }

    /// [`Self::songs_for`], each kept song with the place it held in the wire's
    /// list: the places let a caller tell which song an index names after the
    /// ones that can't play here were dropped, instead of the row after them.
    /// The explicit songs this computer hides are dropped the same way, so the
    /// row a phone picked — when that one is hidden — is a refusal in `/play`,
    /// not its clean neighbour.
    fn songs_for_placed(&self, device: &PairedDevice, list: Option<&Value>) -> Vec<(usize, Track)> {
        let files: HashSet<String> = self
            .store
            .read()
            .unwrap()
            .files
            .get(&device.id)
            .map(|f| f.iter().map(|f| f.song.id.clone()).collect())
            .unwrap_or_default();
        let hide_explicit = self.settings.read().unwrap().hide_explicit;
        list.and_then(|l| l.as_array())
            .map(|a| {
                a.iter()
                    .enumerate()
                    .filter_map(|(place, s)| Some((place, track_from_wire(s)?)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, s)| !((hide_explicit && s.explicit) || s.id.starts_with("LOCAL_") || (files.contains(&s.id) && s.id.len() != 11)))
            .collect()
    }

    fn note_controller(&self, name: &str) {
        let now = now_ms();
        let fresh = {
            let mut slot = self.controller.write().unwrap();
            let fresh = slot.as_ref().map(|(n, at)| n != name || now - at > 5_000).unwrap_or(true);
            *slot = Some((name.to_string(), now));
            fresh
        };
        if fresh {
            self.changed();
        }
    }

    /// This computer's liked library as a phone takes it: songs it can show,
    /// which of them are liked, and nothing else (its playlists are YouTube's own).
    fn library_json(&self) -> Value {
        let library = self.library.read().unwrap();
        json!({
            "songs": library.iter().map(|t| track_to_wire(t, None)).collect::<Vec<_>>(),
            "liked": library.iter().map(|t| json!({ "id": t.id, "at": 0 })).collect::<Vec<_>>(),
            "playlists": [],
            "events": [],
        })
    }

    /// A phone's sync lands here: its rows upsert songs, and its likes and
    /// unlikes go to the app to land in this computer's liked library.
    async fn apply_incoming(&self, body: &Value) {
        let rows: Vec<(String, Option<String>)> = body
            .get("rows")
            .and_then(|r| r.get("song"))
            .and_then(|s| s.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|r| Some((r.get("id")?.as_str()?.to_string(), r.get("title").and_then(|t| t.as_str()).map(str::to_string))))
                    .collect()
            })
            .unwrap_or_default();
        let ids = |key: &str| -> Vec<String> {
            body.get(key)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default()
        };
        let known: HashMap<String, Option<String>> = rows.into_iter().collect();
        let mut liked: Vec<Track> = ids("liked")
            .into_iter()
            .map(|id| Track {
                title: known.get(&id).cloned().flatten().unwrap_or_else(|| id.clone()),
                id,
                ..Track::default()
            })
            .collect();
        liked.sort_by(|a, b| a.id.cmp(&b.id));
        let unliked = ids("unliked");
        if liked.is_empty() && unliked.is_empty() {
            return;
        }
        self.revision.fetch_add(1, Ordering::Relaxed);
        self.emit(LinkEvent::Likes { liked, unliked });
    }

    // devices

    fn seen(&self, id: &str) {
        let now = now_ms();
        if let Ok(mut inbound) = self.inbound.lock() {
            inbound.insert(id.to_string(), now);
        }
        let write = {
            let mut store = self.store.write().unwrap();
            store.devices.iter_mut().find(|d| d.id == id).map(|d| {
                // Written at most once a minute; a phone calls every few seconds while it's steering.
                if now - d.last_seen_at < 60_000 {
                    return false;
                }
                d.last_seen_at = now;
                true
            }) == Some(true)
        };
        if write {
            self.save_quietly();
        }
    }

    fn mark_live(self: &Arc<Self>, id: &str, host: &str, port: u16, hello: Option<&Value>) {
        let key = match self.store.read().unwrap().devices.iter().find(|d| d.id == id) {
            Some(d) => d.key.clone(),
            None => return,
        };
        let was_around = self.live.read().unwrap().get(id).is_some_and(|l| now_ms() - l.seen_at < LIVE_FOR_MS);
        let previous = self.live.read().unwrap().get(id).cloned();
        let live = LiveDevice {
            id: id.to_string(),
            host: host.to_string(),
            port,
            key,
            seen_at: now_ms(),
            mirror: hello.and_then(|h| h.get("mirror")).and_then(|v| v.as_bool()).or(previous.as_ref().and_then(|p| p.mirror)),
            stream: hello.and_then(|h| h.get("stream")).and_then(|v| v.as_bool()).or(previous.as_ref().and_then(|p| p.stream)),
            rev: hello.and_then(|h| h.get("rev")).and_then(|v| v.as_i64()).or(previous.as_ref().and_then(|p| p.rev)),
            user: hello
                .and_then(|h| h.get("user").or_else(|| h.get("userName")))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| previous.as_ref().and_then(|p| p.user.clone())),
            avatar: hello
                .and_then(|h| h.get("avatar"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| previous.and_then(|p| p.avatar)),
        };
        self.live.write().unwrap().insert(id.to_string(), live);
        let moved = {
            let mut store = self.store.write().unwrap();
            store.devices.iter_mut().find(|d| d.id == id).map(|d| {
                if d.host.as_deref() != Some(host) || d.port != port {
                    d.host = Some(host.to_string());
                    d.port = port;
                    true
                } else {
                    false
                }
            }) == Some(true)
        };
        if moved {
            self.save_quietly();
        }
        if !was_around {
            // Every time the device comes back, its library and this one's catch up at the next heartbeat.
            self.returned.lock().unwrap().insert(id.to_string());
            self.note(format!("{id} came around at {host}:{port}"));
            self.changed();
            self.on_arrival(id);
        }
    }

    /// A device that just turned up is taken over when it asked for that and nothing else is steered.
    fn on_arrival(self: &Arc<Self>, id: &str) {
        if self.remote.read().unwrap().is_some() {
            return;
        }
        let device = self.store.read().unwrap().devices.iter().find(|d| d.id == id).cloned();
        if let Some(d) = device.filter(|d| d.auto_control && d.remote_control) {
            let runtime = self.runtime.get().cloned();
            let hub = self.clone();
            let id = d.id.clone();
            if let Some(runtime) = runtime {
                runtime.spawn(async move {
                    let _ = hub.remote_start(&id).await;
                });
            }
            self.emit(LinkEvent::Toast { message: format!("Controlling {}", d.name) });
        }
    }

    pub fn live_device(&self, id: &str) -> Option<LiveDevice> {
        self.live.read().unwrap().get(id).filter(|l| now_ms() - l.seen_at < LIVE_FOR_MS).cloned()
    }

    /// A permission or the name changed for one device.
    pub fn update_device(&self, id: &str, patch: Value) -> bool {
        let steering_lost = {
            let mut store = self.store.write().unwrap();
            let Some(d) = store.devices.iter_mut().find(|d| d.id == id) else { return false };
            if let Some(v) = patch.get("remoteControl").and_then(|v| v.as_bool()) {
                d.remote_control = v;
                if !v {
                    d.auto_control = false;
                }
            }
            if let Some(v) = patch.get("autoControl").and_then(|v| v.as_bool()) {
                d.auto_control = v && d.remote_control;
            }
            if let Some(v) = patch.get("streamLocal").and_then(|v| v.as_bool()) {
                d.stream_local = v;
            }
            if let Some(v) = patch.get("mirrorLibrary").and_then(|v| v.as_bool()) {
                d.mirror_library = v;
            }
            if let Some(v) = patch.get("name").and_then(|v| v.as_str()).filter(|v| !v.trim().is_empty()) {
                d.name = v.trim().to_string();
            }
            !d.remote_control
        };
        self.saved_or_say();
        if steering_lost && self.remote.read().unwrap().as_ref().is_some_and(|r| r.id == id) {
            self.remote_stop();
        }
        self.changed();
        true
    }

    /// This computer's own name and whether it shares its song files, from the devices page.
    /// Returns false when the store couldn't be written out, so the page can say the
    /// change only lives until the app closes.
    pub fn update_self(&self, name: Option<String>, share_local_files: Option<bool>) -> bool {
        {
            let mut store = self.store.write().unwrap();
            if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
                store.device_name = name.trim().to_string();
            }
            if let Some(share) = share_local_files {
                store.share_local_files = share;
            }
        }
        let saved = self.saved_or_say();
        self.refresh_advert();
        self.changed();
        saved
    }

    /// A phone hears about it straight away, and this side forgets the device either way.
    pub fn unlink(self: &Arc<Self>, id: &str) {
        let live = self.live_device(id);
        let runtime = self.runtime.get().cloned();
        if let (Some(live), Some(runtime)) = (live, runtime) {
            let hub = self.clone();
            let url = format!("{}/unlink", live.base());
            runtime.spawn(async move {
                // An unlink that can't be signed isn't sent: this side forgets
                // the device either way, which is what the call asked for.
                if let Ok(call) = hub.signed(&hub.client, url, (&live.id, &live.key), Some(&json!({}))) {
                    let _ = call.send().await;
                }
            });
        }
        self.forget(id);
    }

    fn forget(&self, id: &str) {
        self.live.write().unwrap().remove(id);
        {
            let mut store = self.store.write().unwrap();
            store.devices.retain(|d| d.id != id);
            store.files.remove(id);
        }
        // Said on the screen when it doesn't go: the removal is in memory
        // either way — the phone has already forgotten this computer — and the
        // next write that lands takes it out for good, but one that hasn't
        // landed yet is lost with the run and the page shouldn't read as
        // confirming it.
        self.saved_or_say();
        if self.remote.read().unwrap().as_ref().is_some_and(|r| r.id == id) {
            self.remote_stop();
        }
        self.refresh_advert();
        self.changed();
    }

    // pairing

    /// While the pairing screen is open, this computer waits on the Wi-Fi for
    /// someone who types the code it shows. The door opens on the link's own
    /// thread; the page reads the code out of the state as soon as it's up.
    pub fn open_pairing(self: &Arc<Self>) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        // The opening is named by this number: closing the page moves the number on,
        // and the door this opening is still binding can be told it came too late.
        let session = self.pairing_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let hub = self.clone();
        runtime.spawn(async move {
            hub.open_pairing_inner(session).await;
        });
    }

    async fn open_pairing_inner(self: &Arc<Self>, session: i64) {
        // A still-current opening, none once the page closed on it.
        let open = |hub: &Self| hub.pairing_gen.load(Ordering::Relaxed) == session;
        if open(self) && self.pairing.lock().unwrap().is_none() {
            let hub = self.clone();
            let handler: http::Handler = Arc::new(move |req| {
                let hub = hub.clone();
                Box::pin(async move { hub.door(req).await })
            });
            // A busy pairing port falls to any port, since the phone finds it by the address it was told.
            if let Ok(server) = http::Server::start(PAIR_PORT, handler).await {
                // The page can close while the door binds. Installation and the
                // check for it are one step under the lock close_pairing clears
                // the slot with: a close that already moved the generation past
                // this session finds it here and the listener never comes up,
                // and a close that comes after takes the listener down with it.
                let mut slot = self.pairing.lock().unwrap();
                if !open(self) || slot.is_some() {
                    return;
                }
                let port = server.port;
                let name = self.name();
                let addrs = lan_ipv4_addrs();
                self.mdns.advertise(
                    PAIR_SERVICE,
                    &format!("Bitchord {}", name),
                    &format!("{}-pair", host_label(&self.me)),
                    port,
                    &addrs,
                    &[(mdns::ATTR_ID, &self.me), (mdns::ATTR_NAME, &name), (mdns::ATTR_KIND, KIND)],
                );
                *slot = Some(Pairing { code: new_code(), wrong: 0, port, _server: server });
                // On an Android hotspot mDNS often stays quiet on the AP side, so the
                // gateway is asked directly for a peer until pairing closes.
                let hub = self.clone();
                tokio::spawn(async move {
                    // Only while this opening is the current one: a close in between
                    // ends the probe rather than letting it speak for a shut page.
                    while hub.pairing_gen.load(Ordering::Relaxed) == session && hub.pairing.lock().unwrap().is_some() {
                        let found = match gateway_address() {
                            Some(gw) => hub.peer_at(&format!("{gw}:{}", PAIR_PORT)).await.ok().filter(|p| !p.id.is_empty() && p.id != hub.me),
                            None => None,
                        };
                        let changed = {
                            let mut cur = hub.gateway_peer.write().unwrap();
                            // The session is checked under the lock that clears the
                            // peer on close, so a probe that outlived its page
                            // can't put one back into the emptied slot.
                            let still_open = hub.pairing_gen.load(Ordering::Relaxed) == session;
                            let diff = still_open && cur.as_ref().map(|p| (&p.id, &p.host, p.port)) != found.as_ref().map(|p| (&p.id, &p.host, p.port));
                            if diff {
                                *cur = found;
                            }
                            diff
                        };
                        if changed {
                            hub.changed();
                        }
                        tokio::time::sleep(Duration::from_millis(2200)).await;
                    }
                });
            }
        }
        let _ = self.ensure_server().await;
        self.changed();
    }

    pub fn close_pairing(&self) {
        // Any opening still in flight is named by the number this moves past, so
        // a door that hasn't bound yet never comes up behind the closed page.
        self.pairing_gen.fetch_add(1, Ordering::Relaxed);
        let had = self.pairing.lock().unwrap().take().is_some();
        *self.gateway_peer.write().unwrap() = None;
        self.mdns.withdraw(PAIR_SERVICE);
        if had {
            self.changed();
        }
    }

    async fn door(self: Arc<Self>, req: Request) -> Response {
        match (req.method.as_str(), req.path.as_str()) {
            (_, "/pair/hello") => Response::json(&json!({
                "id": self.me, "name": self.name(), "kind": KIND, "protocol": PROTOCOL,
            })),
            ("POST", "/pair") => self.on_pair(&req).await,
            _ => Response::status(404, ""),
        }
    }

    async fn on_pair(self: &Arc<Self>, req: &Request) -> Response {
        let body = req.json();
        let given = body.get("code").and_then(|v| v.as_str()).unwrap_or_default().trim().to_string();
        let code = {
            let mut slot = self.pairing.lock().unwrap();
            let Some(pairing) = slot.as_mut() else { return Response::status(409, "not pairing") };
            if !http::equal_secret(&given, &pairing.code) {
                // Guessing is cut short: a few wrong codes and the screen shows a new one.
                pairing.wrong += 1;
                if pairing.wrong >= MAX_WRONG_TRIES {
                    pairing.code = new_code();
                    pairing.wrong = 0;
                    drop(slot);
                    self.changed();
                }
                return Response::status(403, "wrong code");
            }
            pairing.code.clone()
        };
        let Some(id) = body.get("phoneId").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string) else {
            return Response::status(400, "");
        };
        // A device on the old protocol sends the key itself instead of a public half, so it has to update first.
        let Some(other_public) = body.get("pub").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
            return Response::status(426, "update mochy on the other device");
        };
        {
            let store = self.store.read().unwrap();
            if store.devices.len() >= MAX_DEVICES && !store.devices.iter().any(|d| d.id == id) {
                return Response::status(409, "full");
            }
        }
        // The key is worked out from its public half, ours and the code, and ours goes back in the reply.
        let Some((private, public)) = auth::new_key_pair() else { return Response::status(500, "") };
        let Some(key) = auth::shared_key(private, other_public, &code, &[&id, &self.me]) else {
            return Response::status(400, "");
        };
        let now = now_ms();
        let host = req.remote_host();
        let port = body.get("port").and_then(|v| v.as_u64()).map(|p| p as u16).filter(|p| *p > 0).unwrap_or(LINK_PORT);
        let kind = body.get("kind").and_then(|v| v.as_str()).filter(|k| !k.is_empty()).unwrap_or("phone").to_string();
        let name = body.get("phoneName").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("Phone").to_string();
        let saved = self.save_paired(PairedDevice {
            id: id.clone(),
            name: name.clone(),
            key,
            kind,
            paired_at: now,
            last_seen_at: now,
            last_sync_at: 0,
            host: Some(host.clone()),
            port,
            remote_control: true,
            auto_control: false,
            stream_local: true,
            mirror_library: true,
            pushed_seq: 0,
            events_mark: 0,
        });
        self.mark_live(&id, &host, port, None);
        // A used code is never good twice.
        if let Some(p) = self.pairing.lock().unwrap().as_mut() {
            p.code = new_code();
            p.wrong = 0;
        }
        // Paired either way for this run, but a pairing that couldn't be written
        // out is lost with the app, which is worth saying rather than silence.
        if let Err(e) = saved {
            log::warn!("[link] couldn't write {}: {e}", self.path.display());
            self.emit(LinkEvent::Toast { message: format!("Paired with {name}, but this computer couldn't save it — the pairing won't outlast this run.") });
        }
        self.emit(LinkEvent::Paired { name });
        self.spawn_initial_sync(id, true);
        Response::json(&json!({
            "tvId": self.me,
            "tvName": self.name(),
            "kind": KIND,
            "port": self.port(),
            "pub": public,
        }))
    }

    /// Pairing again keeps the switches set for it before.
    fn save_paired(&self, fresh: PairedDevice) -> std::io::Result<()> {
        {
            let mut store = self.store.write().unwrap();
            let merged = match store.devices.iter().find(|d| d.id == fresh.id) {
                Some(old) => PairedDevice {
                    remote_control: old.remote_control,
                    auto_control: old.auto_control,
                    stream_local: old.stream_local,
                    mirror_library: old.mirror_library,
                    pushed_seq: 0,
                    events_mark: old.events_mark,
                    last_sync_at: 0,
                    ..fresh
                },
                None => fresh,
            };
            store.devices.retain(|d| d.id != merged.id);
            store.devices.push(merged);
        }
        let saved = self.save();
        self.refresh_advert();
        self.changed();
        saved
    }

    /// Asks a device in pairing mode to take this computer, with the code its
    /// screen shows. The answer arrives as a `Paired` or `Toast` event.
    pub fn pair(self: &Arc<Self>, peer_id: Option<String>, address: Option<String>, code: String) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        let hub = self.clone();
        runtime.spawn(async move {
            match hub.pair_inner(peer_id, address, code).await {
                Ok(device) => hub.emit(LinkEvent::Paired { name: device.name }),
                Err(message) => hub.emit(LinkEvent::Toast { message }),
            }
        });
    }

    async fn pair_inner(self: &Arc<Self>, peer_id: Option<String>, address: Option<String>, code: String) -> Result<DeviceView, String> {
        // Every place the device's id answers, not just the row the page
        // shows: one that moved and renamed sits in the cache under both its
        // names until the old record expires, and the address that answers
        // is often only the newer one.
        let candidates: Vec<Peer> = match (peer_id, address) {
            (Some(id), _) => {
                let gw_match = self.gateway_peer.read().unwrap().as_ref().filter(|p| p.id == id).cloned();
                let mut found = self.mdns.endpoints(PAIR_SERVICE, &id);
                if let Some(gw) = gw_match.filter(|gw| !found.iter().any(|p| p.host == gw.host && p.port == gw.port)) {
                    found.push(gw);
                }
                if found.is_empty() {
                    return Err("That device stopped pairing. Open its pairing screen again.".into());
                }
                found
            }
            (None, Some(address)) => vec![self.peer_at(&address).await?],
            _ => return Err("Pick a device or type its address".into()),
        };
        if candidates[0].kind == "tv" {
            return Err("A TV pairs with a phone. Pair this computer with your phone instead.".into());
        }
        let link_port = self.ensure_server().await;
        {
            let store = self.store.read().unwrap();
            if store.devices.len() >= MAX_DEVICES && !store.devices.iter().any(|d| d.id == candidates[0].id) {
                return Err("This computer already has 10 devices".into());
            }
        }
        // Only this computer's public half goes over, and the key both sides use
        // is worked out from the two halves and the code.
        let (private, public) = auth::new_key_pair().ok_or("Couldn't get ready to pair. Try again.")?;
        let name = self.name();
        let body = json!({
            "code": code.trim(),
            "phoneId": self.me,
            "phoneName": name,
            "kind": KIND,
            "userName": "",
            "hasAvatar": false,
            "port": link_port,
            "pub": public,
            "protocol": PROTOCOL,
        });
        // The first endpoint that answers says yes or no itself; a row that
        // can't be reached gives way to the next, so a stale advert doesn't
        // end the pairing while a live one would have taken it.
        let mut answered = None;
        for peer in &candidates {
            match self
                .client
                .post(format!("{}/pair", base_url(&peer.host, peer.port)))
                .json(&body)
                .send()
                .await
            {
                Ok(response) => {
                    answered = Some((peer, response));
                    break;
                }
                Err(_) => continue,
            }
        }
        let (peer, response) = answered.ok_or_else(|| format!("Couldn't reach {}", candidates[0].name))?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        match status {
            200 => {}
            403 => return Err("That code didn't match. Check the other screen and try again.".into()),
            426 => return Err(format!("{} runs an older Mochy. Update it, then try the code again.", peer.name)),
            409 if text == "full" => return Err(format!("{} already has all the devices it takes", peer.name)),
            _ => return Err(format!("Couldn't pair with {}", peer.name)),
        }
        let reply: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let now = now_ms();
        let id = reply.get("tvId").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(&peer.id).to_string();
        let kind = reply.get("kind").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(&peer.kind).to_string();
        let port = reply.get("port").and_then(|v| v.as_u64()).map(|p| p as u16).filter(|p| *p > 0).unwrap_or(LINK_PORT);
        // A device on the old protocol sends no public half back, so it has to update before it can pair.
        let other_public = reply
            .get("pub")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{} runs an older Mochy. Update it, then try the code again.", peer.name))?;
        let key = auth::shared_key(private, other_public, &code, &[&self.me, &id]).ok_or_else(|| format!("Couldn't pair with {}", peer.name))?;
        let device = PairedDevice {
            id: id.clone(),
            name: reply.get("tvName").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(&peer.name).to_string(),
            key,
            kind,
            paired_at: now,
            last_seen_at: now,
            last_sync_at: 0,
            host: Some(peer.host.clone()),
            port,
            remote_control: true,
            auto_control: false,
            stream_local: true,
            mirror_library: true,
            pushed_seq: 0,
            events_mark: 0,
        };
        let saved = self.save_paired(device);
        self.mark_live(&id, &peer.host, port, None);
        let sync_id = id;
        self.spawn_initial_sync(sync_id.clone(), false);
        // The pairing holds for this run whatever the disk does, and the Add
        // page closes on it the same as an inbound one does — but a pairing
        // that couldn't be written out is lost with the app, which must be
        // said. A pairing that never installed keeps the page open to retry.
        if let Err(e) = saved {
            log::warn!("[link] couldn't write {}: {e}", self.path.display());
            self.emit(LinkEvent::Toast { message: format!("Paired with {}, but this computer couldn't save it — the pairing won't outlast this run.", peer.name) });
        }
        self.state().devices.into_iter().find(|d| d.id == sync_id).ok_or_else(|| "Paired, but lost track of it".to_string())
    }

    /// The first sync after pairing: a phone that just paired may not have its
    /// link server up the very moment the pair lands, so it's said hello to
    /// again before syncing, and a failure is worth a toast.
    fn spawn_initial_sync(self: &Arc<Self>, id: String, wait_for_server: bool) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        let hub = self.clone();
        runtime.spawn(async move {
            if wait_for_server {
                tokio::time::sleep(Duration::from_millis(400)).await;
                if hub.hello(&id).await.is_none() {
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    let _ = hub.hello(&id).await;
                }
            } else {
                let _ = hub.hello(&id).await;
            }
            if let Err(e) = hub.sync(&id).await {
                hub.emit(LinkEvent::Toast { message: e });
            }
        });
    }

    /// A device on a Wi-Fi that hides devices from each other is asked directly
    /// at the address its pairing screen shows.
    async fn peer_at(&self, address: &str) -> Result<Peer, String> {
        let address = address.trim().trim_start_matches("http://").trim_end_matches('/');
        let (host, port) = match address.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h.to_string(), p.parse::<u16>().map_err(|_| "That address doesn't look right")?),
            _ => (address.to_string(), PAIR_PORT),
        };
        let hello: Value = self
            .client
            .get(format!("{}/pair/hello", base_url(&host, port)))
            .send()
            .await
            .map_err(|_| format!("Nothing answered at {}", address))?
            .json()
            .await
            .map_err(|_| "That isn't a Mochy pairing screen".to_string())?;
        Ok(Peer {
            id: hello.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            name: hello.get("name").and_then(|v| v.as_str()).unwrap_or("Device").to_string(),
            host,
            port,
            kind: hello.get("kind").and_then(|v| v.as_str()).unwrap_or("phone").to_string(),
        })
    }

    // heartbeat

    async fn heartbeat(self: &Arc<Self>) {
        let ids: Vec<String> = self.store.read().unwrap().devices.iter().map(|d| d.id.clone()).collect();
        for id in ids {
            // A TV says hello to its phone, never the other way round.
            if self.store.read().unwrap().devices.iter().any(|d| d.id == id && d.kind == "tv") {
                continue;
            }
            let hub = self.clone();
            let hello_id = id;
            if let Some(hello) = hub.hello(&hello_id).await {
                hub.check_reachable(&hello_id);
                hub.maybe_sync(&hello_id, &hello).await;
            }
        }
    }

    /// This computer reaches the device, but the device hasn't reached this computer
    /// in a while: on Windows that's nearly always the firewall turning its calls
    /// away, so the app is told once per run to check and repair it.
    fn check_reachable(&self, id: &str) {
        // A phone on screen says hello every twenty seconds, so three minutes of
        // silence while it answers ours means it can't get through.
        const UNREACHABLE_AFTER_MS: i64 = 180_000;
        let now = now_ms();
        if now - self.started_at < UNREACHABLE_AFTER_MS || self.unreachable_said.load(Ordering::Relaxed) {
            return;
        }
        let last_in = self.inbound.lock().ok().and_then(|m| m.get(id).copied()).unwrap_or(self.started_at);
        if now - last_in >= UNREACHABLE_AFTER_MS && !self.unreachable_said.swap(true, Ordering::Relaxed) {
            self.note(format!("{id} answers this computer but hasn't called it in {}s", (now - last_in) / 1000));
            self.emit(LinkEvent::Unreachable);
        }
    }

    /// True when the device answered, and if it moved to another address or
    /// never said where it was it's found by its id.
    async fn hello(self: &Arc<Self>, id: &str) -> Option<Value> {
        let device = self.store.read().unwrap().devices.iter().find(|d| d.id == id).cloned()?;
        let my_port = self.port();
        let port_hint = if device.port > 0 { device.port } else { LINK_PORT };
        let mut targets: Vec<(String, u16)> = Vec::new();
        if let Some(host) = &device.host {
            targets.push((host.clone(), port_hint));
        }
        // Every place the phone's id was heard, not just the one row the page
        // shows: one that moved and renamed sits in the cache under both its
        // names until its old record expires, and the address that answers is
        // often only the newer row.
        for found in self.mdns.endpoints(PHONE_SERVICE, id) {
            if !targets.iter().any(|(h, p)| *h == found.host && *p == found.port) {
                targets.push((found.host, found.port));
            }
        }
        if let Some(gw) = gateway_address() {
            if !targets.iter().any(|(h, p)| *h == gw && *p == port_hint) {
                targets.push((gw, port_hint));
            }
        }
        for (host, port) in targets {
            let url = format!("{}/hello?port={}&kind={}", base_url(&host, port), my_port, KIND);
            // A clock found to be off is put right and asked once more straight away.
            for _ in 0..2 {
                // A call that can't be signed isn't sent: this target had its
                // chance and the next address is tried.
                let Ok(call) = self.signed(&self.client, url.clone(), (&device.id, &device.key), None) else { break };
                match call.timeout(Duration::from_secs(6)).send().await {
                    Ok(r) if r.status().as_u16() == 200 => {
                        if let Ok(mut strikes) = self.strikes.lock() {
                            strikes.remove(id);
                        }
                        self.note(format!("hello to {} at {host}:{port} answered 200", device.name));
                        let hello: Value = r.json().await.unwrap_or(Value::Null);
                        self.mark_live(id, &host, port, Some(&hello));
                        return Some(hello);
                    }
                    Ok(r) if r.status().as_u16() == 401 => match self.refused(&device, &r) {
                        Turned::Retry => continue,
                        Turned::Unlinked => {
                            self.forget(id);
                            self.emit(LinkEvent::Toast { message: format!("{} unlinked this computer", device.name) });
                            return None;
                        }
                        Turned::Elsewhere => break,
                    },
                    _ => break,
                }
            }
        }
        let was = self.live_device(id).is_some();
        if !was {
            // It already counted as away, nothing new to say.
            return None;
        }
        self.changed();
        None
    }

    /// What a 401 means: only the paired device itself saying it doesn't know
    /// this computer unpairs, anything else at that address is someone else or a
    /// passing problem.
    fn refused(&self, device: &PairedDevice, answer: &reqwest::Response) -> Turned {
        let header = |name: &str| answer.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let Some(by) = header(auth::REFUSED_BY) else { return self.strike(&device.id) };
        if by != device.id {
            // The address now belongs to another device, so it's looked for by its id instead.
            return Turned::Elsewhere;
        }
        match header(auth::REFUSED_FOR).as_deref() {
            Some("unknown") => Turned::Unlinked,
            Some("clock") => {
                let Some(there) = header(auth::REFUSED_AT).and_then(|t| t.parse::<i64>().ok()) else { return Turned::Elsewhere };
                if let Ok(mut skews) = self.skews.lock() {
                    skews.insert(device.id.clone(), there - now_ms());
                }
                Turned::Retry
            }
            _ => Turned::Elsewhere,
        }
    }

    /// A device too old to say why it turned a call away only counts as
    /// unlinked after three in a row over ten minutes, never from one.
    fn strike(&self, id: &str) -> Turned {
        let Ok(mut strikes) = self.strikes.lock() else { return Turned::Elsewhere };
        let now = now_ms();
        let (count, since) = strikes.entry(id.to_string()).or_insert((0, now));
        *count += 1;
        if *count >= OLD_STRIKES && now - *since >= OLD_STRIKE_SPAN_MS {
            strikes.remove(id);
            return Turned::Unlinked;
        }
        Turned::Elsewhere
    }

    // sync

    /// A like comes over within a heartbeat, while a whole library only syncs
    /// when it changed or a while has passed.
    async fn maybe_sync(self: &Arc<Self>, id: &str, hello: &Value) {
        let Some(device) = self.store.read().unwrap().devices.iter().find(|d| d.id == id).cloned() else { return };
        if !device.mirror_library || hello.get("mirror").and_then(|v| v.as_bool()) == Some(false) {
            return;
        }
        let since = now_ms() - device.last_sync_at;
        let lib_changed = {
            let library = self.library.read().unwrap();
            let pushed = self.pushed.read().unwrap();
            // Compared as what's in them, not as a joined line: the phone takes
            // the list in whatever order this side sends it, so a same set in a
            // different order is not a change worth fetching /files for.
            let mut now: Vec<&str> = library.iter().map(|t| t.id.as_str()).collect();
            now.sort_unstable();
            let mut taken: Vec<&str> = pushed.get(id).map(|p| p.iter().map(String::as_str).collect()).unwrap_or_default();
            taken.sort_unstable();
            taken != now
        };
        let rev_changed = {
            let marks = self.synced_rev.read().unwrap();
            let mark = marks.get(id).copied();
            hello.get("rev").and_then(|v| v.as_i64()).map(|r| Some(r) != mark).unwrap_or(false)
        };
        let came_back = self.returned.lock().unwrap().remove(id);
        if came_back || device.last_sync_at == 0 || since > AUTO_SYNC_GAP_MS || ((lib_changed || rev_changed) && since > MIN_SYNC_GAP_MS) {
            let _ = self.sync(id).await;
        }
    }

    fn set_status(&self, id: &str, phase: &str, message: Option<String>) {
        self.sync_status.write().unwrap().insert(id.to_string(), SyncStatus { phase: phase.into(), at: now_ms(), message });
        self.changed();
    }

    /// Sends the likes that changed here, then takes the device's list of its
    /// song files, as far as each side allows.
    pub async fn sync(self: &Arc<Self>, id: &str) -> Result<String, String> {
        {
            let mut busy = self.syncing.lock().unwrap();
            if !busy.insert(id.to_string()) {
                return Err("Already syncing".into());
            }
        }
        let result = self.sync_inner(id).await;
        self.syncing.lock().unwrap().remove(id);
        // Only a sync that went through counts as having taken the device's
        // revision: a failed one that marked it would owe the change forever,
        // its next hello reading as already synced.
        if result.is_ok()
            && let Some(rev) = self.live_device(id).and_then(|l| l.rev)
        {
            self.synced_rev.write().unwrap().insert(id.to_string(), rev);
        }
        match &result {
            Ok(summary) => self.set_status(id, "synced", (!summary.is_empty()).then(|| summary.clone())),
            Err(e) => self.set_status(id, "failed", Some(e.clone())),
        }
        result
    }

    async fn sync_inner(self: &Arc<Self>, id: &str) -> Result<String, String> {
        let device = self.store.read().unwrap().devices.iter().find(|d| d.id == id).cloned().ok_or("Not paired")?;
        let live = match self.live_device(id) {
            Some(l) => l,
            None => {
                self.hello(id).await;
                self.live_device(id).ok_or_else(|| format!("{} isn't around", device.name))?
            }
        };
        self.set_status(id, "syncing", None);
        let base = live.base();
        let mut summary = Vec::new();

        if device.mirror_library {
            // One read of the library makes the diff, the rows and the
            // acknowledgment: a like taken out while a two-read version built
            // them was in neither, yet still counted as delivered.
            let (rows, unliked, taken) = {
                let library: Vec<Track> = self.library.read().unwrap().clone();
                let known: HashSet<String> = library.iter().map(|t| t.id.clone()).collect();
                let previous: HashSet<String> = self.pushed.read().unwrap().get(id).cloned().unwrap_or_default().into_iter().collect();
                let added: HashSet<String> = library.iter().map(|t| t.id.clone()).filter(|song| !previous.contains(song)).collect();
                let unliked: Vec<String> = previous.difference(&known).cloned().collect();
                let rows: Vec<Track> = library.into_iter().filter(|t| added.contains(&t.id)).collect();
                (rows, unliked, previous)
            };
            if !rows.is_empty() || !unliked.is_empty() {
                let body = changes_body(&rows, &unliked);
                let Ok(call) = self.signed(&self.client, format!("{}/changes", base), (&live.id, &live.key), Some(&body)) else {
                    return Err(format!("Couldn't send likes to {}", device.name));
                };
                let sent = call.send().await;
                match sent {
                    Ok(r) if r.status().is_success() => {
                        // The acknowledgment is the payload the phone took, added
                        // to the last one: the rows are what went, and a like
                        // made while the call was out wasn't in them, so it
                        // stays owed to the next sync. The unlikes leave the
                        // record the same way.
                        let mut taken = taken;
                        for row in &rows {
                            taken.insert(row.id.clone());
                        }
                        for gone in &unliked {
                            taken.remove(gone);
                        }
                        summary.push(format!("sent {} likes", rows.len()));
                        self.pushed.write().unwrap().insert(id.to_string(), taken.into_iter().collect());
                    }
                    // Mirroring is off over there: nothing was applied, so the likes
                    // stay pending — the gap between syncs paces the next try.
                    Ok(r) if r.status().as_u16() == 403 => {}
                    _ => return Err(format!("Couldn't send likes to {}", device.name)),
                }
            }
        }

        self.pull_files(id, &base, &live.key).await?;
        self.with_device(id, |d| d.last_sync_at = now_ms());
        Ok(summary.join(", "))
    }

    fn with_device(&self, id: &str, change: impl FnOnce(&mut PairedDevice)) {
        {
            let mut store = self.store.write().unwrap();
            if let Some(d) = store.devices.iter_mut().find(|d| d.id == id) {
                change(d);
            }
        }
        self.save_quietly();
    }

    /// The song files the device can hand over, named from the phone's own say
    /// of them, kept for the devices page's count and to know which queued songs
    /// only live there. A read that didn't come back whole keeps the last list it
    /// did give and says so, so the sync it belongs to doesn't count as done.
    async fn pull_files(&self, id: &str, base: &str, key: &str) -> Result<(), String> {
        let r = self
            .signed(&self.client, format!("{}/files", base), (id, key), None)?
            .send()
            .await
            .map_err(|_| "couldn't reach the device for its files".to_string())?;
        let list = r
            .json::<Vec<Value>>()
            .await
            .map_err(|_| "the device's file list didn't read".to_string())?;
        let mut files = Vec::new();
        for f in list {
            let Some(fid) = f.get("id").and_then(|v| v.as_str()).map(str::to_string) else { continue };
            files.push(RemoteFile {
                song: Track { id: fid, title: f.get("title").and_then(|v| v.as_str()).unwrap_or(tr!("ui-song")).to_owned(), ..Track::default() },
                bytes: f.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0),
                mime: f.get("mime").and_then(|v| v.as_str()).unwrap_or("audio/mp4").to_string(),
                local: f.get("local").and_then(|v| v.as_bool()).unwrap_or(false),
            });
        }
        self.store.write().unwrap().files.insert(id.to_string(), files);
        self.save_quietly();
        self.changed();
        Ok(())
    }

    // steering another device

    /// Starts steering a paired device from the window: the hub's own thread
    /// runs it, and the view it builds lands with the next poll.
    pub fn remote_start_async(self: &Arc<Self>, id: &str) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        let hub = self.clone();
        let id = id.to_owned();
        runtime.spawn(async move {
            let _ = hub.remote_start(&id).await;
        });
    }

    /// A sync asked for by hand, off the window thread.
    pub fn sync_now(self: &Arc<Self>, id: &str) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        let hub = self.clone();
        let id = id.to_owned();
        runtime.spawn(async move {
            let _ = hub.sync(&id).await;
        });
    }

    /// Whether this computer offers its song files to paired phones.
    pub fn share_local_files(&self) -> bool {
        self.store.read().unwrap().share_local_files
    }

    /// Starts steering a paired device; the player shows what it plays.
    pub async fn remote_start(&self, id: &str) -> Result<RemoteView, String> {
        self.remote_start_at(self.steer_gen.fetch_add(1, Ordering::Relaxed) + 1, id).await
    }

    /// Steering published for the holder of `turn`, and the last look for it
    /// is under the write the publish itself is: a handoff whose turn a newer
    /// choice took — another handoff, a pick on the page, steering stopped —
    /// stands down rather than replacing it, and says nothing over it.
    async fn remote_start_at(&self, turn: i64, id: &str) -> Result<RemoteView, String> {
        let device = self.store.read().unwrap().devices.iter().find(|d| d.id == id).cloned().ok_or("Not paired")?;
        if device.kind == "tv" {
            return Err("A TV is steered from its phone".into());
        }
        let view = RemoteView {
            id: device.id.clone(),
            name: device.name.clone(),
            kind: device.kind.clone(),
            reachable: self.live_device(id).is_some(),
            song: None,
            playing: false,
            position: 0.0,
            duration: 0.0,
            liked: false,
            up_next: Vec::new(),
            read_at: now_ms(),
            shuffle: false,
            repeat: 0,
            volume: None,
        };
        {
            let mut slot = self.remote.write().unwrap();
            if self.steer_gen.load(Ordering::Relaxed) != turn {
                return Err(SUPERSEDED.into());
            }
            *slot = Some(view);
        }
        *self.followed.lock().unwrap() = None;
        self.poll_remote().await;
        self.changed();
        self.remote.read().unwrap().clone().ok_or_else(|| "stopped".into())
    }

    pub fn remote_stop(&self) {
        // A steering choice ends here: a handoff still holding a turn stands
        // down at its commit rather than publishing over the end of steering.
        self.steer_gen.fetch_add(1, Ordering::Relaxed);
        *self.followed.lock().unwrap() = None;
        *self.remote.write().unwrap() = None;
        self.changed();
    }

    /// The steered device as the player shows it.
    pub fn remote_view(&self) -> Option<RemoteView> {
        self.remote.read().unwrap().clone()
    }

    pub fn remote_watch(&self, open: bool) {
        let v = self.watchers.fetch_add(if open { 1 } else { -1 }, Ordering::Relaxed) + if open { 1 } else { -1 };
        if v < 0 {
            self.watchers.store(0, Ordering::Relaxed);
        }
    }

    /// One call to the steered device, a get without a body or a post with one,
    /// and the error says why it didn't go.
    pub async fn remote_call(&self, path: &str, body: Option<Value>) -> Result<Value, String> {
        let target = self.remote_target().ok_or("Not steering anything")?;
        self.remote_call_on(target.0, target.1, path, body).await
    }

    /// One call to a device named by id, wherever it is: the target is the
    /// caller's own say of it, so a command queued for one phone never lands on
    /// whichever is steered by the time it runs.
    async fn remote_call_on(&self, id: String, name: String, path: &str, body: Option<Value>) -> Result<Value, String> {
        let live = self.live_device(&id).ok_or_else(|| format!("{name} isn't around"))?;
        let url = format!("{}{}", live.base(), path);
        let r = self
            .signed(&self.client, url, (&live.id, &live.key), body.as_ref())?
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|_| format!("Couldn't reach {name}"))?;
        let status = r.status().as_u16();
        let text = r.text().await.unwrap_or_default();
        match status {
            200 => Ok(serde_json::from_str(&text).unwrap_or(json!({}))),
            403 => Err(if text.is_empty() { format!("{name} doesn't let this computer steer it") } else { text }),
            409 => Err(format!("Open Mochy on {name} first")),
            _ => Err(format!("{name} said no ({status})")),
        }
    }

    /// The steered phone's id and name, taken together so a queued command
    /// names one phone rather than whichever is steered when it runs.
    fn remote_target(&self) -> Option<(String, String)> {
        self.remote.read().unwrap().as_ref().map(|r| (r.id.clone(), r.name.clone()))
    }

    /// Whether `id` is the phone steered right now.
    fn steering(&self, id: &str) -> bool {
        self.remote.read().unwrap().as_ref().is_some_and(|r| r.id == id)
    }

    /// A button on the player: one control call at the steered device, the
    /// whole `/control` body so every action shape goes through here. The phone
    /// it's for is named when it's queued — steering ending or moving on by the
    /// time it runs means the command goes nowhere rather than to another
    /// phone — and a failure is said on the screen: the command was for the
    /// phone, so nothing plays here in its place.
    pub fn remote_command(self: &Arc<Self>, body: Value) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        let Some(target) = self.remote_target() else { return };
        let hub = self.clone();
        runtime.spawn(async move {
            if !hub.steering(&target.0) {
                return;
            }
            if let Err(message) = hub.remote_call_on(target.0, target.1, "/control", Some(body)).await {
                hub.emit(LinkEvent::Toast { message });
            }
        });
    }

    /// A queue picked here plays on the steered device instead; the hub's own
    /// thread sends it, windowed the way the phone takes it. Bound to the phone
    /// it was picked for, and a refusal is said on the screen. The name of
    /// the offer and the phone it was made to come back, so the fill waiting
    /// on this very offer can tell its own answer from an earlier pick's.
    pub fn remote_play_async(self: &Arc<Self>, songs: Vec<Track>, index: usize, position: f64, mode: &'static str) -> Option<(u64, String)> {
        let Some(runtime) = self.runtime.get().cloned() else { return None };
        let Some(target) = self.remote_target() else { return None };
        // The offer is named before it goes out: whichever answer comes back
        // settles only the fill that waited on this number.
        let offer = self.offers.fetch_add(1, Ordering::Relaxed) + 1;
        let hub = self.clone();
        // The id comes back before the task even runs: the fill that waits on
        // this offer is named with it, and the event the task emits is drained
        // only after the frame that named the fill has ended.
        let phone = target.0.clone();
        runtime.spawn(async move {
            if !hub.steering(&target.0) {
                // The phone it was picked for isn't the one steered any more:
                // the offer is refused rather than left unanswered, so the
                // pages waiting on it are retired with it.
                if mode == "play" {
                    hub.emit(LinkEvent::RemotePlay { offer, phone: target.0.clone(), ok: false });
                }
                return;
            }
            match hub.remote_play(target.clone(), songs, index, position, mode, None).await {
                Ok(()) => {
                    // Only a replacement says so: a page joining the phone's
                    // queue is its own operation and needs no word.
                    if mode == "play" {
                        hub.emit(LinkEvent::RemotePlay { offer, phone: target.0, ok: true });
                    }
                }
                Err(message) => {
                    // A list the phone turned away retires the pages of a
                    // playlist still loading here for it — they must not land
                    // on whatever the phone had before through /queue.
                    if mode == "play" {
                        hub.emit(LinkEvent::RemotePlay { offer, phone: target.0, ok: false });
                    }
                    hub.emit(LinkEvent::Toast { message });
                }
            }
        });
        Some((offer, phone))
    }

    async fn poll_remote(&self) {
        let Some(target) = self.remote.read().unwrap().clone() else { return };
        let answer = self.remote_call("/now", None).await;
        // The steered view is swapped in a scope of its own, so no lock is held
        // over the awaits around it.
        let (answered, was_reachable) = {
            let mut slot = self.remote.write().unwrap();
            let Some(view) = slot.as_mut().filter(|v| v.id == target.id) else { return };
            let was_reachable = view.reachable;
            let answered = answer.is_ok();
            match answer {
                Ok(now) => {
                    view.reachable = true;
                    view.shuffle = now.get("shuffle").and_then(|v| v.as_bool()).unwrap_or(false);
                    view.repeat = now.get("repeat").and_then(|v| v.as_i64()).unwrap_or(0);
                    view.volume = now.get("volume").and_then(|v| v.as_f64()).map(|v| (v as f32).clamp(0.0, 1.0));
                    view.song = now.get("song").and_then(track_from_wire);
                    view.playing = now.get("playing").and_then(|v| v.as_bool()).unwrap_or(false);
                    view.position = now.get("position").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;
                    view.duration = now.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0;
                    view.liked = now.get("liked").and_then(|v| v.as_bool()).unwrap_or(false);
                    view.up_next = now
                        .get("upNext")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|i| Some((i.get("index")?.as_i64()?, track_from_wire(i.get("song")?)?)))
                                .collect()
                        })
                        .unwrap_or_default();
                    view.read_at = now_ms();
                }
                Err(_) => view.reachable = false,
            }
            (answered, was_reachable)
        };
        self.changed();
        if answered {
            if !was_reachable {
                // Back after being away: the whole set goes again.
                *self.followed.lock().unwrap() = None;
            }
            // Every answered poll takes the settings diff, so a setting changed
            // on the desktop rides the next one to the phone instead of waiting
            // for a reconnect — a phone that has everything sends nothing.
            self.follow_settings().await;
        }
    }

    /// This computer's settings win on the device it steers, all of them the
    /// first time and then only what changed since it last took them.
    pub async fn follow_settings(&self) {
        let Some(target) = self.remote.read().unwrap().as_ref().filter(|r| r.reachable).map(|r| r.id.clone()) else { return };
        // A failed ask is given its quiet moment — and only the phone that
        // failed keeps it, so steering to another phone takes its settings at
        // once rather than behind the first one's wait.
        {
            let mut quiet = self.settings_quiet_until.lock().unwrap();
            match quiet.get(&target).copied() {
                Some(until) if now_ms() < until => return,
                // The wait has passed: the entry goes now, so the map never
                // holds a phone's wait longer than it stands.
                Some(_) => {
                    quiet.remove(&target);
                }
                None => {}
            }
        }
        let now = follow::values(&self.settings.read().unwrap());
        // What changed is worked out under the lock, which is let go before the call goes out.
        let send = match self.followed.lock().unwrap().as_ref().filter(|(id, _)| *id == target) {
            Some((_, before)) => follow::changed(&now, before),
            None => now.clone(),
        };
        if send.is_empty() {
            return;
        }
        match self.remote_call("/settings", Some(json!({ "values": send }))).await {
            // A call that couldn't be signed never left: the settings stay owed,
            // so a later poll that can sign takes them.
            Err(e) if e == SIGNING_FAILED => {}
            // Taken: the phone's own set is recorded, so only what changes
            // after this goes again — and its quiet moment, if it had one, is
            // over. Only its own: another phone's wait is not this call's to end.
            Ok(_) => {
                self.settings_quiet_until.lock().unwrap().remove(&target);
                *self.followed.lock().unwrap() = Some((target, now));
            }
            // A phone with no /settings of its own (an older one) is asked
            // again only once in a while — an update may teach it — and one
            // that couldn't be reached keeps the set owed and is asked again
            // sooner. The wait is written under the phone it belongs to, so a
            // late failure of another steered before lands nowhere near it.
            Err(e) if e.ends_with("(404)") => {
                self.settings_quiet_until.lock().unwrap().insert(target.clone(), now_ms() + SETTINGS_UNHEARD_MS);
            }
            Err(_) => {
                self.settings_quiet_until.lock().unwrap().insert(target.clone(), now_ms() + SETTINGS_UNREACHED_MS);
            }
        }
    }

    /// A queue picked here plays on the steered device instead, and a long one
    /// goes over as a window around the picked song.
    pub async fn remote_play(&self, target: (String, String), songs: Vec<Track>, index: usize, position: f64, mode: &str, title: Option<String>) -> Result<(), String> {
        self.remote_send(target, songs, index, position, mode, title).await?;
        self.poll_remote().await;
        Ok(())
    }

    /// [`Self::remote_play`] without the view refresh: a handoff offers the
    /// queue to the phone it names while the desktop still plays, so the call
    /// must not touch whichever phone happens to be steered by then.
    async fn remote_send(&self, target: (String, String), songs: Vec<Track>, index: usize, position: f64, mode: &str, title: Option<String>) -> Result<Value, String> {
        let playable: Vec<&Track> = songs.iter().collect();
        let (window, start) = if mode == "play" {
            let from = index.saturating_sub(50);
            let to = (from + 300).min(playable.len());
            (&playable[from..to], index.min(to.saturating_sub(1)).saturating_sub(from))
        } else {
            (&playable[..], 0)
        };
        let wire: Vec<Value> = window.iter().map(|s| track_to_wire(s, None)).collect();
        let path = match mode {
            "next" => "/next",
            "queue" => "/queue",
            _ => "/play",
        };
        let mut body = json!({ "songs": wire, "index": start, "position": (position * 1000.0) as i64 });
        if let Some(t) = title {
            body["title"] = Value::String(t);
        }
        self.remote_call_on(target.0, target.1, path, Some(body)).await
    }

    /// Moves what plays here onto a device from the same spot in the same song,
    /// and steers it from then on. The queue is offered before steering is
    /// published: a phone that refuses playback — or has gone — leaves the
    /// desktop playing exactly as it was, with the refusal said on the screen
    /// and success said only once the phone has taken the songs. A pick made
    /// while the offer is out stands: the handoff checks its turn at the
    /// commit and stands down over a newer choice instead of replacing it.
    pub fn hand_over(self: &Arc<Self>, id: &str, songs: Vec<Track>, index: usize, position: f64) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        let Some(name) = self.store.read().unwrap().devices.iter().find(|d| d.id == id).map(|d| d.name.clone()) else { return };
        let hub = self.clone();
        let id = id.to_owned();
        // The turn is taken at the click, not when the task runs: a pick or a
        // stop made in between moves the number past it, so the handoff stands
        // down over that choice rather than taking a newer turn after it.
        let turn = self.steer_gen.fetch_add(1, Ordering::Relaxed) + 1;
        runtime.spawn(async move {
            if songs.is_empty() {
                // Nothing to hand over: only steering begins, as before.
                match hub.remote_start_at(turn, &id).await {
                    Err(message) if message == SUPERSEDED => {}
                    // The start's own poll waits on the phone: whatever moved
                    // steering while it did also moved the turn, and the
                    // result that comes back answers that choice, not this
                    // handoff — so it says nothing over it.
                    Err(message) => {
                        if hub.steer_gen.load(Ordering::Relaxed) == turn {
                            hub.emit(LinkEvent::Toast { message });
                        }
                    }
                    Ok(_) => {}
                }
                return;
            }
            // The play goes out before steering is published, so a refusal lands
            // with the desktop untouched: its playback was never paused and its
            // queue never set aside for a phone that wouldn't take them. The
            // offer names the phone this handoff is for, never whichever is
            // steered by the time it runs.
            if let Err(message) = hub.remote_send((id.clone(), name.clone()), songs, index, position, "play", None).await {
                hub.emit(LinkEvent::Toast { message });
                return;
            }
            // Accepted: the player shows the phone from here on — but only the
            // handoff still holding its turn publishes, and a newer choice
            // made while the play was out is neither replaced nor announced
            // over.
            match hub.remote_start_at(turn, &id).await {
                Err(message) if message == SUPERSEDED => {}
                // The poll inside the start waits on the phone: a newer pick
                // or a stop that landed while it did moved the turn, and the
                // result that comes back then belongs to that choice — the
                // handoff neither toasts its success over it nor repeats its
                // stop as if it were a failure.
                Err(message) => {
                    if hub.steer_gen.load(Ordering::Relaxed) == turn {
                        hub.emit(LinkEvent::Toast { message });
                    }
                }
                Ok(_) => {
                    if hub.steer_gen.load(Ordering::Relaxed) == turn {
                        hub.emit(LinkEvent::Toast { message: format!("Playing on {name}.") });
                    }
                }
            }
        });
    }

    /// The steered device's queue jumps or drops one of its rows.
    pub fn remote_queue(self: &Arc<Self>, what: &str, index: i64) {
        let Some(runtime) = self.runtime.get().cloned() else { return };
        let Some(target) = self.remote_target() else { return };
        let hub = self.clone();
        let what = what.to_owned();
        runtime.spawn(async move {
            if !hub.steering(&target.0) {
                return;
            }
            let path = format!("/{}", what);
            if let Err(message) = hub.remote_call_on(target.0, target.1, &path, Some(json!({ "index": index }))).await {
                hub.emit(LinkEvent::Toast { message });
            }
        });
    }
}

/// One of this computer's song files as a phone reads the list: enough to show
/// it, and where to stream it from.
fn file_wire(track: &Track) -> Value {
    let path = crate::local::path(&track.id);
    let bytes = path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
    json!({
        "id": track.id,
        "bytes": bytes,
        "mime": path.as_deref().map(|p| mime_of(p)).unwrap_or_else(|| "audio/mp4".into()),
        "local": true,
        "title": track.title,
        "artist": track.artists.first().map(|a| a.name.clone()).unwrap_or_default(),
        "album": track.album.as_ref().map(|a| a.name.clone()),
        "duration": track.duration.map(|d| d as i64).unwrap_or(-1),
        "art": !track.thumbs.is_empty(),
        "name": path.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
    })
}

fn mime_of(path: &std::path::Path) -> String {
    match path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase().as_str() {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "wav" => "audio/wav",
        "webm" | "mkv" | "mka" => "audio/webm",
        _ => "audio/mp4",
    }
    .to_owned()
}

/// The liked songs that changed here, as the phone's changes endpoint takes it:
/// rows for the songs it doesn't know, then the likes and unlikes.
fn changes_body(added: &[Track], unliked: &[String]) -> Value {
    let now = now_ms();
    let mut song_rows = Vec::new();
    let mut artist_rows = Vec::new();
    let mut map_rows = Vec::new();
    let mut seen_artists = HashSet::new();
    let mut liked: Vec<&str> = Vec::new();
    for track in added {
        liked.push(&track.id);
        song_rows.push(json!({
            "id": track.id,
            "title": track.title,
            "duration": track.duration.map(|d| d as i64).unwrap_or(-1),
            "thumbnailUrl": track.thumbs.first().map(|t| t.url.clone()).filter(|u| u.starts_with("http")),
            "albumId": track.album.as_ref().filter(|a| a.id.as_deref().is_some_and(|i| !i.is_empty())).and_then(|a| a.id.clone()),
            "albumName": track.album.as_ref().map(|a| a.name.clone()),
            "explicit": track.explicit as i64,
            "liked": 1,
            "likedDate": now,
            "totalPlayTime": 0,
        }));
        for (position, artist) in track.artists.iter().enumerate() {
            let id = artist_row_id(artist);
            if seen_artists.insert(id.clone()) {
                artist_rows.push(json!({ "id": id, "name": artist.name, "lastUpdateTime": now, "isLocal": artist.id.is_none() as i64 }));
            }
            map_rows.push(json!({ "songId": track.id, "artistId": id, "position": position }));
        }
    }
    json!({
        "rows": { "song": song_rows, "artist": artist_rows, "song_artist_map": map_rows },
        "plays": [],
        "liked": liked,
        "unliked": unliked,
        "added": [],
        "removed": [],
        "playlists": [],
    })
}

// An artist with no YouTube id gets one made from its name, the way the phone makes its own.
fn artist_row_id(artist: &crate::model::Link) -> String {
    if let Some(id) = &artist.id {
        return id.clone();
    }
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in artist.name.to_lowercase().as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("LA{:014x}", hash & 0x00ff_ffff_ffff_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str) -> Track {
        Track {
            id: id.into(),
            title: format!("Song {id}"),
            artists: vec![crate::model::Link { name: "A".into(), id: Some("UCx".into()) }, crate::model::Link { name: "B".into(), id: None }],
            duration: Some(200),
            ..Track::default()
        }
    }

    #[test]
    fn codes_are_six_digits() {
        for _ in 0..10 {
            let code = new_code();
            assert_eq!(code.len(), 6);
            assert!(code.chars().all(|c| c.is_ascii_digit()));
        }
    }

    #[test]
    fn tracks_round_trip_the_wire() {
        let wire = track_to_wire(&song("dQw4w9WgXcQ"), None);
        let back = track_from_wire(&wire).unwrap();
        assert_eq!(back.id, "dQw4w9WgXcQ");
        assert_eq!(back.title, "Song dQw4w9WgXcQ");
        assert_eq!(back.duration, Some(200));
        assert_eq!(back.artists.len(), 2);
        assert_eq!(back.artists[1].id, None);
        // a song with no id doesn't come back at all
        assert!(track_from_wire(&json!({ "title": "x" })).is_none());
    }

    #[test]
    fn changes_carry_rows_for_the_songs_and_artists() {
        let body = changes_body(&[song("yt1"), song("yt2")], &["yt3".to_owned()]);
        assert_eq!(body["liked"], json!(["yt1", "yt2"]));
        assert_eq!(body["unliked"], json!(["yt3"]));
        assert_eq!(body["rows"]["song"].as_array().unwrap().len(), 2);
        // one row per artist, however many songs share it
        assert_eq!(body["rows"]["artist"].as_array().unwrap().len(), 2);
        assert_eq!(body["rows"]["song_artist_map"].as_array().unwrap().len(), 4);
        assert!(body["rows"]["artist"][1]["id"].as_str().unwrap().starts_with("LA"));
    }

    #[test]
    fn lan_ipv4_ranking_excludes_loopback_link_local_and_demotes_cgnat() {
        use std::net::Ipv4Addr;
        assert_eq!(mdns::rank_ipv4(Ipv4Addr::new(127, 0, 0, 1)), None);
        assert_eq!(mdns::rank_ipv4(Ipv4Addr::new(169, 254, 10, 2)), None);
        assert_eq!(mdns::rank_ipv4(Ipv4Addr::new(192, 168, 1, 20)).map(|(r, _)| r), Some(0));
        assert_eq!(mdns::rank_ipv4(Ipv4Addr::new(10, 106, 52, 188)).map(|(r, _)| r), Some(1));
        assert_eq!(mdns::rank_ipv4(Ipv4Addr::new(100, 74, 68, 119)).map(|(r, _)| r), Some(3));
    }

    #[test]
    fn parses_linux_default_gateway_skipping_virtual_ifaces() {
        use std::net::Ipv4Addr;
        let route = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
tailscale0\t00000000\t01000064\t0003\t0\t0\t10\t00000000\t0\t0\t0
wlo1\t00000000\t0F346A0A\t0003\t0\t0\t600\t00000000\t0\t0\t0
wlo1\t00346A0A\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
";
        assert_eq!(parse_proc_net_route_gateway(route), Some(Ipv4Addr::new(10, 106, 52, 15)));
    }

    #[test]
    fn phone_only_songs_are_left_out_of_the_queue() {
        let hub = LinkHub::new(std::env::temp_dir().join("link-test-devices").as_path());
        let wire = json!([song("dQw4w9WgXcQ"), { "id": "LOCAL_9", "title": "A phone file" }]);
        let kept = hub.songs_for(
            &PairedDevice {
                id: "p".into(),
                name: "Phone".into(),
                key: String::new(),
                kind: "phone".into(),
                paired_at: 0,
                last_seen_at: 0,
                last_sync_at: 0,
                host: None,
                port: 0,
                remote_control: true,
                auto_control: false,
                stream_local: true,
                mirror_library: true,
                pushed_seq: 0,
                events_mark: 0,
            },
            Some(&wire),
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "dQw4w9WgXcQ");
    }
}
