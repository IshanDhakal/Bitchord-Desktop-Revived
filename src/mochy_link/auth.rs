//! How paired devices prove a call is theirs, the Mochy Link protocol's `LinkAuth`:
//! an HMAC with the time and a nonce so a copied call is no good, and pairing
//! never sends the key. Ported from Mochy so its phone app pairs with this app.

use super::http::{equal_secret, percent_decode_path, Request};
use base64::Engine;
use hmac::{Hmac, Mac};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{ecdh::EphemeralSecret, PublicKey};
use p256::elliptic_curve::rand_core::OsRng;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

pub const HEADER: &str = "x-mochy-auth";
// A turned away call says who turned it away, why, and the time there, so the
// caller only unpairs when its own partner says it doesn't know it.
pub const REFUSED_BY: &str = "x-mochy-id";
pub const REFUSED_FOR: &str = "x-mochy-reason";
pub const REFUSED_AT: &str = "x-mochy-time";
// The header protocol 1 carried the key itself in, only looked for so an old
// device is told to update instead of being unpaired.
pub const OLD_KEY_HEADER: &str = "x-mochy-key";
const SCHEME: &str = "v2";
// A phone's clock and this computer's can drift a little, and past this the call
// is turned away.
const WINDOW_MS: i64 = 10 * 60_000;
// A song or cover link a player opens stays good this long, longer than any song takes.
pub const LINK_GOOD_FOR_MS: i64 = 12 * 60 * 60_000;
const LINK_FIELDS: [&str; 3] = ["d", "e", "s"];
const SEEN_KEPT: usize = 2048;
// The hard safety limit on remembered nonces: past it, calls are turned away
// rather than an entry that still guards a valid timestamp being forgotten.
// The DER head java puts in front of a P-256 point when it writes a public key out.
const SPKI_P256_HEAD: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
    0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_hex(len: usize) -> Result<String, getrandom::Error> {
    let mut bytes = vec![0u8; len];
    getrandom::fill(&mut bytes)?;
    Ok(hex(&bytes))
}

// The call written out the one way both sides agree on, so what's signed is
// what's checked.
fn canonical(method: &str, path: &str, query: &HashMap<String, String>, time: i64, nonce: &str, body: &[u8]) -> String {
    let fields: BTreeMap<&str, &str> = query
        .iter()
        .filter(|(k, _)| !LINK_FIELDS.contains(&k.as_str()))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let fields = fields.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join("&");
    let body_hash = hex(Sha256::digest(body).as_slice());
    [method.to_ascii_uppercase(), path.to_string(), fields, time.to_string(), nonce.to_string(), body_hash].join("\n")
}

fn sign(key: &str, text: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("hmac takes any key length");
    mac.update(text.as_bytes());
    hex(&mac.finalize().into_bytes())
}

/// The header for one call to a paired device, made fresh each time from the url
/// and body it's about to send. `skew` is how far the other side's clock runs
/// ahead of this one's, learned when it turned a call away for the time.
/// No header comes back when the nonce can't be made — a repeated one would
/// only be turned away as a copy anyway.
pub fn header(me: &str, key: &str, method: &str, url: &str, body: &[u8], skew_ms: i64) -> Result<String, getrandom::Error> {
    let parsed = url::Url::parse(url).ok();
    let path = parsed.as_ref().map(|u| percent_decode_path(u.path())).unwrap_or_default();
    let query: HashMap<String, String> = parsed.map(|u| u.query_pairs().into_owned().collect()).unwrap_or_default();
    let time = now_ms() + skew_ms;
    let nonce = random_hex(12)?;
    let mac = sign(key, &canonical(method, &path, &query, time, &nonce, body));
    Ok(format!("{} {} {} {} {}", SCHEME, me, time, nonce, mac))
}

/// The query for a link a player opens with no header of ours, only the path is
/// signed so a range or a head request is fine.
pub fn signed_query(id: &str, key: &str, path: &str, expires_at: i64) -> String {
    let mac = sign(key, &canonical("GET", path, &HashMap::new(), expires_at, "", &[]));
    let id: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
    format!("d={}&e={}&s={}", id, expires_at, mac)
}

/// Why a call was turned away, and only `Unknown` means the caller isn't paired
/// here any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Unsigned,
    Clock,
    Unknown,
    Signature,
    Replay,
}

impl Refusal {
    pub fn word(self) -> &'static str {
        match self {
            Refusal::Unsigned => "unsigned",
            Refusal::Clock => "clock",
            Refusal::Unknown => "unknown",
            Refusal::Signature => "signature",
            Refusal::Replay => "replay",
        }
    }
}

/// One per server, remembering the nonces it has seen so a copied call can't
/// run twice.
#[derive(Default)]
pub struct Verifier {
    seen: HashSet<String>,
    /// The nonces in the order they came, each with its timestamp: an entry
    /// is only forgotten once no call carrying its time can pass the window.
    order: VecDeque<(String, i64)>,
}

