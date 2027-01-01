//! The web server: the app's files, `/ws` for each page's secure channel (`channel.rs`), and the
//! requests a page seals into a channel of their own (`/file`, `/render`, `/upload`, `/answer`). The same
//! router serves what comes through the relay (`relay.rs`).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Extension;
use axum::Router;
use axum::body::Body;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use rust_embed::RustEmbed;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::actions;
use crate::app::App;
use crate::auth::{self, Access, Guarded};
use crate::channel::{self, Carrier, Device, DeviceKey, Frame, Opener, Peer};
use crate::push;
use crate::queue;
use crate::screen::DialogInput;
use crate::secure;
use crate::system;
use crate::uploads;
use crate::views::{self, ChatReq};

#[derive(RustEmbed)]
#[folder = "web/dist"]
struct Assets;

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
                   img-src 'self' data: blob:; connect-src 'self'; frame-ancestors 'none'; \
                   base-uri 'none'; form-action 'none'";

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/ws", get(ws))
        .route("/manifest.webmanifest", get(web_manifest))
        .route("/agent-icon/{file}", get(agent_icon))
        .route("/file", get(file))
        .route("/render", get(render_page))
        .route("/answer", post(answer_prompt))
        .route("/key", get(identity_key))
        .route("/upload", post(upload))
        .fallback(get(asset))
        // Answers are small; an upload reads its own body, once unlocked.
        .layer(DefaultBodyLimit::max(BODY_MAX))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// The largest body of a request other than an upload.
const BODY_MAX: usize = 64 * 1024;

/// Host name from a `Host` header or an origin, without port or scheme.
pub fn host_of(value: &str) -> &str {
    let v = value.split_once("://").map_or(value, |(_, rest)| rest);
    let v = v.split('/').next().unwrap_or(v);
    if let Some(rest) = v.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    v.rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
        .map_or(v, |(host, _)| host)
}

pub fn allowed(app: &App, host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
        || app
            .allowed_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(host))
}

/// Whether a request came from the public internet through Tailscale Funnel. Tailscale marks
/// every such request with `Tailscale-Funnel-Request`, dropping any copy the client sent
/// (<https://tailscale.com/s/serve-headers>); mobimux listens only on loopback, so nothing else
/// can add it. Passkeys are set up only from the tailnet, even with Funnel allowed (see
/// `register_start`): a setup code then never has to stand alone against Funnel's internet.
fn from_funnel(headers: &HeaderMap) -> bool {
    headers.contains_key("tailscale-funnel-request")
}

/// Refuses requests for a host name mobimux does not serve (DNS rebinding), WebSocket
/// connections and uploads from another site's page, and requests from the internet unless
/// allowed.
async fn guard(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if from_funnel(headers) && !app.allow_funnel {
        // Quietly: the internet's scanners would fill the log.
        tracing::debug!(path = req.uri().path(), "refused: from Funnel");
        return (
            StatusCode::FORBIDDEN,
            "mobimux is not open to the internet. Start it with --allow-funnel to allow that.",
        )
            .into_response();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(host_of);
    if !host.is_some_and(|h| allowed(&app, h)) {
        tracing::warn!(?host, "refused: unknown host");
        return (
            StatusCode::FORBIDDEN,
            "Unknown host. Start mobimux with --allow-host <name>.",
        )
            .into_response();
    }
    if req.uri().path() == "/ws" || !matches!(*req.method(), Method::GET | Method::HEAD) {
        let origin = headers.get(header::ORIGIN).and_then(|h| h.to_str().ok());
        if !origin.is_some_and(|o| allowed(&app, host_of(o))) {
            tracing::warn!(?origin, "refused: foreign origin");
            return (StatusCode::FORBIDDEN, "Foreign origin").into_response();
        }
    }
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    // A route with a stricter policy of its own (`/file`) keeps it.
    h.entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(CSP));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

/// Whether the request's `Accept-Encoding` takes `coding` (and does not refuse it with `q=0`).
fn accepts(headers: &HeaderMap, coding: &str) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.split(';').map(str::trim);
            parts.next().is_some_and(|c| c.eq_ignore_ascii_case(coding))
                && !parts.any(|p| {
                    p.strip_prefix("q=")
                        .and_then(|q| q.trim().parse::<f32>().ok())
                        .is_some_and(|q| q <= 0.0)
                })
        })
}

/// The web app manifest, named after the server so each installed app is distinguishable.
/// The static manifest supplies everything else, including the stable identity `/mobimux`.
fn manifest_for(hostname: &str) -> Option<String> {
    let file = Assets::get("manifest.webmanifest")?;
    let mut manifest: serde_json::Value = serde_json::from_slice(&file.data).ok()?;
    let fields = manifest.as_object_mut()?;
    fields.insert("name".into(), hostname.into());
    fields.insert("short_name".into(), hostname.into());
    serde_json::to_string(&manifest).ok()
}

async fn web_manifest(State(app): State<Arc<App>>) -> Response {
    let Some(body) = manifest_for(&app.hostname) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "application/manifest+json"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn asset(req: Request) -> Response {
    let path = req.uri().path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let (file, path) = match Assets::get(path) {
        Some(f) => (f, path),
        None => match Assets::get("index.html") {
            Some(f) if !path.contains('.') => (f, "index.html"),
            _ => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    // Scripts and style sheets are built with Brotli and gzip copies beside them.
    let (file, encoding) = ["br", "gzip"]
        .into_iter()
        .filter(|&c| accepts(req.headers(), c))
        .find_map(|c| {
            let ext = if c == "br" { "br" } else { "gz" };
            Assets::get(&format!("{path}.{ext}")).map(|f| (f, Some(c)))
        })
        .unwrap_or((file, None));
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    // Built assets carry a content hash in their name; everything else must be re-checked.
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(mime.as_ref()) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if let Some(c) = encoding {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(c));
    }
    (headers, Body::from(file.data.into_owned())).into_response()
}

#[derive(Deserialize)]
struct UploadQuery {
    /// The file's name on the phone.
    name: String,
}

/// Saves a file from the composer, answering `{"path": …}` for the prompt to name.
async fn upload(
    State(app): State<Arc<App>>,
    Query(q): Query<UploadQuery>,
    device: Option<Extension<Device>>,
    body: Body,
) -> Response {
    // Checked before the body is read: a locked request never gets memory for its file.
    if let Some(refusal) = locked(&app, device.as_ref()) {
        return refusal;
    }
    let Ok(body) = axum::body::to_bytes(body, uploads::MAX_BYTES).await else {
        let mb = uploads::MAX_BYTES / 1024 / 1024;
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("The file is larger than {mb} MB"),
        )
            .into_response();
    };
    let Some(dir) = app.store.path().parent().map(|d| d.join("uploads")) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    match tokio::task::spawn_blocking(move || uploads::save(&dir, &q.name, &body)).await {
        Ok(Ok(path)) => {
            tracing::info!(path = %path.display(), "saved an upload");
            axum::Json(json!({ "path": path })).into_response()
        }
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The folders a path typed in a session is read from: the agent's working folder (else the
/// pane's, else the home folder), and the home folder for `~`. A hosted session's files are not
/// on this machine, so it has no local folder.
fn folders(
    app: &App,
    pane: Option<&str>,
) -> Option<(std::path::PathBuf, Option<std::path::PathBuf>)> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let fallback = || home.clone().unwrap_or_else(|| "/".into());
    let cwd = match pane {
        None => fallback(),
        Some(key) => match app.session(key) {
            None => fallback(),
            Some(rec) => match rec.location {
                crate::connector::Location::Tmux(_) => rec
                    .agent
                    .as_ref()
                    .and_then(|a| a.cwd.clone())
                    .unwrap_or_else(|| std::path::PathBuf::from(&rec.tmux_pane().pane.path)),
                crate::connector::Location::Process => rec
                    .agent
                    .as_ref()
                    .and_then(|a| a.cwd.clone())
                    .unwrap_or_else(fallback),
                crate::connector::Location::Managed => rec
                    .info
                    .cwd
                    .clone()
                    .or_else(|| rec.agent.as_ref().and_then(|a| a.cwd.clone()))
                    .unwrap_or_else(fallback),
                crate::connector::Location::Remote => return None,
            },
        },
    };
    Some((cwd, home))
}

/// Every file served from disk runs in a sandbox of its own: an HTML or SVG file an agent wrote
/// cannot run script as mobimux (with the user's login). It may show its own images and media.
const FILE_CSP: &str = "sandbox; default-src 'none'; img-src 'self' data:; media-src 'self'; \
                        style-src 'unsafe-inline'; frame-ancestors 'self'";

#[derive(Deserialize)]
struct FileQuery {
    /// The pane whose folder a relative path is read from.
    pane: Option<String>,
    path: String,
    /// Asks the phone to save it rather than show it.
    #[serde(default)]
    download: bool,
}

/// `GET /file?pane=&path=`: a file from disk, to an unlocked login only, with its kind read from
/// its content, in parts when asked (`Range`), shown in place unless `download`.
async fn file(
    State(app): State<Arc<App>>,
    Query(q): Query<FileQuery>,
    device: Option<Extension<Device>>,
    headers: HeaderMap,
) -> Response {
    if let Some(refusal) = locked(&app, device.as_ref()) {
        return refusal;
    }
    let Some((cwd, home)) = folders(&app, q.pane.as_deref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(path) = crate::files::resolve(&cwd, home.as_deref(), &q.path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let looked = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || crate::files::look(&path)).await
    };
    let Ok(Some(found)) = looked else {
        return (StatusCode::NOT_FOUND, "No such file").into_response();
    };
    let asked = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let Ok(part) = crate::files::range(asked, found.size) else {
        return (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{}", found.size))],
        )
            .into_response();
    };
    let (start, end) = part.unwrap_or((0, found.size));
    let mut f = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => return (StatusCode::FORBIDDEN, e.to_string()).into_response(),
    };
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    if start > 0 && f.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let body = Body::from_stream(file_stream(f.take(end - start)));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let disposition = format!(
        "{}; filename*=UTF-8''{}",
        if q.download { "attachment" } else { "inline" },
        percent_encode(&name)
    );
    let mut res = Response::new(body);
    *res.status_mut() = if part.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let h = res.headers_mut();
    let mut set = |k: header::HeaderName, v: String| {
        if let Ok(v) = HeaderValue::from_str(&v) {
            h.insert(k, v);
        }
    };
    set(header::CONTENT_TYPE, found.mime);
    set(header::CONTENT_LENGTH, (end - start).to_string());
    set(header::ACCEPT_RANGES, "bytes".into());
    set(header::CONTENT_DISPOSITION, disposition);
    set(header::CACHE_CONTROL, "private, no-cache".into());
    set(header::CONTENT_SECURITY_POLICY, FILE_CSP.into());
    if part.is_some() {
        set(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{}", end - 1, found.size),
        );
    }
    res
}

#[derive(Deserialize)]
struct RenderQuery {
    /// The pane whose folder a relative path is read from.
    pane: Option<String>,
    path: String,
    /// The picture's size in CSS pixels; clamped to what a screen can be.
    #[serde(default)]
    w: Option<u32>,
    #[serde(default)]
    h: Option<u32>,
}

/// `GET /render?pane=&path=&w=&h=`, sealed: a picture of a web page, rendered on this machine
/// when asked for, at the phone's size. Nothing is kept.
async fn render_page(
    State(app): State<Arc<App>>,
    Query(q): Query<RenderQuery>,
    device: Option<Extension<Device>>,
) -> Response {
    if let Some(refusal) = locked(&app, device.as_ref()) {
        return refusal;
    }
    let Some((cwd, home)) = folders(&app, q.pane.as_deref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(path) = crate::files::resolve(&cwd, home.as_deref(), &q.path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let looked = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || crate::files::look(&path)).await
    };
    let Ok(Some(found)) = looked else {
        return (StatusCode::NOT_FOUND, "No such file").into_response();
    };
    if !found.mime.starts_with("text/html") {
        return (StatusCode::BAD_REQUEST, "Not a web page").into_response();
    }
    let width = q.w.unwrap_or(412).clamp(240, 2000);
    let height = q.h.unwrap_or(900).clamp(320, 4000);
    match app.render.render(&path, width, height).await {
        Ok(png) => {
            let mut res = png.into_response();
            let headers = res.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("sandbox; default-src 'none'"),
            );
            res
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), "rendering a page: {e:#}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Could not render the page: {e:#}"),
            )
                .into_response()
        }
    }
}

/// A file read as a stream of chunks, for a response body; it ends at the first error.
fn file_stream(
    r: impl tokio::io::AsyncRead + Unpin + Send + 'static,
) -> impl futures_util::Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    use tokio::io::AsyncReadExt;
    futures_util::stream::unfold(Some(r), |state| async move {
        let mut r = state?;
        let mut buf = vec![0u8; 64 * 1024];
        match r.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), Some(r)))
            }
            Err(e) => Some((Err(e), None)),
        }
    })
}

/// A file name for `filename*=UTF-8''…`: unreserved characters as they are, the rest
/// percent-encoded.
fn percent_encode(name: &str) -> String {
    name.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[derive(Deserialize)]
struct AnswerBody {
    pane: String,
    n: u32,
    sig: String,
}

/// `POST /answer {pane, n, sig}`: answers a prompt from a notification's button, sealed by the
/// service worker. 401 when locked, 409 when that prompt is no longer on screen.
async fn answer_prompt(
    State(app): State<Arc<App>>,
    device: Option<Extension<Device>>,
    axum::Json(a): axum::Json<AnswerBody>,
) -> Response {
    if let Some(refusal) = locked(&app, device.as_ref()) {
        return refusal;
    }
    match actions::answer(&app, &a.pane, DialogInput::Pick(a.n), &a.sig).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::CONFLICT, e.to_string()).into_response(),
    }
}

/// A 401 unless the request was sealed by a device that is in: what serves files and acts for
/// the user comes only through the secure channel.
fn locked(app: &App, device: Option<&Extension<Device>>) -> Option<Response> {
    match device {
        Some(Extension(Device(d))) if app.auth.access(d) == Access::Unlocked => None,
        _ => Some(
            (
                StatusCode::UNAUTHORIZED,
                "Locked: open mobimux and unlock it first.",
            )
                .into_response(),
        ),
    }
}

/// `GET /key`: mobimux's public key, which pages pin and seal their channels to.
async fn identity_key(State(app): State<Arc<App>>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-cache")],
        app.identity.public_text(),
    )
        .into_response()
}

