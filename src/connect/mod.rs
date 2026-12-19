//! BitChord Connect v1.11 manager: encrypted two-way playback sync & handoff with
//! BitChord Android v1.11+ over local Wi-Fi, Ethernet, hotspot, USB tethering, or VPN.
//!
//! Architecture (matching official `TeamBitChord/BitChord-PC` & `kushagrasinghx/BitChord`):
//! - The Android phone listens (`_bitchord._tcp`, default port `47231`, path `/connect`)
//!   and this desktop dials it, avoiding Windows inbound firewall prompts.
//! - Pairing uses ephemeral P-256 ECDH + HKDF-SHA256 with a 6-digit verification code.
//! - Every post-handshake frame is sealed with AES-256-GCM and a replay-checked counter.

pub mod crypto;
pub mod discovery;
pub mod link;
pub mod protocol;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use crossbeam_channel::{Receiver, Sender, unbounded};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use self::discovery::{Found, browse, gateways, network_signature};
use self::link::{HandshakeError, LinkHandle, LinkIncoming, OwnIdentity, greet, pair, resume};
pub use self::protocol::{
    CONNECT_DEFAULT_PORT, ConnectAddon, ConnectControl, ConnectLoad, ConnectQueue, ConnectState,
    ConnectTrack, QUEUE_AHEAD, QUEUE_BEHIND, REPEAT_ALL, REPEAT_OFF, REPEAT_ONE, SessionMessage,
    is_portable,
};

const CONFIG_FILE: &str = "bitchord-connect.json";
const SCAN_INTERVAL: Duration = Duration::from_secs(12);
const NETWORK_POLL_INTERVAL: Duration = Duration::from_secs(4);

/// Default name this computer advertises to phones (also used by `mochy_link`).
pub fn default_device_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .unwrap_or_default();
    let trimmed = raw.trim().trim_end_matches(".local").trim();
    if trimmed.is_empty() {
        return "BitChord PC".to_owned();
    }
    #[cfg(target_os = "macos")]
    let cleaned = trimmed.replace('-', " ");
    #[cfg(not(target_os = "macos"))]
    let cleaned = trimmed.to_owned();
    cleaned.chars().take(64).collect()
}

fn current_platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PairedPhone {
    id: String,
    name: String,
    #[serde(default = "default_android")]
    platform: String,
    #[serde(default = "default_phone")]
    form: String,
    /// Base64-encoded 32-byte HKDF pairing key.
    key: String,
    #[serde(default)]
    paired_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
}

fn default_android() -> String {
    "android".to_owned()
}

fn default_phone() -> String {
    "phone".to_owned()
}

