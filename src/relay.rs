//! mobimux's end of the relay (see RELAY.md, "The relay"): one WebSocket to the relay's Durable
//! Object, kept open whenever the network allows, proving mobimux holds the relay key, and carrying
//! every phone's connection through it. Each phone WebSocket becomes a channel exactly like one
//! to mobimux's own port; each plain HTTP request (the app's files, `/key`) goes through the same
//! router.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Method, Request, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{SinkExt, StreamExt};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;

use crate::app::App;
use crate::channel::{self, Carrier, Frame, Peer};

/// What the relay signs over: the nonce it sent, after this.
const PROOF_PREFIX: &str = "mobimux-relay-v1:";

/// The environment variables holding the Cloudflare Access service token for a relay behind
/// Access. They are convenient on a service manager, but on macOS `ps eww` shows a process's
/// environment, so `--relay-access-stdin` is the way to keep a secret out of the process list.
pub const ACCESS_ID_VAR: &str = "MOBIMUX_RELAY_ACCESS_CLIENT_ID";
pub const ACCESS_SECRET_VAR: &str = "MOBIMUX_RELAY_ACCESS_CLIENT_SECRET";

/// Frame types on the link, the same in `relay/src/index.ts`: `[u8 type][u32 stream][payload]`.
mod kind {
    /// To mobimux: a phone's WebSocket opened (JSON: origin, host, user agent, address).
    pub const OPEN_WS: u8 = 1;
    /// To mobimux: a plain request (JSON: method, path, headers, address).
    pub const OPEN_HTTP: u8 = 2;
    /// Either way: a WebSocket message.
    pub const DATA_BIN: u8 = 3;
    pub const DATA_TEXT: u8 = 4;
    /// Either way: the stream ended.
    pub const CLOSE: u8 = 5;
    /// From mobimux: a response's head (JSON: status, headers), its body in pieces, its end.
    pub const HTTP_HEAD: u8 = 6;
    pub const HTTP_BODY: u8 = 7;
    pub const HTTP_END: u8 = 8;
}

/// How often mobimux pings the relay, and how long a ping may go unanswered before the link is
/// taken for dead (a laptop waking from sleep, a network gone).
const PING_EVERY: Duration = Duration::from_secs(20);
const PONG_WAIT: Duration = Duration::from_secs(10);
/// The longest wait between tries to reach the relay.
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// The largest body piece of a plain response.
const PIECE: usize = 64 * 1024;

/// A Cloudflare Access service token, which mobimux shows Access on every link to a relay that
/// Access guards. No `Debug`, so the secret cannot end up in a log line.
pub struct Access {
    id: String,
    secret: String,
}

impl Access {
    /// The token from [`ACCESS_ID_VAR`] and [`ACCESS_SECRET_VAR`]: both or neither.
    pub fn from_env() -> Result<Option<Self>> {
        Self::from_vars(
            std::env::var(ACCESS_ID_VAR).ok(),
            std::env::var(ACCESS_SECRET_VAR).ok(),
        )
    }

    /// Reads the token as two lines on stdin: the client id, then the secret. Nothing is put in
    /// the environment or the argument list, so neither `ps` form can show it.
    pub fn from_stdin() -> Result<Option<Self>> {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() {
            bail!(
                "--relay-access-stdin reads the client id and secret as two lines on stdin; pipe them in"
            );
        }
        Self::from_reader(std::io::stdin().lock())
    }

    fn from_reader(mut reader: impl std::io::BufRead) -> Result<Option<Self>> {
        let mut id = String::new();
        let mut secret = String::new();
        reader
            .read_line(&mut id)
            .context("reading the Access client id from stdin")?;
        reader
            .read_line(&mut secret)
            .context("reading the Access client secret from stdin")?;
        let id = id.trim_end_matches(['\r', '\n']).to_string();
        let secret = secret.trim_end_matches(['\r', '\n']).to_string();
        if id.is_empty() && secret.is_empty() {
            bail!(
                "--relay-access-stdin needs the client id on the first line and the secret on the second"
            );
        }
        Self::from_vars(Some(id), Some(secret))
    }