/// An agent plugin's icon, as `/agent-icon/<id>.svg`.
async fn agent_icon(State(app): State<Arc<App>>, Path(file): Path<String>) -> Response {
    let Some(plugin) = file.strip_suffix(".svg").and_then(|id| app.plugin(id)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        plugin.icon(),
    )
        .into_response()
}

/// Names this build of mobimux: the program file's size and modification time, and the page's
/// main script. Changes whenever mobimux is rebuilt and installed.
fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        if let Ok(m) = std::env::current_exe().and_then(std::fs::metadata) {
            m.len().hash(&mut h);
            m.modified().ok().hash(&mut h);
        }
        main_script().hash(&mut h);
        format!("{:016x}", h.finish())
    })
}

/// The path of the page's main script in the embedded index.html. Its name carries a hash of its
/// content, so it changes with every frontend build.
fn main_script() -> Option<&'static str> {
    static SCRIPT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SCRIPT
        .get_or_init(|| {
            let index = Assets::get("index.html")?;
            let html = std::str::from_utf8(&index.data).ok()?;
            let start = html.find("src=\"/assets/")? + 5;
            let end = start + html[start..].find('"')?;
            Some(html[start..end].to_string())
        })
        .as_deref()
}

/// Who is on the other end of a direct connection. One from loopback came through a local proxy
/// (tailscale serve), which names the real client in its headers; headers from anyone else are
/// not trusted. The guard has checked the origin is one of mobimux's own.
fn peer_of(addr: SocketAddr, headers: &HeaderMap) -> Peer {
    let header = |name: header::HeaderName| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let loopback = addr.ip().is_loopback();
    let forwarded = header(header::HeaderName::from_static("x-forwarded-for"))
        .filter(|_| loopback)
        .and_then(|v| v.split(',').next().map(|ip| ip.trim().to_string()));
    Peer {
        ip: forwarded.unwrap_or_else(|| addr.ip().to_string()),
        user_agent: header(header::USER_AGENT).unwrap_or_default(),
        user: header(header::HeaderName::from_static("tailscale-user-login")).filter(|_| loopback),
        origin: header(header::ORIGIN).unwrap_or_default(),
        host: header(header::HOST)
            .map(|h| host_of(&h).to_string())
            .unwrap_or_default(),
        funnel: from_funnel(headers),
        relay: false,
    }
}

/// `/ws`: a page's secure channel, carried by this WebSocket.
async fn ws(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let peer = peer_of(addr, &headers);
    upgrade
        .max_message_size(1 << 20)
        .on_upgrade(move |socket| carry(app, peer, socket))
}

/// Carries a channel on a WebSocket of mobimux's own: says the carrier is up (the relay says it
/// for its own), then passes frames both ways.
async fn carry(app: Arc<App>, peer: Peer, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (to_page, mut outbox) = mpsc::channel::<Frame>(64);
    let (inbox, from_page) = mpsc::channel::<Frame>(64);
    let online = json!({"t": "carrier", "online": true}).to_string();
    let writer = tokio::spawn(async move {
        if sink.send(Message::Text(online.into())).await.is_err() {
            return;
        }
        while let Some(f) = outbox.recv().await {
            let m = match f {
                Frame::Text(t) => Message::Text(t.into()),
                Frame::Bin(b) => Message::Binary(b.into()),
            };
            if sink.send(m).await.is_err() {
                return;
            }
        }
        let _ = sink.close().await;
    });
    let reader = tokio::spawn(async move {
        while let Some(Ok(m)) = stream.next().await {
            let f = match m {
                Message::Text(t) => Frame::Text(t.to_string()),
                Message::Binary(b) => Frame::Bin(b.to_vec()),
                Message::Close(_) => break,
                _ => continue,
            };
            if inbox.send(f).await.is_err() {
                break;
            }
        }
    });
    channel::serve(
        app,
        peer,
        Carrier {
            tx: to_page,
            rx: from_page,
        },
    )
    .await;
    reader.abort();
    // Let the last messages out before the socket closes.
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}

/// Messages from the page.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum In {
    Chat {
        pane: String,
        sub: Option<String>,
    },
    Older {
        before: usize,
    },
    Term {
        pane: String,
    },
    Unview,
    /// Asks for a `pong`, to check the connection is alive.
    Ping,
    Fit {
        pane: String,
        cols: u32,
        rows: u32,
    },
    Keys {
        pane: String,
        data: String,
    },
    /// A shell session's Clear: screen and scrollback, nothing running is touched.
    ShellClear {
        pane: String,
    },
    /// A shell session's Reset: the `reset` command at its prompt.
    ShellReset {
        pane: String,
    },
    /// Interrupts the agent's turn (the chat's stop button).
    Interrupt {
        pane: String,
    },
    /// The screen this page shows `pane`'s chat on, for the agent that designs its board.
    Screen {
        pane: String,
        #[serde(flatten)]
        report: crate::boards::screens::Report,
    },
    /// Moves through, ticks or closes a session's board.
    Board {
        pane: String,
        id: u64,
        #[serde(flatten)]
        act: crate::boards::Act,
    },
    /// Sends the agent the words on a button of its board.
    BoardAsk {
        pane: String,
        text: String,
    },
    /// Stops one of the agent's background tasks.
    TaskStop {
        pane: String,
        task: String,
    },
    Prompt {
        pane: String,
        client: String,
        seq: u64,
        text: String,
    },
    /// Takes back a prompt not yet typed, for the user to edit.
    /// Queues a prompt for when the agent finishes its turn.
    QueueAdd {
        pane: String,
        text: String,
    },
    /// Takes a queued prompt back, to edit it or drop it.
    QueueTake {
        pane: String,
        id: u64,
    },
    /// Types a queued prompt now.
    QueueSend {
        pane: String,
        id: u64,
    },
    /// Lets a held queue go on.
    QueueResume {
        pane: String,
    },
    Withdraw {
        client: String,
        seq: u64,
    },
    /// Picks option `n` of the dialog `sig`; with `text`, the option that takes text.
    Answer {
        pane: String,
        n: u32,
        sig: String,
        text: Option<String>,
    },
    /// Moves to the next question of the dialog `sig`'s form, or `back` to the one before.
    DialogMove {
        pane: String,
        sig: String,
        back: bool,
    },
    /// Closes the dialog `sig` without an answer, as Esc does.
    DialogClose {
        pane: String,
        sig: String,
    },
    /// Starts an agent or a shell: in `dir`, named `name` (or a made-up name when empty), with
    /// these labels, asked `prompt` first; `model` empty lets the agent use its own. When `in_pane`
    /// is set with `agent == "shell"`, adds a new shell window inside that pane's tmux session.
    /// A `dir` that does not exist is answered with `no_folder`, carrying the request back, unless
    /// `make_dir` (the owner agreed to it) creates it first.
    Create {
        agent: String,
        dir: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        labels: Vec<String>,
        #[serde(default)]
        prompt: String,
        #[serde(default)]
        model: String,
        #[serde(default)]
        in_pane: Option<String>,
        #[serde(default)]
        make_dir: bool,
    },
    /// Lists non-live stored conversations on demand; all home filtering stays client-side.
    PastSessions {
        all: bool,
        req: u64,
    },
    /// Resumes a plugin-verified transcript, or opens its already-live session.
    ResumeSession {
        agent: String,
        transcript: std::path::PathBuf,
    },
    /// Permanently removes a non-live stored transcript verified inside the plugin's directory.
    DeleteSession {
        agent: String,
        transcript: std::path::PathBuf,
    },
    RecoveryList,
    RecoveryBackup,
    RecoveryDismiss,
    Recover {
        at: u64,
        choices: Vec<crate::recovery::Choice>,
    },
    UsageCancel {
        pane: String,
        #[serde(default)]
        cancel_agent_timer: bool,
    },
    UsageResume {
        pane: String,
    },
    UsageReschedule {
        pane: String,
        due_ms: u64,
        #[serde(default)]
        cancel_agent_timer: bool,
    },
    IdleDefaultsSave {
        config: crate::idle::Defaults,
    },
    IdleSessionSave {
        pane: String,
        config: crate::idle::SessionConfig,
    },
    /// The models `agent` offers, for the start sheet or a running session. `dir` (when set) or
    /// `pane` resolves them in that folder, where the agent's own extensions may add models.
    /// `model`, when set and accepted by the plugin, is included so a valid current selection is
    /// not marked unavailable.
    Models {
        agent: String,
        req: u64,
        pane: Option<String>,
        #[serde(default)]
        dir: Option<String>,
        #[serde(default)]
        model: Option<String>,
    },
    /// Pins the session holding the pane to the top of the home page, or unpins it.
    Pin {
        pane: String,
        on: bool,
    },
    /// Whether Jarvis attaches to the session holding the pane when the user opens it; null
    /// follows its labels.
    JarvisOpen {
        pane: String,
        on: Option<bool>,
    },
    /// Archives the session holding the pane, or unarchives it.
    Archive {
        pane: String,
        on: bool,
    },
    Kill {
        pane: String,
    },
    /// Ends the subprocesses and nested agents scoped to `pane` (whole session for a primary or
    /// sole pane; only that pane for a nested pane), leaving the pane and its agent running.
    EndSubprocesses {
        pane: String,
    },
    /// Ends one subprocess of the pane and its children, if it is still a descendant.
    EndProcess {
        pane: String,
        pid: u32,
    },
    /// Reads a subprocess's full arguments for its expanded row, on demand.
    ProcessInfo {
        pane: String,
        pid: u32,
    },
    /// Moves a screen's tmux window into an agent session on the same tmux server.
    MoveScreen {
        pane: String,
        target: String,
    },
    /// Frees a nested shell into a top-level tmux session of its own.
    FreeScreen {
        pane: String,
    },
    /// Renames the session holding the pane.
    Rename {
        pane: String,
        name: String,
    },
    /// Gives the session holding the pane exactly these labels.
    Labels {
        pane: String,
        labels: Vec<String>,
    },
    /// Creates a label (no `from`) or changes one: its name, what it tells the agents started
    /// with it (empty for nothing), whether Jarvis attaches to its sessions (what is left out stays as it is), and the sessions of the panes it is given to or taken from.
    LabelSave {
        from: Option<String>,
        name: String,
        #[serde(default)]
        instructions: Option<String>,
        #[serde(default)]
        project_dir: Option<String>,
        #[serde(default)]
        jarvis_open: Option<bool>,
        #[serde(default)]
        add: Vec<String>,
        #[serde(default)]
        remove: Vec<String>,
    },
    /// Applies a label's project folder to every live session that has the label.
    LabelApply {
        name: String,
        project_dir: String,
    },
    LabelDelete {
        name: String,
    },
    /// Saves a start template, replacing the one of the same name.
    TemplateSave {
        template: crate::store::Template,
    },
    /// Saves the follow-up defaults every session starts from.
    FollowupDefaultsSave {
        config: crate::store::FollowupConfig,
    },
    /// Saves a session's follow-up choices in its tmux options.
    FollowupSessionSave {
        pane: String,
        config: crate::store::SessionFollowups,
    },
    /// Starts a session's follow-up now.
    FollowupRun {
        pane: String,
    },
    TemplateDelete {
        name: String,
    },
    /// Suggested next prompts on or off, and optionally how many per turn.
    Suggest {
        on: bool,
        #[serde(default)]
        count: Option<u8>,
    },
    /// Replaces the saved prompts.
    Prompts {
        prompts: Vec<String>,
    },
    /// Switches one default saved prompt on or off.
    PromptDefault {
        name: String,
        on: bool,
    },
    /// What to do when an agent looks stuck or looping.
    AutoFix {
        mode: crate::store::AutoFix,
    },
    /// Sends the corrective prompt for the agent's current warning.
    Fix {
        pane: String,
    },
    /// Hides the agent's current warning until it changes.
    DismissAlert {
        pane: String,
    },
    /// Asks for the status page's figures.
    Status,
    /// Starts one of the three aside modes about the reply at event `at`.
    Aside {
        pane: String,
        at: usize,
        mode: crate::connector::AsideMode,
        question: String,
    },
    /// The user has seen the agent's latest reply.
    Seen {
        pane: String,
    },
    /// Asks for the whole conversation of the open chat, as Markdown.
    Export,
    /// This browser turns notifications on: its push subscription, and what it wants.
    PushSubscribe {
        endpoint: String,
        p256dh: String,
        auth: String,
        prefs: push::Prefs,
    },
    PushPrefs {
        endpoint: String,
        prefs: push::Prefs,
    },
    PushUnsubscribe {
        endpoint: String,
    },
    /// Mutes this browser's notifications for now, or lets them come again.
    PushPause {
        endpoint: String,
        paused: bool,
    },
    /// Gives one session its own notification settings on this browser; with no `prefs`, it
    /// follows the defaults again.
    PushSession {
        endpoint: String,
        session: String,
        prefs: Option<push::Prefs>,
    },
    /// Asks whether this browser gets notifications, and which.
    PushGet {
        endpoint: String,
    },
    PushTest {
        endpoint: String,
    },
    /// An error in the page, for the log: phones have no console the user can read.
    PageError {
        text: String,
    },
    /// Asks for the devices connected now and lately.
    Devices,
    /// The page came into sight or went out of it: time away counts towards locking.
    Visible {
        on: bool,
    },
    /// Which of these paths, as written in a pane's conversation, are files, and of what kind
    /// (null for those that are not).
    Look {
        pane: String,
        paths: Vec<String>,
    },
    /// Names of files and folders that complete `text`, a word typed in a pane's composer.
    /// Completes a path: from the pane's folder, or, with no pane (the start sheet's folder), from
    /// the home folder; with `folders`, folders only.
    Complete {
        pane: Option<String>,
        text: String,
        #[serde(default)]
        folders: bool,
    },
    /// Asks for the passkeys and the lock rule.
    AuthKeys,
    AuthRemove {
        id: String,
    },
    AuthRule {
        rule: auth::LockRule,
    },
    /// Asks for a one-time code to set up another device.
    AuthCode,
    /// Starts asking for the passkey again, for one guarded action on an unlocked page.
    AuthConfirmStart {
        action: auth::Guarded,
    },
    /// Finishes it: the action's own message is then taken once.
    AuthConfirmFinish {
        id: String,
        credential: Box<webauthn_rs::prelude::PublicKeyCredential>,
    },
    /// Locks this page's login now.
    AuthLock,
    /// Starts setting up a passkey on a locked page, with a setup code.
    AuthRegisterStart {
        code: String,
    },
    /// Finishes it: the page is in.
    AuthRegisterFinish {
        id: String,
        name: String,
        credential: Box<webauthn_rs::prelude::RegisterPublicKeyCredential>,
    },
    /// Starts unlocking a locked page with a passkey.
    AuthLoginStart,
    /// Finishes it: the page is in.
    AuthLoginFinish {
        id: String,
        credential: Box<webauthn_rs::prelude::PublicKeyCredential>,
        /// The passkey's PRF output (base64url), when the authenticator gave one: it opens the
        /// connections' vault.
        #[serde(default)]
        prf: Option<String>,
    },
    /// A request of the Connections page (the MCP gateway); its answer carries the same `id`.
    Gateway {
        id: u64,
        req: crate::gateway::page::Req,
    },
    /// Saves the global preferred speaker voice for the optional local voice concierge.
    VoiceSet {
        voice: String,
    },
    /// Previews one local voice name from Settings.
    VoiceTest {
        voice: String,
    },
    VoiceSpeakerEnroll {
        label: String,
        pcm16: String,
    },
    VoiceSpeakerDelete {
        id: String,
    },
    VoiceSpeakerClear,
    VoiceSpeakerForget,
    VoiceSpeakerTest {
        pcm16: String,
    },
    /// Triggers a rate-limited live health check for the configured voice service.
    VoiceProbe,
    /// One 16 kHz mono int16 PCM mic audio chunk (base64) for the active Jarvis voice session.
    VoiceAudio {
        pcm16: String,
        /// Heard while Jarvis spoke, with his echo taken out by the page.
        #[serde(default)]
        over: bool,
    },
    /// How taking Jarvis's voice out of the microphone went over one stretch of speech: numbers only,
    /// for the log. -1 stands for never or not found.
    #[serde(rename_all = "camelCase")]
    VoiceEcho {
        played_ms: i64,
        cleaned_ms: i64,
        delay_ms: i64,
        removed_db: i64,
        mic_db: i64,
        talks: i64,
    },
    /// Something Jarvis's page did, for the history.
    JarvisNote {
        what: PageNote,
    },
    /// Asks for the history of what Jarvis heard and did.
    JarvisHistory,
    JarvisHistoryClear,
    /// A piece of the sound the user saves when Jarvis went wrong, 16-bit at 16 kHz.
    JarvisClipPart {
        id: u64,
        sound: crate::jarvishistory::Sound,
        data: String,
    },
    /// Saves the sound sent under `id`, with what the page says of it.
    JarvisClipSave {
        id: u64,
        about: serde_json::Value,
    },
    JarvisClipDelete {
        id: u64,
    },
    /// Streams one reply through the optional local voice daemon's TTS for Read aloud.
    VoiceRead {
        id: u64,
        text: String,
    },
    /// Stops this connection's active local Read aloud TTS stream.
    VoiceReadStop,
    /// Opens an always-listening Jarvis voice session, optionally attaching to `pane`.
    JarvisStart {
        #[serde(default)]
        pane: Option<String>,
        #[serde(default)]
        sid: u64,
        #[serde(default)]
        engaged: bool,
        /// The device's Android audio mode, for the log; none on other devices.
        #[serde(default)]
        audio: Option<AudioRoute>,
    },
    /// Hot-switches the active Jarvis session to `pane` (or detaches when `null`).
    JarvisAttach {
        #[serde(default)]
        pane: Option<String>,
    },
    /// Closes the active Jarvis voice session.
    JarvisStop,
    /// Manually wakes Jarvis from Standby into Engaged.
    JarvisWake,
    /// Manually returns Jarvis from Engaged to Standby.
    JarvisStandby,
    /// Cancels active Jarvis TTS synthesis (and resets listening state).
    JarvisInterrupt,
    /// Validates and persists server-wide Jarvis settings.
    JarvisSettingsSet {
        jarvis: crate::store::JarvisSettings,
    },
}

