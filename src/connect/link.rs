//! One WebSocket session to a BitChord Android phone (desktop dials, phone listens).
//!
//! Mirrors `web/desktop/src/connect/link.ts`:
//! 1. `greet`: open `ws://<host>:<port>/connect`, send cleartext `Hello`, read phone's `Hello`.
//! 2. `LinkHandle::resume`: for paired phones, derive session keys, exchange sealed `Ready`.
//! 3. `LinkHandle::pair`: for new phones, run ephemeral P-256 ECDH, surface 6-digit code via
//!    callback, wait up to 95s for phone's sealed `Ready`, then reply with our sealed `Ready`.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::crypto::{
    Channel, KeyPair, NONCE_BYTES, nonce, pairing_code, pairing_key, session_keys, transcript,
};
use super::protocol::{
    CONNECT_PATH, CONNECT_VERSION, Hello, SessionMessage, WireHandshake,
};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone, Debug)]
pub struct OwnIdentity {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub form: String,
    pub app: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandshakeError {
    Unreachable(String),
    Timeout,
    Protocol(String),
    Version(String),
    Unpaired,
    Declined,
    Busy,
    Closed(String),
    Cancelled,
}

impl std::fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(m) => write!(f, "Could not reach phone: {m}"),
            Self::Timeout => write!(f, "Connection timed out"),
            Self::Protocol(m) => write!(f, "Protocol error: {m}"),
            Self::Version(m) => write!(f, "{m}"),
            Self::Unpaired => write!(f, "Phone no longer holds this pairing"),
            Self::Declined => write!(f, "Pairing declined on phone"),
            Self::Busy => write!(f, "Phone is already pairing with another device"),
            Self::Closed(r) => write!(f, "Connection closed ({r})"),
            Self::Cancelled => write!(f, "Pairing cancelled"),
        }
    }
}

pub struct Greeting {
    ws: WsStream,
    pub hello: Hello,
    client_nonce: [u8; NONCE_BYTES],
    server_nonce: [u8; NONCE_BYTES],
}

/// Event delivered from an active session back to `ConnectManager`.
#[derive(Debug)]
pub enum LinkIncoming {
    Message(SessionMessage),
    Closed,
}

/// Handle to a live, AES-256-GCM sealed session with one phone.
#[derive(Clone)]
pub struct LinkHandle {
    pub session_id: u64,
    pub peer: Hello,
    tx: mpsc::UnboundedSender<SessionMessage>,
    close_tx: std::sync::Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>,
    /// Lets the manager install the handle before the session task can emit events.
    activate_tx: std::sync::Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>,
}

impl LinkHandle {
    /// Queues a frame for the session's writer; FIFO and never drops while the task lives.
    pub fn send(&self, msg: SessionMessage) -> bool {
        if self.tx.send(msg).is_ok() {
            true
        } else {
            log::warn!("connect: session already closed for {} ({})", self.peer.name, self.peer.id);
            false
        }
    }

    /// Releases the session task after the manager has registered this handle.
    pub fn activate(&self) {
        if let Ok(mut guard) = self.activate_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }

    pub fn close(&self) {
        if let Ok(mut guard) = self.activate_tx.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.close_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    }
}

fn ws_url(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("ws://[{host}]:{port}{CONNECT_PATH}")
    } else {
        format!("ws://{host}:{port}{CONNECT_PATH}")
    }
}

async fn next_ws_frame(ws: &mut WsStream, wait: Duration) -> Result<Message, HandshakeError> {
    loop {
        let item = tokio::time::timeout(wait, ws.next())
            .await
            .map_err(|_| HandshakeError::Timeout)?;
        match item {
            Some(Ok(Message::Ping(payload))) => {
                let _ = ws.send(Message::Pong(payload)).await;
            }
            Some(Ok(Message::Pong(_))) => {}
            Some(Ok(Message::Close(frame))) => {
                let reason = frame
                    .map(|f| f.reason.to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "closed".to_owned());
                return Err(HandshakeError::Closed(reason));
            }
            Some(Ok(msg)) => return Ok(msg),
            Some(Err(e)) => return Err(HandshakeError::Closed(e.to_string())),
            None => return Err(HandshakeError::Closed("eof".to_owned())),
        }
    }
}