    fn from_vars(id: Option<String>, secret: Option<String>) -> Result<Option<Self>> {
        let set = |v: Option<String>| v.filter(|v| !v.is_empty());
        match (set(id), set(secret)) {
            (Some(id), Some(secret)) => Ok(Some(Access { id, secret })),
            (None, None) => Ok(None),
            _ => bail!("set both {ACCESS_ID_VAR} and {ACCESS_SECRET_VAR}, or neither"),
        }
    }
}

/// The relay, as the status page shows it.
pub struct Relay {
    pub url: String,
    access: Option<Access>,
    online: AtomicBool,
}

impl Relay {
    pub fn new(url: &str, access: Option<Access>) -> Result<Self> {
        let url = url.trim_end_matches('/').to_string();
        if !(url.starts_with("https://") || url.starts_with("http://localhost")) {
            bail!("the relay's address starts with https:// (got {url})");
        }
        Ok(Relay {
            url,
            access,
            online: AtomicBool::new(false),
        })
    }

    /// The relay's host name, which mobimux answers to.
    pub fn host(&self) -> &str {
        crate::server::host_of(&self.url)
    }

    pub fn online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }
}

/// mobimux's relay key, in `<state>/pki/relay.pem`: the relay holds its public half.
pub fn key(state: &Path) -> Result<SigningKey> {
    crate::push::load_key(&state.join("pki").join("relay.pem"), "relay key")
}

/// The relay key's public half as the relay's `HOST_KEY` takes it: the uncompressed point,
/// base64url.
pub fn public_text(key: &SigningKey) -> String {
    URL_SAFE_NO_PAD.encode(key.verifying_key().to_encoded_point(false).as_bytes())
}