/// The most a page may say of a clip it saves, in bytes of JSON.
const MAX_CLIP_ABOUT: usize = 64 * 1024;

/// What a page tells the history: where the sound now plays, and taps.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PageNote {
    SoundMedia,
    SoundCall,
    TapStop,
    TapMute,
    TapUnmute,
    WentWrong,
}

impl PageNote {
    fn as_str(self) -> &'static str {
        match self {
            PageNote::SoundMedia => "sound_media",
            PageNote::SoundCall => "sound_call",
            PageNote::TapStop => "tap_stop",
            PageNote::TapMute => "tap_mute",
            PageNote::TapUnmute => "tap_unmute",
            PageNote::WentWrong => "went_wrong",
        }
    }
}

/// Adds to Jarvis's history, when the user keeps one.
fn note_jarvis(app: &App, kind: &str, why: &str) {
    crate::voice::note(
        app,
        crate::jarvishistory::Note {
            kind: kind.to_string(),
            why: why.to_string(),
            ..Default::default()
        },
    );
}

/// How a page on Android sounds while Jarvis is on.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AudioRoute {
    Auto,
    Media,
    Call,
}

struct View {
    task: JoinHandle<()>,
    requests: Option<mpsc::Sender<ChatReq>>,
}

/// A page's channel: its handshake is answered with `hello`, then it runs locked (only the
/// passkey steps) or unlocked (everything), changing in place as it unlocks and locks. `first`:
/// view requests from the handshake, run at once when the page is in.
pub async fn page(
    app: Arc<App>,
    peer: Peer,
    device: DeviceKey,
    opened: secure::Opened,
    first: Vec<serde_json::Value>,
    carrier: Carrier,
) {
    let in_now = app.auth.access(&device) == Access::Unlocked;
    // Tells the page which build it talks to, so a page from an older build offers to reload.
    let hello = json!({
        "t": "hello",
        "build": build_id(),
        "script": main_script(),
        // The release, for the settings page's About.
        "version": env!("CARGO_PKG_VERSION"),
        // The key browsers subscribe to notifications with; none when they are unavailable.
        "push_key": app.push.as_ref().map(|p| p.public_key()),
        // The server's clock, so the page counts how long agents have been at something by it.
        "now": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        "locked": !in_now,
    });
    let Ok((sealer, mut opener)) =
        channel::open(opened, hello.to_string().as_bytes(), carrier).await
    else {
        return;
    };
    let (out, mut rx) = mpsc::channel::<String>(256);
    let writer = {
        let sealer = sealer.clone();
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if !sealer.send(secure::JSON, m.as_bytes()).await {
                    break;
                }
            }
        })
    };
    let key = app.auth.key_of(&device);
    tracing::info!(
        ip = %peer.ip,
        device = key.as_ref().map_or("(unknown)", |(_, name)| name.as_str()),
        key = key.as_ref().map_or("-", |(id, _)| auth::short_key(id)),
        locked = !in_now,
        relay = peer.relay,
        user = peer.user.as_deref().unwrap_or("-"),
        user_agent = %peer.user_agent,
        "new connection"
    );
    // View requests from the handshake: only those that change nothing, as it could be replayed.
    let mut first: Vec<In> = first
        .into_iter()
        .filter_map(|m| serde_json::from_value(m).ok())
        .filter(|m| matches!(m, In::Chat { .. } | In::Term { .. } | In::Ping))
        .collect();
    // The page knows it is locked from `hello`; later it hears of each change.
    let mut told_locked = !in_now;
    loop {
        if app.auth.access(&device) == Access::Locked {
            if !told_locked {
                let _ = out.send(locked_msg()).await;
            }
            if !locked_page(&app, &peer, &device, &out, &mut opener).await {
                break;
            }
            let _ = out.send(json!({"t": "unlocked"}).to_string()).await;
            told_locked = false;
        }
        let ended = unlocked_page(
            &app,
            &peer,
            &device,
            &out,
            &mut opener,
            std::mem::take(&mut first),
        )
        .await;
        if ended == Ended::Closed {
            break;
        }
    }
    // Let a last message reach the page before the channel closes.
    drop(out);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}

/// How an unlocked page's time ended.
#[derive(PartialEq, Eq)]
enum Ended {
    Closed,
    Locked,
}

/// The next message from the page, or None once it has gone.
async fn next_msg(opener: &mut Opener, out: &views::Out) -> Option<Option<In>> {
    let (kind, body) = opener.recv().await?;
    if kind != secure::JSON {
        return Some(None);
    }
    match serde_json::from_slice::<In>(&body) {
        Ok(m) => Some(Some(m)),
        Err(e) => {
            tracing::debug!("a bad request: {e}");
            let _ = out
                .send(json!({"t": "error", "text": "Bad request"}).to_string())
                .await;
            Some(None)
        }
    }
}

/// A passkey step finished on another channel than the one it started on, or after the page
/// reconnected.
const STEP_ENDED: &str = "That passkey step has ended: try again.";

/// A locked page: only the passkey steps, until one lets it in (true) or it goes (false).
async fn locked_page(
    app: &App,
    peer: &Peer,
    device: &str,
    out: &views::Out,
    opener: &mut Opener,
) -> bool {
    // Steps this channel started: another cannot finish them.
    let mut started: Vec<String> = Vec::new();
    let send = |v: serde_json::Value| {
        let out = out.clone();
        async move {
            let _ = out.send(v.to_string()).await;
        }
    };
    loop {
        let Some(msg) = next_msg(opener, out).await else {
            return false;
        };
        let Some(msg) = msg else { continue };
        let who = peer.who();
        let result = match msg {
            In::Ping => {
                send(json!({"t": "pong"})).await;
                continue;
            }
            In::PageError { text } => {
                let text: String = text.chars().take(1000).collect();
                tracing::warn!(%text, "error in a page");
                continue;
            }
            In::AuthRegisterStart { code } => {
                if peer.funnel {
                    Err(anyhow::anyhow!(
                        "Set up a passkey from your tailnet, not over the internet."
                    ))
                } else {
                    app.auth
                        .register_start(&who, &peer.origin, &code, peer.relay)
                        .map(|(id, options)| {
                            started.push(id.clone());
                            Some(json!({"t": "auth_options", "id": id, "options": options}))
                        })
                }
            }
            In::AuthRegisterFinish {
                id,
                name,
                credential,
            } => {
                if started.contains(&id) {
                    app.auth
                        .register_finish(&who, &peer.origin, &id, &name, &credential, device)
                        .map(|()| None)
                } else {
                    Err(anyhow::anyhow!(STEP_ENDED))
                }
            }
            In::AuthLoginStart => app
                .auth
                .login_start(&who, &peer.origin)
                .map(|(id, options)| {
                    started.push(id.clone());
                    // With the PRF input whose output opens the connections' vault.
                    let prf = crate::gateway::vault::PRF_SALT;
                    Some(json!({"t": "auth_options", "id": id, "options": options, "prf": prf}))
                }),
            In::AuthLoginFinish {
                id,
                credential,
                prf,
            } => {
                if started.contains(&id) {
                    app.auth
                        .login_finish(&who, &peer.origin, &id, &credential, device)
                        .map(|key| {
                            if let Some(prf) = prf {
                                offer_prf(app, &key, &prf);
                            }
                            None
                        })
                } else {
                    Err(anyhow::anyhow!(STEP_ENDED))
                }
            }
            _ => {
                // A page that thought it was in: it hears again that it is not.
                send(json!({"t": "locked"})).await;
                continue;
            }
        };
        match result {
            Ok(Some(options)) => send(options).await,
            Ok(None) => return true,
            Err(e) => {
                send(auth_error(&e)).await;
            }
        }
    }
}

/// Maximum concurrent background requests tracked per unlocked connection.
const MAX_BG_TASKS: usize = 16;

/// Cloneable check that an unlocked phase is still open AND the device is still unlocked.
#[derive(Clone)]
struct PhaseGuard {
    app: Arc<App>,
    device: String,
    open: tokio::sync::watch::Receiver<bool>,
}

impl PhaseGuard {
    fn is_open(&self) -> bool {
        *self.open.borrow() && self.app.auth.access(&self.device) == Access::Unlocked
    }

    async fn send_if_open(&self, out: &views::Out, msg: String) -> bool {
        let Ok(permit) = out.reserve().await else {
            return false;
        };
        if !self.is_open() {
            return false;
        }
        permit.send(msg);
        true
    }
}

#[derive(Clone)]
struct ModelsReq {
    agent: String,
    req: u64,
    pane: Option<String>,
    dir: Option<String>,
    model: Option<String>,
}

/// Owns background request tasks for one unlocked phase so leaving that phase (lock, timeout,
/// passkey removal, or disconnect) immediately cancels pending tasks and blocks late replies.
struct UnlockedTasks {
    app: Arc<App>,
    device: String,
    out: views::Out,
    open: tokio::sync::watch::Sender<bool>,
    past_tx: Option<tokio::sync::watch::Sender<(u64, bool)>>,
    past_worker: Option<tokio::task::JoinHandle<()>>,
    models_tx: Option<tokio::sync::watch::Sender<ModelsReq>>,
    models_worker: Option<tokio::task::JoinHandle<()>>,
    voice: Option<crate::voice::ActiveVoice>,
    voice_actions: Arc<tokio::sync::Semaphore>,
    voice_read: Option<(u64, tokio::task::JoinHandle<()>)>,
    handles: Vec<tokio::task::JoinHandle<()>>,
    /// The passkey prompts this page started to unlock the connections' vault.
    gateway_steps: Arc<Mutex<Vec<String>>>,
    confirmations: auth::Confirmations,
    seat: crate::boards::screens::Seat,
}

impl UnlockedTasks {
    fn new(app: &Arc<App>, device: &str, out: &views::Out) -> Self {
        let (open, _) = tokio::sync::watch::channel(true);
        Self {
            app: app.clone(),
            device: device.to_string(),
            out: out.clone(),
            open,
            past_tx: None,
            past_worker: None,
            models_tx: None,
            models_worker: None,
            voice: None,
            voice_actions: Arc::new(tokio::sync::Semaphore::new(
                crate::voice::MAX_CONCURRENT_ACTIONS,
            )),
            voice_read: None,
            handles: Vec::new(),
            gateway_steps: Arc::default(),
            confirmations: auth::Confirmations::default(),
            seat: app.boards.screens.seat(device),
        }
    }

    fn stop_voice(&mut self) {
        if let Some(v) = self.voice.take() {
            v.abort();
        }
    }

    fn stop_voice_read(&mut self) -> Option<u64> {
        self.voice_read.take().map(|(id, h)| {
            h.abort();
            id
        })
    }

    fn guard(&self) -> PhaseGuard {
        PhaseGuard {
            app: self.app.clone(),
            device: self.device.clone(),
            open: self.open.subscribe(),
        }
    }