impl Verifier {
    /// The sender's id when the call checks out against the key `key_of` gives
    /// for that id, and why not otherwise.
    pub fn verify(&mut self, request: &Request, key_of: impl Fn(&str) -> Option<String>) -> Result<String, Refusal> {
        if request.query.contains_key("s") {
            return verify_link(request, key_of);
        }
        let header = request.header(HEADER).ok_or(Refusal::Unsigned)?;
        let parts: Vec<&str> = header.split(' ').collect();
        if parts.len() != 5 || parts[0] != SCHEME {
            return Err(Refusal::Unsigned);
        }
        let (id, nonce) = (parts[1], parts[3]);
        let key = key_of(id).ok_or(Refusal::Unknown)?;
        let time: i64 = parts[2].parse().map_err(|_| Refusal::Unsigned)?;
        // The distance, not the difference: a wild time near i64's ends would
        // overflow the subtraction on one side or the other.
        if now_ms().abs_diff(time) > WINDOW_MS.unsigned_abs() {
            return Err(Refusal::Clock);
        }
        let expected = sign(&key, &canonical(&request.method, &request.path, &request.query, time, nonce, &request.body));
        if !equal_secret(&expected, parts[4]) {
            return Err(Refusal::Signature);
        }
        // The same call twice is a copy, the first one already ran.
        let seen = format!("{}:{}", id, nonce);
        if !self.seen.insert(seen.clone()) {
            return Err(Refusal::Replay);
        }
        let now = now_ms();
        // A nonce guards its request's whole accepted window, so entries leave
        // only once no call carrying their time can pass the clock any more:
        // forgetting one earlier would open the door to a copy of it. The
        // sweep runs over the whole queue, not just its front — a call whose
        // time runs ahead of this clock can sit at the front while the ones
        // behind it expire, so the front alone never says what is still live.
        // Only the past edge of the window drops an entry: a time ahead of
        // this clock may yet be lived through (a clock stepped back would
        // otherwise forget a nonce whose copy passes again once it steps
        // forward), and one exactly at the edge can still be a copy.
        let mut keep = VecDeque::with_capacity(self.order.len());
        while let Some((nonce, at)) = self.order.pop_front() {
            if now.saturating_sub(at) > WINDOW_MS {
                self.seen.remove(&nonce);
            } else {
                keep.push_back((nonce, at));
            }
        }
        self.order = keep;
        if self.order.len() >= SEEN_KEPT {
            // A cache full of entries still inside their windows turns the new
            // call away rather than evict one to make room — and the entry is
            // taken back out, since this call didn't run and its nonce may
            // still be its own first arrival once there is room.
            self.seen.remove(&seen);
            return Err(Refusal::Replay);
        }
        self.order.push_back((seen, time));
        Ok(id.to_string())
    }
}

fn verify_link(request: &Request, key_of: impl Fn(&str) -> Option<String>) -> Result<String, Refusal> {
    let id = request.query.get("d").ok_or(Refusal::Unsigned)?;
    let expires_at: i64 = request.query.get("e").and_then(|e| e.parse().ok()).ok_or(Refusal::Unsigned)?;
    let key = key_of(id).ok_or(Refusal::Unknown)?;
    if expires_at < now_ms() {
        return Err(Refusal::Clock);
    }
    let expected = sign(&key, &canonical("GET", &request.path, &HashMap::new(), expires_at, "", &[]));
    let given = request.query.get("s").ok_or(Refusal::Unsigned)?;
    if equal_secret(&expected, given) {
        Ok(id.clone())
    } else {
        Err(Refusal::Signature)
    }
}

/// Pairing: each side makes a key pair and sends only its public half, written
/// the way java writes one (a DER SPKI wrapper around the P-256 point).
pub fn new_key_pair() -> Option<(EphemeralSecret, String)> {
    let private = EphemeralSecret::random(&mut OsRng);
    let point = private.public_key();
    let mut spki = SPKI_P256_HEAD.to_vec();
    spki.extend_from_slice(point.to_encoded_point(false).as_bytes());
    Some((private, base64::engine::general_purpose::STANDARD.encode(spki)))
}