fn map_error_message(code: &str, message: Option<String>) -> HandshakeError {
    match code {
        "version" => HandshakeError::Version(message.unwrap_or_else(|| "Unsupported Connect version".to_owned())),
        "unpaired" => HandshakeError::Unpaired,
        "declined" => HandshakeError::Declined,
        "busy" => HandshakeError::Busy,
        _ => HandshakeError::Protocol(message.unwrap_or_else(|| code.to_owned())),
    }
}

fn fail_from_frame(msg: Message) -> HandshakeError {
    if let Message::Text(text) = msg
        && let Ok(WireHandshake::Error { code, message }) = serde_json::from_str(&text)
    {
        return map_error_message(&code, message);
    }
    HandshakeError::Protocol("unexpected handshake frame".to_owned())
}

/// Dials the phone, sends `Hello`, and reads its `Hello` back.
pub async fn greet(
    host: &str,
    port: u16,
    own: &OwnIdentity,
    wait: Duration,
) -> Result<Greeting, HandshakeError> {
    let url = ws_url(host, port);
    let (mut ws, _) = tokio::time::timeout(wait, tokio_tungstenite::connect_async(&url))
        .await
        .map_err(|_| HandshakeError::Unreachable("timed out".to_owned()))?
        .map_err(|e| HandshakeError::Unreachable(e.to_string()))?;

    let client_nonce = nonce().map_err(HandshakeError::Protocol)?;
    let hello = WireHandshake::Hello(Hello {
        v: CONNECT_VERSION,
        id: own.id.clone(),
        name: own.name.clone(),
        platform: own.platform.clone(),
        form: own.form.clone(),
        app: own.app.clone(),
        nonce: B64.encode(client_nonce),
        known: None,
    });
    let text = serde_json::to_string(&hello).map_err(|e| HandshakeError::Protocol(e.to_string()))?;
    ws.send(Message::Text(text.into()))
        .await
        .map_err(|e| HandshakeError::Closed(e.to_string()))?;

    let frame = match next_ws_frame(&mut ws, wait).await {
        Ok(f) => f,
        Err(e) => {
            let _ = ws.close(None).await;
            return Err(e);
        }
    };

    let back = match frame {
        Message::Text(t) => match serde_json::from_str::<WireHandshake>(&t) {
            Ok(WireHandshake::Hello(h)) => h,
            Ok(WireHandshake::Error { code, message }) => {
                let _ = ws.close(None).await;
                return Err(map_error_message(&code, message));
            }
            _ => {
                let _ = ws.close(None).await;
                return Err(HandshakeError::Protocol("expected hello".to_owned()));
            }
        },
        other => {
            let _ = ws.close(None).await;
            return Err(fail_from_frame(other));
        }
    };

    if back.v != CONNECT_VERSION {
        let _ = ws.close(None).await;
        return Err(HandshakeError::Version(format!(
            "The phone speaks Connect v{}",
            back.v
        )));
    }

    let decoded = B64
        .decode(back.nonce.as_bytes())
        .map_err(|_| HandshakeError::Protocol("invalid server nonce base64".to_owned()))?;
    if decoded.len() != NONCE_BYTES {
        let _ = ws.close(None).await;
        return Err(HandshakeError::Protocol("invalid server nonce length".to_owned()));
    }
    let mut server_nonce = [0u8; NONCE_BYTES];
    server_nonce.copy_from_slice(&decoded);

    Ok(Greeting {
        ws,
        hello: back,
        client_nonce,
        server_nonce,
    })
}