    /// Serializes and coalesces past-session listings per connection so rapid scope switches or
    /// bursts never queue multiple blocking filesystem scans concurrently.
    fn request_past(&mut self, req: u64, all: bool) {
        if let Some(tx) = &self.past_tx {
            let _ = tx.send((req, all));
            return;
        }
        let (tx, mut rx) = tokio::sync::watch::channel((req, all));
        let app = self.app.clone();
        let guard = self.guard();
        let out = self.out.clone();
        self.past_tx = Some(tx);
        self.past_worker = Some(tokio::spawn(async move {
            loop {
                let (req, all) = *rx.borrow_and_update();
                if !guard.is_open() {
                    break;
                }
                let sessions = crate::restore::list(&app, all).await;
                if rx.has_changed().unwrap_or(false) {
                    continue;
                }
                let Ok(permit) = out.reserve().await else {
                    break;
                };
                if rx.has_changed().unwrap_or(false) {
                    continue;
                }
                if !guard.is_open() {
                    break;
                }
                let msg = json!({
                    "t": "past_sessions",
                    "req": req,
                    "sessions": sessions,
                })
                .to_string();
                permit.send(msg);
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }));
    }

    /// Coalesces model-list requests per connection and cancels superseded in-flight listings so
    /// rapid folder or agent changes never pile up harness subprocesses.
    fn request_models(&mut self, next: ModelsReq) {
        if let Some(tx) = &self.models_tx {
            let _ = tx.send(next);
            return;
        }
        let (tx, mut rx) = tokio::sync::watch::channel(next);
        let app = self.app.clone();
        let guard = self.guard();
        let out = self.out.clone();
        self.models_tx = Some(tx);
        self.models_worker = Some(tokio::spawn(async move {
            loop {
                let current = rx.borrow_and_update().clone();
                if !guard.is_open() {
                    break;
                }
                let fetch = models_for_request(&app, &current);
                let models = tokio::select! {
                    biased;
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        continue;
                    }
                    models = fetch => models,
                };
                if rx.has_changed().unwrap_or(false) {
                    continue;
                }
                let Ok(permit) = out.reserve().await else {
                    break;
                };
                if rx.has_changed().unwrap_or(false) {
                    continue;
                }
                if !guard.is_open() {
                    break;
                }
                let msg = json!({
                    "t": "models",
                    "agent": current.agent,
                    "req": current.req,
                    "models": models,
                })
                .to_string();
                permit.send(msg);
                if rx.changed().await.is_err() {
                    break;
                }
            }
        }));
    }

    fn spawn_reply<F>(&mut self, work: F)
    where
        F: std::future::Future<Output = Option<String>> + Send + 'static,
    {
        self.handles.retain(|h| !h.is_finished());
        if self.handles.len() >= MAX_BG_TASKS {
            let _ = self.out.try_send(
                json!({"t": "error", "text": "Too many requests in flight; wait a moment"})
                    .to_string(),
            );
            return;
        }
        let guard = self.guard();
        let out = self.out.clone();
        self.handles.push(tokio::spawn(async move {
            let Some(msg) = work.await else { return };
            let _ = guard.send_if_open(&out, msg).await;
        }));
    }

    fn abort_all(&mut self) {
        let _ = self.open.send(false);
        self.past_tx = None;
        if let Some(worker) = self.past_worker.take() {
            worker.abort();
        }
        self.models_tx = None;
        if let Some(worker) = self.models_worker.take() {
            worker.abort();
        }
        self.stop_voice();
        self.stop_voice_read();
        for h in self.handles.drain(..) {
            h.abort();
        }
    }
}

impl Drop for UnlockedTasks {
    fn drop(&mut self) {
        self.abort_all();
    }
}

/// A page that is in: everything, until it goes or its login locks.
async fn unlocked_page(
    app: &Arc<App>,
    peer: &Peer,
    device: &str,
    out: &views::Out,
    opener: &mut Opener,
    first: Vec<In>,
) -> Ended {
    let tree = {
        let out = out.clone();
        let mut trees = app.tree.subscribe();
        tokio::spawn(async move {
            loop {
                let msg = serde_json::to_string(&**trees.borrow_and_update()).unwrap_or_default();
                if out.send(msg).await.is_err() || trees.changed().await.is_err() {
                    break;
                }
            }
        })
    };
    // What the gateway needs of the owner (an approval, an unlock), on every page.
    let gateway = {
        let out = out.clone();
        let gw = app.gateway.clone();
        let mut changed = gw.changed.subscribe();
        tokio::spawn(async move {
            loop {
                changed.borrow_and_update();
                if out.send(gw.brief().to_string()).await.is_err()
                    || changed.changed().await.is_err()
                {
                    break;
                }
            }
        })
    };
    let mut view: Option<View> = None;
    let mut tasks = UnlockedTasks::new(app, device, out);
    for req in first {
        handle(app, peer, device, out, &mut view, &mut tasks, req).await;
    }
    // Counted as a device in sight, and listed, only from its first message: the handshake alone
    // could be a recording replayed.
    let mut visible = false;
    let mut conn_id = None;
    let mut check = tokio::time::interval(LOCK_CHECK);
    let ended = loop {
        let msg = tokio::select! {
            msg = next_msg(opener, out) => msg,
            _ = check.tick() => {
                if app.auth.access(device) == Access::Locked {
                    break Ended::Locked;
                }
                continue;
            }
        };
        let Some(msg) = msg else { break Ended::Closed };
        let Some(req) = msg else { continue };
        let id = *conn_id.get_or_insert_with(|| {
            app.devices.opened(
                app.auth.key_of(device),
                peer.ip.clone(),
                peer.user.clone(),
                &peer.user_agent,
            )
        });
        match req {
            In::Devices => {
                let (live, past) = app.devices.list();
                // The passkeys there are, so the page offers to remove only those.
                let keys = app.auth.key_ids();
                let msg =
                    json!({"t": "devices", "this": id, "live": live, "past": past, "keys": keys});
                let _ = out.send(msg.to_string()).await;
            }
            In::Visible { on } => {
                if on != visible {
                    if !on {
                        app.auth.disconnected(device);
                    } else if app.auth.access(device) == Access::Locked {
                        break Ended::Locked;
                    } else {
                        app.auth.connected(device);
                    }
                }
                visible = on;
                if !on {
                    tasks.seat.leave(None);
                }
            }
            In::AuthLock => {
                if let Err(e) = app.auth.lock_now(device) {
                    tracing::warn!("could not lock: {e:#}");
                }
                break Ended::Locked;
            }
            req => handle(app, peer, device, out, &mut view, &mut tasks, req).await,
        }
        tasks.seat.jarvis(tasks.voice.is_some());
    };
    tasks.abort_all();
    if visible {
        app.auth.disconnected(device);
    }
    if let Some(id) = conn_id {
        app.devices.closed(id);
    }
    if let Some(v) = view {
        v.task.abort();
    }
    tree.abort();
    gateway.abort();
    ended
}

/// The most paths one `look` checks.
const LOOK_MAX: usize = 64;

/// How often an open page's login is checked against the lock rule.
const LOCK_CHECK: Duration = Duration::from_secs(20);

fn locked_msg() -> String {
    json!({"t": "locked"}).to_string()
}

/// Opens the connections' vault with a passkey's PRF output, given with an unlock by it. An
/// unlock never fails for it.
fn offer_prf(app: &App, key: &str, prf: &str) {
    use base64::Engine;
    let decoded =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(prf.trim_end_matches('='));
    let offered = decoded
        .map_err(anyhow::Error::from)
        .and_then(|prf| app.gateway.offer_prf(key, &prf, false));
    match offered {
        Ok(crate::gateway::vault::Offered::Opened) => app.gateway.refresh_tools(),
        Ok(_) => {}
        Err(e) => {
            tracing::warn!("the passkey's secret did not open the connections' vault: {e:#}")
        }
    }
}

/// A passkey step refused; `wait` when it is only too soon after failed tries.
fn auth_error(e: &anyhow::Error) -> serde_json::Value {
    let wait = e.downcast_ref::<auth::TooSoon>().is_some();
    json!({"t": "auth_error", "text": e.to_string(), "wait": wait})
}

fn speaker_error(e: &anyhow::Error) -> serde_json::Value {
    json!({"t": "voice.speaker_error", "text": e.to_string()})
}

/// The passkeys and lock rule, for the settings page.
fn auth_state(app: &App, device: &str) -> serde_json::Value {
    json!({"t": "auth_state", "keys": app.auth.keys(device), "rule": app.auth.rule()})
}

/// What a refused start answers: `no_folder` with the `create` request when its folder is not
/// there, so the page can offer to create it and send the request again with `make_dir`; else the
/// error.
fn start_refused(e: anyhow::Error, create: serde_json::Value) -> serde_json::Value {
    match e.downcast_ref::<actions::NoFolder>() {
        Some(actions::NoFolder(path)) => json!({"t": "no_folder", "dir": path, "create": create}),
        None => json!({"t": "error", "text": e.to_string()}),
    }
}

