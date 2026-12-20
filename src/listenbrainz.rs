//! ListenBrainz scrobbling: "playing_now" when a song starts, and a listen submission
//! once it has played half its length or 4 minutes (songs under 30 s don't count).
//!
//! Unlike Last.fm, ListenBrainz requires no build-time developer API key: every account
//! authenticates with its own User Token (`Authorization: Token <token>`), captured
//! either through the embedded sign-in window (`login::Site::ListenBrainz`) or pasted
//! directly in Settings › Connections, validated via `/1/validate-token`, and kept in
//! the OS credential store. Listens that fail to send wait in `listenbrainz_queue.json`.

use std::path::{Path, PathBuf};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use crate::lastfm::Scrobble;

const ROOT: &str = "https://api.listenbrainz.org/1";
const VAULT: &str = "listenbrainz";
const QUEUE_FILE: &str = "listenbrainz_queue.json";
const BATCH: usize = 100;

#[derive(Serialize, Deserialize)]
struct SavedQueue {
    user: String,
    items: Vec<Scrobble>,
}

struct Session {
    name: String,
    token: String,
}

struct State {
    session: Option<Session>,
    session_gen: u64,
    data_dir: PathBuf,
    queue: Vec<Scrobble>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        session: None,
        session_gen: 0,
        data_dir: PathBuf::new(),
        queue: Vec::new(),
    })
});
static SESSION_PRESENT: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize, Default)]
struct SavedQueues {
    #[serde(default)]
    queues: BTreeMap<String, Vec<Scrobble>>,
}
/// One send at a time, so a queued listen never goes out twice.
static SENDING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);

/// Load the saved ListenBrainz session and any queued listens still waiting to be sent.
pub fn init(data_dir: &Path) {
    let session = crate::vault::get(VAULT, data_dir).and_then(|b| {
        let s = String::from_utf8(b).ok()?;
        let mut lines = s.split('\n');
        let name = lines.next()?.trim().to_owned();
        let token = lines.next()?.trim().to_owned();
        if name.is_empty() || token.is_empty() {
            return None;
        }
        Some(Session { name, token })
    });
    let queue = session
        .as_ref()
        .map(|s| load_queue_for(data_dir, &s.name))
        .unwrap_or_default();
    let mut st = STATE.lock().unwrap();
    let next_gen = st.session_gen.wrapping_add(1);
    *st = State {
        session,
        session_gen: next_gen,
        data_dir: data_dir.to_owned(),
        queue,
    };
    SESSION_PRESENT.store(st.session.is_some(), Ordering::Release);
}

/// The signed-in ListenBrainz username.
pub fn user() -> Option<String> {
    STATE.lock().unwrap().session.as_ref().map(|s| s.name.clone())
}

/// Whether a ListenBrainz session is currently signed in (lock-free).
pub fn session_present() -> bool {
    SESSION_PRESENT.load(Ordering::Acquire)
}

pub fn sign_out() {
    let mut st = STATE.lock().unwrap();
    clear_session_locked(&mut st);
    SESSION_PRESENT.store(false, Ordering::Release);
}

fn sign_out_if_gen(expected_gen: u64) {
    let mut st = STATE.lock().unwrap();
    if st.session_gen == expected_gen {
        clear_session_locked(&mut st);
    }
}

fn clear_session_locked(st: &mut State) {
    let user = st.session.as_ref().map(|s| s.name.clone());
    st.session = None;
    st.session_gen = st.session_gen.wrapping_add(1);
    st.queue.clear();
    // Remove this account's queued listens, retaining any other accounts' queues.
    if let Some(u) = user {
        let mut queues = load_all_queues(&st.data_dir);
        queues.remove(&u);
        let path = st.data_dir.join(QUEUE_FILE);
        if queues.is_empty() {
            let _ = std::fs::remove_file(path);
        } else if let Ok(json) = serde_json::to_vec(&SavedQueues { queues }) {
            let tmp = path.with_extension("json.tmp");
            let _ = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path));
            let _ = std::fs::remove_file(&tmp);
        }
    }
    crate::vault::delete(VAULT, &st.data_dir);
    SESSION_PRESENT.store(false, Ordering::Release);
}

