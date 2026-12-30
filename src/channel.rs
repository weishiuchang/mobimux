//! A page's connection, whatever carries it (a WebSocket to mobimux's own port, or a stream through
//! the relay): the secure channel's handshake (`secure.rs`), then a page's messages (`server.rs`)
//! or one sealed HTTP request (`http`). See RELAY.md, "The secure channel".

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Method, Request, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tower::ServiceExt;

use crate::app::App;
use crate::secure::{self, BYTES, JSON};

/// One WebSocket message of a carrier.
pub enum Frame {
    Text(String),
    Bin(Vec<u8>),
}

/// A carrier's two directions; dropping `tx` closes it, and `rx` ends when the other side has.
pub struct Carrier {
    pub tx: mpsc::Sender<Frame>,
    pub rx: mpsc::Receiver<Frame>,
}

/// Who is on the other end of a connection, as far as mobimux can tell.
#[derive(Clone)]
pub struct Peer {
    pub ip: String,
    /// The browser, as its `User-Agent` names it; empty when it does not.
    pub user_agent: String,
    /// The tailnet login, when the connection came through tailscale serve.
    pub user: Option<String>,
    /// The page's origin (checked to be one of mobimux's own): passkeys are bound to it.
    pub origin: String,
    /// The host name the page was opened at.
    pub host: String,
    /// Came from the public internet through Tailscale Funnel.
    pub funnel: bool,
    /// Came through the relay.
    pub relay: bool,
}

impl Peer {
    /// Who a passkey step comes from, for its wait after failed tries: the tailnet login when
    /// Serve names one, else the address.
    pub fn who(&self) -> String {
        self.user.clone().unwrap_or_else(|| self.ip.clone())
    }
}

/// A device's public key, as logins name it: base64url.
pub type DeviceKey = String;

/// The device a sealed HTTP request came from, for the handlers that serve only an unlocked one
/// (`/file`, `/upload`, `/answer`). Requests not sealed carry none.
#[derive(Clone)]
pub struct Device(pub DeviceKey);

/// How long a carrier may wait before the handshake's first message.
const HANDSHAKE_WAIT: Duration = Duration::from_secs(30);
/// The largest body piece of a sealed response.
const PIECE: usize = 64 * 1024;

/// What a channel is for, from the handshake's first message. It could be replayed by someone who
/// recorded it, so it asks only for things that change nothing.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum First {
    /// The app's page; `msgs` are its first view requests.
    Page {
        #[serde(default)]
        msgs: Vec<serde_json::Value>,
    },
    /// One HTTP request, sealed: its body follows the handshake.
    Http {
        method: String,
        path: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
    },
}

/// Serves one channel to its end.
pub async fn serve(app: Arc<App>, peer: Peer, mut carrier: Carrier) {
    let msg1 = match tokio::time::timeout(HANDSHAKE_WAIT, carrier.rx.recv()).await {
        Ok(Some(Frame::Bin(b))) => b,
        _ => return,
    };
    let opened = match secure::accept(&app.identity, &msg1) {
        Ok(o) => o,
        Err(e) => {
            // A page that pinned another mobimux's key, or noise: it learns nothing but the close.
            tracing::debug!(ip = %peer.ip, "refused a channel: {e:#}");
            return;
        }
    };
    let device = URL_SAFE_NO_PAD.encode(opened.device);
    let first = match serde_json::from_slice::<First>(&opened.payload) {
        Ok(f) => f,
        Err(e) => {
            tracing::debug!(ip = %peer.ip, "a channel asked for nothing known: {e}");
            return;
        }
    };
    match first {
        First::Page { msgs } => {
            crate::server::page(app, peer, device, opened, msgs, carrier).await;
        }
        First::Http {
            method,
            path,
            headers,
        } => {
            if let Err(e) = http(app, &peer, device, opened, (method, path, headers), carrier).await
            {
                tracing::debug!(ip = %peer.ip, "a sealed request failed: {e:#}");
            }
        }
    }
}

/// The sealing end of a channel, shared by whatever writes to the page.
#[derive(Clone)]
pub struct Sealer {
    chan: Arc<Mutex<secure::Channel>>,
    tx: mpsc::Sender<Frame>,
}

