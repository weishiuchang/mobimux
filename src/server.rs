//! The web server: the app's pages, and one WebSocket per open page.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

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
use crate::auth::{self, Access};
use crate::push;
use crate::queue;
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
        .route("/agent-icon/{file}", get(agent_icon))
        .route("/file", get(file))
        .route("/answer", post(answer_prompt))
        .route("/auth/register/start", post(register_start))
        .route("/auth/register/finish", post(register_finish))
        .route("/auth/login/start", post(login_start))
        .route("/auth/login/finish", post(login_finish))
        .route("/upload", post(upload))
        .fallback(get(asset))
        // Passkey steps and answers are small; an upload reads its own body, once unlocked.
        .layer(DefaultBodyLimit::max(BODY_MAX))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// The largest body of a request other than an upload.
const BODY_MAX: usize = 64 * 1024;

/// Host name from a `Host` header or an origin, without port or scheme.
fn host_of(value: &str) -> &str {
    let v = value.split_once("://").map_or(value, |(_, rest)| rest);
    let v = v.split('/').next().unwrap_or(v);
    if let Some(rest) = v.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    v.rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
        .map_or(v, |(host, _)| host)
}

fn allowed(app: &App, host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
        || app
            .allowed_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(host))
}

/// Why a request from the public internet is refused, if it is. Tailscale marks every request
/// that came through Funnel with `Tailscale-Funnel-Request`, dropping any copy the client sent
/// (<https://tailscale.com/s/serve-headers>); mobimux listens only on loopback, so
/// nothing else can add it. Passkeys are set up only from the tailnet, even with Funnel allowed:
/// a setup code then never has to stand alone against the internet.
fn funnel_refusal(allow_funnel: bool, headers: &HeaderMap, path: &str) -> Option<&'static str> {
    if !headers.contains_key("tailscale-funnel-request") {
        return None;
    }
    if !allow_funnel {
        return Some(
            "mobimux is not open to the internet. Start it with --allow-funnel to allow that.",
        );
    }
    path.starts_with("/auth/register/")
        .then_some("Set up a passkey from your tailnet, not over the internet.")
}