/// Validate a ListenBrainz User Token via `/1/validate-token` and persist it in the OS vault.
pub async fn sign_in_with_token(http: &reqwest::Client, raw_token: &str) -> anyhow::Result<String> {
    let token = raw_token.trim();
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        anyhow::bail!("Enter a valid ListenBrainz user token.");
    }
    let resp = http
        .get(format!("{ROOT}/validate-token"))
        .header("Authorization", format!("Token {token}"))
        .timeout(Duration::from_secs(20))
        .send()
        .await?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let name = parse_validated_user(status.as_u16(), &v)?;
    let data_dir = STATE.lock().unwrap().data_dir.clone();
    crate::vault::set(VAULT, &data_dir, format!("{name}\n{token}").as_bytes())?;
    let mut st = STATE.lock().unwrap();
    let same_user = st.session.as_ref().is_some_and(|s| s.name == name);
    if !same_user {
        st.queue = load_queue_for(&st.data_dir, &name);
    }
    st.session = Some(Session {
        name: name.clone(),
        token: token.to_owned(),
    });
    st.session_gen = st.session_gen.wrapping_add(1);
    SESSION_PRESENT.store(true, Ordering::Release);
    log::info!("listenbrainz: signed in as {name}");
    Ok(name)
}

fn parse_validated_user(status: u16, body: &Value) -> anyhow::Result<String> {
    if status == 401 || body["valid"].as_bool() == Some(false) {
        anyhow::bail!("ListenBrainz token is invalid or revoked.");
    }
    if !(200..300).contains(&status) {
        let msg = body["error"].as_str().unwrap_or("request failed");
        anyhow::bail!("ListenBrainz error {status}: {msg}");
    }
    if body["valid"].as_bool() != Some(true) {
        anyhow::bail!("Unexpected response from ListenBrainz.");
    }
    let name = body["user_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("ListenBrainz did not return a username."))?;
    Ok(name.to_owned())
}

fn track_metadata(s: &Scrobble) -> Value {
    let mut info = serde_json::Map::new();
    info.insert("media_player".to_owned(), json!("BitChord"));
    info.insert("submission_client".to_owned(), json!("BitChord"));
    info.insert(
        "submission_client_version".to_owned(),
        json!(env!("CARGO_PKG_VERSION")),
    );
    if let Some(secs) = s.duration {
        info.insert("duration_ms".to_owned(), json!(u64::from(secs) * 1000));
    }
    let mut meta = serde_json::Map::new();
    meta.insert("artist_name".to_owned(), json!(s.artist));
    meta.insert("track_name".to_owned(), json!(s.track));
    if let Some(album) = &s.album
        && !album.is_empty()
    {
        meta.insert("release_name".to_owned(), json!(album));
    }
    meta.insert("additional_info".to_owned(), Value::Object(info));
    Value::Object(meta)
}

fn build_playing_now_payload(s: &Scrobble) -> Value {
    json!({
        "listen_type": "playing_now",
        "payload": [{
            "track_metadata": track_metadata(s),
        }],
    })
}

fn build_scrobble_payload(batch: &[Scrobble]) -> Value {
    let listen_type = if batch.len() == 1 { "single" } else { "import" };
    let items: Vec<Value> = batch
        .iter()
        .map(|s| {
            json!({
                "listened_at": s.timestamp,
                "track_metadata": track_metadata(s),
            })
        })
        .collect();
    json!({
        "listen_type": listen_type,
        "payload": items,
    })
}

pub async fn now_playing(http: &reqwest::Client, s: &Scrobble, snapshot: Option<(u64, String)>) {
    let Some((session_gen, token)) = snapshot else { return };
    {
        let st = STATE.lock().unwrap();
        if st.session_gen != session_gen || st.session.is_none() {
            return;
        }
    }
    let body = build_playing_now_payload(s);
    match http
        .post(format!("{ROOT}/submit-listens"))
        .header("Authorization", format!("Token {token}"))
        .json(&body)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            log::debug!("listenbrainz: now playing {} - {}", s.artist, s.track);
        }
        Ok(resp) if resp.status().as_u16() == 401 => {
            log::warn!("listenbrainz: token revoked during now_playing; signing out");
            sign_out_if_gen(session_gen);
        }
        Ok(resp) => {
            log::warn!("listenbrainz: now_playing HTTP {}", resp.status());
        }
        Err(e) => {
            log::warn!("listenbrainz: now_playing failed: {e:#}");
        }
    }
}