/// Resumes a session with an already-paired phone using its stored 32-byte pairing key.
pub async fn resume(
    greeting: Greeting,
    key: &[u8; 32],
    own: &OwnIdentity,
    session_id: u64,
    incoming_tx: mpsc::UnboundedSender<(String, u64, LinkIncoming)>,
) -> Result<LinkHandle, HandshakeError> {
    let Greeting {
        mut ws,
        hello,
        client_nonce,
        server_nonce,
    } = greeting;

    if hello.known != Some(true) {
        let _ = ws.close(None).await;
        return Err(HandshakeError::Unpaired);
    }

    let (c2s, s2c) = session_keys(key, &client_nonce, &server_nonce);
    let (mut sender, mut receiver) = Channel::new(&c2s, &s2c).split();

    let ready_json = serde_json::to_vec(&SessionMessage::Ready {
        name: Some(own.name.clone()),
    })
    .map_err(|e| HandshakeError::Protocol(e.to_string()))?;
    let sealed = sender.seal(&ready_json).map_err(HandshakeError::Protocol)?;
    ws.send(Message::Binary(sealed.into()))
        .await
        .map_err(|e| HandshakeError::Closed(e.to_string()))?;

    let frame = match next_ws_frame(&mut ws, Duration::from_secs(5)).await {
        Ok(f) => f,
        Err(e) => {
            let _ = ws.close(None).await;
            return Err(e);
        }
    };
    let bytes = match frame {
        Message::Binary(b) => b,
        other => {
            let _ = ws.close(None).await;
            return Err(fail_from_frame(other));
        }
    };
    let Some(plain) = receiver.open(&bytes) else {
        let _ = ws.close(None).await;
        return Err(HandshakeError::Unpaired);
    };
    match serde_json::from_slice::<SessionMessage>(&plain) {
        Ok(SessionMessage::Ready { .. }) => {}
        _ => {
            let _ = ws.close(None).await;
            return Err(HandshakeError::Unpaired);
        }
    }

    log::info!(
        "connect: resumed session #{} with {} ({})",
        session_id,
        hello.name,
        hello.id
    );
    Ok(spawn_session(ws, sender, receiver, hello, session_id, incoming_tx))
}

/// Runs the P-256 ECDH pairing flow with a new phone, returning `(LinkHandle, pairing_key)`.
pub async fn pair<F>(
    greeting: Greeting,
    own: &OwnIdentity,
    session_id: u64,
    on_code: F,
    mut cancel_rx: oneshot::Receiver<()>,
    incoming_tx: mpsc::UnboundedSender<(String, u64, LinkIncoming)>,
) -> Result<(LinkHandle, [u8; 32]), HandshakeError>
where
    F: FnOnce(String),
{
    let Greeting {
        mut ws,
        hello,
        client_nonce,
        server_nonce,
    } = greeting;

    let mine = KeyPair::generate().map_err(HandshakeError::Protocol)?;
    let offer = WireHandshake::PairOffer {
        pub_key: B64.encode(mine.pub_bytes),
    };
    let text = serde_json::to_string(&offer).map_err(|e| HandshakeError::Protocol(e.to_string()))?;
    ws.send(Message::Text(text.into()))
        .await
        .map_err(|e| HandshakeError::Closed(e.to_string()))?;

    let offered = match next_ws_frame(&mut ws, Duration::from_secs(5)).await {
        Ok(f) => f,
        Err(e) => {
            let _ = ws.close(None).await;
            return Err(e);
        }
    };
    let peer_pub_b64 = match offered {
        Message::Text(t) => match serde_json::from_str::<WireHandshake>(&t) {
            Ok(WireHandshake::PairOffer { pub_key }) => pub_key,
            Ok(WireHandshake::Error { code, message }) => {
                let _ = ws.close(None).await;
                return Err(map_error_message(&code, message));
            }
            _ => {
                let _ = ws.close(None).await;
                return Err(HandshakeError::Protocol("expected pair offer".to_owned()));
            }
        },
        other => {
            let _ = ws.close(None).await;
            return Err(fail_from_frame(other));
        }
    };

    let server_pub = B64
        .decode(peer_pub_b64.as_bytes())
        .map_err(|_| HandshakeError::Protocol("invalid peer public key base64".to_owned()))?;
    let shared = mine.agree(&server_pub).map_err(HandshakeError::Protocol)?;
    let script = transcript(
        &own.id,
        &hello.id,
        &client_nonce,
        &server_nonce,
        &mine.pub_bytes,
        &server_pub,
    );
    let code = pairing_code(&shared, &script);
    on_code(code);

    // Phone gives the listener 90 seconds to compare codes and tap Accept.
    let decided = tokio::select! {
        res = next_ws_frame(&mut ws, Duration::from_secs(95)) => res,
        _ = &mut cancel_rx => {
            let _ = ws.close(None).await;
            return Err(HandshakeError::Cancelled);
        }
    };
    let frame = match decided {
        Ok(f) => f,
        Err(e) => {
            let _ = ws.close(None).await;
            return Err(e);
        }
    };
    let bytes = match frame {
        Message::Binary(b) => b,
        other => {
            let _ = ws.close(None).await;
            return Err(fail_from_frame(other));
        }
    };

    let key = pairing_key(&shared, &script);
    let (c2s, s2c) = session_keys(&key, &client_nonce, &server_nonce);
    let (mut sender, mut receiver) = Channel::new(&c2s, &s2c).split();
    let Some(plain) = receiver.open(&bytes) else {
        let _ = ws.close(None).await;
        return Err(HandshakeError::Protocol("failed to open phone's ready frame".to_owned()));
    };
    match serde_json::from_slice::<SessionMessage>(&plain) {
        Ok(SessionMessage::Ready { .. }) => {}
        _ => {
            let _ = ws.close(None).await;
            return Err(HandshakeError::Protocol("expected ready after pairing".to_owned()));
        }
    }

    let ready_json = serde_json::to_vec(&SessionMessage::Ready {
        name: Some(own.name.clone()),
    })
    .map_err(|e| HandshakeError::Protocol(e.to_string()))?;
    let sealed = sender.seal(&ready_json).map_err(HandshakeError::Protocol)?;
    if let Err(e) = ws.send(Message::Binary(sealed.into())).await {
        let _ = ws.close(None).await;
        return Err(HandshakeError::Closed(e.to_string()));
    }

    log::info!(
        "connect: paired session #{} with {} ({})",
        session_id,
        hello.name,
        hello.id
    );
    let handle = spawn_session(ws, sender, receiver, hello, session_id, incoming_tx);
    Ok((handle, key))
}