fn default_laptop() -> String {
    "laptop".to_owned()
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredConfig {
    device_id: String,
    device_name: String,
    #[serde(default = "default_laptop")]
    form: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    phones: Vec<PairedPhone>,
}

impl StoredConfig {
    fn load(data_dir: &Path) -> (Self, Option<String>) {
        let path = data_dir.join(CONFIG_FILE);
        match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(mut cfg) => {
                    let mut dirty = false;
                    if cfg.device_id.trim().is_empty() {
                        cfg.device_id = crypto::random_id().unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());
                        dirty = true;
                    }
                    if cfg.device_name.trim().is_empty() {
                        cfg.device_name = default_device_name();
                        dirty = true;
                    }
                    let err = if dirty { cfg.save(data_dir).err() } else { None };
                    (cfg, err)
                }
                Err(e) => (
                    Self::fresh(false),
                    Some(format!("Could not parse {CONFIG_FILE}: {e}. Connect kept off; file preserved.")),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let cfg = Self::fresh(true);
                let err = cfg.save(data_dir).err();
                (cfg, err)
            }
            Err(e) => (
                Self::fresh(false),
                Some(format!("Could not read {CONFIG_FILE}: {e}. Connect kept off; file preserved.")),
            ),
        }
    }

    fn fresh(enabled: bool) -> Self {
        Self {
            device_id: crypto::random_id().unwrap_or_else(|_| uuid::Uuid::new_v4().to_string()),
            device_name: default_device_name(),
            form: default_laptop(),
            enabled,
            phones: Vec::new(),
        }
    }

    fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir)
            .map_err(|e| format!("Failed to create config directory: {e}"))?;
        let path = data_dir.join(CONFIG_FILE);
        let tmp = data_dir.join(format!("{CONFIG_FILE}.tmp"));
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("Failed to serialize Connect config: {e}"))?;
        write_private_file(&tmp, &bytes)?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Failed to write {CONFIG_FILE}: {e}")
        })
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
            .map_err(|e| format!("Failed to write {}: {e}", path.display()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingStatus {
    Connecting,
    Waiting,
    Paired,
    Declined,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectPairing {
    pub device_id: String,
    pub name: String,
    /// Six-digit verification code once both sides have exchanged keys.
    pub code: Option<String>,
    pub status: PairingStatus,
    pub message: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ConnectDevice {
    pub id: String,
    pub name: String,
    pub paired: bool,
    pub connected: bool,
    pub state: Option<ConnectState>,
    pub state_at: Option<Instant>,
    pub queue: Option<ConnectQueue>,
    pub addons: Option<Vec<ConnectAddon>>,
}

impl ConnectDevice {
    /// Live playhead position in milliseconds, advancing at `state.rate` while playing.
    pub fn position_ms_now(&self) -> i64 {
        let Some(s) = &self.state else {
            return 0;
        };
        if !s.playing || s.buffering {
            return s.position_ms.max(0);
        }
        let elapsed_ms = self
            .state_at
            .map_or(0.0, |at| at.elapsed().as_secs_f64() * 1000.0);
        let rate = if s.rate.is_finite() && s.rate > 0.0 {
            f64::from(s.rate)
        } else {
            1.0
        };
        let advanced = s.position_ms.max(0) as f64 + elapsed_ms * rate;
        if s.duration_ms > 0 {
            advanced.min(s.duration_ms as f64) as i64
        } else {
            advanced as i64
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConnectSnapshot {
    pub enabled: bool,
    pub device_name: String,
    pub form: String,
    pub last_error: Option<String>,
    pub devices: Vec<ConnectDevice>,
    pub pairing: Option<ConnectPairing>,
}

#[derive(Clone, Debug)]
pub enum ConnectEvent {
    Message {
        from: String,
        session_id: u64,
        message: SessionMessage,
        received_at: Instant,
    },
    Connected { id: String },
    Disconnected { id: String },
    Paired { name: String },
}

struct TransferWatch {
    peer: String,
    expected_id: Option<String>,
    expected_position_ms: i64,
    started_at: Instant,
    deadline: Instant,
    /// Time and session that confirmed this transfer; a replacement session cannot inherit it.
    confirmed: Option<(Instant, u64)>,
}

#[derive(Clone)]
struct PeerMeta {
    name: String,
}

#[derive(Default)]
struct LiveEntry {
    found: Option<Found>,
    link: Option<LinkHandle>,
    hello: Option<PeerMeta>,
    state: Option<ConnectState>,
    state_at: Option<Instant>,
    queue: Option<ConnectQueue>,
    addons: Option<Vec<ConnectAddon>>,
    expect_state: bool,
}

struct SharedState {
    data_dir: PathBuf,
    config: StoredConfig,
    live: HashMap<String, LiveEntry>,
    pairing: Option<ConnectPairing>,
    pairing_attempt: u64,
    /// Incremented whenever Connect is disabled so in-flight handshakes do not install stale links.
    enabled_gen: u64,
    transfer_watch: Option<TransferWatch>,
    last_error: Option<String>,
}

impl SharedState {
    fn own(&self) -> OwnIdentity {
        OwnIdentity {
            id: self.config.device_id.clone(),
            name: self.config.device_name.clone(),
            platform: current_platform().to_owned(),
            form: self.config.form.clone(),
            app: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    fn device(&self, id: &str) -> Option<ConnectDevice> {
        let paired = self.config.phones.iter().find(|p| p.id == id);
        let entry = self.live.get(id);
        if paired.is_none() && entry.is_none() {
            return None;
        }
        let live_name = entry
            .filter(|e| e.link.is_some())
            .and_then(|e| e.hello.as_ref().map(|h| h.name.clone()));
        let name = live_name
            .or_else(|| paired.map(|p| p.name.clone()))
            .or_else(|| entry.and_then(|e| e.hello.as_ref().map(|h| h.name.clone())))
            .or_else(|| entry.and_then(|e| e.found.as_ref().and_then(|f| f.name.clone())))
            .unwrap_or_else(|| "Phone".to_owned());
        Some(ConnectDevice {
            id: id.to_owned(),
            name,
            paired: paired.is_some(),
            connected: entry.is_some_and(|e| e.link.is_some()),
            state: entry.and_then(|e| e.state.clone()),
            state_at: entry.and_then(|e| e.state_at),
            queue: entry.and_then(|e| e.queue.clone()),
            addons: entry.and_then(|e| e.addons.clone()),
        })
    }

    fn snapshot(&self) -> ConnectSnapshot {
        let mut ids: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for p in &self.config.phones {
            if seen.insert(p.id.clone()) {
                ids.push(p.id.clone());
            }
        }
        let mut nearby_ids: Vec<String> = self
            .live
            .keys()
            .filter(|id| !seen.contains(*id))
            .cloned()
            .collect();
        nearby_ids.sort();
        ids.extend(nearby_ids);

        let devices = ids
            .into_iter()
            .map(|id| {
                let paired = self.config.phones.iter().find(|p| p.id == id);
                let entry = self.live.get(&id);
                let live_name = entry
                    .filter(|e| e.link.is_some())
                    .and_then(|e| e.hello.as_ref().map(|h| h.name.clone()));
                let name = live_name
                    .or_else(|| paired.map(|p| p.name.clone()))
                    .or_else(|| entry.and_then(|e| e.hello.as_ref().map(|h| h.name.clone())))
                    .or_else(|| entry.and_then(|e| e.found.as_ref().and_then(|f| f.name.clone())))
                    .unwrap_or_else(|| "Phone".to_owned());
                ConnectDevice {
                    id,
                    name,
                    paired: paired.is_some(),
                    connected: entry.is_some_and(|e| e.link.is_some()),
                    state: entry.and_then(|e| e.state.clone()),
                    state_at: entry.and_then(|e| e.state_at),
                    queue: entry.and_then(|e| e.queue.clone()),
                    addons: entry.and_then(|e| e.addons.clone()),
                }
            })
            .collect();

        ConnectSnapshot {
            enabled: self.config.enabled,
            device_name: self.config.device_name.clone(),
            form: self.config.form.clone(),
            last_error: self.last_error.clone(),
            devices,
            pairing: self.pairing.clone(),
        }
    }
}

enum ManagerCmd {
    Scan,
    PairDevice { id: String },
    CancelPairing,
    Send { id: String, message: SessionMessage },
    Broadcast { message: SessionMessage, except: Option<String> },
    SetEnabled { enabled: bool },
    SetName { name: String },
    Shutdown,
}

/// Manages BitChord Connect v1.11 discovery, pairing, and encrypted WebSocket sessions.
pub struct ConnectManager {
    state: Arc<Mutex<SharedState>>,
    cmd_tx: Option<mpsc::UnboundedSender<ManagerCmd>>,
    event_rx: Receiver<ConnectEvent>,
    event_tx: Sender<ConnectEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    next_session: Arc<AtomicU64>,
}

impl ConnectManager {
    pub fn new(data_dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (config, load_err) = StoredConfig::load(&data_dir);
        let (event_tx, event_rx) = unbounded();
        let state = Arc::new(Mutex::new(SharedState {
            data_dir,
            config,
            live: HashMap::new(),
            pairing: None,
            pairing_attempt: 0,
            enabled_gen: 0,
            transfer_watch: None,
            last_error: load_err,
        }));
        Self {
            state,
            cmd_tx: None,
            event_rx,
            event_tx,
            wake,
            next_session: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Starts the background manager actor on the shared Tokio runtime.
    pub fn start(&mut self, backend: &crate::backend::Backend) {
        if self.cmd_tx.is_some() {
            return;
        }
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        self.cmd_tx = Some(cmd_tx);
        let state = Arc::clone(&self.state);
        let event_tx = self.event_tx.clone();
        let wake = Arc::clone(&self.wake);
        let next_session = Arc::clone(&self.next_session);
        let _ = backend.spawn_handle(async move {
            run_manager(state, cmd_rx, event_tx, wake, next_session).await;
        });
    }

    /// Stops the background manager actor and closes any live sessions.
    pub fn stop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(ManagerCmd::Shutdown);
        }
    }

    pub fn snapshot(&self) -> ConnectSnapshot {
        self.state.lock().unwrap().snapshot()
    }

    pub fn device(&self, id: &str) -> Option<ConnectDevice> {
        self.state.lock().unwrap().device(id)
    }

    pub fn is_connected(&self, id: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .live
            .get(id)
            .is_some_and(|e| e.link.is_some())
    }

    pub fn has_connected(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .live
            .values()
            .any(|e| e.link.is_some())
    }

    pub fn take_events(&self, limit: usize) -> Vec<ConnectEvent> {
        let mut out = Vec::new();
        while out.len() < limit {
            match self.event_rx.try_recv() {
                Ok(ev) => out.push(ev),
                Err(_) => break,
            }
        }
        out
    }

    pub fn has_pending_events(&self) -> bool {
        !self.event_rx.is_empty()
    }

    pub fn rescan(&self) {
        self.dispatch(ManagerCmd::Scan);
    }

    pub fn pair_device(&self, id: &str) {
        self.dispatch(ManagerCmd::PairDevice { id: id.to_owned() });
    }

    pub fn cancel_pairing(&self) {
        self.dispatch(ManagerCmd::CancelPairing);
    }

    pub fn watch_transfer(
        &self,
        peer: &str,
        expected_id: Option<&str>,
        expected_position_ms: i64,
        started_at: Instant,
        deadline: Instant,
    ) {
        let mut guard = self.state.lock().unwrap();
        guard.transfer_watch = Some(TransferWatch {
            peer: peer.to_owned(),
            expected_id: expected_id.map(str::to_owned),
            expected_position_ms,
            started_at,
            deadline,
            confirmed: None,
        });
    }

    pub fn clear_transfer_watch(&self) {
        self.state.lock().unwrap().transfer_watch = None;
    }

    /// Whether `peer`'s current live session confirmed the pending transfer.
    pub fn transfer_confirmed(&self, peer: &str) -> bool {
        let guard = self.state.lock().unwrap();
        transfer_confirmed_locked(&guard, peer)
    }

    /// Sends the source release only when the destination's live session is still the
    /// session that confirmed the transfer; returns false if that evidence is stale.
    pub fn release_after_transfer(&self, prev: &str, peer: &str) -> bool {
        let prev_link = {
            let guard = self.state.lock().unwrap();
            if !transfer_confirmed_locked(&guard, peer) {
                return false;
            }
            let prev_link = guard.live.get(prev).and_then(|e| e.link.clone());
            if guard.live.get(prev).is_some_and(|e| e.link.is_none()) {
                return false;
            }
            prev_link
        };
        match prev_link {
            Some(link) => link.send(SessionMessage::Release { stop: true }),
            None => false,
        }
    }

    pub fn is_session_current(&self, id: &str, session_id: u64) -> bool {
        let guard = self.state.lock().unwrap();
        guard.config.enabled
            && guard.config.phones.iter().any(|p| p.id == id)
            && guard
                .live
                .get(id)
                .is_some_and(|e| e.link.as_ref().is_some_and(|l| l.session_id == session_id))
    }

    pub fn forget(&self, id: &str) -> Result<bool, String> {
        let (removed, old_link) = {
            let mut guard = self.state.lock().unwrap();
            let mut candidate = guard.config.clone();
            let before = candidate.phones.len();
            candidate.phones.retain(|p| p.id != id);
            let changed = candidate.phones.len() != before;
            if changed {
                if let Err(e) = candidate.save(&guard.data_dir) {
                    guard.last_error = Some(e.clone());
                    return Err(e);
                }
                guard.config = candidate;
                guard.last_error = None;
            }
            if guard.transfer_watch.as_ref().is_some_and(|w| w.peer == id) {
                guard.transfer_watch = None;
            }
            let link = guard.live.get_mut(id).and_then(|entry| {
                entry.state = None;
                entry.state_at = None;
                entry.queue = None;
                entry.addons = None;
                entry.expect_state = false;
                entry.link.take()
            });
            (changed, link)
        };
        let had_link = old_link.is_some();
        if let Some(link) = old_link {
            link.close();
        }
        if removed || had_link {
            let _ = self.event_tx.send(ConnectEvent::Disconnected {
                id: id.to_owned(),
            });
        }
        (self.wake)();
        Ok(removed)
    }

    pub fn send(&self, id: &str, message: SessionMessage) {
        self.dispatch(ManagerCmd::Send {
            id: id.to_owned(),
            message,
        });
    }

    pub fn broadcast(&self, message: SessionMessage) {
        self.dispatch(ManagerCmd::Broadcast {
            message,
            except: None,
        });
    }

    pub fn broadcast_except(&self, except_id: &str, message: SessionMessage) {
        self.dispatch(ManagerCmd::Broadcast {
            message,
            except: Some(except_id.to_owned()),
        });
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        {
            let mut guard = self.state.lock().unwrap();
            let mut candidate = guard.config.clone();
            candidate.enabled = enabled;
            if let Err(e) = candidate.save(&guard.data_dir) {
                guard.last_error = Some(e.clone());
                return Err(e);
            }
            guard.config = candidate;
            if !enabled {
                guard.enabled_gen = guard.enabled_gen.wrapping_add(1);
            }
            guard.last_error = None;
        }
        self.dispatch(ManagerCmd::SetEnabled { enabled });
        (self.wake)();
        Ok(())
    }

    pub fn set_form(&self, form: &str) -> Result<(), String> {
        let normalized = match form {
            "laptop" => "laptop",
            "desktop" => "desktop",
            _ => return Err("Device form must be laptop or desktop.".to_owned()),
        };
        {
            let mut guard = self.state.lock().unwrap();
            if guard.config.form == normalized {
                return Ok(());
            }
            let mut candidate = guard.config.clone();
            candidate.form = normalized.to_owned();
            if let Err(e) = candidate.save(&guard.data_dir) {
                guard.last_error = Some(e.clone());
                return Err(e);
            }
            guard.config = candidate;
            guard.last_error = None;
        }
        (self.wake)();
        Ok(())
    }

    pub fn set_device_name(&self, name: &str) -> Result<String, String> {
        let trimmed = name.trim();
        let next: String = if trimmed.is_empty() {
            default_device_name()
        } else {
            trimmed.chars().take(64).collect()
        };
        {
            let mut guard = self.state.lock().unwrap();
            let mut candidate = guard.config.clone();
            candidate.device_name = next.clone();
            if let Err(e) = candidate.save(&guard.data_dir) {
                guard.last_error = Some(e.clone());
                return Err(e);
            }
            guard.config = candidate;
            guard.last_error = None;
        }
        self.dispatch(ManagerCmd::SetName { name: next.clone() });
        (self.wake)();
        Ok(next)
    }

    fn dispatch(&self, cmd: ManagerCmd) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }
}

impl Drop for ConnectManager {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(ManagerCmd::Shutdown);
        }
    }
}

async fn run_manager(
    state: Arc<Mutex<SharedState>>,
    mut cmd_rx: mpsc::UnboundedReceiver<ManagerCmd>,
    event_tx: Sender<ConnectEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    next_session: Arc<AtomicU64>,
) {
    let (in_tx, mut in_rx) = mpsc::unbounded_channel::<(String, u64, LinkIncoming)>();
    let (rescan_tx, mut rescan_rx) = mpsc::unbounded_channel::<()>();

    let mut scan_tick = tokio::time::interval(SCAN_INTERVAL);
    scan_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut net_tick = tokio::time::interval(NETWORK_POLL_INTERVAL);
    net_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut last_net = network_signature();
    let mut pairing_cancel: Option<oneshot::Sender<()>> = None;
    let scanning_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dialling: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

    // Trigger an initial scan right away if Connect is enabled.
    if state.lock().unwrap().config.enabled {
        let _ = rescan_tx.send(());
    }

    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else { break };
                match cmd {
                    ManagerCmd::Shutdown => {
                        halt_all(&state, &mut pairing_cancel);
                        break;
                    }
                    ManagerCmd::Scan => {
                        if state.lock().unwrap().config.enabled {
                            trigger_scan(
                                &state,
                                &scanning_flag,
                                &dialling,
                                &in_tx,
                                &event_tx,
                                &wake,
                                &next_session,
                            );
                        }
                    }
                    ManagerCmd::SetEnabled { enabled } => {
                        if enabled {
                            last_net = network_signature();
                            trigger_scan(
                                &state,
                                &scanning_flag,
                                &dialling,
                                &in_tx,
                                &event_tx,
                                &wake,
                                &next_session,
                            );
                        } else {
                            halt_all(&state, &mut pairing_cancel);
                            (wake)();
                        }
                    }
                    ManagerCmd::SetName { name } => {
                        let links: Vec<LinkHandle> = state
                            .lock()
                            .unwrap()
                            .live
                            .values()
                            .filter_map(|e| e.link.clone())
                            .collect();
                        for link in links {
                            link.send(SessionMessage::Device { name: name.clone() });
                        }
                    }
                    ManagerCmd::Send { id, message } => {
                        let link = {
                            let mut guard = state.lock().unwrap();
                            guard.live.get_mut(&id).and_then(|e| {
                                if e.link.is_some() && matches!(message, SessionMessage::Load(_)) {
                                    e.expect_state = true;
                                }
                                e.link.clone()
                            })
                        };
                        if let Some(link) = link {
                            link.send(message);
                        }
                    }
                    ManagerCmd::Broadcast { message, except } => {
                        let links: Vec<LinkHandle> = state
                            .lock()
                            .unwrap()
                            .live
                            .iter()
                            .filter(|(id, _)| except.as_deref() != Some(id.as_str()))
                            .filter_map(|(_, e)| e.link.clone())
                            .collect();
                        for link in links {
                            link.send(message.clone());
                        }
                    }
                    ManagerCmd::CancelPairing => {
                        if let Some(tx) = pairing_cancel.take() {
                            let _ = tx.send(());
                        }
                        {
                            let mut guard = state.lock().unwrap();
                            guard.pairing_attempt = guard.pairing_attempt.wrapping_add(1);
                            guard.pairing = None;
                        }
                        (wake)();
                    }
                    ManagerCmd::PairDevice { id } => {
                        let target = {
                            let guard = state.lock().unwrap();
                            guard.live.get(&id).and_then(|e| {
                                e.found.clone().map(|f| {
                                    let name = e
                                        .hello
                                        .as_ref()
                                        .map(|h| h.name.clone())
                                        .or_else(|| f.name.clone())
                                        .unwrap_or_else(|| "Phone".to_owned());
                                    (f, name)
                                })
                            })
                        };
                        if let Some((found, name)) = target {
                            start_pairing(
                                found,
                                Some(id),
                                name,
                                &state,
                                &mut pairing_cancel,
                                &in_tx,
                                &event_tx,
                                &wake,
                                &next_session,
                            );
                        } else {
                            state.lock().unwrap().pairing = Some(ConnectPairing {
                                device_id: id,
                                name: "Phone".to_owned(),
                                code: None,
                                status: PairingStatus::Failed,
                                message: Some("Phone is no longer reachable. Rescan and try again.".to_owned()),
                            });
                            (wake)();
                        }
                    }
                }
            }
            Some(()) = rescan_rx.recv() => {
                if state.lock().unwrap().config.enabled {
                    trigger_scan(
                        &state,
                        &scanning_flag,
                        &dialling,
                        &in_tx,
                        &event_tx,
                        &wake,
                        &next_session,
                    );
                }
            }
            _ = scan_tick.tick() => {
                let should_scan = {
                    let guard = state.lock().unwrap();
                    guard.config.enabled
                        && guard
                            .config
                            .phones
                            .iter()
                            .any(|p| guard.live.get(&p.id).is_none_or(|e| e.link.is_none()))
                };
                if should_scan {
                    trigger_scan(
                        &state,
                        &scanning_flag,
                        &dialling,
                        &in_tx,
                        &event_tx,
                        &wake,
                        &next_session,
                    );
                }
            }
            _ = net_tick.tick() => {
                let enabled = state.lock().unwrap().config.enabled;
                if enabled {
                    let now_sig = network_signature();
                    if now_sig != last_net {
                        last_net = now_sig;
                        {
                            let mut guard = state.lock().unwrap();
                            guard.live.retain(|_, e| e.link.is_some());
                        }
                        trigger_scan(
                            &state,
                            &scanning_flag,
                            &dialling,
                            &in_tx,
                            &event_tx,
                            &wake,
                            &next_session,
                        );
                    }
                }
            }
            Some((peer_id, session_id, incoming)) = in_rx.recv() => {
                match incoming {
                    LinkIncoming::Message(msg) => {
                        handle_incoming_message(&state, &peer_id, session_id, &msg, &event_tx, &wake);
                    }
                    LinkIncoming::Closed => {
                        let was_active = {
                            let mut guard = state.lock().unwrap();
                            let active = if let Some(entry) = guard.live.get_mut(&peer_id)
                                && entry.link.as_ref().is_some_and(|l| l.session_id == session_id)
                            {
                                entry.link = None;
                                entry.state = None;
                                entry.state_at = None;
                                entry.queue = None;
                                entry.expect_state = false;
                                true
                            } else {
                                false
                            };
                            if active
                                && guard
                                    .transfer_watch
                                    .as_ref()
                                    .is_some_and(|w| w.peer == peer_id)
                            {
                                guard.transfer_watch = None;
                            }
                            active
                        };
                        if was_active {
                            let _ = event_tx.send(ConnectEvent::Disconnected { id: peer_id });
                            (wake)();
                            // Re-scan shortly in case the disconnect was a quick Wi-Fi blip.
                            let tx = rescan_tx.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                                let _ = tx.send(());
                            });
                        }
                    }
                }
            }
        }
    }
}

fn halt_all(state: &Arc<Mutex<SharedState>>, pairing_cancel: &mut Option<oneshot::Sender<()>>) {
    if let Some(tx) = pairing_cancel.take() {
        let _ = tx.send(());
    }
    let mut guard = state.lock().unwrap();
    guard.enabled_gen = guard.enabled_gen.wrapping_add(1);
    guard.pairing_attempt = guard.pairing_attempt.wrapping_add(1);
    guard.transfer_watch = None;
    for entry in guard.live.values_mut() {
        if let Some(link) = entry.link.take() {
            link.close();
        }
    }
    guard.live.clear();
    guard.pairing = None;
}

fn transfer_confirmed_locked(state: &SharedState, peer: &str) -> bool {
    let Some(watch) = state.transfer_watch.as_ref() else {
        return false;
    };
    if watch.peer != peer {
        return false;
    }
    let Some((_, session_id)) = watch.confirmed else {
        return false;
    };
    state
        .live
        .get(peer)
        .and_then(|e| e.link.as_ref())
        .is_some_and(|l| l.session_id == session_id)
}

fn handle_incoming_message(
    state: &Arc<Mutex<SharedState>>,
    peer_id: &str,
    session_id: u64,
    msg: &SessionMessage,
    event_tx: &Sender<ConnectEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
) {
    let received_at = Instant::now();
    let mut valid = false;
    let mut forward = true;
    {
        let mut guard = state.lock().unwrap();
        let live_match = guard
            .live
            .get(peer_id)
            .is_some_and(|e| e.link.as_ref().is_some_and(|l| l.session_id == session_id));
        if live_match {
            valid = true;
            match msg {
                SessionMessage::State(s) => {
                    if let Some(entry) = guard.live.get_mut(peer_id) {
                        // Only forward State to the UI event queue when meaningful state fields
                        // changed; SharedState always holds the latest position/state for mirroring,
                        // so periodic playhead ticks never pile up while the window is minimized.
                        let prev = entry.state.as_ref();
                        let changed = prev.is_none_or(|p| {
                            p.active != s.active
                                || p.playing != s.playing
                                || p.track.as_ref().map(|t| t.id.as_str())
                                    != s.track.as_ref().map(|t| t.id.as_str())
                        });
                        entry.state = Some(s.clone());
                        entry.state_at = Some(received_at);
                        // Always forward the first active State after a Load so handoff confirmation
                        // completes even when active/playing/track.id match the previous State.
                        let expected = s.active && std::mem::take(&mut entry.expect_state);
                        forward = changed || expected;
                    }
                    if s.active
                        && !s.buffering
                        && let Some(watch) = &mut guard.transfer_watch
                        && watch.confirmed.is_none()
                        && watch.peer == peer_id
                        && received_at >= watch.started_at
                        && received_at <= watch.deadline
                        && watch
                            .expected_id
                            .as_ref()
                            .is_none_or(|exp| s.track.as_ref().is_some_and(|t| t.id == *exp))
                        && (s.position_ms - watch.expected_position_ms).abs() <= 15_000
                    {
                        watch.confirmed = Some((received_at, session_id));
                    }
                }
                SessionMessage::Queue(q) => {
                    if let Some(entry) = guard.live.get_mut(peer_id) {
                        entry.queue = Some(q.clone());
                    }
                }
                SessionMessage::Addons { addons } => {
                    if let Some(entry) = guard.live.get_mut(peer_id) {
                        entry.addons = Some(addons.clone());
                    }
                    forward = false;
                }
                SessionMessage::Device { name } => {
                    if let Some(entry) = guard.live.get_mut(peer_id)
                        && let Some(h) = &mut entry.hello
                    {
                        h.name = name.clone();
                    }
                    if let Some(phone) = guard.config.phones.iter_mut().find(|p| p.id == peer_id) {
                        phone.name = name.clone();
                        let _ = guard.config.save(&guard.data_dir);
                    }
                    forward = false;
                }
                SessionMessage::Pong { .. } | SessionMessage::Ready { .. } => {
                    forward = false;
                }
                _ => {}
            }
        }
    }
    if valid {
        if forward {
            let _ = event_tx.send(ConnectEvent::Message {
                from: peer_id.to_owned(),
                session_id,
                message: msg.clone(),
                received_at,
            });
        }
        (wake)();
    }
}

#[allow(clippy::too_many_arguments)]
fn attach_session(
    state: &Arc<Mutex<SharedState>>,
    found: Found,
    handle: LinkHandle,
    new_key: Option<[u8; 32]>,
    expected_enabled_gen: u64,
    expected_pairing_attempt: Option<u64>,
    event_tx: &Sender<ConnectEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
) -> Result<(), String> {
    let peer = handle.peer.clone();
    let id = peer.id.clone();
    let name = peer.name.clone();
    let replaced_old = {
        let mut guard = state.lock().unwrap();
        if !guard.config.enabled || guard.enabled_gen != expected_enabled_gen {
            handle.close();
            return Err("Connect was disabled before the session completed.".to_owned());
        }
        if let Some(attempt) = expected_pairing_attempt
            && guard.pairing_attempt != attempt
        {
            handle.close();
            return Err("Pairing was cancelled before the session completed.".to_owned());
        }
        if new_key.is_none() && !guard.config.phones.iter().any(|p| p.id == id) {
            handle.close();
            return Err("Phone was forgotten before resume completed.".to_owned());
        }
        if let Some(key) = new_key {
            let key_b64 = B64.encode(key);
            let mut candidate = guard.config.clone();
            if let Some(existing) = candidate.phones.iter_mut().find(|p| p.id == id) {
                existing.name = peer.name.clone();
                existing.platform = peer.platform.clone();
                existing.form = peer.form.clone();
                existing.key = key_b64;
                existing.host = Some(found.host.clone());
                existing.port = Some(found.port);
                existing.paired_at = unix_ms();
            } else {
                candidate.phones.push(PairedPhone {
                    id: id.clone(),
                    name: peer.name.clone(),
                    platform: peer.platform.clone(),
                    form: peer.form.clone(),
                    key: key_b64,
                    paired_at: unix_ms(),
                    host: Some(found.host.clone()),
                    port: Some(found.port),
                });
            }
            if let Err(e) = candidate.save(&guard.data_dir) {
                guard.last_error = Some(e.clone());
                handle.close();
                return Err(e);
            }
            guard.config = candidate;
            guard.last_error = None;
        } else if let Some(phone) = guard.config.phones.iter().find(|p| p.id == id) {
            let changed = phone.host.as_deref() != Some(found.host.as_str())
                || phone.port != Some(found.port)
                || phone.name != peer.name;
            if changed {
                let mut candidate = guard.config.clone();
                if let Some(p) = candidate.phones.iter_mut().find(|p| p.id == id) {
                    p.host = Some(found.host.clone());
                    p.port = Some(found.port);
                    p.name = peer.name.clone();
                }
                match candidate.save(&guard.data_dir) {
                    Ok(()) => {
                        guard.config = candidate;
                        guard.last_error = None;
                    }
                    Err(e) => {
                        guard.last_error = Some(e);
                    }
                }
            }
        }

        let entry = guard.live.entry(id.clone()).or_default();
        let old = entry.link.replace(handle.clone());
        entry.found = Some(found);
        entry.hello = Some(PeerMeta {
            name: peer.name.clone(),
        });
        // Registered before activation, so an immediate Closed event is handled.
        handle.activate();
        old
    };

    if let Some(old) = replaced_old {
        old.close();
    }
    handle.send(SessionMessage::AddonsRequest {});
    if new_key.is_some() {
        let _ = event_tx.send(ConnectEvent::Paired { name });
    }
    let _ = event_tx.send(ConnectEvent::Connected { id });
    (wake)();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn trigger_scan(
    state: &Arc<Mutex<SharedState>>,
    scanning_flag: &Arc<std::sync::atomic::AtomicBool>,
    dialling: &Arc<Mutex<HashSet<String>>>,
    in_tx: &mpsc::UnboundedSender<(String, u64, LinkIncoming)>,
    event_tx: &Sender<ConnectEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
    next_session: &Arc<AtomicU64>,
) {
    if scanning_flag
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let state = Arc::clone(state);
    let scanning_flag = Arc::clone(scanning_flag);
    let dialling = Arc::clone(dialling);
    let in_tx = in_tx.clone();
    let event_tx = event_tx.clone();
    let wake = Arc::clone(wake);
    let next_session = Arc::clone(next_session);

    tokio::spawn(async move {
        let (own, remembered, connected_ids) = {
            let guard = state.lock().unwrap();
            let remembered: Vec<Found> = guard
                .config
                .phones
                .iter()
                .filter(|p| guard.live.get(&p.id).is_none_or(|e| e.link.is_none()))
                .filter_map(|p| {
                    p.host.as_ref().map(|h| Found {
                        id: Some(p.id.clone()),
                        name: Some(p.name.clone()),
                        host: h.clone(),
                        port: p.port.unwrap_or(CONNECT_DEFAULT_PORT),
                        via: discovery::FoundVia::Remembered,
                    })
                })
                .collect();
            let connected: HashSet<String> = guard
                .live
                .iter()
                .filter_map(|(id, e)| e.link.as_ref().map(|_| id.clone()))
                .collect();
            (guard.own(), remembered, connected)
        };

        let (mdns_found, gw_ips) = tokio::join!(browse(Duration::from_millis(1500)), gateways());

        let mut candidates: Vec<Found> = Vec::new();
        let mut seen_addr: HashSet<String> = HashSet::new();

        for item in remembered.into_iter().chain(mdns_found.into_iter()) {
            if item
                .id
                .as_ref()
                .is_some_and(|id| connected_ids.contains(id))
            {
                continue;
            }
            let key = format!("{}:{}", item.host, item.port);
            if seen_addr.insert(key) {
                candidates.push(item);
            }
        }
        for gw in gw_ips {
            let key = format!("{gw}:{CONNECT_DEFAULT_PORT}");
            if seen_addr.insert(key) {
                candidates.push(Found {
                    id: None,
                    name: None,
                    host: gw,
                    port: CONNECT_DEFAULT_PORT,
                    via: discovery::FoundVia::Gateway,
                });
            }
        }

        let mut probe_tasks = Vec::with_capacity(candidates.len());
        for cand in candidates {
            let addr_key = format!("{}:{}", cand.host, cand.port);
            {
                let mut d = dialling.lock().unwrap();
                if !d.insert(addr_key.clone()) {
                    continue;
                }
            }
            let state = Arc::clone(&state);
            let dialling = Arc::clone(&dialling);
            let own = own.clone();
            let in_tx = in_tx.clone();
            let event_tx = event_tx.clone();
            let wake = Arc::clone(&wake);
            let next_session = Arc::clone(&next_session);

            probe_tasks.push(tokio::spawn(async move {
                probe_candidate(cand, &own, &state, &in_tx, &event_tx, &wake, &next_session).await;
                dialling.lock().unwrap().remove(&addr_key);
            }));
        }

        for t in probe_tasks {
            let _ = t.await;
        }

        scanning_flag.store(false, Ordering::Release);
        (wake)();
    });
}

async fn probe_candidate(
    found: Found,
    own: &OwnIdentity,
    state: &Arc<Mutex<SharedState>>,
    in_tx: &mpsc::UnboundedSender<(String, u64, LinkIncoming)>,
    event_tx: &Sender<ConnectEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
    next_session: &Arc<AtomicU64>,
) {
    let Ok(greeting) = greet(&found.host, found.port, own, Duration::from_secs(3)).await else {
        return;
    };
    let peer = greeting.hello.clone();
    let (paired_key, enabled_gen): (Option<[u8; 32]>, u64) = {
        let mut guard = state.lock().unwrap();
        if !guard.config.enabled {
            return;
        }
        // Record discovered phone regardless of whether it's paired yet.
        let entry = guard.live.entry(peer.id.clone()).or_default();
        if entry.link.is_some() {
            return;
        }
        entry.found = Some(Found {
            id: Some(peer.id.clone()),
            name: Some(peer.name.clone()),
            host: found.host.clone(),
            port: found.port,
            via: found.via,
        });
        entry.hello = Some(PeerMeta {
            name: peer.name.clone(),
        });

        // Never delete a saved pairing key on an unauthenticated `known == Some(false)` or
        // resume failure: keep the stored key until the user explicitly chooses Forget or re-pairs.
        let phone_key = if peer.known == Some(true) {
            guard
                .config
                .phones
                .iter()
                .find(|p| p.id == peer.id)
                .and_then(|p| B64.decode(p.key.as_bytes()).ok())
                .and_then(|raw| <[u8; 32]>::try_from(raw).ok())
        } else {
            None
        };
        (phone_key, guard.enabled_gen)
    };
    (wake)();

    if let Some(key) = paired_key {
        let session_id = next_session.fetch_add(1, Ordering::AcqRel);
        if let Ok(handle) = resume(greeting, &key, own, session_id, in_tx.clone()).await {
            let _ = attach_session(state, found, handle, None, enabled_gen, None, event_tx, wake);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_pairing(
    found: Found,
    known_id: Option<String>,
    display_name: String,
    state: &Arc<Mutex<SharedState>>,
    pairing_cancel: &mut Option<oneshot::Sender<()>>,
    in_tx: &mpsc::UnboundedSender<(String, u64, LinkIncoming)>,
    event_tx: &Sender<ConnectEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
    next_session: &Arc<AtomicU64>,
) {
    if let Some(prev) = pairing_cancel.take() {
        let _ = prev.send(());
    }
    let (cancel_tx, cancel_rx) = oneshot::channel();
    *pairing_cancel = Some(cancel_tx);

    let (own, attempt, enabled_gen) = {
        let mut guard = state.lock().unwrap();
        guard.pairing_attempt = guard.pairing_attempt.wrapping_add(1);
        let attempt = guard.pairing_attempt;
        guard.pairing = Some(ConnectPairing {
            device_id: known_id.unwrap_or_default(),
            name: display_name,
            code: None,
            status: PairingStatus::Connecting,
            message: None,
        });
        (guard.own(), attempt, guard.enabled_gen)
    };
    (wake)();

    let state = Arc::clone(state);
    let in_tx = in_tx.clone();
    let event_tx = event_tx.clone();
    let wake = Arc::clone(wake);
    let next_session = Arc::clone(next_session);

    tokio::spawn(async move {
        let greeting = match greet(&found.host, found.port, &own, Duration::from_secs(4)).await {
            Ok(g) => g,
            Err(e) => {
                let mut guard = state.lock().unwrap();
                if guard.pairing_attempt == attempt
                    && let Some(p) = &mut guard.pairing
                {
                    p.status = PairingStatus::Failed;
                    p.message = Some(e.to_string());
                }
                (wake)();
                return;
            }
        };

        let peer = greeting.hello.clone();
        // If already paired and phone still remembers us, just resume!
        let existing_key: Option<[u8; 32]> = {
            let mut guard = state.lock().unwrap();
            if guard.pairing_attempt != attempt
                || !guard.config.enabled
                || guard.enabled_gen != enabled_gen
            {
                return;
            }
            if let Some(p) = &mut guard.pairing {
                p.device_id = peer.id.clone();
                p.name = peer.name.clone();
            }
            if peer.known == Some(true) {
                guard
                    .config
                    .phones
                    .iter()
                    .find(|p| p.id == peer.id)
                    .and_then(|p| B64.decode(p.key.as_bytes()).ok())
                    .and_then(|raw| <[u8; 32]>::try_from(raw).ok())
            } else {
                None
            }
        };

        let session_id = next_session.fetch_add(1, Ordering::AcqRel);
        if let Some(key) = existing_key {
            match resume(greeting, &key, &own, session_id, in_tx.clone()).await {
                Ok(handle) => {
                    let attached = attach_session(
                        &state,
                        found,
                        handle,
                        None,
                        enabled_gen,
                        Some(attempt),
                        &event_tx,
                        &wake,
                    );
                    let mut guard = state.lock().unwrap();
                    if guard.pairing_attempt == attempt
                        && let Some(p) = &mut guard.pairing
                    {
                        match attached {
                            Ok(()) => {
                                p.status = PairingStatus::Paired;
                                p.message = Some(format!("Connected to {}", peer.name));
                            }
                            Err(err) => {
                                p.status = PairingStatus::Failed;
                                p.message = Some(err);
                            }
                        }
                    }
                    (wake)();
                    return;
                }
                Err(e) => {
                    let mut guard = state.lock().unwrap();
                    if guard.pairing_attempt == attempt
                        && let Some(p) = &mut guard.pairing
                    {
                        p.status = PairingStatus::Failed;
                        p.message = Some(e.to_string());
                    }
                    (wake)();
                    return;
                }
            }
        }

        let state_code = Arc::clone(&state);
        let wake_code = Arc::clone(&wake);
        let result = pair(
            greeting,
            &own,
            session_id,
            move |code| {
                let mut guard = state_code.lock().unwrap();
                if guard.pairing_attempt == attempt
                    && let Some(p) = &mut guard.pairing
                {
                    p.code = Some(code);
                    p.status = PairingStatus::Waiting;
                    p.message = Some("Confirm this code on your phone.".to_owned());
                }
                (wake_code)();
            },
            cancel_rx,
            in_tx,
        )
        .await;

        match result {
            Ok((handle, key)) => {
                let attached = attach_session(
                    &state,
                    found,
                    handle,
                    Some(key),
                    enabled_gen,
                    Some(attempt),
                    &event_tx,
                    &wake,
                );
                let mut guard = state.lock().unwrap();
                if guard.pairing_attempt == attempt
                    && let Some(p) = &mut guard.pairing
                {
                    match attached {
                        Ok(()) => {
                            p.status = PairingStatus::Paired;
                            p.message = Some(format!("Paired with {}", peer.name));
                        }
                        Err(err) => {
                            p.status = PairingStatus::Failed;
                            p.message = Some(err);
                        }
                    }
                }
                (wake)();
            }
            Err(HandshakeError::Cancelled) => {
                let mut guard = state.lock().unwrap();
                if guard.pairing_attempt == attempt {
                    guard.pairing = None;
                }
                (wake)();
            }
            Err(HandshakeError::Declined) => {
                let mut guard = state.lock().unwrap();
                if guard.pairing_attempt == attempt
                    && let Some(p) = &mut guard.pairing
                {
                    p.status = PairingStatus::Declined;
                    p.message = Some("Pairing was declined on the phone.".to_owned());
                }
                (wake)();
            }
            Err(e) => {
                let mut guard = state.lock().unwrap();
                if guard.pairing_attempt == attempt
                    && let Some(p) = &mut guard.pairing
                {
                    p.status = PairingStatus::Failed;
                    p.message = Some(e.to_string());
                }
                (wake)();
            }
        }
    });
}
