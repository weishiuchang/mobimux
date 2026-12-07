//! A web page as a picture, rendered when it is opened: a loopback static server for the page's
//! folder, headless Chrome or Chromium, and the PNG read into memory and deleted at once. Nothing
//! is kept. The page's scripts run in that browser, never in mobimux's page, and its requests come
//! from this machine, not the phone.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::extract::{Path as AxPath, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;

/// How long one rendering may take.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The largest picture accepted from Chrome.
const MAX_PNG: u64 = 32 * 1024 * 1024;
/// The largest file the loopback server gives the page.
const MAX_FILE: u64 = 64 * 1024 * 1024;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Renders one page at a time: Chrome is heavy, and a phone asks for one picture at a time.
#[derive(Default)]
pub struct Renderer {
    busy: Mutex<()>,
}

impl Renderer {
    /// A PNG of `page`, at `width` × `height` CSS pixels, with its folder served as the site's
    /// root. The picture is read into memory and its temporary folder removed before this
    /// returns.
    pub async fn render(&self, page: &Path, width: u32, height: u32) -> Result<Vec<u8>> {
        let _busy = self.busy.lock().await;
        let page = page.canonicalize().context("the page is gone")?;
        let root = page.parent().context("the page has no folder")?;
        let entry = page
            .file_name()
            .context("the page has no name")?
            .to_string_lossy()
            .into_owned();
        let dir = TempDir::create()?;
        let server = Server::start(root).await?;
        let url = format!("http://127.0.0.1:{}/{}", server.port, encode_path(&entry));
        let png = dir.path().join("page.png");
        let chrome = find_chrome()
            .context("Chrome or Chromium was not found; install it or set MOBIMUX_CHROME")?;
        let mut cmd = tokio::process::Command::new(chrome);
        cmd.arg("--headless=new")
            .arg("--disable-gpu")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-extensions")
            .arg("--disable-background-networking")
            .arg("--disable-component-update")
            .arg("--hide-scrollbars")
            .arg("--mute-audio")
            .arg("--force-device-scale-factor=1")
            .arg(format!("--window-size={width},{height}"))
            .arg("--virtual-time-budget=5000")
            .arg(format!(
                "--user-data-dir={}",
                dir.path().join("profile").display()
            ))
            .arg(format!("--screenshot={}", png.display()))
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env("TMPDIR", dir.path().join("tmp"))
            .kill_on_drop(true);
        let child = cmd.spawn().context("starting Chrome")?;
        let out = match tokio::time::timeout(TIMEOUT, child.wait_with_output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => return Err(e).context("waiting for Chrome"),
            Err(_) => bail!("Chrome took longer than {} s", TIMEOUT.as_secs()),
        };
        drop(server);
        if !out.status.success() {
            let why: String = String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(500)
                .collect();
            bail!("Chrome could not render the page: {why}");
        }
        let size = tokio::fs::metadata(&png)
            .await
            .context("Chrome wrote no picture")?
            .len();
        if size > MAX_PNG {
            bail!("the picture is too large ({size} bytes)");
        }
        tokio::fs::read(&png).await.context("reading the picture")
    }
}

/// A temporary folder, removed when dropped, even on an error.
struct TempDir(PathBuf);