fn spawn_session(
    ws: WsStream,
    mut sender: super::crypto::ChannelSender,
    mut receiver: super::crypto::ChannelReceiver,
    peer: Hello,
    session_id: u64,
    incoming_tx: mpsc::UnboundedSender<(String, u64, LinkIncoming)>,
) -> LinkHandle {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<SessionMessage>();
    let (close_tx, mut close_rx) = oneshot::channel::<()>();
    let (activate_tx, activate_rx) = oneshot::channel::<()>();
    let peer_id = peer.id.clone();
    let peer_name = peer.name.clone();

    let (mut ws_sink, mut ws_stream) = ws.split();
    tokio::spawn(async move {
        // Events are held until the manager has put this handle in its live map, so an
        // immediate EOF can't be discarded as an unknown session.
        if activate_rx.await.is_err() {
            let _ = ws_sink.close().await;
            return;
        }
        let close_reason;
        loop {
            tokio::select! {
                _ = &mut close_rx => {
                    close_reason = "local close".to_owned();
                    let _ = ws_sink.close().await;
                    break;
                }
                maybe_out = out_rx.recv() => {
                    let Some(msg) = maybe_out else {
                        close_reason = "outbox dropped".to_owned();
                        let _ = ws_sink.close().await;
                        break;
                    };
                    match &msg {
                        SessionMessage::Load(l) => log::info!(
                            "connect: -> {} load (tracks={}, idx={}, pos_ms={}, playing={})",
                            peer_name, l.tracks.len(), l.index, l.position_ms, l.playing
                        ),
                        SessionMessage::Control(c) => log::info!(
                            "connect: -> {} control ({})",
                            peer_name, c.action
                        ),
                        SessionMessage::Release { stop } => log::info!(
                            "connect: -> {} release (stop={})",
                            peer_name, stop
                        ),
                        SessionMessage::Error { code, .. } => log::info!(
                            "connect: -> {} error ({})",
                            peer_name, code
                        ),
                        _ => {}
                    }
                    let plain = match serde_json::to_vec(&msg) {
                        Ok(p) => p,
                        Err(e) => {
                            log::warn!("connect: serialize failed for {}: {e}", peer_name);
                            continue;
                        }
                    };
                    let sealed = match sender.seal(&plain) {
                        Ok(s) => s,
                        Err(e) => {
                            close_reason = format!("seal error: {e}");
                            let _ = ws_sink.close().await;
                            break;
                        }
                    };
                    match tokio::time::timeout(Duration::from_secs(10), ws_sink.send(Message::Binary(sealed.into()))).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            close_reason = format!("ws send error: {e}");
                            break;
                        }
                        Err(_) => {
                            close_reason = "ws send timed out".to_owned();
                            break;
                        }
                    }
                }
                maybe_in = ws_stream.next() => {
                    match maybe_in {
                        Some(Ok(Message::Binary(bytes))) => {
                            let Some(plain) = receiver.open(&bytes) else {
                                log::warn!("connect: failed to open sealed frame from {} (len={})", peer_name, bytes.len());
                                continue;
                            };
                            let msg = match serde_json::from_slice::<SessionMessage>(&plain) {
                                Ok(m) => m,
                                Err(e) => {
                                    log::warn!("connect: unreadable session JSON from {}: {e}", peer_name);
                                    continue;
                                }
                            };
                            match &msg {
                                SessionMessage::Load(l) => log::info!(
                                    "connect: <- {} load (tracks={}, idx={}, pos_ms={}, playing={})",
                                    peer_name, l.tracks.len(), l.index, l.position_ms, l.playing
                                ),
                                SessionMessage::Control(c) => log::info!(
                                    "connect: <- {} control ({}, id={:?}, idx={:?})",
                                    peer_name, c.action, c.id, c.index
                                ),
                                SessionMessage::Queue(q) => log::info!(
                                    "connect: <- {} queue (tracks={}, idx={})",
                                    peer_name, q.tracks.len(), q.index
                                ),
                                SessionMessage::Release { stop } => log::info!(
                                    "connect: <- {} release (stop={})",
                                    peer_name, stop
                                ),
                                SessionMessage::Error { code, .. } => log::info!(
                                    "connect: <- {} error ({})",
                                    peer_name, code
                                ),
                                _ => {}
                            }
                            if let SessionMessage::Ping { at } = msg {
                                if let Ok(p) = serde_json::to_vec(&SessionMessage::Pong { at })
                                    && let Ok(sealed) = sender.seal(&p)
                                {
                                    let _ = ws_sink.send(Message::Binary(sealed.into())).await;
                                }
                                continue;
                            }
                            if incoming_tx.send((peer_id.clone(), session_id, LinkIncoming::Message(msg))).is_err() {
                                close_reason = "manager dropped".to_owned();
                                break;
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            // Ensure a Pong is sent & flushed promptly for Ktor's 10s/25s ping timeout.
                            match tokio::time::timeout(Duration::from_secs(10), ws_sink.send(Message::Pong(payload))).await {
                                Ok(Ok(())) => {}
                                Ok(Err(e)) => {
                                    close_reason = format!("pong send error: {e}");
                                    break;
                                }
                                Err(_) => {
                                    close_reason = "pong send timed out".to_owned();
                                    break;
                                }
                            }
                        }
                        Some(Ok(Message::Close(frame))) => {
                            close_reason = frame
                                .map(|f| format!("peer close {}: {}", f.code, f.reason))
                                .unwrap_or_else(|| "peer close".to_owned());
                            break;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            close_reason = format!("ws recv error: {e}");
                            break;
                        }
                        None => {
                            close_reason = "ws stream eof".to_owned();
                            break;
                        }
                    }
                }
            }
        }
        log::info!(
            "connect: session #{} with {} ({}) closed: {}",
            session_id,
            peer_name,
            peer_id,
            close_reason
        );
        let _ = incoming_tx.send((peer_id, session_id, LinkIncoming::Closed));
    });

    LinkHandle {
        session_id,
        peer,
        tx: out_tx,
        close_tx: std::sync::Arc::new(std::sync::Mutex::new(Some(close_tx))),
        activate_tx: std::sync::Arc::new(std::sync::Mutex::new(Some(activate_tx))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::protocol::{ConnectControl, ConnectLoad, ConnectTrack, REPEAT_OFF};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn full_pair_multi_load_control_and_resume_with_mock_android() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared_key = std::sync::Arc::new(std::sync::Mutex::new(None::<[u8; 32]>));
        let server_key = std::sync::Arc::clone(&shared_key);

        // Mock Android v1.11 LanConnect.kt server (handles 1st connection: pair + multi-load + control,
        // then 2nd connection: resume).
        let server = tokio::spawn(async move {
            // --- Connection 1: Pair ---
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let Message::Text(hello_txt) = ws.next().await.unwrap().unwrap() else {
                panic!("expected client hello");
            };
            let WireHandshake::Hello(client_hello) = serde_json::from_str(&hello_txt).unwrap() else {
                panic!("bad client hello");
            };
            let client_nonce = B64.decode(client_hello.nonce.as_bytes()).unwrap();
            let server_nonce = nonce().unwrap();
            let server_hello = WireHandshake::Hello(Hello {
                v: CONNECT_VERSION,
                id: "android-1".to_owned(),
                name: "Test Phone".to_owned(),
                platform: "android".to_owned(),
                form: "phone".to_owned(),
                app: "1.11.0".to_owned(),
                nonce: B64.encode(server_nonce),
                known: Some(false),
            });
            ws.send(Message::Text(serde_json::to_string(&server_hello).unwrap().into()))
                .await
                .unwrap();

            let Message::Text(pair_txt) = ws.next().await.unwrap().unwrap() else {
                panic!("expected pair offer");
            };
            let WireHandshake::PairOffer { pub_key } = serde_json::from_str(&pair_txt).unwrap() else {
                panic!("bad pair offer");
            };
            let client_pub = B64.decode(pub_key.as_bytes()).unwrap();
            let phone_kp = KeyPair::generate().unwrap();
            ws.send(Message::Text(
                serde_json::to_string(&WireHandshake::PairOffer {
                    pub_key: B64.encode(phone_kp.pub_bytes),
                })
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();

            let shared = phone_kp.agree(&client_pub).unwrap();
            let script = transcript(
                &client_hello.id,
                "android-1",
                &client_nonce,
                &server_nonce,
                &client_pub,
                &phone_kp.pub_bytes,
            );
            let expected_code = pairing_code(&shared, &script);
            let key = pairing_key(&shared, &script);
            *server_key.lock().unwrap() = Some(key);

            let (c2s, s2c) = session_keys(&key, &client_nonce, &server_nonce);
            let mut phone_ch = Channel::new(&s2c, &c2s);

            // Phone accepts -> sends sealed Ready first.
            let ready_frame = phone_ch
                .seal(&serde_json::to_vec(&SessionMessage::Ready { name: Some("Test Phone".to_owned()) }).unwrap())
                .unwrap();
            ws.send(Message::Binary(ready_frame.into())).await.unwrap();

            // Read client's sealed Ready.
            let Message::Binary(c_ready) = ws.next().await.unwrap().unwrap() else {
                panic!("expected binary ready");
            };
            let plain = phone_ch.open(&c_ready).expect("client ready decrypt");
            assert!(matches!(serde_json::from_slice(&plain).unwrap(), SessionMessage::Ready { .. }));

            // Send WS Ping (like Ktor's 10s pingPeriod) + 1st Load + 2nd Load + Control(jump).
            ws.send(Message::Ping(vec![1, 2, 3].into())).await.unwrap();
            for vid in ["dQw4w9WgXcQ", "ab_CD-01239"] {
                let load = SessionMessage::Load(ConnectLoad {
                    tracks: vec![ConnectTrack {
                        id: vid.to_owned(),
                        title: format!("Track {vid}"),
                        artist: "Artist".to_owned(),
                        ..ConnectTrack::default()
                    }],
                    index: 0,
                    position_ms: 0,
                    playing: true,
                    repeat: REPEAT_OFF.to_owned(),
                    shuffle: false,
                });
                let frame = phone_ch.seal(&serde_json::to_vec(&load).unwrap()).unwrap();
                ws.send(Message::Binary(frame.into())).await.unwrap();
            }
            let jump = SessionMessage::Control(ConnectControl {
                action: "jump".to_owned(),
                id: Some("dQw4w9WgXcQ".to_owned()),
                index: Some(0),
                ..ConnectControl::default()
            });
            ws.send(Message::Binary(phone_ch.seal(&serde_json::to_vec(&jump).unwrap()).unwrap().into()))
                .await
                .unwrap();

            // Expect PC->Android Load + Control(pause) (skip Pong frames).
            let mut saw_load = false;
            let mut saw_pause = false;
            while !(saw_load && saw_pause) {
                match ws.next().await.unwrap().unwrap() {
                    Message::Pong(_) => {}
                    Message::Binary(b) => {
                        let p = phone_ch.open(&b).expect("open pc frame");
                        match serde_json::from_slice::<SessionMessage>(&p).unwrap() {
                            SessionMessage::Load(l) => {
                                assert!(l.playing);
                                assert_eq!(l.tracks.len(), 1);
                                saw_load = true;
                            }
                            SessionMessage::Control(c) if c.action == "pause" => {
                                saw_pause = true;
                            }
                            _ => {}
                        }
                    }
                    other => panic!("unexpected frame: {other:?}"),
                }
            }
            let _ = ws.close(None).await;

            // --- Connection 2: Resume ---
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let Message::Text(hello_txt) = ws.next().await.unwrap().unwrap() else {
                panic!("expected resume hello");
            };
            let WireHandshake::Hello(ch2) = serde_json::from_str(&hello_txt).unwrap() else {
                panic!("bad resume hello");
            };
            let cn2 = B64.decode(ch2.nonce.as_bytes()).unwrap();
            let sn2 = nonce().unwrap();
            ws.send(Message::Text(
                serde_json::to_string(&WireHandshake::Hello(Hello {
                    v: CONNECT_VERSION,
                    id: "android-1".to_owned(),
                    name: "Test Phone".to_owned(),
                    platform: "android".to_owned(),
                    form: "phone".to_owned(),
                    app: "1.11.0".to_owned(),
                    nonce: B64.encode(sn2),
                    known: Some(true),
                }))
                .unwrap()
                .into(),
            ))
            .await
            .unwrap();
            let (c2s2, s2c2) = session_keys(&key, &cn2, &sn2);
            let mut ch2_phone = Channel::new(&s2c2, &c2s2);
            let Message::Binary(r2) = ws.next().await.unwrap().unwrap() else {
                panic!("expected resume ready");
            };
            let p2 = ch2_phone.open(&r2).expect("open resume ready");
            assert!(matches!(serde_json::from_slice(&p2).unwrap(), SessionMessage::Ready { .. }));
            let sr2 = ch2_phone
                .seal(&serde_json::to_vec(&SessionMessage::Ready { name: Some("Test Phone".to_owned()) }).unwrap())
                .unwrap();
            ws.send(Message::Binary(sr2.into())).await.unwrap();
            let _ = ws.close(None).await;
            expected_code
        });

        let own = OwnIdentity {
            id: "pc-test".to_owned(),
            name: "Test PC".to_owned(),
            platform: "windows".to_owned(),
            form: "desktop".to_owned(),
            app: "2.0.4".to_owned(),
        };
        let (in_tx, mut in_rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = oneshot::channel();
        let seen_code = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen_code_cb = std::sync::Arc::clone(&seen_code);

        let greeting = greet("127.0.0.1", port, &own, Duration::from_secs(3)).await.unwrap();
        let (handle, key) = pair(
            greeting,
            &own,
            1,
            move |code| *seen_code_cb.lock().unwrap() = code,
            cancel_rx,
            in_tx.clone(),
        )
        .await
        .unwrap();
        handle.activate();

        // Receive 1st Load, 2nd Load, and Control(jump) from Android.
        let mut received_loads = Vec::new();
        let mut saw_jump = false;
        while received_loads.len() < 2 || !saw_jump {
            let (_, _, ev) = tokio::time::timeout(Duration::from_secs(3), in_rx.recv())
                .await
                .unwrap()
                .unwrap();
            match ev {
                LinkIncoming::Message(SessionMessage::Load(l)) => received_loads.push(l.tracks[0].id.clone()),
                LinkIncoming::Message(SessionMessage::Control(c)) if c.action == "jump" => saw_jump = true,
                LinkIncoming::Closed => panic!("session closed unexpectedly"),
                _ => {}
            }
        }
        assert_eq!(received_loads, vec!["dQw4w9WgXcQ", "ab_CD-01239"]);

        // Send PC->Android Load + Control(pause).
        assert!(handle.send(SessionMessage::Load(ConnectLoad {
            tracks: vec![ConnectTrack {
                id: "dQw4w9WgXcQ".to_owned(),
                title: "PC Song".to_owned(),
                artist: "Artist".to_owned(),
                ..ConnectTrack::default()
            }],
            index: 0,
            position_ms: 5_000,
            playing: true,
            repeat: REPEAT_OFF.to_owned(),
            shuffle: false,
        })));
        assert!(handle.send(SessionMessage::Control(ConnectControl {
            action: "pause".to_owned(),
            ..ConnectControl::default()
        })));

        // Wait for session 1 close, then resume on connection 2.
        loop {
            let (_, _, ev) = tokio::time::timeout(Duration::from_secs(3), in_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if matches!(ev, LinkIncoming::Closed) {
                break;
            }
        }

        let g2 = greet("127.0.0.1", port, &own, Duration::from_secs(3)).await.unwrap();
        let handle2 = resume(g2, &key, &own, 2, in_tx).await.unwrap();
        handle2.activate();
        handle2.close();

        let expected_code = server.await.unwrap();
        assert_eq!(*seen_code.lock().unwrap(), expected_code);
        assert_eq!(shared_key.lock().unwrap().unwrap(), key);
    }
}