/// Submit `s`, along with any earlier listens still queued offline.
pub async fn scrobble(http: &reqwest::Client, s: Scrobble, snapshot: Option<(u64, String)>) {
    let Some((session_gen, token)) = snapshot else { return };
    {
        let mut st = STATE.lock().unwrap();
        if st.session_gen != session_gen || st.session.is_none() {
            return;
        }
        st.queue.push(s);
        if let Err(e) = save_queue(&st) {
            log::warn!("listenbrainz: failed to save queue: {e:#}");
        }
    }
    let _sending = SENDING.lock().await;
    let mut batch_limit = BATCH;
    loop {
        let batch: Vec<Scrobble> = {
            let st = STATE.lock().unwrap();
            if st.session_gen != session_gen || st.session.is_none() {
                break;
            }
            st.queue.iter().take(batch_limit).cloned().collect()
        };
        if batch.is_empty() {
            break;
        }
        let body = build_scrobble_payload(&batch);
        match http
            .post(format!("{ROOT}/submit-listens"))
            .header("Authorization", format!("Token {token}"))
            .json(&body)
            .timeout(Duration::from_secs(20))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                log::info!("listenbrainz: submitted {} listen(s)", batch.len());
                if !drain_matching_batch(session_gen, &batch) {
                    break;
                }
                batch_limit = BATCH;
            }
            Ok(resp) if resp.status().as_u16() == 401 => {
                log::warn!("listenbrainz: token no longer valid; signing out");
                sign_out_if_gen(session_gen);
                break;
            }
            Ok(resp) if resp.status().as_u16() == 400 => {
                if batch.len() > 1 {
                    batch_limit = (batch.len() / 2).max(1);
                    log::warn!(
                        "listenbrainz: server rejected batch of {} with HTTP 400; retrying with batch size {}",
                        batch.len(),
                        batch_limit
                    );
                } else {
                    log::warn!("listenbrainz: server rejected malformed listen with HTTP 400; dropping it");
                    if !drain_matching_batch(session_gen, &batch) {
                        break;
                    }
                    batch_limit = BATCH;
                }
            }
            Ok(resp) => {
                log::warn!(
                    "listenbrainz: submit HTTP {}, keeping {} for later",
                    resp.status(),
                    batch.len()
                );
                let st = STATE.lock().unwrap();
                if st.session_gen == session_gen
                    && let Err(e) = save_queue(&st)
                {
                    log::warn!("listenbrainz: failed to save queue: {e:#}");
                }
                break;
            }
            Err(e) => {
                log::warn!(
                    "listenbrainz: submit failed, keeping {} for later: {e:#}",
                    batch.len()
                );
                let st = STATE.lock().unwrap();
                if st.session_gen == session_gen
                    && let Err(e) = save_queue(&st)
                {
                    log::warn!("listenbrainz: failed to save queue: {e:#}");
                }
                break;
            }
        }
    }
}

pub fn session_snapshot() -> Option<(u64, String)> {
    let st = STATE.lock().unwrap();
    st.session.as_ref().map(|s| (st.session_gen, s.token.clone()))
}

fn drain_matching_batch(expected_gen: u64, batch: &[Scrobble]) -> bool {
    let mut st = STATE.lock().unwrap();
    drain_matching_batch_locked(&mut st, expected_gen, batch)
}

fn drain_matching_batch_locked(st: &mut State, expected_gen: u64, batch: &[Scrobble]) -> bool {
    if st.session_gen != expected_gen || st.queue.len() < batch.len() || st.queue[..batch.len()] != *batch {
        return false;
    }
    st.queue.drain(..batch.len());
    if let Err(e) = save_queue(st) {
        log::warn!("listenbrainz: failed to save queue: {e:#}");
    }
    true
}

fn load_all_queues(data_dir: &Path) -> BTreeMap<String, Vec<Scrobble>> {
    let bytes = match std::fs::read(data_dir.join(QUEUE_FILE)) {
        Ok(b) => b,
        Err(_) => return BTreeMap::new(),
    };
    // Old single-account format first, for backward compatibility.
    if let Ok(saved) = serde_json::from_slice::<SavedQueue>(&bytes) {
        let mut m = BTreeMap::new();
        m.insert(saved.user, saved.items);
        return m;
    }
    serde_json::from_slice::<SavedQueues>(&bytes)
        .map(|s| s.queues)
        .unwrap_or_default()
}