/// Keeps mobimux on the relay for as long as it runs.
pub async fn run(app: Arc<App>, relay: Arc<Relay>, key: SigningKey) {
    let mut wait = Duration::from_secs(1);
    loop {
        let began = Instant::now();
        let r = link(&app, &relay, &key).await;
        relay.online.store(false, Ordering::Relaxed);
        match r {
            Ok(()) => tracing::info!("the relay link closed"),
            Err(e) => tracing::warn!("the relay link: {e:#}"),
        }
        // A link that held a while starts the waits again.
        if began.elapsed() > BACKOFF_MAX * 2 {
            wait = Duration::from_secs(1);
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(BACKOFF_MAX);
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// Opens TCP, and TLS checked against the system's certificates for `https`.
async fn dial(url: &str) -> Result<Box<dyn Io>> {
    let (tls, rest) = match url.split_once("://") {
        Some(("https", rest)) => (true, rest),
        Some(("http", rest)) => (false, rest),
        _ => bail!("not an http(s) address: {url}"),
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = crate::server::host_of(authority).to_string();
    let port = authority
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(if tls { 443 } else { 80 });
    let tcp = tokio::net::TcpStream::connect((host.as_str(), port))
        .await
        .with_context(|| format!("connecting to {host}:{port}"))?;
    tcp.set_nodelay(true)?;
    if !tls {
        return Ok(Box::new(tcp));
    }
    use rustls_platform_verifier::ConfigVerifierExt;
    let config = rustls::ClientConfig::with_platform_verifier()?;
    let name = rustls::pki_types::ServerName::try_from(host)?;
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .context("TLS with the relay")?;
    Ok(Box::new(stream))
}

/// The relay's messages before the link carries streams.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Hello {
    Challenge { nonce: String },
    Ready,
}

/// The WebSocket request for the link: `<url>/_relay/host`, with the Access service token's
/// headers when there is one.
fn host_request(relay: &Relay) -> Result<tungstenite::handshake::client::Request> {
    let ws_url = format!(
        "{}/_relay/host",
        relay
            .url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1)
    );
    let mut req = ws_url.into_client_request()?;
    if let Some(a) = &relay.access {
        let headers = req.headers_mut();
        headers.insert("CF-Access-Client-Id", a.id.parse()?);
        headers.insert("CF-Access-Client-Secret", a.secret.parse()?);
    }
    Ok(req)
}

/// One link to the relay, until it drops.
async fn link(app: &Arc<App>, relay: &Arc<Relay>, key: &SigningKey) -> Result<()> {
    let req = host_request(relay)?;
    let io = dial(&relay.url).await?;
    let opened = tokio::time::timeout(
        Duration::from_secs(20),
        tokio_tungstenite::client_async(req, io),
    )
    .await
    .context("the relay did not answer")?;
    let (ws, _) = match opened {
        Ok(ws) => ws,
        // Access answers a link without a token it allows with a redirect to its login page, or
        // a refusal.
        Err(tungstenite::Error::Http(res)) if matches!(res.status().as_u16(), 302 | 401 | 403) => {
            bail!(
                "Cloudflare Access turned the relay link away (HTTP {}): give mobimux a service \
                 token that the relay's Access policy allows, in {ACCESS_ID_VAR} and \
                 {ACCESS_SECRET_VAR}",
                res.status().as_u16()
            )
        }
        Err(e) => return Err(e).context("opening the relay link"),
    };
    let (mut sink, mut stream) = ws.split();
    // It asks mobimux to sign a nonce with the relay key, then says it is ready.
    let mut next_hello = async || -> Result<Hello> {
        let m = tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .context("the relay went quiet")?
            .context("the relay closed")??;
        let t = match m {
            Message::Text(t) => t,
            Message::Close(Some(f)) => bail!("the relay closed the link: {}", f.reason),
            _ => bail!("the relay sent something unexpected"),
        };
        serde_json::from_str(&t).map_err(|e| anyhow!("the relay sent {t}: {e}"))
    };
    let Hello::Challenge { nonce } = next_hello().await? else {
        bail!("the relay did not ask who mobimux is");
    };
    let sig: Signature = key.sign(format!("{PROOF_PREFIX}{nonce}").as_bytes());
    let proof = json!({"t": "proof", "sig": URL_SAFE_NO_PAD.encode(sig.to_bytes())});
    sink.send(Message::Text(proof.to_string().into())).await?;
    if !matches!(next_hello().await, Ok(Hello::Ready)) {
        bail!(
            "the relay refused mobimux's relay key: set its HOST_KEY secret to what `mobimux relay-key` prints"
        );
    }
    relay.online.store(true, Ordering::Relaxed);
    tracing::info!(url = %relay.url, "on the relay");

    let (to_relay, mut outbox) = mpsc::channel::<Message>(256);
    let mut writer = tokio::spawn(async move {
        while let Some(m) = outbox.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let mut streams: HashMap<u32, mpsc::Sender<Frame>> = HashMap::new();
    let (ended_tx, mut ended) = mpsc::channel::<u32>(64);
    // The relay's runtime answers "ping" with "pong" without waking the Durable Object.
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut last_ping = Instant::now();
    let mut waiting_since: Option<Instant> = None;
    let result = loop {
        let msg = tokio::select! {
            m = stream.next() => m,
            _ = tick.tick() => {
                if waiting_since.is_some_and(|t| t.elapsed() > PONG_WAIT) {
                    break Err(anyhow!("the relay stopped answering"));
                }
                if waiting_since.is_none() && last_ping.elapsed() >= PING_EVERY {
                    last_ping = Instant::now();
                    waiting_since = Some(last_ping);
                    if to_relay.send(Message::Text("ping".into())).await.is_err() {
                        break Ok(());
                    }
                }
                continue;
            }
            Some(id) = ended.recv() => {
                streams.remove(&id);
                continue;
            }
            _ = &mut writer => break Ok(()),
        };
        let m = match msg {
            Some(Ok(m)) => m,
            Some(Err(e)) => break Err(e.into()),
            None => break Ok(()),
        };
        // Anything from the relay shows the link is alive.
        waiting_since = None;
        let b = match m {
            Message::Binary(b) => b,
            Message::Close(_) => break Ok(()),
            _ => continue,
        };
        let Some((&t, rest)) = b.split_first() else {
            continue;
        };
        let Some((id, payload)) = rest
            .split_first_chunk::<4>()
            .map(|(id, p)| (u32::from_be_bytes(*id), p))
        else {
            continue;
        };
        match t {
            kind::OPEN_WS => match open_ws(app, id, payload, &to_relay, &ended_tx) {
                Ok(inbox) => {
                    streams.insert(id, inbox);
                }
                Err(e) => {
                    tracing::warn!("refused a phone through the relay: {e:#}");
                    let _ = to_relay.send(frame(kind::CLOSE, id, &[])).await;
                }
            },
            kind::OPEN_HTTP => {
                let (app, to_relay, payload) = (app.clone(), to_relay.clone(), payload.to_vec());
                tokio::spawn(async move {
                    if let Err(e) = plain_http(app, id, &payload, &to_relay).await {
                        tracing::debug!("a request through the relay: {e:#}");
                        let head = json!({"status": 502, "headers": []}).to_string();
                        let _ = to_relay
                            .send(frame(kind::HTTP_HEAD, id, head.as_bytes()))
                            .await;
                        let _ = to_relay.send(frame(kind::HTTP_END, id, &[])).await;
                    }
                });
            }
            kind::DATA_BIN | kind::DATA_TEXT => {
                let f = if t == kind::DATA_BIN {
                    Frame::Bin(payload.to_vec())
                } else {
                    Frame::Text(String::from_utf8_lossy(payload).into_owned())
                };
                if let Some(inbox) = streams.get(&id)
                    && inbox.send(f).await.is_err()
                {
                    streams.remove(&id);
                }
            }
            kind::CLOSE => {
                streams.remove(&id);
            }
            _ => {}
        }
    };
    writer.abort();
    result
}

/// A frame of the link.
fn frame(t: u8, id: u32, payload: &[u8]) -> Message {
    let mut b = Vec::with_capacity(5 + payload.len());
    b.push(t);
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(payload);
    Message::Binary(b.into())
}

/// Who opened a stream, as the relay saw them.
#[derive(Deserialize)]
struct Opener {
    #[serde(default)]
    origin: String,
    host: String,
    #[serde(default)]
    user_agent: String,
    #[serde(default)]
    ip: String,
}

/// A phone's WebSocket through the relay: a channel like any other, with the same host and origin
/// checks as one to mobimux's own port. Returns where its messages go.
fn open_ws(
    app: &Arc<App>,
    id: u32,
    payload: &[u8],
    to_relay: &mpsc::Sender<Message>,
    ended: &mpsc::Sender<u32>,
) -> Result<mpsc::Sender<Frame>> {
    let who: Opener = serde_json::from_slice(payload)?;
    let host = crate::server::host_of(&who.host);
    if !crate::server::allowed(app, host) {
        bail!("unknown host {host}");
    }
    if !crate::server::allowed(app, crate::server::host_of(&who.origin)) {
        bail!("foreign origin {}", who.origin);
    }
    let peer = Peer {
        ip: who.ip,
        user_agent: who.user_agent,
        user: None,
        origin: who.origin,
        host: host.to_string(),
        funnel: false,
        relay: true,
    };
    let (inbox, rx) = mpsc::channel::<Frame>(64);
    let (tx, mut outbox) = mpsc::channel::<Frame>(64);
    let to_relay = to_relay.clone();
    tokio::spawn(async move {
        while let Some(f) = outbox.recv().await {
            let m = match f {
                Frame::Bin(b) => frame(kind::DATA_BIN, id, &b),
                Frame::Text(t) => frame(kind::DATA_TEXT, id, t.as_bytes()),
            };
            if to_relay.send(m).await.is_err() {
                return;
            }
        }
        let _ = to_relay.send(frame(kind::CLOSE, id, &[])).await;
    });
    let app = app.clone();
    let ended = ended.clone();
    tokio::spawn(async move {
        channel::serve(app, peer, Carrier { tx, rx }).await;
        let _ = ended.send(id).await;
    });
    Ok(inbox)
}

/// A plain request through the relay.
#[derive(Deserialize)]
struct Plain {
    method: String,
    path: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
}

/// Serves a plain request (the app's own files, `/key`) through the router, as if to mobimux's
/// own port: the guard checks its host as always. Only GET and HEAD: everything else is sealed.
async fn plain_http(
    app: Arc<App>,
    id: u32,
    payload: &[u8],
    to_relay: &mpsc::Sender<Message>,
) -> Result<()> {
    let p: Plain = serde_json::from_slice(payload)?;
    let method = Method::from_bytes(p.method.as_bytes())?;
    if !matches!(method, Method::GET | Method::HEAD) || !p.path.starts_with('/') {
        bail!("{} {} is not served plain", p.method, p.path);
    }
    let mut req = Request::builder().method(method).uri(&p.path);
    for (k, v) in &p.headers {
        if let (Ok(k), Ok(v)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) && k != header::COOKIE
            && !k.as_str().starts_with("tailscale-")
        {
            req = req.header(k, v);
        }
    }
    let res = crate::server::router(app)
        .oneshot(req.body(Body::empty())?)
        .await?;
    let head = json!({
        "status": res.status().as_u16(),
        "headers": res
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str(), v.to_str().ok()?)))
            .collect::<Vec<_>>(),
    });
    to_relay
        .send(frame(kind::HTTP_HEAD, id, head.to_string().as_bytes()))
        .await?;
    let mut body = res.into_body().into_data_stream();
    while let Some(chunk) = body.next().await {
        for piece in chunk?.chunks(PIECE) {
            to_relay.send(frame(kind::HTTP_BODY, id, piece)).await?;
        }
    }
    to_relay.send(frame(kind::HTTP_END, id, &[])).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_proof_verifies_with_the_public_text() {
        use p256::ecdsa::signature::Verifier;
        let key = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
        let sig: Signature = key.sign(format!("{PROOF_PREFIX}abc").as_bytes());
        let public = URL_SAFE_NO_PAD.decode(public_text(&key)).unwrap();
        assert_eq!(public.len(), 65);
        let verifying = p256::ecdsa::VerifyingKey::from_sec1_bytes(&public).unwrap();
        assert!(
            verifying
                .verify(format!("{PROOF_PREFIX}abc").as_bytes(), &sig)
                .is_ok()
        );
        assert_eq!(sig.to_bytes().len(), 64, "the r||s form WebCrypto checks");
    }

    #[test]
    fn a_relay_address_is_https() {
        assert!(Relay::new("https://mobimux-relay.example.workers.dev/", None).is_ok());
        assert_eq!(
            Relay::new("https://r.example.com", None).unwrap().host(),
            "r.example.com"
        );
        assert!(Relay::new("http://localhost:8787", None).is_ok());
        assert!(Relay::new("http://r.example.com", None).is_err());
    }

    #[test]
    fn an_access_token_needs_both_halves() {
        let s = |v: &str| Some(v.to_string());
        assert!(Access::from_vars(s("id"), s("secret")).unwrap().is_some());
        assert!(Access::from_vars(None, None).unwrap().is_none());
        assert!(Access::from_vars(s(""), s("")).unwrap().is_none());
        assert!(Access::from_vars(s("id"), None).is_err());
        assert!(Access::from_vars(None, s("secret")).is_err());
    }

    #[test]
    fn an_access_token_reads_two_lines_from_stdin() {
        assert!(
            Access::from_reader(&b"id.access\r\nsecret\r\n"[..])
                .unwrap()
                .is_some()
        );
        assert!(Access::from_reader(&b""[..]).is_err());
        assert!(Access::from_reader(&b"id.access\n"[..]).is_err());
    }

    #[test]
    fn the_link_shows_access_its_token() {
        let plain = Relay::new("https://r.example.com", None).unwrap();
        let req = host_request(&plain).unwrap();
        assert_eq!(req.uri(), "wss://r.example.com/_relay/host");
        assert!(!req.headers().contains_key("cf-access-client-id"));

        let access = Access::from_vars(Some("id.access".into()), Some("s3cret".into())).unwrap();
        let guarded = Relay::new("https://r.example.com", access).unwrap();
        let req = host_request(&guarded).unwrap();
        assert_eq!(req.headers()["cf-access-client-id"], "id.access");
        assert_eq!(req.headers()["cf-access-client-secret"], "s3cret");
    }
}