async fn handle(
    app: &Arc<App>,
    peer: &Peer,
    device: &str,
    out: &views::Out,
    view: &mut Option<View>,
    tasks: &mut UnlockedTasks,
    req: In,
) {
    let reply = |v: serde_json::Value| {
        let out = out.clone();
        async move {
            let _ = out.send(v.to_string()).await;
        }
    };
    let failed = |e: anyhow::Error| json!({"t": "error", "text": e.to_string()});
    match req {
        In::Chat { pane, sub } => {
            // A subagent's page has no board.
            tasks.seat.leave(sub.is_none().then_some(pane.as_str()));
            if let Some(v) = view.take() {
                v.task.abort();
            }
            let (tx, rx) = mpsc::channel(4);
            *view = Some(View {
                task: tokio::spawn(views::chat(app.clone(), pane, sub, out.clone(), rx)),
                requests: Some(tx),
            });
        }
        In::Term { pane } => {
            tasks.seat.leave(None);
            if let Some(v) = view.take() {
                v.task.abort();
            }
            *view = Some(View {
                task: tokio::spawn(views::terminal(app.clone(), pane, out.clone())),
                requests: None,
            });
        }
        In::Unview => {
            tasks.seat.leave(None);
            if let Some(v) = view.take() {
                v.task.abort();
            }
        }
        In::VoiceSet { voice } => match app.store.set_voice(&voice) {
            Ok(()) => {
                if let Some(v) = &tasks.voice {
                    let _ = v
                        .ctrl_tx
                        .try_send(crate::voice::VoiceCtrl::UpdateVoice(voice));
                }
                app.refresh.notify_one();
            }
            Err(e) => reply(failed(e)).await,
        },
        In::VoiceTest { voice } => {
            let Some(vc) = app.voice() else {
                reply(json!({"t": "voice.test_error", "text": "Local voice daemon is not configured"})).await;
                return;
            };
            tasks.spawn_reply(async move {
                match vc.speak_test(&voice).await {
                    Ok(res) => Some(
                        json!({
                            "t": "voice.test_audio",
                            "sample_rate": res.sample_rate,
                            "pcm16": res.pcm16,
                        })
                        .to_string(),
                    ),
                    Err(e) => {
                        Some(json!({"t": "voice.test_error", "text": e.to_string()}).to_string())
                    }
                }
            });
        }
        In::VoiceSpeakerEnroll { label, pcm16 } => {
            if let Err(e) = tasks.confirmations.take(&Guarded::VoiceEnroll) {
                reply(speaker_error(&e)).await;
                return;
            }
            let Some(vc) = app.voice() else {
                reply(json!({"t": "voice.speaker_error", "text": "Local voice daemon is not configured"})).await;
                return;
            };
            let app_c = app.clone();
            let speaker_ctrl = tasks.voice.as_ref().map(|v| v.ctrl_tx.clone());
            tasks.spawn_reply(async move {
                let result = match vc.speaker_embed(&pcm16).await {
                    Ok(embedded) => {
                        let voiceprints = app_c.voiceprints.clone();
                        match tokio::task::spawn_blocking(move || {
                            voiceprints.add_sample(
                                &embedded.model,
                                &label,
                                embedded.duration_ms,
                                embedded.embedding,
                            )
                        })
                        .await
                        {
                            Ok(result) => result,
                            Err(e) => Err(anyhow::anyhow!("speaker enrollment task failed: {e}")),
                        }
                    }
                    Err(e) => Err(e),
                };
                match result {
                    Ok(sample) => {
                        if let Some(ctrl) = speaker_ctrl {
                            let _ = ctrl.try_send(crate::voice::VoiceCtrl::UpdateSpeaker);
                        }
                        app_c.refresh.notify_one();
                        Some(json!({"t": "voice.speaker_enrolled", "sample": sample}).to_string())
                    }
                    Err(e) => {
                        Some(json!({"t": "voice.speaker_error", "text": e.to_string()}).to_string())
                    }
                }
            });
        }
        In::VoiceSpeakerDelete { id } => {
            let action = Guarded::VoiceDelete { id: id.clone() };
            if let Err(e) = tasks.confirmations.take(&action) {
                reply(speaker_error(&e)).await;
                return;
            }
            let app_c = app.clone();
            let speaker_ctrl = tasks.voice.as_ref().map(|v| v.ctrl_tx.clone());
            tasks.spawn_reply(async move {
                let voiceprints = app_c.voiceprints.clone();
                let result =
                    match tokio::task::spawn_blocking(move || voiceprints.delete_sample(&id)).await
                    {
                        Ok(result) => result,
                        Err(e) => Err(anyhow::anyhow!("voiceprint delete task failed: {e}")),
                    };
                match result {
                    Ok(true) => {
                        if let Some(ctrl) = speaker_ctrl {
                            let _ = ctrl.try_send(crate::voice::VoiceCtrl::UpdateSpeaker);
                        }
                        app_c.refresh.notify_one();
                        None
                    }
                    Ok(false) => Some(
                        json!({"t": "voice.speaker_error", "text": "Voice sample not found"})
                            .to_string(),
                    ),
                    Err(e) => {
                        Some(json!({"t": "voice.speaker_error", "text": e.to_string()}).to_string())
                    }
                }
            });
        }
        In::VoiceSpeakerClear => {
            if let Err(e) = tasks.confirmations.take(&Guarded::VoiceClear) {
                reply(speaker_error(&e)).await;
                return;
            }
            let app_c = app.clone();
            let speaker_ctrl = tasks.voice.as_ref().map(|v| v.ctrl_tx.clone());
            tasks.spawn_reply(async move {
                let voiceprints = app_c.voiceprints.clone();
                let result = match tokio::task::spawn_blocking(move || voiceprints.clear()).await {
                    Ok(result) => result,
                    Err(e) => Err(anyhow::anyhow!("voiceprint clear task failed: {e}")),
                };
                match result {
                    Ok(()) => {
                        if let Some(ctrl) = speaker_ctrl {
                            let _ = ctrl.try_send(crate::voice::VoiceCtrl::UpdateSpeaker);
                        }
                        app_c.refresh.notify_one();
                        None
                    }
                    Err(e) => {
                        Some(json!({"t": "voice.speaker_error", "text": e.to_string()}).to_string())
                    }
                }
            });
        }
        In::VoiceSpeakerForget => {
            let app_c = app.clone();
            let speaker_ctrl = tasks.voice.as_ref().map(|v| v.ctrl_tx.clone());
            tasks.spawn_reply(async move {
                let voiceprints = app_c.voiceprints.clone();
                match tokio::task::spawn_blocking(move || voiceprints.forget_learned()).await {
                    Ok(Ok(_)) => {
                        if let Some(ctrl) = speaker_ctrl {
                            let _ = ctrl.try_send(crate::voice::VoiceCtrl::UpdateSpeaker);
                        }
                        app_c.refresh.notify_one();
                        None
                    }
                    Ok(Err(e)) => {
                        Some(json!({"t": "voice.speaker_error", "text": e.to_string()}).to_string())
                    }
                    Err(e) => {
                        Some(json!({"t": "voice.speaker_error", "text": e.to_string()}).to_string())
                    }
                }
            });
        }
        In::VoiceSpeakerTest { pcm16 } => {
            let Some(profile) = app.voiceprints.profile_for_daemon() else {
                reply(
                    json!({"t": "voice.speaker_error", "text": "No usable voiceprint is enrolled"}),
                )
                .await;
                return;
            };
            let Some(vc) = app.voice() else {
                reply(json!({"t": "voice.speaker_error", "text": "Local voice daemon is not configured"})).await;
                return;
            };
            tasks.spawn_reply(async move {
                match vc.speaker_verify(&pcm16, &profile).await {
                    Ok(verdict) => Some(
                        json!({
                            "t": "voice.speaker_tested",
                            "status": verdict.status,
                            "confidence": verdict.confidence,
                            "duration_ms": verdict.duration_ms,
                            "reason": verdict.reason,
                        })
                        .to_string(),
                    ),
                    Err(e) => {
                        Some(json!({"t": "voice.speaker_error", "text": e.to_string()}).to_string())
                    }
                }
            });
        }
        In::VoiceProbe => {
            let Some(vc) = app.voice() else {
                return;
            };
            let app = app.clone();
            tasks.spawn_reply(async move {
                if vc.probe_fresh().await {
                    app.refresh.notify_one();
                }
                None
            });
        }
        In::VoiceAudio { pcm16, over } => {
            if let Some(v) = &tasks.voice {
                let _ = v.audio_tx.try_send(crate::voice::MicAudio { pcm16, over });
            }
        }
        In::VoiceEcho {
            played_ms,
            cleaned_ms,
            delay_ms,
            removed_db,
            mic_db,
            talks,
        } => {
            tracing::info!(
                played_ms,
                cleaned_ms,
                delay_ms,
                removed_db,
                mic_db,
                talks,
                "jarvis echo"
            );
        }
        In::JarvisNote { what } => note_jarvis(app, what.as_str(), ""),
        In::JarvisHistory => reply(app.jarvis_history.view()).await,
        In::JarvisHistoryClear => {
            if let Err(e) = app.jarvis_history.clear() {
                reply(failed(e)).await;
            }
            reply(app.jarvis_history.view()).await;
        }
        In::JarvisClipDelete { id } => {
            if let Err(e) = app.jarvis_history.delete_clip(id) {
                reply(failed(e)).await;
            }
            reply(app.jarvis_history.view()).await;
        }
        In::JarvisClipPart { id, sound, data } => {
            use base64::Engine as _;
            if app.store.settings().jarvis.history
                && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data)
                && let Err(e) = app.jarvis_history.clip_part(id, sound, &bytes)
            {
                reply(failed(e)).await;
            }
        }
        In::JarvisClipSave { id, about } => {
            let jarvis = app.store.settings().jarvis;
            if !jarvis.history || about.to_string().len() > MAX_CLIP_ABOUT {
                reply(json!({"t": "error", "text": "The recording was not saved"})).await;
                return;
            }
            let about = json!({
                "page": about,
                "wake_phrases": jarvis.wake_phrases,
                "sleep_phrases": jarvis.sleep_phrases,
                "build": build_id(),
            });
            let app_c = app.clone();
            let saved =
                tokio::task::spawn_blocking(move || app_c.jarvis_history.save_clip(id, about))
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!("saving stopped: {e}")));
            match saved {
                Ok(()) => reply(json!({"t": "jarvis.clip_saved", "id": id})).await,
                Err(e) => reply(failed(e)).await,
            }
        }
        In::VoiceRead { id, text } => {
            tasks.stop_voice_read();
            if let Some(v) = &tasks.voice {
                let _ = v.ctrl_tx.try_send(crate::voice::VoiceCtrl::Interrupt);
            }
            let Some(vc) = app.voice() else {
                reply(json!({"t": "voice.read_error", "id": id, "text": "Local voice daemon is not configured"})).await;
                return;
            };
            let voice_name = vc.resolve_voice(&app.store.settings().voice);
            let guard = tasks.guard();
            let out = out.clone();
            tasks.voice_read = Some((
                id,
                tokio::spawn(async move {
                    if let Err(e) = vc
                        .stream_read(id, &voice_name, &text, &out, || guard.is_open())
                        .await
                        && guard.is_open()
                    {
                        let _ = guard
                            .send_if_open(
                                &out,
                                json!({"t": "voice.read_error", "id": id, "text": e.to_string()})
                                    .to_string(),
                            )
                            .await;
                    }
                }),
            ));
        }
        In::VoiceReadStop => {
            tasks.stop_voice_read();
        }
        In::JarvisStart {
            pane,
            sid,
            engaged,
            audio,
        } => {
            tracing::info!(?audio, "jarvis start");
            note_jarvis(app, "started", "");
            if let Some(aborted_id) = tasks.stop_voice_read() {
                reply(json!({"t": "voice.read_end", "id": aborted_id})).await;
            }
            tasks.stop_voice();
            let Some(vc) = app.voice() else {
                reply(json!({"t": "voice.error", "sid": sid, "text": "Local voice daemon is not configured"})).await;
                return;
            };
            let guard = tasks.guard();
            let active = crate::voice::start_jarvis_session(
                app.clone(),
                vc,
                pane,
                engaged,
                tasks.seat.id(),
                sid,
                out.clone(),
                Arc::new(move || guard.is_open()),
                tasks.open.subscribe(),
                tasks.voice_actions.clone(),
            );
            tasks.voice = Some(active);
        }
        In::JarvisAttach { pane } => {
            if let Some(v) = &tasks.voice {
                let _ = v.ctrl_tx.try_send(crate::voice::VoiceCtrl::Attach(pane));
            }
        }
        In::JarvisStop => {
            note_jarvis(app, "ended", "");
            tasks.stop_voice();
        }
        In::JarvisWake => {
            if let Some(v) = &tasks.voice {
                let _ = v.ctrl_tx.try_send(crate::voice::VoiceCtrl::Wake);
            }
        }
        In::JarvisStandby => {
            if let Some(v) = &tasks.voice {
                let _ = v.ctrl_tx.try_send(crate::voice::VoiceCtrl::Standby);
            }
        }
        In::JarvisInterrupt => {
            if let Some(v) = &tasks.voice {
                let _ = v.ctrl_tx.try_send(crate::voice::VoiceCtrl::Interrupt);
            }
        }
        In::JarvisSettingsSet { jarvis } => {
            let valid_agents: Vec<&str> = app.plugins.iter().map(|p| p.id()).collect();
            match app.store.set_jarvis(&jarvis, &valid_agents) {
                Ok(saved) => {
                    // Switched off, it is forgotten at once.
                    if !saved.history
                        && let Err(e) = app.jarvis_history.clear()
                    {
                        reply(failed(e)).await;
                    }
                    if let Some(v) = &tasks.voice {
                        let _ = v
                            .ctrl_tx
                            .try_send(crate::voice::VoiceCtrl::UpdateConfig(saved));
                    }
                    app.refresh.notify_one();
                }
                Err(e) => reply(failed(e)).await,
            }
        }
        In::Ping => {
            let _ = out.send(json!({"t": "pong"}).to_string()).await;
        }
        In::Older { before } => {
            if let Some(tx) = view.as_ref().and_then(|v| v.requests.as_ref()) {
                let _ = tx.try_send(ChatReq::Older(before));
            }
        }
        In::PushSubscribe {
            endpoint,
            p256dh,
            auth,
            prefs,
        } => {
            let r = with_push(app).and_then(|p| {
                p.subscribe(push::Subscriber {
                    endpoint: endpoint.clone(),
                    p256dh,
                    auth,
                    prefs,
                    sessions: Default::default(),
                    paused: false,
                })
            });
            push_reply(app, &reply, &endpoint, r).await;
            app.refresh.notify_one();
        }
        In::PushPrefs { endpoint, prefs } => {
            let r = with_push(app).and_then(|p| p.set_prefs(&endpoint, prefs));
            push_reply(app, &reply, &endpoint, r).await;
            app.refresh.notify_one();
        }
        In::PushSession {
            endpoint,
            session,
            prefs,
        } => {
            let r = with_push(app).and_then(|p| p.set_session_prefs(&endpoint, &session, prefs));
            push_reply(app, &reply, &endpoint, r).await;
            app.refresh.notify_one();
        }
        In::PushPause { endpoint, paused } => {
            let r = with_push(app).and_then(|p| p.set_paused(&endpoint, paused));
            push_reply(app, &reply, &endpoint, r).await;
            app.refresh.notify_one();
        }
        In::PushUnsubscribe { endpoint } => {
            let r = with_push(app).and_then(|p| p.unsubscribe(&endpoint));
            push_reply(app, &reply, &endpoint, r).await;
            app.refresh.notify_one();
        }
        In::PushGet { endpoint } => push_reply(app, &reply, &endpoint, Ok(())).await,
        // Handled by the page's channel itself.
        In::Visible { .. }
        | In::Devices
        | In::AuthLock
        | In::AuthRegisterStart { .. }
        | In::AuthRegisterFinish { .. }
        | In::AuthLoginStart
        | In::AuthLoginFinish { .. } => {}
        In::Gateway { id, req } => {
            let ctx = crate::gateway::page::Ctx {
                who: peer.who(),
                origin: peer.origin.clone(),
                device: device.to_string(),
                steps: tasks.gateway_steps.clone(),
            };
            let app = app.clone();
            tasks.spawn_reply(async move {
                Some(
                    crate::gateway::page::handle(app, ctx, id, req)
                        .await
                        .to_string(),
                )
            });
        }
        In::Look { pane, paths } => {
            let Some((cwd, home)) = folders(app, Some(&pane)) else {
                reply(json!({"t": "found", "pane": pane, "files": {}})).await;
                return;
            };
            let found = tokio::task::spawn_blocking(move || {
                paths
                    .into_iter()
                    .take(LOOK_MAX)
                    .map(|p| {
                        let found = crate::files::resolve(&cwd, home.as_deref(), &p)
                            .and_then(|path| crate::files::look(&path));
                        (p, found)
                    })
                    .collect::<std::collections::HashMap<_, _>>()
            })
            .await
            .unwrap_or_default();
            reply(json!({"t": "found", "pane": pane, "files": found})).await;
        }
        In::Complete {
            pane,
            text,
            folders: folders_only,
        } => {
            if pane.as_ref().is_some_and(|p| app.pane(p).is_none()) {
                return;
            }
            let Some((cwd, home)) = folders(app, pane.as_deref()) else {
                return;
            };
            let typed = text.clone();
            let items = tokio::task::spawn_blocking(move || {
                crate::complete::complete(&cwd, home.as_deref(), &typed, folders_only)
            })
            .await
            .unwrap_or_default();
            reply(json!({"t": "completions", "pane": pane, "text": text, "items": items})).await;
        }
        In::AuthKeys => reply(auth_state(app, device)).await,
        In::AuthRemove { id } => {
            let removed = tasks
                .confirmations
                .take(&Guarded::PasskeyRemove { id: id.clone() })
                .and_then(|()| app.gateway.check_passkey_removal(&id))
                .and_then(|()| app.auth.remove(&id));
            match removed {
                Ok(()) => app.gateway.forget_passkey(&id),
                Err(e) => reply(failed(e)).await,
            }
            reply(auth_state(app, device)).await;
        }
        In::AuthRule { rule } => {
            if let Err(e) = app.auth.set_rule(rule) {
                reply(failed(e)).await;
            }
            reply(auth_state(app, device)).await;
        }
        In::AuthCode => {
            let code = tasks
                .confirmations
                .take(&Guarded::DeviceCode)
                .and_then(|()| app.auth.new_code());
            match code {
                Ok(code) => reply(json!({"t": "auth_code", "code": code})).await,
                Err(e) => reply(failed(e)).await,
            }
        }
        In::AuthConfirmStart { action } => match app.auth.login_start(&peer.who(), &peer.origin) {
            Ok((id, options)) => {
                tasks.confirmations.ask(id.clone(), action);
                reply(json!({"t": "auth_options", "id": id, "options": options})).await;
            }
            Err(e) => reply(auth_error(&e)).await,
        },
        In::AuthConfirmFinish { id, credential } => {
            let confirmed = tasks
                .confirmations
                .answered(&id)
                .ok_or_else(|| anyhow::anyhow!(STEP_ENDED))
                .and_then(|action| {
                    app.auth
                        .login_finish(&peer.who(), &peer.origin, &id, &credential, device)?;
                    Ok(action)
                });
            match confirmed {
                Ok(action) => {
                    tasks.confirmations.confirm(action);
                    reply(json!({"t": "auth_confirmed"})).await;
                }
                Err(e) => reply(auth_error(&e)).await,
            }
        }
        In::PageError { text } => {
            let text: String = text.chars().take(1000).collect();
            tracing::warn!(%text, "error in a page");
        }
        In::PushTest { endpoint } => {
            let r = match with_push(app) {
                Ok(p) => p.test(&endpoint).await,
                Err(e) => Err(e),
            };
            match r {
                Ok(()) => reply(json!({"t": "push_tested"})).await,
                Err(e) => reply(failed(e)).await,
            }
        }
        In::Export => {
            if let Some(tx) = view.as_ref().and_then(|v| v.requests.as_ref()) {
                let _ = tx.try_send(ChatReq::Export);
            }
        }
        In::Fit { pane, cols, rows } => {
            if let Err(e) = actions::fit(app, &pane, cols, rows).await {
                reply(failed(e)).await;
            }
        }
        In::Keys { pane, data } => {
            if let Err(e) = actions::keys(app, &pane, &data).await {
                reply(failed(e)).await;
            }
        }
        In::ShellClear { pane } => {
            if let Err(e) = actions::clear_terminal(app, &pane).await {
                reply(failed(e)).await;
            }
        }
        In::ShellReset { pane } => {
            if let Err(e) = actions::reset_terminal(app, &pane).await {
                reply(failed(e)).await;
            }
        }
        In::Screen { pane, report } => tasks.seat.report(pane, report),
        In::Board { pane, id, act } => {
            app.boards.act(&pane, id, act);
        }
        In::BoardAsk { pane, text } => {
            tasks.seat.prompted(&pane);
            crate::usage::cancel(app, &pane);
            crate::idle::note_user_prompt(app, &pane);
            if let Err(e) = actions::board_ask(app, &pane, &text).await {
                reply(failed(e)).await;
            }
        }
        In::TaskStop { pane, task } => {
            if let Err(e) = actions::stop_task(app, &pane, &task).await {
                reply(failed(e)).await;
            }
            app.refresh.notify_one();
        }
        // Takes seconds, waiting for the agent to stop: the page's other messages go on meanwhile.
        In::Interrupt { pane } => {
            let app = app.clone();
            tasks.spawn_reply(async move {
                actions::interrupt(&app, &pane)
                    .await
                    .err()
                    .map(|e| failed(e).to_string())
            });
        }
        In::Prompt {
            pane,
            client,
            seq,
            text,
        } => {
            tasks.seat.prompted(&pane);
            crate::usage::cancel(app, &pane);
            crate::idle::note_user_prompt(app, &pane);
            let conversation = app.conversation_id(&pane);
            let r = actions::prompt(app, &pane, &client, seq, &text).await;
            let typed = matches!(&r, Ok(true));
            if typed {
                crate::voice::clear_voice_gate_for_prompt(app, &pane);
            }
            reply(json!({
                "t": "ack",
                "client": client,
                "seq": seq,
                "conversation": typed.then_some(conversation).flatten(),
                "ok": r.is_ok(),
                "error": r.err().map(|e| e.to_string()),
            }))
            .await;
        }
        In::QueueAdd { pane, text } => {
            tasks.seat.prompted(&pane);
            let added = match app.pane(&pane) {
                Some(rec) => app.queues().add(&pane, &rec, &text),
                None => Err(anyhow::anyhow!("That pane has closed")),
            };
            match added {
                Ok(_) => app.refresh.notify_one(),
                // The text goes back to the composer.
                Err(e) => {
                    reply(json!({"t": "queue.failed", "pane": pane, "text": text, "error": e.to_string()}))
                        .await
                }
            }
        }
        In::QueueTake { pane, id } => {
            let taken = app.queues().take(&pane, id);
            match taken {
                Ok(text) => {
                    reply(json!({"t": "queue.taken", "pane": pane, "id": id, "text": text})).await
                }
                Err(e) => reply(failed(e)).await,
            }
        }
        In::QueueSend { pane, id } => {
            if let Err((e, text)) = queue::send_now(app, &pane, id).await {
                reply(json!({"t": "queue.failed", "pane": pane, "text": text, "error": e.to_string()}))
                    .await;
            }
        }
        In::QueueResume { pane } => {
            let rec = app.pane(&pane);
            let resumed = app
                .queues()
                .resume(&pane, rec.as_ref().and_then(|r| r.agent.as_ref()));
            if let Err(e) = resumed {
                reply(failed(e)).await;
            }
        }
        In::Withdraw { client, seq } => {
            let typed = actions::withdraw(app, &client, seq);
            reply(json!({"t": "withdrawn", "client": client, "seq": seq, "typed": typed})).await;
        }
        In::Answer { pane, n, sig, text } => {
            let input = match &text {
                Some(t) => DialogInput::Text(n, t),
                None => DialogInput::Pick(n),
            };
            if let Err(e) = actions::answer(app, &pane, input, &sig).await {
                reply(json!({"t": "error", "text": e.to_string(), "pane": pane, "sig": sig})).await;
            }
        }
        In::DialogMove { pane, sig, back } => {
            let input = if back {
                DialogInput::Back
            } else {
                DialogInput::Next
            };
            if let Err(e) = actions::answer(app, &pane, input, &sig).await {
                reply(json!({"t": "error", "text": e.to_string(), "pane": pane, "sig": sig})).await;
            }
        }
        In::DialogClose { pane, sig } => {
            if let Err(e) = actions::answer(app, &pane, DialogInput::Cancel, &sig).await {
                reply(failed(e)).await;
            }
        }
        In::Create {
            agent,
            dir,
            name,
            labels,
            prompt,
            model,
            in_pane,
            make_dir,
        } => {
            let refused = |e: anyhow::Error| {
                start_refused(
                    e,
                    json!({
                        "agent": agent,
                        "dir": dir,
                        "name": name,
                        "labels": labels,
                        "prompt": prompt,
                        "model": model,
                        "in_pane": in_pane,
                    }),
                )
            };
            if make_dir && let Err(e) = actions::make_start_dir(&dir).await {
                reply(failed(e)).await;
            } else if let Some(in_pane) =
                in_pane.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                if agent != "shell" {
                    reply(failed(anyhow::anyhow!(
                        "Only a shell can start inside an existing session"
                    )))
                    .await;
                } else {
                    match actions::create_shell_window(app, in_pane, &dir).await {
                        Ok(pane) => reply(
                            json!({"t": "created", "pane": pane, "agent": "shell", "model": ""}),
                        )
                        .await,
                        Err(e) => reply(refused(e)).await,
                    }
                }
            } else {
                let start = actions::Start {
                    agent: &agent,
                    dir: &dir,
                    name: &name,
                    labels: &labels,
                    prompt: &prompt,
                    model: &model,
                };
                match actions::create(app, &start).await {
                    Ok(pane) => {
                        reply(json!({"t": "created", "pane": pane, "agent": agent, "model": model}))
                            .await
                    }
                    Err(e) => reply(refused(e)).await,
                }
            }
        }
        In::PastSessions { all, req } => {
            tasks.request_past(req, all);
        }
        In::ResumeSession { agent, transcript } => {
            let app = app.clone();
            let guard = tasks.guard();
            tasks.spawn_reply(async move {
                if !guard.is_open() {
                    return None;
                }
                let msg = match crate::restore::resume(&app, &agent, &transcript).await {
                    Ok(resumed) => {
                        json!({"t": "resumed", "pane": resumed.pane, "read_only": resumed.read_only})
                    }
                    Err(e) => failed(e),
                };
                Some(msg.to_string())
            });
        }
        In::DeleteSession { agent, transcript } => {
            let app = app.clone();
            let guard = tasks.guard();
            tasks.spawn_reply(async move {
                if !guard.is_open() {
                    return None;
                }
                let check = guard.clone();
                let msg = match crate::restore::delete_if(&app, &agent, &transcript, move || {
                    check.is_open()
                })
                .await
                {
                    Ok(deleted) => {
                        json!({"t": "session_deleted", "transcript": deleted, "requested": transcript})
                    }
                    Err(e) => failed(e),
                };
                Some(msg.to_string())
            });
        }
        In::RecoveryList => {
            let snapshots = app
                .recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshots();
            reply(json!({"t": "recovery_list", "snapshots": snapshots})).await;
        }
        In::RecoveryBackup => {
            let app = app.clone();
            let guard = tasks.guard();
            tasks.spawn_reply(async move {
                if !guard.is_open() {
                    return None;
                }
                let result = tokio::task::spawn_blocking(move || {
                    let panes = app.panes();
                    let mut journal = app.recovery.lock().unwrap_or_else(|e| e.into_inner());
                    let outcome = journal.backup_now(
                        &panes,
                        &app.store,
                        std::time::SystemTime::now(),
                        std::time::Instant::now(),
                    );
                    let snapshots = journal.snapshots();
                    drop(journal);
                    if matches!(outcome, Ok(crate::recovery::BackupOutcome::Saved)) {
                        app.refresh.notify_one();
                    }
                    (outcome, snapshots)
                })
                .await;
                if !guard.is_open() {
                    return None;
                }
                let msg = match result {
                    Ok((Ok(crate::recovery::BackupOutcome::Saved), snapshots)) => {
                        json!({"t": "recovery_backed_up", "saved": true, "snapshots": snapshots})
                    }
                    Ok((Ok(crate::recovery::BackupOutcome::Unchanged), snapshots)) => {
                        json!({"t": "recovery_backed_up", "saved": false, "snapshots": snapshots})
                    }
                    Ok((Ok(crate::recovery::BackupOutcome::Empty), snapshots)) => {
                        json!({
                            "t": "recovery_backed_up",
                            "saved": false,
                            "error": "No running tmux sessions to back up",
                            "snapshots": snapshots,
                        })
                    }
                    Ok((Err(e), snapshots)) => {
                        json!({
                            "t": "recovery_backed_up",
                            "saved": false,
                            "error": format!("Could not save backup: {e:#}"),
                            "snapshots": snapshots,
                        })
                    }
                    Err(e) => {
                        json!({
                            "t": "recovery_backed_up",
                            "saved": false,
                            "error": format!("Backup failed: {e}"),
                            "snapshots": [],
                        })
                    }
                };
                Some(msg.to_string())
            });
        }
        In::RecoveryDismiss => {
            app.recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .dismiss();
            app.refresh.notify_one();
        }
        In::Recover { at, choices } => {
            let app = app.clone();
            let guard = tasks.guard();
            tasks.spawn_reply(async move {
                if !guard.is_open() {
                    return None;
                }
                let outcomes = crate::recovery::recover(&app, at, choices).await;
                Some(json!({"t": "recovered", "outcomes": outcomes}).to_string())
            });
        }
        In::UsageCancel {
            pane,
            cancel_agent_timer,
        } => {
            if let Err(e) = crate::usage::cancel_with_agent(app, &pane, cancel_agent_timer).await {
                reply(failed(e)).await;
            }
            app.refresh.notify_one();
        }
        In::UsageResume { pane } => {
            if let Err(e) = crate::usage::resume_now(app, &pane).await {
                reply(failed(e)).await;
            }
            app.refresh.notify_one();
        }
        In::UsageReschedule {
            pane,
            due_ms,
            cancel_agent_timer,
        } => {
            if let Err(e) = crate::usage::reschedule(app, &pane, due_ms, cancel_agent_timer).await {
                reply(failed(e)).await;
            }
            app.refresh.notify_one();
        }
        In::IdleDefaultsSave { config } => {
            stored(app, out, app.store.save_idle_defaults(config)).await
        }
        In::IdleSessionSave { pane, config } => {
            stored(
                app,
                out,
                crate::idle::save_session(app, &pane, config).await,
            )
            .await;
        }
        // Listing models can start the harness; coalesce per connection so rapid folder or agent
        // changes cancel superseded listings and keep the page responsive.
        In::Models {
            agent,
            req,
            pane,
            dir,
            model,
        } => {
            tasks.request_models(ModelsReq {
                agent,
                req,
                pane,
                dir,
                model,
            });
        }
        In::Pin { pane, on } => {
            if let Err(e) = actions::pin(app, &pane, on) {
                reply(failed(e)).await;
            }
        }
        In::JarvisOpen { pane, on } => {
            if let Err(e) = actions::set_jarvis_open(app, &pane, on) {
                reply(failed(e)).await;
            }
        }
        In::Archive { pane, on } => {
            if let Err(e) = actions::archive(app, &pane, on).await {
                reply(failed(e)).await;
            }
        }
        In::Kill { pane } => {
            if let Err(e) = actions::kill(app, &pane).await {
                reply(failed(e)).await;
            }
        }
        In::EndSubprocesses { pane } => {
            if let Err(e) = actions::end_subprocesses(app, &pane).await {
                reply(failed(e)).await;
            }
        }
        In::EndProcess { pane, pid } => {
            if let Err(e) = actions::end_process(app, &pane, pid).await {
                reply(failed(e)).await;
            }
        }
        In::ProcessInfo { pane, pid } => {
            let app = app.clone();
            tasks.spawn_reply(async move {
                let result = tokio::task::spawn_blocking({
                    let app = app.clone();
                    let pane = pane.clone();
                    move || actions::process_info(&app, &pane, pid)
                })
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("reading process: {e}")));
                let msg = match result {
                    Ok(info) => {
                        json!({"t": "process_info", "pane": pane, "pid": pid, "info": info})
                    }
                    Err(e) => {
                        json!({"t": "process_info", "pane": pane, "pid": pid, "error": e.to_string()})
                    }
                };
                Some(msg.to_string())
            });
        }
        In::MoveScreen { pane, target } => {
            if let Err(e) = actions::move_screen(app, &pane, &target).await {
                reply(failed(e)).await;
            }
        }
        In::FreeScreen { pane } => {
            if let Err(e) = actions::free_screen(app, &pane).await {
                reply(failed(e)).await;
            }
        }
        In::Rename { pane, name } => {
            if let Err(e) = actions::rename(app, &pane, &name).await {
                reply(failed(e)).await;
            }
        }
        In::Labels { pane, labels } => {
            if let Err(e) = actions::set_labels(app, &pane, &labels).await {
                reply(failed(e)).await;
            }
        }
        In::LabelSave {
            from,
            name,
            instructions,
            project_dir,
            jarvis_open,
            add,
            remove,
        } => {
            let edit = crate::store::LabelEdit {
                from: from.as_deref(),
                name: &name,
                instructions: instructions.as_deref(),
                project_dir: project_dir.as_deref(),
                jarvis_open,
                add: &add,
                remove: &remove,
            };
            let r = actions::save_label(app, &edit).await;
            if let Err(e) = r {
                reply(failed(e)).await;
            }
        }
        In::LabelApply { name, project_dir } => {
            if let Err(e) = actions::apply_label_project(app, &name, &project_dir).await {
                reply(failed(e)).await;
            }
        }
        In::LabelDelete { name } => stored(app, out, app.store.delete_label(&name)).await,
        In::TemplateSave { template } => {
            let known = template.agent == "shell" || app.plugin(&template.agent).is_some();
            let r = if known {
                app.store.save_template(&template)
            } else {
                Err(anyhow::anyhow!("Unknown agent {}", template.agent))
            };
            stored(app, out, r).await
        }
        In::TemplateDelete { name } => stored(app, out, app.store.delete_template(&name)).await,
        In::FollowupDefaultsSave { config } => {
            let r = if config
                .reviewers
                .iter()
                .any(|r| app.plugin(&r.agent).is_none())
            {
                Err(anyhow::anyhow!("A reviewer names an unknown agent"))
            } else if config
                .actions
                .ai
                .as_ref()
                .is_some_and(|a| app.plugin(&a.agent).is_none())
            {
                Err(anyhow::anyhow!(
                    "The AI remediation action names an unknown agent"
                ))
            } else {
                app.store.save_followup_defaults(&config)
            };
            stored(app, out, r).await
        }
        In::FollowupSessionSave { pane, config } => {
            if let Err(e) = crate::followups::save_session(app, &pane, config).await {
                reply(failed(e)).await;
            }
        }
        In::FollowupRun { pane } => {
            if let Err(e) = crate::followups::run_now(app, &pane).await {
                reply(failed(e)).await;
            }
        }
        In::Suggest { on, count } => stored(app, out, app.store.set_suggest(on, count)).await,
        In::Prompts { prompts } => stored(app, out, app.store.set_prompts(&prompts)).await,
        In::PromptDefault { name, on } => {
            stored(app, out, app.store.set_default_prompt(&name, on)).await
        }
        In::AutoFix { mode } => stored(app, out, app.store.set_auto_fix(mode)).await,
        In::Fix { pane } => {
            let fixed = actions::fix_alert(app, &pane).await;
            if let Err(e) = fixed {
                reply(failed(e)).await;
            }
            app.refresh.notify_one();
        }
        In::DismissAlert { pane } => {
            app.stuck
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .dismiss(&pane);
            app.refresh.notify_one();
        }
        In::Status => {
            // Measuring CPU use takes a moment; the connection keeps serving meanwhile.
            let msg = json!({
                "t": "status",
                "client": peer.ip,
                "user": peer.user,
                "listen": app.listen,
                "relay": app.relay.as_ref().map(|r| json!({"url": r.url, "online": r.online()})),
                "version": env!("CARGO_PKG_VERSION"),
                "uptime_s": app.started.elapsed().as_secs(),
            });
            let state = app.store.path().to_path_buf();
            tasks.spawn_reply(async move {
                let mut msg = msg;
                let sample = system::sample(&state).await;
                msg["system"] = json!(sample.system);
                msg["process"] = json!(sample.process);
                Some(msg.to_string())
            });
        }
        In::Aside {
            pane,
            at,
            mode,
            question,
        } => {
            let app = app.clone();
            let out = out.clone();
            let guard = tasks.guard();
            tasks.spawn_reply(async move {
                if !guard.is_open() {
                    return None;
                }
                if mode == crate::connector::AsideMode::Summary
                    && !guard
                        .send_if_open(
                            &out,
                            json!({"t": "aside_progress", "pane": pane, "stage": "summarizing"})
                                .to_string(),
                        )
                        .await
                {
                    return None;
                }
                let prepared = actions::prepare_aside(&app, &pane, at, mode).await;
                if !guard.is_open() {
                    return None;
                }
                let msg = match prepared {
                    Ok(prepared) => {
                        if !guard
                            .send_if_open(
                                &out,
                                json!({"t": "aside_progress", "pane": pane, "stage": "starting"})
                                    .to_string(),
                            )
                            .await
                        {
                            return None;
                        }
                        if !guard.is_open() {
                            return None;
                        }
                        match actions::aside(&app, &pane, at, mode, &question, &prepared).await {
                            Ok(pane) => {
                                json!({"t": "created", "pane": pane, "agent": "aside", "model": ""})
                            }
                            Err(e) => failed(e),
                        }
                    }
                    Err(e) => failed(e),
                };
                Some(msg.to_string())
            });
        }
        In::Seen { pane } => {
            if let Err(e) = actions::seen(app, &pane).await {
                reply(failed(e)).await;
            }
        }
    }
}