fn load_queue_for(data_dir: &Path, user: &str) -> Vec<Scrobble> {
    load_all_queues(data_dir).remove(user).unwrap_or_default()
}

fn save_queue(st: &State) -> Result<(), std::io::Error> {
    let path = st.data_dir.join(QUEUE_FILE);
    let Some(user) = st.session.as_ref().map(|s| s.name.clone()) else {
        // No active session: leave any persisted queues intact for later recovery.
        return Ok(());
    };
    let mut queues = load_all_queues(&st.data_dir);
    if st.queue.is_empty() {
        queues.remove(&user);
    } else {
        queues.insert(user, st.queue.clone());
    }
    if queues.is_empty() {
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    } else {
        let json = serde_json::to_vec(&SavedQueues { queues })
            .map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &json).and_then(|_| std::fs::rename(&tmp, &path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Scrobble {
        Scrobble {
            artist: "Threesixty Skatepunk".to_owned(),
            track: "Serein".to_owned(),
            album: Some("Serein".to_owned()),
            duration: Some(240),
            timestamp: 1_766_100_000,
        }
    }

    #[test]
    fn playing_now_payload_omits_listened_at_and_includes_duration_ms() {
        let body = build_playing_now_payload(&sample());
        assert_eq!(body["listen_type"], "playing_now");
        assert!(body["payload"][0].get("listened_at").is_none());
        assert_eq!(body["payload"][0]["track_metadata"]["artist_name"], "Threesixty Skatepunk");
        assert_eq!(body["payload"][0]["track_metadata"]["track_name"], "Serein");
        assert_eq!(body["payload"][0]["track_metadata"]["release_name"], "Serein");
        assert_eq!(body["payload"][0]["track_metadata"]["additional_info"]["duration_ms"], 240_000);
        assert_eq!(body["payload"][0]["track_metadata"]["additional_info"]["media_player"], "BitChord");
    }

    #[test]
    fn scrobble_payload_uses_single_for_one_and_import_for_many() {
        let one = build_scrobble_payload(&[sample()]);
        assert_eq!(one["listen_type"], "single");
        assert_eq!(one["payload"][0]["listened_at"], 1_766_100_000);

        let two = build_scrobble_payload(&[sample(), sample()]);
        assert_eq!(two["listen_type"], "import");
        assert_eq!(two["payload"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn validate_response_checks_valid_flag_and_username() {
        let ok = json!({"code": 200, "message": "Token valid.", "valid": true, "user_name": "kagefortysix"});
        assert_eq!(parse_validated_user(200, &ok).unwrap(), "kagefortysix");

        let bad = json!({"code": 200, "message": "Token invalid.", "valid": false});
        assert!(parse_validated_user(200, &bad).is_err());
        assert!(parse_validated_user(401, &json!({})).is_err());
    }

    #[test]
    fn stale_batch_drain_is_ignored_without_panicking() {
        let dir = std::env::temp_dir().join(format!("bitchord-lb-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let item = sample();
        let mut st = State {
            session: None,
            session_gen: 2,
            data_dir: dir.clone(),
            queue: Vec::new(),
        };
        assert!(!drain_matching_batch_locked(&mut st, 1, std::slice::from_ref(&item)));

        // Replacement session with a different queued listen is untouched by stale completion.
        let mut other = sample();
        other.track = "Replacement".to_owned();
        st.session = Some(Session { name: "u2".to_owned(), token: "t2".to_owned() });
        st.queue.push(other.clone());
        assert!(!drain_matching_batch_locked(&mut st, 1, std::slice::from_ref(&item)));
        assert_eq!(st.queue, vec![other.clone()]);

        // Matching generation + batch drains cleanly.
        assert!(drain_matching_batch_locked(&mut st, 2, std::slice::from_ref(&other)));
        assert!(st.queue.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_queue_binds_to_account_and_replaces_atomically() {
        let dir = std::env::temp_dir().join(format!("bitchord-lb-atomic-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let st = State {
            session: Some(Session { name: "alice".to_owned(), token: "tok-a".to_owned() }),
            session_gen: 1,
            data_dir: dir.clone(),
            queue: vec![sample()],
        };
        save_queue(&st).unwrap();
        let path = dir.join(QUEUE_FILE);
        assert_eq!(load_queue_for(&dir, "alice"), st.queue);
        assert!(load_queue_for(&dir, "bob").is_empty());
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
