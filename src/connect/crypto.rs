//! BitChord Connect v1.11 cryptography, byte-for-byte compatible with
//! `ConnectCrypto.kt` (BitChord Android) and `desktop/src/connect/crypto.ts` (BitChord PC).
//!
//! - **Pairing:** ephemeral P-256 ECDH. Both screens display a 6-digit code derived
//!   from the shared secret and the handshake transcript; the 32-byte pairing key is
//!   derived from the same secret via HKDF-SHA256.
//! - **Session:** each connection derives two 32-byte AES-256-GCM keys (dialler→listener,
//!   listener→dialler) from the pairing key and both hellos' 16-byte nonces. Every binary
//!   frame is an 8-byte big-endian strictly increasing counter followed by ciphertext + 16-byte
//!   GCM tag, with IV `[0, 0, 0, 0, counter_be...]`.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

const PAIR_CONTEXT: &[u8] = b"bitchord-connect/v1 pair";
const KEY_INFO: &[u8] = b"bitchord-connect/v1 key";
const SESSION_INFO: &[u8] = b"bitchord-connect/v1 session";

pub const NONCE_BYTES: usize = 16;
const TAG_BYTES: usize = 16;

type HmacSha256 = Hmac<Sha256>;

/// Cryptographically random 16-byte handshake nonce.
pub fn nonce() -> Result<[u8; NONCE_BYTES], String> {
    let mut out = [0u8; NONCE_BYTES];
    getrandom::fill(&mut out).map_err(|e| format!("CSPRNG failed: {e}"))?;
    Ok(out)
}

/// Cryptographically random 24-hex-character device identifier (12 bytes).
pub fn random_id() -> Result<String, String> {
    let mut raw = [0u8; 12];
    getrandom::fill(&mut raw).map_err(|e| format!("CSPRNG failed: {e}"))?;
    let mut hex = String::with_capacity(24);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Ephemeral P-256 key pair with its 65-byte X9.62 uncompressed public key.
pub struct KeyPair {
    secret: SecretKey,
    pub pub_bytes: [u8; 65],
}

impl KeyPair {
    /// Generates a fresh random P-256 key pair.
    pub fn generate() -> Result<Self, String> {
        let mut scalar = [0u8; 32];
        loop {
            getrandom::fill(&mut scalar).map_err(|e| format!("CSPRNG failed: {e}"))?;
            if let Ok(secret) = SecretKey::from_slice(&scalar) {
                return Ok(Self::from_secret(secret));
            }
        }
    }

    #[cfg(test)]
    pub fn from_raw_private(bytes: &[u8]) -> Result<Self, String> {
        let secret = SecretKey::from_slice(bytes).map_err(|e| format!("invalid P-256 scalar: {e}"))?;
        Ok(Self::from_secret(secret))
    }

    fn from_secret(secret: SecretKey) -> Self {
        let point = secret.public_key().to_encoded_point(false);
        let mut pub_bytes = [0u8; 65];
        pub_bytes.copy_from_slice(point.as_bytes());
        Self { secret, pub_bytes }
    }

    /// Computes the 32-byte shared X coordinate with a peer's 65-byte uncompressed P-256 key.
    pub fn agree(&self, peer_pub: &[u8]) -> Result<[u8; 32], String> {
        if peer_pub.len() != 65 || peer_pub[0] != 0x04 {
            return Err("not an uncompressed P-256 point".to_owned());
        }
        let peer = PublicKey::from_sec1_bytes(peer_pub).map_err(|e| format!("invalid peer P-256 key: {e}"))?;
        let shared = p256::ecdh::diffie_hellman(self.secret.to_nonzero_scalar(), peer.as_affine());
        let mut out = [0u8; 32];
        out.copy_from_slice(shared.raw_secret_bytes().as_slice());
        Ok(out)
    }
}

/// SHA-256 transcript binding both identities, nonces, and public keys (dialler first).
pub fn transcript(
    client_id: &str,
    server_id: &str,
    client_nonce: &[u8],
    server_nonce: &[u8],
    client_pub: &[u8],
    server_pub: &[u8],
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(PAIR_CONTEXT);
    h.update([0u8]);
    h.update(client_id.as_bytes());
    h.update([0u8]);
    h.update(server_id.as_bytes());
    h.update([0u8]);
    h.update(client_nonce);
    h.update(server_nonce);
    h.update(client_pub);
    h.update(server_pub);
    h.finalize().into()
}

/// Six-digit verification code displayed on both screens during pairing.
pub fn pairing_code(shared: &[u8], script: &[u8]) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(shared).expect("HMAC accepts any key size");
    mac.update(script);
    let digest = mac.finalize().into_bytes();
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) & 0x7fff_ffff;
    format!("{:06}", n % 1_000_000)
}

/// Persistent 32-byte pairing key derived via HKDF-SHA256.
pub fn pairing_key(shared: &[u8], script: &[u8]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(script), shared);
    let mut out = [0u8; 32];
    hk.expand(KEY_INFO, &mut out).expect("32 bytes is valid HKDF-SHA256 output");
    out
}

/// Per-connection AES-256-GCM keys: `(client_to_server, server_to_client)`.
pub fn session_keys(key: &[u8], client_nonce: &[u8], server_nonce: &[u8]) -> ([u8; 32], [u8; 32]) {
    let mut salt = Vec::with_capacity(client_nonce.len() + server_nonce.len());
    salt.extend_from_slice(client_nonce);
    salt.extend_from_slice(server_nonce);
    let hk = Hkdf::<Sha256>::new(Some(&salt), key);
    let mut okm = [0u8; 64];
    hk.expand(SESSION_INFO, &mut okm).expect("64 bytes is valid HKDF-SHA256 output");
    let mut c2s = [0u8; 32];
    let mut s2c = [0u8; 32];
    c2s.copy_from_slice(&okm[..32]);
    s2c.copy_from_slice(&okm[32..]);
    (c2s, s2c)
}