impl Sealer {
    /// Sends one message; false once the carrier has closed.
    pub async fn send(&self, kind: u8, body: &[u8]) -> bool {
        let sealed = {
            let mut chan = self.chan.lock().unwrap_or_else(|e| e.into_inner());
            chan.seal(kind, body)
        };
        match sealed {
            Ok(s) => self.tx.send(Frame::Bin(s)).await.is_ok(),
            Err(e) => {
                tracing::warn!("could not seal a message: {e:#}");
                false
            }
        }
    }
}

/// The opening end: the page's messages, in order.
pub struct Opener {
    chan: Arc<Mutex<secure::Channel>>,
    rx: mpsc::Receiver<Frame>,
}

impl Opener {
    /// The next message; None when the carrier closed, or a message did not open (the channel is
    /// then broken for good).
    pub async fn recv(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            match self.rx.recv().await? {
                Frame::Bin(b) => {
                    let opened = self.chan.lock().unwrap_or_else(|e| e.into_inner()).open(&b);
                    return match opened {
                        Ok(m) => Some(m),
                        Err(e) => {
                            tracing::warn!("closing a channel: {e:#}");
                            None
                        }
                    };
                }
                // Carriers say things of their own in text; nothing in the channel is.
                Frame::Text(_) => continue,
            }
        }
    }
}

/// Answers the handshake with `payload`; then the channel's two ends.
pub async fn open(
    opened: secure::Opened,
    payload: &[u8],
    carrier: Carrier,
) -> Result<(Sealer, Opener)> {
    let (msg2, chan) = opened.reply(payload)?;
    carrier
        .tx
        .send(Frame::Bin(msg2))
        .await
        .ok()
        .context("the carrier closed")?;
    let chan = Arc::new(Mutex::new(chan));
    Ok((
        Sealer {
            chan: chan.clone(),
            tx: carrier.tx,
        },
        Opener {
            chan,
            rx: carrier.rx,
        },
    ))
}