/// After a change to labels or settings: the tree carries them, so refresh it, or report why
/// nothing changed.
fn with_push(app: &App) -> anyhow::Result<&Arc<push::Push>> {
    app.push
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Notifications are not available on this server"))
}

/// Tells the browser whether it gets notifications now, and which; or what went wrong.
async fn push_reply<F, Fut>(app: &App, reply: &F, endpoint: &str, r: anyhow::Result<()>)
where
    F: Fn(serde_json::Value) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    if let Err(e) = r {
        reply(json!({"t": "error", "text": e.to_string()})).await;
    }
    let state = app.push.as_ref().and_then(|p| p.state(endpoint));
    let (prefs, sessions, paused) = state.map_or((None, None, false), |s| {
        (Some(s.prefs), Some(s.sessions), s.paused)
    });
    reply(
        json!({"t": "push_state", "endpoint": endpoint, "prefs": prefs, "sessions": sessions,
        "paused": paused}),
    )
    .await;
}

async fn stored(app: &App, out: &views::Out, r: anyhow::Result<()>) {
    match r {
        Ok(()) => app.refresh.notify_one(),
        Err(e) => {
            let _ = out
                .send(json!({"t": "error", "text": e.to_string()}).to_string())
                .await;
        }
    }
}

/// Resolves the model list for a `models` request: the plugin's `start_models` in the target
/// folder plus any requested `model` or matching live `pane` model accepted by the plugin, so a
/// valid pre-populated full model name is never marked unavailable in the picker.
async fn models_for_request(app: &App, req: &ModelsReq) -> Vec<String> {
    let target_dir = resolve_models_dir(app, &req.agent, req.pane.as_deref(), req.dir.as_deref());
    let Some(plugin) = app.plugin(&req.agent) else {
        return Vec::new();
    };
    let mut models = plugin.start_models(&target_dir).await;
    let pane_model = req.pane.as_deref().and_then(|key| {
        let sessions = app.sessions();
        let a = sessions.get(key)?.agent.as_ref()?;
        if a.harness != req.agent {
            return None;
        }
        let model = a.model.as_deref()?.trim();
        if model.is_empty() {
            return None;
        }
        Some(
            match a
                .provider
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                Some(p) if !model.starts_with(&format!("{p}/")) => format!("{p}/{model}"),
                _ => model.to_string(),
            },
        )
    });
    let mut extra = Vec::new();
    for candidate in [req.model.as_deref(), pane_model.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        if !models.iter().any(|m| m == candidate)
            && !extra.iter().any(|m| m == candidate)
            && plugin.accepts_start_model(candidate, &models)
        {
            extra.push(candidate.to_string());
        }
    }
    models.extend(extra);
    models
}