impl TempDir {
    fn create() -> Result<Self> {
        let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("mobimux-render-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        crate::store::private_dir(&path)?;
        std::fs::create_dir_all(path.join("profile"))?;
        std::fs::create_dir_all(path.join("tmp"))?;
        Ok(TempDir(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Chrome or Chromium: $MOBIMUX_CHROME, the usual macOS application, or a program on PATH.
fn find_chrome() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("MOBIMUX_CHROME") {
        return Some(PathBuf::from(path));
    }
    #[cfg(target_os = "macos")]
    {
        let mut apps = vec![PathBuf::from("/Applications/Google Chrome.app")];
        if let Some(home) = std::env::var_os("HOME") {
            apps.push(PathBuf::from(home).join("Applications/Google Chrome.app"));
        }
        for app in apps {
            let chrome = app.join("Contents/MacOS/Google Chrome");
            if chrome.is_file() {
                return Some(chrome);
            }
        }
        let chromium = PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium");
        if chromium.is_file() {
            return Some(chromium);
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ] {
            let chrome = dir.join(name);
            if chrome.is_file() {
                return Some(chrome);
            }
        }
    }
    None
}

/// The loopback server for one rendering; stopped and dropped when the rendering ends.
struct Server {
    port: u16,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl Server {
    async fn start(root: &Path) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("binding the loopback server")?;
        let port = listener.local_addr()?.port();
        let root = Arc::new(root.to_path_buf());
        let app = Router::new()
            .route("/", get(index))
            .route("/{*path}", get(file))
            .with_state(root);
        let (shutdown, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Server {
            port,
            shutdown: Some(shutdown),
            task: Some(task),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn index(State(root): State<Arc<PathBuf>>) -> Response {
    serve(&root, "").await
}

async fn file(State(root): State<Arc<PathBuf>>, AxPath(path): AxPath<String>) -> Response {
    serve(&root, &path).await
}

/// The file at `path` inside `root`, or a folder's index. A folder without its trailing slash is
/// redirected to it, so its relative links resolve inside it.
async fn serve(root: &Path, path: &str) -> Response {
    let dir_path = path.is_empty() || path.ends_with('/');
    let path = path.trim_matches('/');
    if path.split('/').any(|part| part == "." || part == "..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut wanted = root.to_path_buf();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        wanted.push(part);
    }
    let Ok(found) = wanted.canonicalize() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !found.starts_with(root) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if found.is_dir() {
        if !dir_path {
            return Redirect::permanent(&format!("/{}/", encode_path(path))).into_response();
        }
        let index = found.join("index.html");
        let Ok(index) = index.canonicalize() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !index.starts_with(root) || !index.is_file() {
            return StatusCode::NOT_FOUND.into_response();
        }
        return bytes(index).await;
    }
    if !found.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    bytes(found).await
}

async fn bytes(path: PathBuf) -> Response {
    let Some(found) = crate::files::look(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if found.size > MAX_FILE {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut res = bytes.into_response();
            let headers = res.headers_mut();
            if let Ok(value) = found.mime.parse() {
                headers.insert(header::CONTENT_TYPE, value);
            }
            headers.insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                header::HeaderValue::from_static("*"),
            );
            res
        }
        Err(e) => (StatusCode::FORBIDDEN, e.to_string()).into_response(),
    }
}

/// A path as URL path segments, `/` kept between them.
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|part| {
            part.bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mobimux-render-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn paths_are_url_segments() {
        assert_eq!(encode_path("a b/c#d"), "a%20b/c%23d");
    }

    #[tokio::test]
    async fn serves_only_files_inside_the_folder() {
        let dir = scratch("serve");
        let root = dir.join("site");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::create_dir_all(root.join("guide")).unwrap();
        std::fs::write(root.join("index.html"), "home").unwrap();
        std::fs::write(root.join("assets/app.js"), "js").unwrap();
        std::fs::write(root.join("guide/index.html"), "guide").unwrap();
        std::fs::write(dir.join("secret"), "secret").unwrap();
        let root = root.canonicalize().unwrap();

        let res = serve(&root, "").await;
        assert_eq!(res.status(), StatusCode::OK);
        let res = serve(&root, "assets/app.js").await;
        assert_eq!(res.status(), StatusCode::OK);
        let res = serve(&root, "guide").await;
        assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(res.headers()[header::LOCATION], "/guide/");
        let res = serve(&root, "guide/").await;
        assert_eq!(res.status(), StatusCode::OK);
        let res = serve(&root, "../secret").await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("secret"), root.join("link")).unwrap();
            let res = serve(&root, "link").await;
            assert_eq!(res.status(), StatusCode::NOT_FOUND);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    #[ignore = "needs Chrome or Chromium"]
    async fn renders_a_page_and_leaves_no_picture_behind() {
        if find_chrome().is_none() {
            return;
        }
        let dir = scratch("chrome");
        let page = dir.join("index.html");
        std::fs::write(&page, "<h1>rendered</h1>").unwrap();
        let before: Vec<PathBuf> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("mobimux-render-"))
            })
            .collect();
        let png = Renderer::default().render(&page, 320, 480).await.unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "{} bytes", png.len());
        let after: Vec<PathBuf> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("mobimux-render-"))
            })
            .collect();
        assert_eq!(before, after, "temporary render folders are left");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