/// Request headers a sealed request may not set: the channel's own carrier says these.
const CARRIER_HEADERS: [HeaderName; 6] = [
    header::HOST,
    header::ORIGIN,
    header::COOKIE,
    header::CONNECTION,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

/// Serves one sealed HTTP request through mobimux's router, as from `device`: `J {status,
/// headers}`, then the body in `B` pieces, then an empty `B`. Its own body comes the same way
/// from the page, after the handshake, so a recorded handshake replayed does nothing.
async fn http(
    app: Arc<App>,
    peer: &Peer,
    device: DeviceKey,
    opened: secure::Opened,
    (method, path, headers): (String, String, Vec<(String, String)>),
    carrier: Carrier,
) -> Result<()> {
    let (sealer, mut opener) = open(opened, b"{}", carrier).await?;
    let method = Method::from_bytes(method.as_bytes())?;
    if !path.starts_with('/') || path.starts_with("/ws") {
        bail!("not a path for a sealed request: {path}");
    }
    let mut req = Request::builder().method(method.clone()).uri(&path);
    for (k, v) in &headers {
        let Ok(name) = HeaderName::from_bytes(k.as_bytes()) else {
            continue;
        };
        if CARRIER_HEADERS.contains(&name) || name.as_str().starts_with("tailscale-") {
            continue;
        }
        if let Ok(v) = HeaderValue::from_str(v) {
            req = req.header(name, v);
        }
    }
    req = req.header(header::HOST, &peer.host);
    req = req.header(header::ORIGIN, &peer.origin);
    if peer.funnel {
        req = req.header("tailscale-funnel-request", "?1");
    }
    // The body, as the page sends it; GET and HEAD have none, and do not wait for it.
    let body = if matches!(method, Method::GET | Method::HEAD) {
        Body::empty()
    } else {
        let (tx, rx) = mpsc::channel::<std::io::Result<axum::body::Bytes>>(8);
        tokio::spawn(async move {
            while let Some((kind, piece)) = opener.recv().await {
                if kind != BYTES || piece.is_empty() {
                    return;
                }
                if tx.send(Ok(piece.into())).await.is_err() {
                    return;
                }
            }
            let _ = tx
                .send(Err(std::io::Error::other("the page went away")))
                .await;
        });
        Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|piece| (piece, rx))
        }))
    };
    let mut req = req.body(body)?;
    req.extensions_mut().insert(Device(device));
    let res = crate::server::router(app).oneshot(req).await?;
    let head = json!({
        "status": res.status().as_u16(),
        "headers": res
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str(), v.to_str().ok()?)))
            .collect::<Vec<_>>(),
    });
    if !sealer.send(JSON, head.to_string().as_bytes()).await {
        return Ok(());
    }
    let mut body = res.into_body().into_data_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        for piece in chunk.chunks(PIECE) {
            if !sealer.send(BYTES, piece).await {
                return Ok(());
            }
        }
    }
    sealer.send(BYTES, &[]).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure::Identity;

    /// An App in a folder of its own, reached from nowhere but these tests.
    fn app(name: &str) -> (Arc<App>, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("mobimux-channel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::new(
            crate::app::Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: Identity::open(&dir).unwrap(),
            },
            crate::store::Store::open(&dir.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&dir)),
            crate::devices::Devices::open(&dir),
        );
        (app, dir)
    }

    fn peer(ip: &str) -> Peer {
        Peer {
            ip: ip.into(),
            user_agent: "test".into(),
            user: None,
            origin: "http://localhost".into(),
            host: "localhost".into(),
            funnel: false,
            relay: false,
        }
    }

    /// A page's end: the handshake as the page makes it, with snow.
    struct Page {
        to: mpsc::Sender<Frame>,
        from: mpsc::Receiver<Frame>,
        chan: secure::Channel,
    }

    impl Page {
        async fn open(
            app: &Arc<App>,
            peer: Peer,
            first: serde_json::Value,
        ) -> (Page, serde_json::Value) {
            let (to, rx) = mpsc::channel(16);
            let (tx, mut from) = mpsc::channel(16);
            tokio::spawn(serve(app.clone(), peer, Carrier { tx, rx }));
            let (msg1, state) = secure::tests::initiator(&app.identity, &[5u8; 32], &first);
            to.send(Frame::Bin(msg1)).await.unwrap();
            let Some(Frame::Bin(msg2)) = from.recv().await else {
                panic!("no answer to the handshake");
            };
            let (hello, chan) = secure::tests::finish(state, &msg2);
            (Page { to, from, chan }, hello)
        }

        async fn send(&mut self, kind: u8, body: &[u8]) {
            let sealed = self.chan.seal(kind, body).unwrap();
            self.to.send(Frame::Bin(sealed)).await.unwrap();
        }

        async fn recv(&mut self) -> Option<(u8, Vec<u8>)> {
            let wait = tokio::time::timeout(Duration::from_secs(5), self.from.recv());
            match wait.await.ok()?? {
                Frame::Bin(b) => Some(self.chan.open(&b).unwrap()),
                Frame::Text(_) => None,
            }
        }

        async fn json(&mut self) -> serde_json::Value {
            let (kind, body) = self.recv().await.expect("a message");
            assert_eq!(kind, JSON);
            serde_json::from_slice(&body).unwrap()
        }
    }

    #[tokio::test]
    async fn a_new_device_is_locked_and_only_the_passkey_steps_are_open() {
        let (app, dir) = app("page");
        let first = json!({"kind": "page", "msgs": [{"t": "unview"}]});
        let (mut page, hello) = Page::open(&app, peer("10.0.0.1"), first.clone()).await;
        assert_eq!(hello["t"], "hello");
        assert_eq!(hello["locked"], true);
        // The app's messages get "locked" back; a step this channel did not start is refused.
        page.send(JSON, br#"{"t":"devices"}"#).await;
        assert_eq!(page.json().await["t"], "locked");
        page.send(JSON, br#"{"t":"auth_login_finish","id":"nope","credential":{"id":"x","rawId":"eA","response":{"authenticatorData":"eA","clientDataJSON":"eA","signature":"eA"},"type":"public-key","extensions":{}}}"#).await;
        let refused = page.json().await;
        assert_eq!(refused["t"], "auth_error", "{refused}");
        // A wrong setup code, with the reason.
        page.send(JSON, br#"{"t":"auth_register_start","code":"ABCD-EFGH"}"#)
            .await;
        let refused = page.json().await;
        assert_eq!(refused["t"], "auth_error");
        assert!(refused["text"].as_str().unwrap().contains("wrong"));
        // Even a right one waits a moment after a wrong one, from the same address.
        let code = app.auth.new_code().unwrap();
        let start = json!({"t": "auth_register_start", "code": code}).to_string();
        page.send(JSON, start.as_bytes()).await;
        assert_eq!(page.json().await["wait"], true);
        // From another: the browser's options.
        let (mut page, _) = Page::open(&app, peer("10.0.0.2"), first).await;
        page.send(JSON, start.as_bytes()).await;
        let options = page.json().await;
        assert_eq!(options["t"], "auth_options");
        assert_eq!(options["options"]["publicKey"]["rp"]["id"], "localhost");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_unlocked_page_needs_the_passkey_again_for_guarded_actions() {
        let (app, dir) = app("guarded");
        let (mut page, hello) =
            Page::open(&app, peer("10.0.0.1"), json!({"kind": "page", "msgs": []})).await;
        assert_eq!(hello["locked"], true);
        drop(page);
        app.auth
            .unlock_for_test(&secure::tests::device_of(&[5u8; 32]));
        let sample = app
            .voiceprints
            .add_sample("model", "Mine", 2000, vec![1.0; 192])
            .unwrap();
        (page, _) = Page::open(&app, peer("10.0.0.1"), json!({"kind": "page", "msgs": []})).await;
        let refusals = [
            json!({"t": "voice_speaker_enroll", "label": "Theirs", "pcm16": ""}),
            json!({"t": "voice_speaker_delete", "id": sample.id}),
            json!({"t": "voice_speaker_clear"}),
            json!({"t": "auth_remove", "id": "test-key"}),
            json!({"t": "auth_code"}),
            // Nor does a finish for a prompt this page did not start confirm anything.
            json!({"t": "auth_confirm_finish", "id": "nope", "credential": {"id": "x", "rawId": "eA", "response": {"authenticatorData": "eA", "clientDataJSON": "eA", "signature": "eA"}, "type": "public-key", "extensions": {}}}),
        ];
        for msg in refusals {
            page.send(JSON, msg.to_string().as_bytes()).await;
            let answer = loop {
                let m = page.json().await;
                assert_ne!(m["t"], "auth_code", "{m}");
                let refused = ["error", "voice.speaker_error", "auth_error"];
                if refused.iter().any(|t| m["t"] == *t) {
                    break m;
                }
            };
            let text = answer["text"].as_str().unwrap();
            assert!(text.contains("passkey"), "{msg}: {answer}");
        }
        assert!(app.voiceprints.profile_for_daemon().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn passkeys_are_never_set_up_from_funnel() {
        let (app, dir) = app("funnel");
        let code = app.auth.new_code().unwrap();
        let funnel = Peer {
            funnel: true,
            ..peer("203.0.113.9")
        };
        let (mut page, _) = Page::open(&app, funnel, json!({"kind": "page"})).await;
        let start = json!({"t": "auth_register_start", "code": code}).to_string();
        page.send(JSON, start.as_bytes()).await;
        let refused = page.json().await;
        assert!(refused["text"].as_str().unwrap().contains("tailnet"));
        // Unlocking with a passkey set up before is allowed.
        page.send(JSON, br#"{"t":"auth_login_start"}"#).await;
        assert_ne!(page.json().await["text"], refused["text"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_sealed_request_serves_only_a_device_that_is_in() {
        let (app, dir) = app("http");
        let path = dir.join("state.json");
        let first = json!({"kind": "http", "method": "GET", "path": format!("/file?path={}", path.display()), "headers": [["range", "bytes=0-1"]]});
        let (mut page, hello) = Page::open(&app, peer("10.0.0.1"), first).await;
        assert_eq!(hello, json!({}));
        let head = page.json().await;
        assert_eq!(head["status"], 401);
        // The body, then its end.
        let mut body = Vec::new();
        while let Some((kind, piece)) = page.recv().await {
            assert_eq!(kind, BYTES);
            if piece.is_empty() {
                break;
            }
            body.extend(piece);
        }
        assert!(String::from_utf8(body).unwrap().contains("Locked"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_handshake_for_another_key_is_dropped_unanswered() {
        let (app, dir) = app("other");
        std::fs::create_dir_all(dir.join("other")).unwrap();
        let other = Identity::open(&dir.join("other")).unwrap();
        let (to, rx) = mpsc::channel(16);
        let (tx, mut from) = mpsc::channel(16);
        tokio::spawn(serve(app.clone(), peer("10.0.0.1"), Carrier { tx, rx }));
        let (msg1, _) = secure::tests::initiator(&other, &[5u8; 32], &json!({"kind": "page"}));
        to.send(Frame::Bin(msg1)).await.unwrap();
        assert!(from.recv().await.is_none(), "closed without an answer");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