/// Both sides end up with the same key from the two halves and the code on the
/// screen, and someone who only listened in has neither private half.
pub fn shared_key(private: EphemeralSecret, other_public: &str, code: &str, ids: &[&str]) -> Option<String> {
    let der = base64::engine::general_purpose::STANDARD.decode(other_public.trim()).ok()?;
    // The point is the last 65 bytes of java's DER, or the whole thing when it came bare.
    let point = der.get(der.len().checked_sub(65)?..)?;
    if point[0] != 0x04 {
        return None;
    }
    let public = PublicKey::from_sec1_bytes(point).ok()?;
    let mut ids: Vec<&str> = ids.to_vec();
    ids.sort();
    let code = code.trim().to_string();
    let secret = private.diffie_hellman(&public);
    let mut hash = Sha256::new();
    hash.update(b"mochy-link-v2");
    hash.update(secret.raw_secret_bytes());
    hash.update(code.as_bytes());
    for id in &ids {
        hash.update(id.as_bytes());
    }
    Some(hex(&hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, path: &str, query: &[(&str, &str)], headers: &[(&str, &str)], body: &[u8]) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            query: query.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: body.to_vec(),
            remote: "127.0.0.1".parse().unwrap(),
        }
    }

    #[test]
    fn signed_calls_check_out_once() {
        let auth = header("phone", "secret", "POST", "http://10.0.0.2:47801/control?b=2&a=1", b"{}", 0).unwrap();
        let req = request("POST", "/control", &[("a", "1"), ("b", "2")], &[(HEADER, &auth)], b"{}");
        let mut verifier = Verifier::default();
        assert_eq!(verifier.verify(&req, |id| (id == "phone").then(|| "secret".to_string())), Ok("phone".into()));
        assert_eq!(verifier.verify(&req, |_| Some("secret".into())), Err(Refusal::Replay));
        let tampered = request("POST", "/control", &[("a", "1"), ("b", "2")], &[(HEADER, &auth)], b"{\"x\":1}");
        assert_eq!(Verifier::default().verify(&tampered, |_| Some("secret".into())), Err(Refusal::Signature));
    }

    #[test]
    fn refusals_say_why() {
        let auth = header("phone", "secret", "GET", "http://10.0.0.2:47801/hello", b"", 0).unwrap();
        let req = request("GET", "/hello", &[], &[(HEADER, &auth)], b"");
        assert_eq!(Verifier::default().verify(&req, |_| None), Err(Refusal::Unknown));
        let late = header("phone", "secret", "GET", "http://10.0.0.2:47801/hello", b"", -20 * 60_000).unwrap();
        let req = request("GET", "/hello", &[], &[(HEADER, &late)], b"");
        assert_eq!(Verifier::default().verify(&req, |_| Some("secret".into())), Err(Refusal::Clock));
        let bare = request("GET", "/hello", &[], &[], b"");
        assert_eq!(Verifier::default().verify(&bare, |_| Some("secret".into())), Err(Refusal::Unsigned));
    }

    #[test]
    fn a_time_from_the_end_of_the_clock_is_only_late() {
        // A time near i64's ends must be turned away for the clock, not
        // overflow the window's subtraction on one side or the other.
        for time in [i64::MIN, i64::MAX] {
            let nonce = "nonce";
            let mac = sign("secret", &canonical("GET", "/hello", &HashMap::new(), time, nonce, &[]));
            let auth = format!("{SCHEME} phone {time} {nonce} {mac}");
            let req = request("GET", "/hello", &[], &[(HEADER, &auth)], b"");
            assert_eq!(Verifier::default().verify(&req, |_| Some("secret".into())), Err(Refusal::Clock));
        }
    }

    #[test]
    fn the_sweep_only_forgets_what_the_window_has_passed() {
        // A clock stepped back leaves a kept entry's time looking far ahead;
        // the sweep must not forget it, or the same call could pass again
        // once the clock steps forward and its copy would be let in. Only an
        // entry the window has fully gone past — further behind than it —
        // goes; the others keep a margin around the edge, since the sweep
        // runs on this clock's own reading and the test's is a moment older.
        let mut verifier = Verifier::default();
        let late = now_ms() - WINDOW_MS - 60_000;
        let near_edge = now_ms() - WINDOW_MS + 5_000;
        let ahead = now_ms() + WINDOW_MS + 60_000;
        for (name, at) in [("phone:late", late), ("phone:near", near_edge), ("phone:ahead", ahead)] {
            verifier.seen.insert(name.into());
            verifier.order.push_back((name.into(), at));
        }
        let auth = header("phone", "secret", "GET", "http://10.0.0.2:47801/hello", b"", 0).unwrap();
        let req = request("GET", "/hello", &[], &[(HEADER, &auth)], b"");
        assert_eq!(verifier.verify(&req, |_| Some("secret".into())), Ok("phone".into()));
        assert!(!verifier.seen.contains("phone:late"));
        assert!(verifier.seen.contains("phone:near"));
        assert!(verifier.seen.contains("phone:ahead"));
    }

    #[test]
    fn signed_links_check_out() {
        let query = signed_query("phone", "secret", "/art/pc1", now_ms() + 60_000);
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        let pairs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let req = request("GET", "/art/pc1", &pairs, &[], b"");
        assert_eq!(Verifier::default().verify(&req, |_| Some("secret".into())), Ok("phone".into()));
        let other = request("GET", "/art/pc2", &pairs, &[], b"");
        assert_eq!(Verifier::default().verify(&other, |_| Some("secret".into())), Err(Refusal::Signature));
    }

    #[test]
    fn both_sides_work_out_the_same_key() {
        let (a, a_pub) = new_key_pair().unwrap();
        let (b, b_pub) = new_key_pair().unwrap();
        let one = shared_key(a, &b_pub, "123456", &["x", "y"]).unwrap();
        let two = shared_key(b, &a_pub, " 123456 ", &["y", "x"]).unwrap();
        assert_eq!(one, two);
        assert_eq!(one.len(), 64);
    }
}