/// Sealed session half-channels (send & receive) with strictly increasing replay counters.
pub struct Channel {
    sender: ChannelSender,
    receiver: ChannelReceiver,
}

pub struct ChannelSender {
    cipher: Aes256Gcm,
    sent: u64,
}

pub struct ChannelReceiver {
    cipher: Aes256Gcm,
    received: u64,
}

impl Channel {
    pub fn new(send_key: &[u8; 32], receive_key: &[u8; 32]) -> Self {
        Self {
            sender: ChannelSender {
                cipher: Aes256Gcm::new(send_key.into()),
                sent: 0,
            },
            receiver: ChannelReceiver {
                cipher: Aes256Gcm::new(receive_key.into()),
                received: 0,
            },
        }
    }

    pub fn split(self) -> (ChannelSender, ChannelReceiver) {
        (self.sender, self.receiver)
    }

    #[cfg(test)]
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, String> {
        self.sender.seal(plain)
    }

    #[cfg(test)]
    pub fn open(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        self.receiver.open(frame)
    }
}

impl ChannelSender {
    /// Encrypts `plain` under the next counter and returns `[counter_be(8) || ciphertext || tag(16)]`.
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, String> {
        let counter = self.sent.checked_add(1).ok_or_else(|| "frame counter exhausted".to_owned())?;
        self.sent = counter;
        let iv = counter_iv(counter);
        let body = self
            .cipher
            .encrypt(Nonce::from_slice(&iv), plain)
            .map_err(|_| "AES-GCM encrypt failed".to_owned())?;
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }
}

impl ChannelReceiver {
    /// Decrypts and authenticates a frame, returning `None` for any forged, truncated, or replayed frame.
    pub fn open(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        if frame.len() < 8 + TAG_BYTES {
            return None;
        }
        let counter = u64::from_be_bytes([
            frame[0], frame[1], frame[2], frame[3], frame[4], frame[5], frame[6], frame[7],
        ]);
        if counter <= self.received {
            return None;
        }
        let iv = counter_iv(counter);
        let plain = self.cipher.decrypt(Nonce::from_slice(&iv), &frame[8..]).ok()?;
        self.received = counter;
        Some(plain)
    }
}

fn counter_iv(counter: u64) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[4..12].copy_from_slice(&counter.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_decode(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn hex_encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    /// Exact shared test vector from Android's `ConnectCryptoTest` and BitChord PC's `crypto.test.ts`.
    #[test]
    fn matches_android_and_pc_vector() {
        let client = KeyPair::from_raw_private(&[0x11; 32]).unwrap();
        let server = KeyPair::from_raw_private(&[0x22; 32]).unwrap();
        let client_nonce = hex_decode("000102030405060708090a0b0c0d0e0f");
        let server_nonce = hex_decode("101112131415161718191a1b1c1d1e1f");

        assert_eq!(
            hex_encode(&client.pub_bytes),
            "040217e617f0b6443928278f96999e69a23a4f2c152bdf6d6cdf66e5b80282d4ed194a7debcb97712d2dda3ca85aa8765a56f45fc758599652f2897c65306e5794"
        );

        let shared = client.agree(&server.pub_bytes).unwrap();
        assert_eq!(shared, server.agree(&client.pub_bytes).unwrap());
        assert_eq!(
            hex_encode(&shared),
            "ccfc261f58193c98ca4ad4a53bbac6f0ee29bc4d48438090446908622ca79af6"
        );

        let script = transcript(
            "pc-1",
            "phone-1",
            &client_nonce,
            &server_nonce,
            &client.pub_bytes,
            &server.pub_bytes,
        );
        assert_eq!(
            hex_encode(&script),
            "917f3df64a233368e3e6fd15c9a0299a88097a7e5f5c85373af37c212eb2cecd"
        );
        assert_eq!(pairing_code(&shared, &script), "015679");

        let key = pairing_key(&shared, &script);
        assert_eq!(
            hex_encode(&key),
            "4395c41fe2edb50476682d294cc441beb83c3721cb756b86afe3a516db84d6bb"
        );

        let (c2s, s2c) = session_keys(&key, &client_nonce, &server_nonce);
        assert_eq!(
            hex_encode(&c2s),
            "5a1cc364da8fec0cff7e5e1e14bab99412c950ea5b07f52ebad3144feed8c4cd"
        );
        assert_eq!(
            hex_encode(&s2c),
            "5e0773202f352971f0ee9669dadf26d312e69dcb487e563f048af3bf45471565"
        );

        let mut pc = Channel::new(&c2s, &s2c);
        let frame = pc.seal(br#"{"t":"ready"}"#).unwrap();
        assert_eq!(
            hex_encode(&frame),
            "0000000000000001127adc3851297a36a8a24bdb9988b8f379cba30a0503bff86b86cd81b0"
        );

        let mut phone = Channel::new(&s2c, &c2s);
        assert_eq!(phone.open(&frame).as_deref(), Some(&br#"{"t":"ready"}"#[..]));
        // Replay rejected.
        assert_eq!(phone.open(&frame), None);
    }
}