/// Resolves which folder `models` queries: the explicit destination `dir` when it names an
/// existing folder (matching `actions::create_on`), else the running `pane`'s folder, else the
/// home folder (or `/` when `HOME` is unset).
fn resolve_models_dir(
    app: &App,
    agent: &str,
    pane: Option<&str>,
    dir: Option<&str>,
) -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    resolve_models_dir_with_home(app, agent, pane, dir, home.as_deref())
}

fn resolve_models_dir_with_home(
    app: &App,
    agent: &str,
    pane: Option<&str>,
    dir: Option<&str>,
    home: Option<&std::path::Path>,
) -> std::path::PathBuf {
    let base = home
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    dir.map(str::trim)
        .filter(|d| !d.is_empty())
        .and_then(|d| crate::files::resolve(&base, home, d))
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(|| {
            pane.and_then(|key| {
                let sessions = app.sessions();
                let s = sessions.get(key)?;
                let a = s.agent.as_ref()?;
                (a.harness == agent)
                    .then(|| a.cwd.clone().or_else(|| s.info.cwd.clone()))
                    .flatten()
            })
        })
        .unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::{HeaderMap, UnlockedTasks, accepts, folders, host_of, manifest_for, peer_of};
    use crate::app::{App, Net};
    use crate::auth::Auth;
    use crate::connector::{self, Agent, Capabilities, Location, Session, SessionInfo};
    use crate::devices::Devices;
    use crate::secure::Identity;
    use crate::store::Store;
    use crate::tmux::{PaneInfo, Server};
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    fn app_in(dir: &Path) -> Arc<App> {
        App::new(
            Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: Identity::open(dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(Auth::open(dir)),
            Devices::open(dir),
        )
    }

    fn app_with_plugins(dir: &Path, plugins: Vec<Arc<dyn crate::agents::AgentPlugin>>) -> Arc<App> {
        App::new_with_plugins(
            Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: Identity::open(dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(Auth::open(dir)),
            Devices::open(dir),
            plugins,
        )
    }

    #[test]
    fn hosted_sessions_have_no_local_file_folder() {
        let dir = std::env::temp_dir().join(format!("mobimux-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = app_in(&dir);
        let connector = app.connector("tmux").unwrap();
        let remote = Session {
            key: "hosted:1".into(),
            connector,
            info: SessionInfo {
                id: "1".into(),
                name: "hosted".into(),
                created: 0,
                owned: true,
                archived: false,
                cwd: Some("/etc".into()),
                caps: Capabilities::read_only(),
                labels_key: "hosted:1".into(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: Location::Remote,
            agent: None,
        };
        app.set_sessions(HashMap::from([("hosted:1".to_string(), remote)]));
        assert!(folders(&app, Some("hosted:1")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tmux_and_outside_sessions_keep_their_local_folders() {
        let dir = std::env::temp_dir().join(format!("mobimux-files-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = app_in(&dir);
        let connector = app.connector("tmux").unwrap();
        let tmux = connector::tmux::session(
            connector.clone(),
            "tmux:1".into(),
            Server {
                socket: "/tmp/tmux-test/default".into(),
            },
            PaneInfo {
                session_name: "one".into(),
                session_id: "$1".into(),
                owned: true,
                window_index: 0,
                window_name: "w".into(),
                window_layout: String::new(),
                pane_index: 0,
                pane_id: "%1".into(),
                pane_pid: 1,
                command: "claude".into(),
                path: "/tmp/tmux-folder".into(),
                dead: false,
                archived: false,
                created: 0,
                fitted: false,
                pane_tty: String::new(),
                activity: 0,
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
            },
            None,
        );
        let mut agent = Agent::local(
            app.plugins[0].clone(),
            (1, 1),
            Default::default(),
            crate::connector::State::Idle,
        );
        agent.cwd = Some("/tmp/outside-folder".into());
        let outside = Session {
            key: "proc:1-1".into(),
            connector,
            info: SessionInfo {
                id: "proc:1-1".into(),
                name: "outside".into(),
                created: 0,
                owned: false,
                archived: false,
                cwd: agent.cwd.clone(),
                caps: Capabilities::read_only(),
                labels_key: "proc:1-1".into(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: Location::Process,
            agent: Some(agent),
        };
        app.set_sessions(HashMap::from([
            ("tmux:1".to_string(), tmux),
            ("proc:1-1".to_string(), outside),
        ]));
        assert_eq!(
            folders(&app, Some("tmux:1")).unwrap().0,
            std::path::PathBuf::from("/tmp/tmux-folder")
        );
        assert_eq!(
            folders(&app, Some("proc:1-1")).unwrap().0,
            std::path::PathBuf::from("/tmp/outside-folder")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trusts_forwarding_headers_only_from_loopback() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "100.64.0.7, 10.0.0.1".parse().unwrap());
        headers.insert(
            "tailscale-user-login",
            "someone@example.com".parse().unwrap(),
        );
        // Tailscale Serve on the same machine names the real client.
        let served = peer_of("127.0.0.1:50000".parse().unwrap(), &headers);
        assert_eq!(served.ip, "100.64.0.7");
        assert_eq!(served.user.as_deref(), Some("someone@example.com"));
        // A client on the network (an --https address) is its TCP peer, whatever it claims.
        let direct = peer_of("192.168.1.50:50000".parse().unwrap(), &headers);
        assert_eq!(direct.ip, "192.168.1.50");
        assert_eq!(direct.user, None);
    }

    #[test]
    fn reads_which_encodings_a_browser_takes() {
        let with = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert("accept-encoding", v.parse().unwrap());
            h
        };
        assert!(accepts(&with("gzip, deflate, br, zstd"), "br"));
        assert!(accepts(&with("gzip;q=1.0, br;q=0.5"), "br"));
        assert!(!accepts(&with("gzip, br;q=0"), "br"));
        assert!(accepts(&with("gzip, br;q=0.01"), "br"));
        assert!(!accepts(&with("gzip"), "br"));
        assert!(!accepts(&HeaderMap::new(), "gzip"));
    }

    #[test]
    fn host_of_strips_scheme_port_and_path() {
        assert_eq!(host_of("localhost:7820"), "localhost");
        assert_eq!(host_of("https://box.tail1.ts.net:8443"), "box.tail1.ts.net");
        assert_eq!(host_of("http://[::1]:7820/x"), "::1");
        assert_eq!(host_of("example.com"), "example.com");
    }

    #[test]
    fn the_manifest_names_the_server_and_keeps_its_identity() {
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest_for("testbox").unwrap()).unwrap();
        assert_eq!(manifest["name"], "testbox");
        assert_eq!(manifest["short_name"], "testbox");
        assert_eq!(manifest["id"], "/mobimux");
        assert_eq!(manifest["start_url"], "/");
        assert!(manifest["icons"].as_array().is_some_and(|i| !i.is_empty()));
    }

    #[tokio::test]
    async fn unlocked_tasks_cancel_pending_work_on_abort_drop_and_supersede() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct CancelFlag(Arc<AtomicBool>);
        impl Drop for CancelFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        struct DummyTranscript;
        impl crate::agents::Transcript for DummyTranscript {
            fn feed(&mut self, _line: &str) {}
            fn events(&self) -> &[crate::agents::Ev] {
                &[]
            }
            fn usage(&self) -> &crate::agents::Usage {
                static EMPTY: std::sync::OnceLock<crate::agents::Usage> =
                    std::sync::OnceLock::new();
                EMPTY.get_or_init(crate::agents::Usage::default)
            }
            fn epoch(&self) -> u64 {
                0
            }
        }
        struct GatePlugin(Arc<tokio::sync::Notify>);
        impl crate::agents::AgentPlugin for GatePlugin {
            fn id(&self) -> &'static str {
                "gate"
            }
            fn matches(&self, _p: &crate::procs::Proc) -> bool {
                false
            }
            fn command(&self) -> &'static str {
                "sh"
            }
            fn start_args(&self, _m: Option<&str>, _i: Option<&Path>) -> Vec<String> {
                Vec::new()
            }
            fn locate(&self, _ctx: &crate::agents::LocateCtx) -> crate::agents::Located {
                crate::agents::Located::default()
            }
            fn transcript(&self) -> Box<dyn crate::agents::Transcript> {
                Box::new(DummyTranscript)
            }
            fn icon(&self) -> &'static str {
                ""
            }
            fn list_sessions(
                &self,
                _since: Option<SystemTime>,
            ) -> Vec<crate::agents::SessionSummary> {
                self.0.notify_one();
                Vec::new()
            }
            fn resume_args(&self, _transcript: &Path) -> Option<Vec<String>> {
                None
            }
            fn suggest_models(
                &self,
                _usage: &crate::agents::Usage,
                _process: (u32, u64),
            ) -> (Option<String>, Option<String>) {
                (None, None)
            }
            fn clear_command(&self) -> Option<&'static str> {
                None
            }
            fn reload_command(&self) -> Option<&'static str> {
                None
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "mobimux-server-lock-race-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let listed = Arc::new(tokio::sync::Notify::new());
        let app = app_with_plugins(&dir, vec![Arc::new(GatePlugin(listed.clone()))]);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);

        // 1. Explicit abort_all() cancels an in-flight task and marks phase closed.
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = CancelFlag(cancelled.clone());
        let mut tasks = UnlockedTasks::new(&app, "dev-1", &tx);
        let guard = tasks.guard();
        assert!(*guard.open.borrow());
        tasks.spawn_reply(async move {
            let _flag = flag;
            std::future::pending::<Option<String>>().await
        });
        // 2. request_past keeps a single coalesced worker per connection across bursts.
        tasks.request_past(1, false);
        tasks.request_past(2, true);
        assert!(tasks.past_worker.is_some());
        tokio::task::yield_now().await;
        tasks.abort_all();
        tokio::task::yield_now().await;
        assert!(!*guard.open.borrow());
        assert!(cancelled.load(Ordering::SeqCst));
        assert!(tasks.past_worker.is_none());

        // 3. Dropping UnlockedTasks (disconnect) cancels remaining tasks too.
        let drop_cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut disconnected = UnlockedTasks::new(&app, "dev-1", &tx);
            let flag = CancelFlag(drop_cancelled.clone());
            disconnected.spawn_reply(async move {
                let _flag = flag;
                std::future::pending::<Option<String>>().await
            });
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        assert!(drop_cancelled.load(Ordering::SeqCst));
        assert!(rx.try_recv().is_err());

        // 4. Production request_past backpressure supersede: when out is full and req=2 arrives
        // after req=1 finished listing and is parked on out.reserve(), only req=2 is emitted.
        app.auth.unlock_for_test("dev-1");
        let (full_tx, mut full_rx) = tokio::sync::mpsc::channel(1);
        full_tx.try_send("blocker".into()).unwrap();
        let mut back = UnlockedTasks::new(&app, "dev-1", &full_tx);
        back.request_past(1, false);
        tokio::time::timeout(Duration::from_secs(2), listed.notified())
            .await
            .unwrap();
        while app.past_scan.available_permits() == 0 {
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        back.request_past(2, true);
        assert_eq!(full_rx.recv().await.as_deref(), Some("blocker"));
        let delivered = tokio::time::timeout(Duration::from_secs(2), full_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&delivered).unwrap();
        assert_eq!(parsed["t"], "past_sessions");
        assert_eq!(parsed["req"], 2);
        back.abort_all();

        // 5. Production spawn_reply lock-during-blocked-send: locking while waiting on outbox
        // capacity suppresses the reply once capacity opens.
        let (lock_tx, mut lock_rx) = tokio::sync::mpsc::channel(1);
        lock_tx.try_send("blocker".into()).unwrap();
        let ready = Arc::new(tokio::sync::Notify::new());
        let mut locked_tasks = UnlockedTasks::new(&app, "dev-1", &lock_tx);
        let signal = ready.clone();
        locked_tasks.spawn_reply(async move {
            signal.notify_one();
            Some("{\"t\":\"secret\"}".to_string())
        });
        tokio::time::timeout(Duration::from_secs(2), ready.notified())
            .await
            .unwrap();
        tokio::task::yield_now().await;
        app.auth.lock_now("dev-1").unwrap();
        assert_eq!(lock_rx.recv().await.as_deref(), Some("blocker"));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !locked_tasks.handles[0].is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(lock_rx.try_recv().is_err());
        locked_tasks.abort_all();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_start_in_a_missing_folder_carries_its_request_back() {
        use crate::actions;
        use serde_json::json;
        let request = json!({"agent": "pi", "dir": "~/new", "name": "", "labels": ["x"]});
        let missing = actions::NoFolder("/home/u/new".into());
        assert_eq!(
            super::start_refused(missing.into(), request.clone()),
            json!({"t": "no_folder", "dir": "/home/u/new", "create": request})
        );
        // Any other failure is only said.
        assert_eq!(
            super::start_refused(anyhow::anyhow!("Not a folder: /etc/passwd"), request),
            json!({"t": "error", "text": "Not a folder: /etc/passwd"})
        );
    }

    #[tokio::test]
    async fn models_list_and_create_validation_use_the_destination_folder() {
        use crate::agents::{AgentPlugin, LocateCtx, Located, Transcript};

        struct DummyTranscript;
        impl Transcript for DummyTranscript {
            fn feed(&mut self, _line: &str) {}
            fn events(&self) -> &[crate::agents::Ev] {
                &[]
            }
            fn usage(&self) -> &crate::agents::Usage {
                static EMPTY: std::sync::OnceLock<crate::agents::Usage> =
                    std::sync::OnceLock::new();
                EMPTY.get_or_init(crate::agents::Usage::default)
            }
            fn epoch(&self) -> u64 {
                0
            }
        }

        struct FolderModelsPlugin {
            dir_a: std::path::PathBuf,
            dir_b: std::path::PathBuf,
        }
        impl AgentPlugin for FolderModelsPlugin {
            fn id(&self) -> &'static str {
                "folder-test"
            }
            fn matches(&self, _p: &crate::procs::Proc) -> bool {
                false
            }
            fn command(&self) -> &'static str {
                "sh"
            }
            fn start_args(&self, _m: Option<&str>, _i: Option<&Path>) -> Vec<String> {
                Vec::new()
            }
            fn locate(&self, _ctx: &LocateCtx<'_>) -> Located {
                Located::default()
            }
            fn transcript(&self) -> Box<dyn Transcript> {
                Box::new(DummyTranscript)
            }
            fn icon(&self) -> &'static str {
                ""
            }
            fn list_sessions(
                &self,
                _since: Option<SystemTime>,
            ) -> Vec<crate::agents::SessionSummary> {
                Vec::new()
            }
            fn resume_args(&self, _transcript: &Path) -> Option<Vec<String>> {
                None
            }
            fn suggest_models(
                &self,
                _usage: &crate::agents::Usage,
                _process: (u32, u64),
            ) -> (Option<String>, Option<String>) {
                (None, None)
            }
            fn clear_command(&self) -> Option<&'static str> {
                None
            }
            fn reload_command(&self) -> Option<&'static str> {
                None
            }
            fn start_models<'a>(
                &'a self,
                dir: &'a Path,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>>
            {
                let dir = dir.to_path_buf();
                let a = self.dir_a.clone();
                let b = self.dir_b.clone();
                Box::pin(async move {
                    if dir == a {
                        vec!["model-a".into()]
                    } else if dir == b {
                        vec!["model-b".into()]
                    } else {
                        vec!["model-home".into()]
                    }
                })
            }
        }

        let root = std::env::temp_dir().join(format!("mobimux-mdir-{}", std::process::id()));
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let dir_a = std::fs::canonicalize(&dir_a).unwrap();
        let dir_b = std::fs::canonicalize(&dir_b).unwrap();

        let plugin: Arc<dyn AgentPlugin> = Arc::new(FolderModelsPlugin {
            dir_a: dir_a.clone(),
            dir_b: dir_b.clone(),
        });
        let app = app_with_plugins(&root, vec![plugin]);
        let connector = app.connector("tmux").unwrap();
        let pane_session = Session {
            key: "default:%1".into(),
            connector,
            info: crate::connector::SessionInfo {
                id: "$1".into(),
                name: "src".into(),
                created: 1,
                owned: true,
                archived: false,
                cwd: Some(dir_a.clone()),
                caps: crate::connector::Capabilities::tmux(),
                labels_key: "default/src".into(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: crate::connector::Location::Managed,
            agent: Some(crate::connector::Agent::local(
                app.plugin("folder-test").unwrap().clone(),
                (1, 0),
                Located::default(),
                crate::connector::State::Idle,
            )),
        };
        app.set_scan(
            HashMap::from([(pane_session.key.clone(), pane_session)]),
            HashMap::new(),
            HashMap::new(),
        );

        // Destination dir overrides pane cwd; omitting dir falls back to pane cwd.
        let resolved_b = super::resolve_models_dir(
            &app,
            "folder-test",
            Some("default:%1"),
            Some(&dir_b.to_string_lossy()),
        );
        assert_eq!(resolved_b, dir_b);
        assert_eq!(
            app.plugin("folder-test")
                .unwrap()
                .start_models(&resolved_b)
                .await,
            vec!["model-b"]
        );

        let resolved_pane =
            super::resolve_models_dir(&app, "folder-test", Some("default:%1"), None);
        assert_eq!(resolved_pane, dir_a);
        assert_eq!(
            app.plugin("folder-test")
                .unwrap()
                .start_models(&resolved_pane)
                .await,
            vec!["model-a"]
        );

        // When HOME is unset and neither dir nor pane is given, fall back to `/` as `create_on` does.
        let resolved_no_home =
            super::resolve_models_dir_with_home(&app, "folder-test", None, None, None);
        assert_eq!(resolved_no_home, std::path::PathBuf::from("/"));

        // create_on validates against the destination folder: model-a is rejected in dir_b.
        let sock_dir =
            std::path::PathBuf::from(format!("/tmp/mobimux-test-mdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sock_dir);
        std::fs::create_dir_all(&sock_dir).unwrap();
        let server = crate::tmux::Server {
            socket: sock_dir.join("s"),
        };
        let err = crate::actions::create_on(
            &app,
            &server,
            &crate::actions::Start {
                agent: "folder-test",
                dir: &dir_b.to_string_lossy(),
                name: "s1",
                labels: &[],
                prompt: "",
                model: "model-a",
            },
            &[],
        )
        .await
        .err()
        .expect("model-a should be rejected in dir_b");
        assert!(err.to_string().contains("has no model model-a"), "{err:#}");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&sock_dir);
    }

    #[tokio::test]
    async fn models_for_request_includes_accepted_full_model_and_drops_invalid() {
        use crate::agents::{AgentPlugin, LocateCtx, Located, Transcript};
        use std::path::Path;
        use std::time::SystemTime;

        struct AliasAndFullPlugin;
        impl AgentPlugin for AliasAndFullPlugin {
            fn id(&self) -> &'static str {
                "alias-full-test"
            }
            fn matches(&self, _p: &crate::procs::Proc) -> bool {
                false
            }
            fn command(&self) -> &'static str {
                "sh"
            }
            fn start_models<'a>(
                &'a self,
                _dir: &'a Path,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>>
            {
                Box::pin(async { vec!["alias-a".into()] })
            }
            fn accepts_start_model(&self, model: &str, offered: &[String]) -> bool {
                offered.iter().any(|k| k == model) || model.starts_with("full-")
            }
            fn start_args(&self, _m: Option<&str>, _i: Option<&Path>) -> Vec<String> {
                Vec::new()
            }
            fn locate(&self, _ctx: &LocateCtx<'_>) -> Located {
                Located::default()
            }
            fn transcript(&self) -> Box<dyn Transcript> {
                unreachable!()
            }
            fn icon(&self) -> &'static str {
                ""
            }
            fn list_sessions(
                &self,
                _since: Option<SystemTime>,
            ) -> Vec<crate::agents::SessionSummary> {
                Vec::new()
            }
            fn resume_args(&self, _transcript: &Path) -> Option<Vec<String>> {
                None
            }
            fn suggest_models(
                &self,
                _usage: &crate::agents::Usage,
                _process: (u32, u64),
            ) -> (Option<String>, Option<String>) {
                (None, None)
            }
            fn clear_command(&self) -> Option<&'static str> {
                None
            }
            fn reload_command(&self) -> Option<&'static str> {
                None
            }
        }

        let dir =
            std::env::temp_dir().join(format!("mobimux-test-models-req-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = app_with_plugins(&dir, vec![std::sync::Arc::new(AliasAndFullPlugin)]);
        let req = super::ModelsReq {
            agent: "alias-full-test".into(),
            req: 1,
            pane: None,
            dir: Some(dir.to_string_lossy().into_owned()),
            model: Some("full-5-5".into()),
        };
        let models = super::models_for_request(&app, &req).await;
        assert!(models.iter().any(|m| m == "alias-a"), "{models:?}");
        assert!(models.iter().any(|m| m == "full-5-5"), "{models:?}");

        let bad = super::ModelsReq {
            model: Some("--bad-flag".into()),
            ..req
        };
        let models = super::models_for_request(&app, &bad).await;
        assert!(!models.iter().any(|m| m == "--bad-flag"), "{models:?}");

        // A matching live pane's accepted full model is also included when `model` is omitted.
        let connector = app.connector("tmux").unwrap();
        let mut agent = Agent::local(
            app.plugin("alias-full-test").unwrap().clone(),
            (1, 0),
            crate::agents::Located::default(),
            crate::connector::State::Idle,
        );
        agent.model = Some("full-pane-1".into());
        let pane_session = Session {
            key: "default:%1".into(),
            connector,
            info: crate::connector::SessionInfo {
                id: "$1".into(),
                name: "alarm".into(),
                created: 1,
                owned: true,
                archived: false,
                cwd: Some(dir.clone()),
                caps: Capabilities::tmux(),
                labels_key: "default/alarm".into(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: Location::Managed,
            agent: Some(agent),
        };
        app.set_sessions(HashMap::from([("default:%1".into(), pane_session)]));
        let from_pane = super::ModelsReq {
            agent: "alias-full-test".into(),
            req: 2,
            pane: Some("default:%1".into()),
            dir: None,
            model: None,
        };
        let models = super::models_for_request(&app, &from_pane).await;
        assert!(models.iter().any(|m| m == "full-pane-1"), "{models:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