/// Refuses requests for a host name mobimux does not serve (DNS rebinding), WebSocket
/// connections and uploads from another site's page, and requests from the internet unless
/// allowed.
async fn guard(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    if let Some(why) = funnel_refusal(app.allow_funnel, headers, req.uri().path()) {
        // Quietly: the internet's scanners would fill the log.
        tracing::debug!(path = req.uri().path(), "refused: {why}");
        return (StatusCode::FORBIDDEN, why).into_response();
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
    headers: HeaderMap,
    body: Body,
) -> Response {
    // Checked before the body is read: a locked request never gets memory for its file.
    if app.auth.access(auth::cookie_of(&headers).as_deref()) == Access::Locked {
        return (StatusCode::UNAUTHORIZED, "Locked: unlock mobimux first").into_response();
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

/// The folders a path typed in a pane is read from: the agent's working folder (else the pane's,
/// else the home folder), and the home folder for `~`.
fn folders(app: &App, pane: Option<&str>) -> (std::path::PathBuf, Option<std::path::PathBuf>) {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let cwd = pane
        .and_then(|p| match app.pane(p) {
            Some(rec) => Some(
                rec.agent
                    .as_ref()
                    .and_then(|a| a.cwd.clone())
                    .unwrap_or_else(|| std::path::PathBuf::from(&rec.info.path)),
            ),
            // An agent outside tmux: its folder, for reading the files its conversation names.
            None => app.outside(p)?.cwd,
        })
        .or_else(|| home.clone())
        .unwrap_or_else(|| "/".into());
    (cwd, home)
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
    headers: HeaderMap,
) -> Response {
    if app.auth.access(auth::cookie_of(&headers).as_deref()) == Access::Locked {
        return (
            StatusCode::UNAUTHORIZED,
            "Locked: open mobimux and unlock it first.",
        )
            .into_response();
    }
    let (cwd, home) = folders(&app, q.pane.as_deref());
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

/// `POST /answer {pane, n, sig}`: answers a prompt from a notification's button (the service
/// worker has no WebSocket). 401 when locked, 409 when that prompt is no longer on screen.
async fn answer_prompt(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::Json(a): axum::Json<AnswerBody>,
) -> Response {
    if app.auth.access(auth::cookie_of(&headers).as_deref()) == Access::Locked {
        return (
            StatusCode::UNAUTHORIZED,
            "Locked: open mobimux and unlock it first.",
        )
            .into_response();
    }
    match actions::answer(&app, &a.pane, a.n, &a.sig).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::CONFLICT, e.to_string()).into_response(),
    }
}

/// The page's origin, as passkeys are bound to it. The guard has already checked it is one of
/// mobimux's own.
fn origin(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::ORIGIN).and_then(|h| h.to_str().ok())
}

/// A refused passkey step: 429 while the address must wait, 400 otherwise.
fn refused(e: anyhow::Error) -> Response {
    let status = if e.downcast_ref::<auth::TooSoon>().is_some() {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, e.to_string()).into_response()
}

/// A JSON answer that also sets the login cookie.
fn logged_in(cookie: &str) -> Response {
    (
        [(header::SET_COOKIE, auth::set_cookie(cookie))],
        axum::Json(json!({ "ok": true })),
    )
        .into_response()
}

/// Who a passkey step comes from, for its wait after failed tries: the tailnet login when Serve
/// names one, else the address.
fn who(app: &App, addr: SocketAddr, headers: &HeaderMap) -> String {
    let peer = Peer::of(app, addr, headers);
    peer.user.unwrap_or(peer.ip)
}

#[derive(Deserialize)]
struct RegisterStart {
    code: String,
}

async fn register_start(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(q): axum::Json<RegisterStart>,
) -> Response {
    let Some(origin) = origin(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    match app
        .auth
        .register_start(&who(&app, addr, &headers), origin, &q.code)
    {
        Ok((id, options)) => axum::Json(json!({ "id": id, "options": options })).into_response(),
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
struct RegisterFinish {
    id: String,
    name: String,
    credential: webauthn_rs::prelude::RegisterPublicKeyCredential,
}

async fn register_finish(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(q): axum::Json<RegisterFinish>,
) -> Response {
    let Some(origin) = origin(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let who = who(&app, addr, &headers);
    match app
        .auth
        .register_finish(&who, origin, &q.id, &q.name, &q.credential)
    {
        Ok(cookie) => logged_in(&cookie),
        Err(e) => refused(e),
    }
}

async fn login_start(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let Some(origin) = origin(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    match app.auth.login_start(&who(&app, addr, &headers), origin) {
        Ok((id, options)) => axum::Json(json!({ "id": id, "options": options })).into_response(),
        Err(e) => refused(e),
    }
}

#[derive(Deserialize)]
struct LoginFinish {
    id: String,
    credential: webauthn_rs::prelude::PublicKeyCredential,
}

async fn login_finish(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    axum::Json(q): axum::Json<LoginFinish>,
) -> Response {
    let Some(origin) = origin(&headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let who = who(&app, addr, &headers);
    let old = auth::cookie_of(&headers);
    match app
        .auth
        .login_finish(&who, origin, &q.id, &q.credential, old.as_deref())
    {
        Ok(cookie) => logged_in(&cookie),
        Err(e) => refused(e),
    }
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

/// Who is on the other end of a connection, as far as the server can tell.
struct Peer {
    ip: String,
    /// The browser, as its `User-Agent` names it; empty when it does not.
    user_agent: String,
    /// The tailnet login, when the connection came through tailscale serve.
    user: Option<String>,
    /// Whether the page may reach the agents, as its login cookie said when it connected.
    access: Access,
}

impl Peer {
    /// A connection from loopback came through a local proxy (tailscale serve), which names the
    /// real client in its headers; headers from anyone else are not trusted.
    fn of(app: &App, addr: SocketAddr, headers: &HeaderMap) -> Self {
        let access = app.auth.access(auth::cookie_of(headers).as_deref());
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let user_agent = header("user-agent").unwrap_or_default();
        if !addr.ip().is_loopback() {
            return Peer {
                ip: addr.ip().to_string(),
                user_agent,
                user: None,
                access,
            };
        }
        let forwarded = header("x-forwarded-for")
            .and_then(|v| v.split(',').next().map(|ip| ip.trim().to_string()));
        Peer {
            ip: forwarded.unwrap_or_else(|| addr.ip().to_string()),
            user_agent,
            user: header("tailscale-user-login"),
            access,
        }
    }
}

async fn ws(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let peer = Peer::of(&app, addr, &headers);
    upgrade
        .max_message_size(1 << 20)
        .on_upgrade(move |socket| connection(app, peer, socket))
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
    Answer {
        pane: String,
        n: u32,
        sig: String,
    },
    /// Starts an agent or a shell: in `dir`, named `name` (or a made-up name when empty), with
    /// these labels, asked `prompt` first.
    Create {
        agent: String,
        dir: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        labels: Vec<String>,
        #[serde(default)]
        prompt: String,
    },
    /// Pins the session holding the pane to the top of the home page, or unpins it.
    Pin {
        pane: String,
        on: bool,
    },
    /// Archives the session holding the pane, or unarchives it.
    Archive {
        pane: String,
        on: bool,
    },
    Kill {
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
    LabelCreate {
        name: String,
    },
    LabelRename {
        from: String,
        to: String,
    },
    LabelDelete {
        name: String,
    },
    /// Sets what a label tells the agents started with it; empty takes it away.
    LabelBrief {
        name: String,
        brief: String,
    },
    /// Saves a start template, replacing the one of the same name.
    TemplateSave {
        template: crate::store::Template,
    },
    TemplateDelete {
        name: String,
    },
    Theme {
        theme: String,
    },
    /// Suggested next prompts on or off.
    Suggest {
        on: bool,
    },
    /// An agent's suggestion command line; with no `command`, the agent's default.
    SuggestCommand {
        agent: String,
        command: Option<String>,
    },
    /// Replaces the saved prompts.
    Prompts {
        prompts: Vec<String>,
    },
    /// Asks for the status page's figures.
    Status,
    /// Starts an aside about one reply in the pane's conversation: the reply at event `at`, its
    /// text, and the prompt it answered.
    Aside {
        pane: String,
        at: usize,
        prompt: String,
        reply: String,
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
    Complete {
        pane: String,
        text: String,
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
    /// Locks this page's login now.
    AuthLock,
}

struct View {
    task: JoinHandle<()>,
    requests: Option<mpsc::Sender<ChatReq>>,
}

async fn connection(app: Arc<App>, peer: Peer, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (out, mut rx) = mpsc::channel::<String>(256);
    let mut writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(Message::Text(m.into())).await.is_err() {
                break;
            }
        }
    });
    // Tells the page which build it talks to, so a page from an older build offers to reload.
    let hello = json!({
        "t": "hello",
        "build": build_id(),
        "script": main_script(),
        // The key browsers subscribe to notifications with; none when they are unavailable.
        "push_key": app.push.as_ref().map(|p| p.public_key()),
        // The server's clock, so the page counts how long agents have been at something by it.
        "now": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    });
    let _ = out.send(hello.to_string()).await;
    let key = match &peer.access {
        Access::Unlocked(hash) => app.auth.key_of(hash),
        Access::Locked => None,
    };
    let none = if peer.access == Access::Locked {
        "(locked)"
    } else {
        "(unnamed)"
    };
    tracing::info!(
        ip = %peer.ip,
        device = key.as_ref().map_or(none, |(_, name)| name.as_str()),
        key = key.as_ref().map_or("-", |(id, _)| auth::short_key(id)),
        user = peer.user.as_deref().unwrap_or("-"),
        user_agent = %peer.user_agent,
        "new connection"
    );
    let login = match &peer.access {
        Access::Locked => {
            let _ = out.send(locked_msg()).await;
            // Let the writer send it before the socket closes.
            drop(out);
            let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
            return;
        }
        Access::Unlocked(hash) => {
            app.auth.connected(hash);
            hash.clone()
        }
    };
    let conn_id = app
        .devices
        .opened(key, peer.ip.clone(), peer.user.clone(), &peer.user_agent);
    let mut visible = true;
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
    let mut view: Option<View> = None;
    let mut check = tokio::time::interval(LOCK_CHECK);
    loop {
        let msg = tokio::select! {
            msg = stream.next() => msg,
            _ = check.tick() => {
                if !app.auth.still_unlocked(&login) {
                    let _ = out.send(locked_msg()).await;
                    break;
                }
                continue;
            }
        };
        let Some(Ok(msg)) = msg else { break };
        let Message::Text(text) = msg else {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            continue;
        };
        let Ok(req) = serde_json::from_str::<In>(&text) else {
            let _ = out
                .send(json!({"t": "error", "text": "Bad request"}).to_string())
                .await;
            continue;
        };
        if let In::Devices = req {
            let (live, past) = app.devices.list();
            // The passkeys there are, so the page offers to remove only those.
            let keys = app.auth.key_ids();
            let msg =
                json!({"t": "devices", "this": conn_id, "live": live, "past": past, "keys": keys});
            let _ = out.send(msg.to_string()).await;
            continue;
        }
        if let In::Visible { on } = req {
            if on != visible {
                if !on {
                    app.auth.disconnected(&login);
                } else if !app.auth.still_unlocked(&login) {
                    let _ = out.send(locked_msg()).await;
                    visible = on;
                    break;
                } else {
                    app.auth.connected(&login);
                }
            }
            visible = on;
            continue;
        }
        if let In::AuthLock = req {
            if let Err(e) = app.auth.lock_now(&login) {
                tracing::warn!("could not lock: {e:#}");
            }
            let _ = out.send(locked_msg()).await;
            break;
        }
        handle(&app, &peer, &out, &mut view, req).await;
    }
    if visible {
        app.auth.disconnected(&login);
    }
    app.devices.closed(conn_id);
    if let Some(v) = view {
        v.task.abort();
    }
    // Let a last "locked" reach the page before the socket closes.
    drop(out);
    let _ = tokio::time::timeout(Duration::from_secs(2), &mut writer).await;
    tree.abort();
    writer.abort();
}

/// The most paths one `look` checks.
const LOOK_MAX: usize = 64;

/// How often an open page's login is checked against the lock rule.
const LOCK_CHECK: Duration = Duration::from_secs(20);

fn locked_msg() -> String {
    json!({"t": "locked"}).to_string()
}

/// The passkeys and lock rule, for the settings page.
fn auth_state(app: &App, peer: &Peer) -> serde_json::Value {
    let mine = match &peer.access {
        Access::Unlocked(h) => Some(h.as_str()),
        Access::Locked => None,
    };
    json!({"t": "auth_state", "keys": app.auth.keys(mine), "rule": app.auth.rule()})
}

async fn handle(app: &Arc<App>, peer: &Peer, out: &views::Out, view: &mut Option<View>, req: In) {
    let reply = |v: serde_json::Value| {
        let out = out.clone();
        async move {
            let _ = out.send(v.to_string()).await;
        }
    };
    let failed = |e: anyhow::Error| json!({"t": "error", "text": e.to_string()});
    match req {
        In::Chat { pane, sub } => {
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
            if let Some(v) = view.take() {
                v.task.abort();
            }
            *view = Some(View {
                task: tokio::spawn(views::terminal(app.clone(), pane, out.clone())),
                requests: None,
            });
        }
        In::Unview => {
            if let Some(v) = view.take() {
                v.task.abort();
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
                })
            });
            push_reply(app, &reply, &endpoint, r).await;
        }
        In::PushPrefs { endpoint, prefs } => {
            let r = with_push(app).and_then(|p| p.set_prefs(&endpoint, prefs));
            push_reply(app, &reply, &endpoint, r).await;
        }
        In::PushSession {
            endpoint,
            session,
            prefs,
        } => {
            let r = with_push(app).and_then(|p| p.set_session_prefs(&endpoint, &session, prefs));
            push_reply(app, &reply, &endpoint, r).await;
        }
        In::PushUnsubscribe { endpoint } => {
            let r = with_push(app).and_then(|p| p.unsubscribe(&endpoint));
            push_reply(app, &reply, &endpoint, r).await;
        }
        In::PushGet { endpoint } => push_reply(app, &reply, &endpoint, Ok(())).await,
        // Handled by the connection itself.
        In::Visible { .. } | In::Devices | In::AuthLock => {}
        In::Look { pane, paths } => {
            let (cwd, home) = folders(app, Some(&pane));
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
        In::Complete { pane, text } => {
            if app.pane(&pane).is_none() {
                return;
            }
            let (cwd, home) = folders(app, Some(&pane));
            let typed = text.clone();
            let items = tokio::task::spawn_blocking(move || {
                crate::complete::complete(&cwd, home.as_deref(), &typed)
            })
            .await
            .unwrap_or_default();
            reply(json!({"t": "completions", "pane": pane, "text": text, "items": items})).await;
        }
        In::AuthKeys => reply(auth_state(app, peer)).await,
        In::AuthRemove { id } => {
            if let Err(e) = app.auth.remove(&id) {
                reply(failed(e)).await;
            }
            reply(auth_state(app, peer)).await;
        }
        In::AuthRule { rule } => {
            if let Err(e) = app.auth.set_rule(rule) {
                reply(failed(e)).await;
            }
            reply(auth_state(app, peer)).await;
        }
        In::AuthCode => match app.auth.new_code() {
            Ok(code) => reply(json!({"t": "auth_code", "code": code})).await,
            Err(e) => reply(failed(e)).await,
        },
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
        In::Prompt {
            pane,
            client,
            seq,
            text,
        } => {
            let r = actions::prompt(app, &pane, &client, seq, &text).await;
            reply(json!({
                "t": "ack",
                "client": client,
                "seq": seq,
                "ok": r.is_ok(),
                "error": r.err().map(|e| e.to_string()),
            }))
            .await;
        }
        In::QueueAdd { pane, text } => {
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
        In::Answer { pane, n, sig } => {
            if let Err(e) = actions::answer(app, &pane, n, &sig).await {
                reply(failed(e)).await;
            }
        }
        In::Create {
            agent,
            dir,
            name,
            labels,
            prompt,
        } => {
            let start = actions::Start {
                agent: &agent,
                dir: &dir,
                name: &name,
                labels: &labels,
                prompt: &prompt,
            };
            match actions::create(app, &start).await {
                Ok(pane) => reply(json!({"t": "created", "pane": pane, "agent": agent})).await,
                Err(e) => reply(failed(e)).await,
            }
        }
        In::Pin { pane, on } => {
            if let Err(e) = actions::pin(app, &pane, on) {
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
        In::Rename { pane, name } => {
            if let Err(e) = actions::rename(app, &pane, &name).await {
                reply(failed(e)).await;
            }
        }
        In::Labels { pane, labels } => {
            if let Err(e) = actions::set_labels(app, &pane, &labels) {
                reply(failed(e)).await;
            }
        }
        In::LabelCreate { name } => stored(app, out, app.store.create_label(&name)).await,
        In::LabelRename { from, to } => stored(app, out, app.store.rename_label(&from, &to)).await,
        In::LabelDelete { name } => stored(app, out, app.store.delete_label(&name)).await,
        In::LabelBrief { name, brief } => {
            stored(app, out, app.store.set_brief(&name, &brief)).await
        }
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
        In::Theme { theme } => stored(app, out, app.store.set_theme(&theme)).await,
        In::Suggest { on } => stored(app, out, app.store.set_suggest(on)).await,
        In::SuggestCommand { agent, command } => {
            let r = if app.plugins.iter().any(|p| p.id() == agent) {
                app.store.set_suggest_command(&agent, command.as_deref())
            } else {
                Err(anyhow::anyhow!("Unknown agent {agent}"))
            };
            stored(app, out, r).await
        }
        In::Prompts { prompts } => stored(app, out, app.store.set_prompts(&prompts)).await,
        In::Status => {
            // Measuring CPU use takes a moment; the connection keeps serving meanwhile.
            let msg = json!({
                "t": "status",
                "client": peer.ip,
                "user": peer.user,
                "listen": app.listen.to_string(),
                "version": env!("CARGO_PKG_VERSION"),
                "uptime_s": app.started.elapsed().as_secs(),
            });
            let out = out.clone();
            let state = app.store.path().to_path_buf();
            tokio::spawn(async move {
                let mut msg = msg;
                let sample = system::sample(&state).await;
                msg["system"] = json!(sample.system);
                msg["process"] = json!(sample.process);
                let _ = out.send(msg.to_string()).await;
            });
        }
        In::Aside {
            pane,
            at,
            prompt,
            reply: answer,
            question,
        } => match actions::aside(app, &pane, at, &prompt, &answer, &question).await {
            Ok(pane) => reply(json!({"t": "created", "pane": pane, "agent": "aside"})).await,
            Err(e) => reply(failed(e)).await,
        },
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
    let (prefs, sessions) = state.map_or((None, None), |s| (Some(s.prefs), Some(s.sessions)));
    reply(json!({"t": "push_state", "endpoint": endpoint, "prefs": prefs, "sessions": sessions}))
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

#[cfg(test)]
mod tests {
    use super::{HeaderMap, accepts, funnel_refusal, host_of};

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
    fn the_internet_is_refused_unless_allowed_and_never_sets_up_passkeys() {
        let tailnet = HeaderMap::new();
        let mut funnel = HeaderMap::new();
        funnel.insert("Tailscale-Funnel-Request", "?1".parse().unwrap());
        assert_eq!(funnel_refusal(false, &tailnet, "/ws"), None);
        assert_eq!(
            funnel_refusal(false, &tailnet, "/auth/register/start"),
            None
        );
        assert!(funnel_refusal(false, &funnel, "/").is_some());
        assert!(funnel_refusal(false, &funnel, "/auth/login/start").is_some());
        assert_eq!(funnel_refusal(true, &funnel, "/ws"), None);
        assert_eq!(funnel_refusal(true, &funnel, "/auth/login/finish"), None);
        assert!(funnel_refusal(true, &funnel, "/auth/register/start").is_some());
        assert!(funnel_refusal(true, &funnel, "/auth/register/finish").is_some());
    }

    #[test]
    fn host_of_strips_scheme_port_and_path() {
        assert_eq!(host_of("localhost:7820"), "localhost");
        assert_eq!(host_of("https://box.tail1.ts.net:8443"), "box.tail1.ts.net");
        assert_eq!(host_of("http://[::1]:7820/x"), "::1");
        assert_eq!(host_of("example.com"), "example.com");
    }
}
