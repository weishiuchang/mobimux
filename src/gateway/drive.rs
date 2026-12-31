//! Google Drive as a native connection: tools mobimux implements itself on the Drive API (v3),
//! because Google's own Drive MCP server cannot restore a file, take back or lower someone's
//! access, or move large files straight to and from this machine's disk. Every tool works on
//! the owner's whole Drive, shared drives included, with the `drive` scope.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::oauth::read_limited;

const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3";
/// The metadata every tool gives for a file.
const FIELDS: &str = "id,name,mimeType,size,createdTime,modifiedTime,parents,webViewLink,\
                      owners(emailAddress),trashed,starred,description,shared";
/// The most of a file downloaded or uploaded.
const FILE_MAX: usize = 100 * 1024 * 1024;
/// What `read` gives back unless asked for another amount, and the most it gives, in characters
/// (well under what one MCP message may hold).
const READ_CHARS: usize = 100_000;
const READ_CHARS_MAX: usize = 1_000_000;
/// The most bytes a character of UTF-8 takes.
const UTF8_MAX: usize = 4;

fn tool(
    name: &str,
    title: &str,
    description: &str,
    read_only: bool,
    destructive: bool,
    schema: Value,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": schema,
        "annotations": {
            "title": title,
            "readOnlyHint": read_only,
            "destructiveHint": destructive,
            "openWorldHint": true,
        },
    })
}

fn id_only(description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {"file_id": {"type": "string", "description": description}},
        "required": ["file_id"],
    })
}

/// The tools, as MCP lists them.
pub fn tools() -> &'static [Value] {
    static TOOLS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(make_tools);
    &TOOLS
}

fn make_tools() -> Vec<Value> {
    vec![
        tool(
            "search",
            "Search Drive",
            "Find files and folders in the owner's Google Drive, shared drives included. `query` uses Drive's search syntax, for example `name contains 'budget' and trashed = false` or `'FOLDER_ID' in parents`; leave it out for the most recently changed files.",
            true,
            false,
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Drive search query (https://developers.google.com/workspace/drive/api/guides/search-files)."},
                    "page_size": {"type": "integer", "minimum": 1, "maximum": 100, "description": "At most this many (default 25)."},
                    "page_token": {"type": "string", "description": "The next_page_token of an earlier search."},
                    "order_by": {"type": "string", "description": "For example `modifiedTime desc` (the default) or `name`."},
                },
            }),
        ),
        tool(
            "get",
            "Get file details",
            "A file's or folder's details: name, type, size, folders, owners, link.",
            true,
            false,
            id_only("The file's id."),
        ),
        tool(
            "read",
            "Read a file",
            "A file's content as text. Google Docs and Slides come as plain text, Sheets as CSV (the first sheet); other text files as they are. For PDFs, images and other binary files, use `download`.",
            true,
            false,
            json!({
                "type": "object",
                "properties": {
                    "file_id": {"type": "string"},
                    "max_chars": {"type": "integer", "minimum": 1, "maximum": READ_CHARS_MAX, "description": "At most this many characters (default 100000)."},
                },
                "required": ["file_id"],
            }),
        ),
        tool(
            "download",
            "Download a file",
            "Saves a file from Drive to `path` on this machine: an absolute path that must not exist yet, outside hidden folders, readable only by the owner. Google Docs, Sheets and Slides are exported as `export_type` (a MIME type such as application/pdf or application/vnd.openxmlformats-officedocument.wordprocessingml.document).",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "file_id": {"type": "string"},
                    "path": {"type": "string", "description": "Absolute path to write; its folder must exist."},
                    "export_type": {"type": "string"},
                },
                "required": ["file_id", "path"],
            }),
        ),
        tool(
            "create",
            "Create a file or folder",
            "Makes a file in Drive from `content` (text) or `from_path` (a file on this machine), or a folder with `kind: folder`. With `kind` document, spreadsheet or presentation, the content is converted to that Google type.",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "parent_id": {"type": "string", "description": "The folder to put it in (default: My Drive)."},
                    "content": {"type": "string"},
                    "from_path": {"type": "string", "description": "Absolute path of a file on this machine to upload, outside hidden folders."},
                    "mime_type": {"type": "string", "description": "The content's type (default text/plain, or guessed from from_path)."},
                    "kind": {"type": "string", "enum": ["file", "folder", "document", "spreadsheet", "presentation"]},
                    "description": {"type": "string"},
                },
                "required": ["name"],
            }),
        ),
        tool(
            "update",
            "Change a file",
            "Changes a file: its content (`content` or `from_path`), name, description or star, and moves it between folders with `add_parents` and `remove_parents`.",
            false,
            true,
            json!({
                "type": "object",
                "properties": {
                    "file_id": {"type": "string"},
                    "name": {"type": "string"},
                    "description": {"type": "string"},
                    "starred": {"type": "boolean"},
                    "content": {"type": "string"},
                    "from_path": {"type": "string"},
                    "mime_type": {"type": "string"},
                    "add_parents": {"type": "array", "items": {"type": "string"}},
                    "remove_parents": {"type": "array", "items": {"type": "string"}},
                },
                "required": ["file_id"],
            }),
        ),
        tool(
            "copy",
            "Copy a file",
            "Copies a file, optionally with a new name or into another folder.",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "file_id": {"type": "string"},
                    "name": {"type": "string"},
                    "parent_id": {"type": "string"},
                },
                "required": ["file_id"],
            }),
        ),
        tool(
            "trash",
            "Move to trash",
            "Moves a file or folder to Drive's trash, where it stays 30 days.",
            false,
            true,
            id_only("The file's id."),
        ),
        tool(
            "untrash",
            "Restore from trash",
            "Takes a file or folder out of the trash.",
            false,
            false,
            id_only("The file's id."),
        ),
        tool(
            "revisions",
            "List revisions",
            "A file's revisions: when, by whom, and their ids.",
            true,
            false,
            id_only("The file's id."),
        ),
        tool(
            "permissions",
            "List sharing",
            "Who a file is shared with, and how.",
            true,
            false,
            id_only("The file's id."),
        ),
        tool(
            "share",
            "Share a file",
            "Shares a file with a person (`email`), or with anyone who has the link (`anyone: true`). Google may email the person.",
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "file_id": {"type": "string"},
                    "email": {"type": "string"},
                    "anyone": {"type": "boolean"},
                    "role": {"type": "string", "enum": ["reader", "commenter", "writer"]},
                    "notify": {"type": "boolean", "description": "Email the person (default true)."},
                    "message": {"type": "string", "description": "Text for that email."},
                },
                "required": ["file_id", "role"],
            }),
        ),
        tool(
            "unshare",
            "Stop sharing",
            "Removes one permission from a file (its id from `permissions`).",
            false,
            true,
            json!({
                "type": "object",
                "properties": {
                    "file_id": {"type": "string"},
                    "permission_id": {"type": "string"},
                },
                "required": ["file_id", "permission_id"],
            }),
        ),
    ]
}

/// The tools that send something under the owner's name to someone else.
pub const OUTBOUND: &[&str] = &["share"];

fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

fn need<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    arg(args, key).with_context(|| format!("`{key}` is missing"))
}

/// A Drive file id: letters, digits, `-` and `_` only, so it is safe in a path.
fn file_id(args: &Value) -> Result<&str> {
    let id = need(args, "file_id")?;
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("`file_id` is not a Drive id");
    }
    Ok(id)
}

fn text(t: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": t.into()}]})
}

fn answer(v: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}],
        "structuredContent": v,
    })
}

struct Drive<'a> {
    http: &'a reqwest::Client,
    token: &'a str,
}

impl Drive<'_> {
    async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let resp = req
            .bearer_auth(self.token)
            .send()
            .await
            .context("reaching Google Drive")?;
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(super::remote::Unauthorized(None).into());
        }
        if !status.is_success() {
            let body = read_limited(resp, 64 * 1024).await.unwrap_or_default();
            let why = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.pointer("/error/message")
                        .and_then(|m| m.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| status.to_string());
            bail!("Google Drive refused: {why}");
        }
        Ok(resp)
    }

    async fn json(&self, req: reqwest::RequestBuilder) -> Result<Value> {
        let resp = self.send(req).await?;
        let body = read_limited(resp, 8 * 1024 * 1024).await?;
        if body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&body).context("Google Drive's answer is not JSON")
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.get(format!("{API}{path}"))
    }

    async fn metadata(&self, id: &str) -> Result<Value> {
        self.json(
            self.get(&format!("/files/{id}"))
                .query(&[("fields", FIELDS), ("supportsAllDrives", "true")]),
        )
        .await
    }

    /// A file's content: exported as `export` for Google's own types, else downloaded.
    fn content(&self, id: &str, export: Option<&str>) -> reqwest::RequestBuilder {
        match export {
            Some(mime) => self
                .get(&format!("/files/{id}/export"))
                .query(&[("mimeType", mime)]),
            None => self
                .get(&format!("/files/{id}"))
                .query(&[("alt", "media"), ("supportsAllDrives", "true")]),
        }
    }

    /// The first `max` bytes of a file's content, and whether there was more. A download asks
    /// only for those (an export cannot be asked for part of it, so it stops reading there).
    async fn head(&self, id: &str, export: Option<&str>, max: usize) -> Result<(Vec<u8>, bool)> {
        let mut req = self.content(id, export);
        if export.is_none() {
            req = req.header("Range", format!("bytes=0-{}", max.saturating_sub(1)));
        }
        let mut resp = self.send(req).await?;
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await.context("reading from Google Drive")? {
            let room = max - out.len();
            if chunk.len() > room {
                out.extend_from_slice(&chunk[..room]);
                return Ok((out, true));
            }
            out.extend_from_slice(&chunk);
        }
        Ok((out, false))
    }

    /// Streams a file's content into `f`, at most [`FILE_MAX`] bytes; gives how many it wrote.
    async fn save(&self, id: &str, export: Option<&str>, f: &mut tokio::fs::File) -> Result<usize> {
        use tokio::io::AsyncWriteExt;
        let mut resp = self.send(self.content(id, export)).await?;
        let mut n = 0;
        while let Some(chunk) = resp.chunk().await.context("reading from Google Drive")? {
            n += chunk.len();
            if n > FILE_MAX {
                bail!("the file is larger than 100 MB");
            }
            f.write_all(&chunk).await?;
        }
        f.sync_all().await?;
        Ok(n)
    }

    /// Whether a file or folder is seen by anyone but the owner: shared, or in a shared drive.
    async fn seen_by_others(&self, id: &str) -> Result<bool> {
        let v = self
            .json(
                self.get(&format!("/files/{id}"))
                    .query(&[("fields", "shared,driveId"), ("supportsAllDrives", "true")]),
            )
            .await?;
        Ok(v.get("shared").and_then(|s| s.as_bool()).unwrap_or(false)
            || v.get("driveId").and_then(|d| d.as_str()).is_some())
    }

    /// Uploads new content with metadata (a multipart upload), to a new file or an existing one.
    async fn upload(
        &self,
        id: Option<&str>,
        meta: &Value,
        content: Content,
        query: &[(&str, String)],
    ) -> Result<Value> {
        let boundary = format!("mobimux-{}", super::oauth::random_text(12)?);
        let head = format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: {}\r\n\r\n",
            content.mime
        );
        let tail = format!("\r\n--{boundary}--\r\n");
        // The file is read straight into the request's body, off the async threads.
        let data = match content.from {
            Source::Text(t) => [head.as_bytes(), t.as_bytes(), tail.as_bytes()].concat(),
            Source::File(path) => {
                tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                    use std::io::Read;
                    let mut f = std::fs::File::open(&path)
                        .with_context(|| format!("cannot read {}", path.display()))?;
                    let mut data = head.into_bytes();
                    (&mut f)
                        .take(FILE_MAX as u64 + 1)
                        .read_to_end(&mut data)
                        .with_context(|| format!("cannot read {}", path.display()))?;
                    if data.len() > FILE_MAX + 4096 {
                        bail!("{} is larger than 100 MB", path.display());
                    }
                    data.extend_from_slice(tail.as_bytes());
                    Ok(data)
                })
                .await??
            }
        };
        let url = match id {
            Some(id) => format!("{UPLOAD}/files/{id}"),
            None => format!("{UPLOAD}/files"),
        };
        let mut q: Vec<(&str, String)> = vec![
            ("uploadType", "multipart".into()),
            ("fields", FIELDS.into()),
            ("supportsAllDrives", "true".into()),
        ];
        q.extend(query.iter().cloned());
        let req = if id.is_some() {
            self.http.patch(url)
        } else {
            self.http.post(url)
        };
        self.json(
            req.query(&q)
                .header(
                    "Content-Type",
                    format!("multipart/related; boundary={boundary}"),
                )
                .body(data),
        )
        .await
    }
}

/// The type a Google file is exported as for reading.
fn read_export(mime: &str) -> Option<&'static str> {
    match mime {
        "application/vnd.google-apps.document" => Some("text/plain"),
        "application/vnd.google-apps.presentation" => Some("text/plain"),
        "application/vnd.google-apps.spreadsheet" => Some("text/csv"),
        _ => None,
    }
}

fn is_text(mime: &str) -> bool {
    mime.starts_with("text/")
        || matches!(
            mime,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-yaml"
                | "application/yaml"
                | "application/x-sh"
                | "application/sql"
                | "image/svg+xml"
        )
}

/// Refuses a path on this machine the Drive tools keep out of: anything hidden or in a hidden
/// folder (where settings, keys and a repository's own files live), and mobimux's state folder.
/// `path` has its links followed already.
fn keep_out(path: &Path, state: &Path) -> Result<()> {
    let hidden = path
        .components()
        .any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with('.')));
    if hidden {
        bail!(
            "{} is hidden or in a hidden folder, where settings and keys live: mobimux's Drive tools keep out of those. Use another folder.",
            path.display()
        );
    }
    let state = std::fs::canonicalize(state).unwrap_or_else(|_| state.to_path_buf());
    if path.starts_with(&state) {
        bail!("{} is mobimux's own folder.", path.display());
    }
    Ok(())
}

/// A file on this machine a tool uploads: an absolute path to an existing file, where
/// [`keep_out`] allows.
fn local_file(p: &str, state: &Path) -> Result<PathBuf> {
    let path = PathBuf::from(p);
    if !path.is_absolute() {
        bail!("`from_path` must be an absolute path");
    }
    let real = std::fs::canonicalize(&path).with_context(|| format!("cannot read {p}"))?;
    keep_out(&real, state)?;
    let meta = std::fs::metadata(&real).with_context(|| format!("cannot read {p}"))?;
    if !meta.is_file() {
        bail!("{p} is not a file");
    }
    if meta.len() > FILE_MAX as u64 {
        bail!("{p} is larger than 100 MB");
    }
    Ok(real)
}

/// Where `download` may write: an absolute path to a new file in an existing folder, where
/// [`keep_out`] allows.
fn new_file(p: &str, state: &Path) -> Result<PathBuf> {
    let path = PathBuf::from(p);
    if !path.is_absolute() {
        bail!("`path` must be an absolute path");
    }
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("`path` must name a file");
    };
    let folder =
        std::fs::canonicalize(folder).with_context(|| format!("no folder {}", folder.display()))?;
    let real = folder.join(name);
    keep_out(&real, state)?;
    Ok(real)
}

/// What an upload sends: text from the call, or a file on this machine.
enum Source {
    Text(String),
    File(PathBuf),
}

struct Content {
    from: Source,
    mime: String,
}

/// The content a tool gives, `content` or `from_path`, with its type.
fn content_of(args: &Value, state: &Path) -> Result<Option<Content>> {
    let mime = arg(args, "mime_type").map(str::to_string);
    if let Some(p) = arg(args, "from_path") {
        let path = local_file(p, state)?;
        let guessed = mime_guess::from_path(&path)
            .first_or_octet_stream()
            .to_string();
        return Ok(Some(Content {
            from: Source::File(path),
            mime: mime.unwrap_or(guessed),
        }));
    }
    if let Some(c) = args.get("content").and_then(|v| v.as_str()) {
        return Ok(Some(Content {
            from: Source::Text(c.to_string()),
            mime: mime.unwrap_or_else(|| "text/plain".into()),
        }));
    }
    Ok(None)
}

fn google_type(kind: &str) -> Option<&'static str> {
    match kind {
        "folder" => Some("application/vnd.google-apps.folder"),
        "document" => Some("application/vnd.google-apps.document"),
        "spreadsheet" => Some("application/vnd.google-apps.spreadsheet"),
        "presentation" => Some("application/vnd.google-apps.presentation"),
        _ => None,
    }
}

/// Makes a new file at `path`, only the owner's to read: never over an existing one, nor through
/// a link.
async fn create_new(path: &Path) -> Result<tokio::fs::File> {
    tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .await
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Whether `id` is a safe Google Drive / Docs file identifier (`[A-Za-z0-9_-]+`).
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(crate) async fn file_seen_by_others_at(
    http: &reqwest::Client,
    token: &str,
    api_base: &str,
    id: &str,
) -> Result<bool> {
    if !valid_id(id) {
        bail!("{id} is not a Drive id");
    }
    let resp = http
        .get(format!("{api_base}/files/{id}"))
        .query(&[("fields", "shared,driveId"), ("supportsAllDrives", "true")])
        .bearer_auth(token)
        .send()
        .await
        .context("reaching Google Drive")?;
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(super::remote::Unauthorized(None).into());
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    if !status.is_success() {
        let body = read_limited(resp, 64 * 1024).await.unwrap_or_default();
        let why = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| status.to_string());
        bail!("Google Drive refused: {why}");
    }
    let body = read_limited(resp, 64 * 1024).await?;
    let v: Value = serde_json::from_slice(&body).context("Google Drive's answer is not JSON")?;
    Ok(v.get("shared").and_then(|s| s.as_bool()).unwrap_or(false)
        || v.get("driveId").and_then(|d| d.as_str()).is_some())
}

/// Whether a call puts something where people other than the owner see it: into a folder they
/// share, or as new content of a file they share. Such a call is outbound, whatever its tool's
/// class. Moving files out, renaming and trashing are not.
pub async fn reaches_others(
    http: &reqwest::Client,
    token: &str,
    name: &str,
    args: &Value,
) -> Result<bool> {
    let d = Drive { http, token };
    let mut ids: Vec<&str> = Vec::new();
    match name {
        "create" | "copy" => ids.extend(arg(args, "parent_id")),
        "update" => {
            if let Some(add) = args.get("add_parents").and_then(|v| v.as_array()) {
                ids.extend(add.iter().filter_map(|v| v.as_str()));
            }
            if args.get("content").is_some() || args.get("from_path").is_some() {
                ids.push(file_id(args)?);
            }
        }
        _ => {}
    }
    for id in ids {
        if !valid_id(id) {
            bail!("{id} is not a Drive id");
        }
        if d.seen_by_others(id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Runs one tool with an access token; its result as MCP's `tools/call` gives it. `state`:
/// mobimux's state folder, which no tool reads or writes.
pub async fn call(
    http: &reqwest::Client,
    token: &str,
    name: &str,
    args: &Value,
    state: &Path,
) -> Result<Value> {
    let d = Drive { http, token };
    match name {
        "search" => {
            let size = args
                .get("page_size")
                .and_then(|v| v.as_u64())
                .unwrap_or(25)
                .clamp(1, 100)
                .to_string();
            let mut q: Vec<(&str, String)> = vec![
                ("pageSize", size),
                ("fields", format!("nextPageToken,files({FIELDS})")),
                ("supportsAllDrives", "true".into()),
                ("includeItemsFromAllDrives", "true".into()),
                (
                    "orderBy",
                    arg(args, "order_by").unwrap_or("modifiedTime desc").into(),
                ),
            ];
            q.push(("q", arg(args, "query").unwrap_or("trashed = false").into()));
            if let Some(t) = arg(args, "page_token") {
                q.push(("pageToken", t.into()));
            }
            let v = d.json(d.get("/files").query(&q)).await?;
            Ok(answer(json!({
                "files": v.get("files").cloned().unwrap_or(json!([])),
                "next_page_token": v.get("nextPageToken"),
            })))
        }
        "get" => Ok(answer(d.metadata(file_id(args)?).await?)),
        "read" => {
            let id = file_id(args)?;
            let meta = d.metadata(id).await?;
            let mime = meta.get("mimeType").and_then(|m| m.as_str()).unwrap_or("");
            let export = read_export(mime);
            if export.is_none() && !is_text(mime) {
                return Ok(text(format!(
                    "This file is {mime}, not text: save it with `download` and open it from there."
                )));
            }
            let max = args
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .map_or(READ_CHARS, |m| (m as usize).clamp(1, READ_CHARS_MAX));
            // At most `max` characters are in the first `max * 4` bytes.
            let (bytes, more) = d.head(id, export, max * UTF8_MAX).await?;
            let all = String::from_utf8_lossy(&bytes);
            let mut chars = all.chars();
            let mut body: String = chars.by_ref().take(max).collect();
            if more || chars.next().is_some() {
                body.push_str(&format!("\n\n[cut at {max} characters: there is more]"));
            }
            Ok(text(body))
        }
        "download" => {
            let id = file_id(args)?;
            let path = new_file(need(args, "path")?, state)?;
            let meta = d.metadata(id).await?;
            let mime = meta.get("mimeType").and_then(|m| m.as_str()).unwrap_or("");
            let export = if mime.starts_with("application/vnd.google-apps.") {
                Some(arg(args, "export_type").unwrap_or("application/pdf"))
            } else {
                None
            };
            let mut f = create_new(&path).await?;
            match d.save(id, export, &mut f).await {
                Ok(n) => Ok(text(format!("Saved {n} bytes to {}", path.display()))),
                Err(e) => {
                    drop(f);
                    let _ = tokio::fs::remove_file(&path).await;
                    Err(e)
                }
            }
        }
        "create" => {
            let name = need(args, "name")?;
            let kind = arg(args, "kind").unwrap_or("file");
            let mut meta = json!({"name": name});
            if let Some(p) = arg(args, "parent_id") {
                meta["parents"] = json!([p]);
            }
            if let Some(desc) = arg(args, "description") {
                meta["description"] = json!(desc);
            }
            if let Some(g) = google_type(kind) {
                meta["mimeType"] = json!(g);
            }
            let content = content_of(args, state)?;
            let v = match content {
                Some(content) if kind != "folder" => d.upload(None, &meta, content, &[]).await?,
                _ => {
                    d.json(
                        d.http
                            .post(format!("{API}/files"))
                            .query(&[("fields", FIELDS), ("supportsAllDrives", "true")])
                            .header("Content-Type", "application/json")
                            .body(meta.to_string()),
                    )
                    .await?
                }
            };
            Ok(answer(v))
        }
        "update" => {
            let id = file_id(args)?;
            let mut meta = json!({});
            for key in ["name", "description"] {
                if let Some(v) = arg(args, key) {
                    meta[key] = json!(v);
                }
            }
            if let Some(s) = args.get("starred").and_then(|v| v.as_bool()) {
                meta["starred"] = json!(s);
            }
            let list = |key: &str| -> String {
                args.get(key)
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default()
            };
            let mut q: Vec<(&str, String)> = Vec::new();
            let (add, remove) = (list("add_parents"), list("remove_parents"));
            if !add.is_empty() {
                q.push(("addParents", add));
            }
            if !remove.is_empty() {
                q.push(("removeParents", remove));
            }
            let v = match content_of(args, state)? {
                Some(content) => d.upload(Some(id), &meta, content, &q).await?,
                None => {
                    q.push(("fields", FIELDS.into()));
                    q.push(("supportsAllDrives", "true".into()));
                    d.json(
                        d.http
                            .patch(format!("{API}/files/{id}"))
                            .query(&q)
                            .header("Content-Type", "application/json")
                            .body(meta.to_string()),
                    )
                    .await?
                }
            };
            Ok(answer(v))
        }
        "copy" => {
            let id = file_id(args)?;
            let mut meta = json!({});
            if let Some(n) = arg(args, "name") {
                meta["name"] = json!(n);
            }
            if let Some(p) = arg(args, "parent_id") {
                meta["parents"] = json!([p]);
            }
            let v = d
                .json(
                    d.http
                        .post(format!("{API}/files/{id}/copy"))
                        .query(&[("fields", FIELDS), ("supportsAllDrives", "true")])
                        .header("Content-Type", "application/json")
                        .body(meta.to_string()),
                )
                .await?;
            Ok(answer(v))
        }
        "trash" | "untrash" => {
            let id = file_id(args)?;
            let v = d
                .json(
                    d.http
                        .patch(format!("{API}/files/{id}"))
                        .query(&[("fields", FIELDS), ("supportsAllDrives", "true")])
                        .header("Content-Type", "application/json")
                        .body(json!({"trashed": name == "trash"}).to_string()),
                )
                .await?;
            Ok(answer(v))
        }
        "revisions" => {
            let id = file_id(args)?;
            let v = d
                .json(d.get(&format!("/files/{id}/revisions")).query(&[(
                    "fields",
                    "revisions(id,modifiedTime,lastModifyingUser(displayName,emailAddress),size,keepForever)",
                )]))
                .await?;
            Ok(answer(v))
        }
        "permissions" => {
            let id = file_id(args)?;
            let v = d
                .json(d.get(&format!("/files/{id}/permissions")).query(&[
                    (
                        "fields",
                        "permissions(id,type,role,emailAddress,domain,displayName)",
                    ),
                    ("supportsAllDrives", "true"),
                ]))
                .await?;
            Ok(answer(v))
        }
        "share" => {
            let id = file_id(args)?;
            let role = need(args, "role")?;
            if !matches!(role, "reader" | "commenter" | "writer") {
                bail!("`role` must be reader, commenter or writer");
            }
            let anyone = args
                .get("anyone")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let body = if anyone {
                json!({"type": "anyone", "role": role})
            } else {
                json!({"type": "user", "role": role, "emailAddress": need(args, "email")?})
            };
            let notify = args.get("notify").and_then(|v| v.as_bool()).unwrap_or(true);
            let mut q: Vec<(&str, String)> = vec![
                ("supportsAllDrives", "true".into()),
                ("fields", "id,type,role,emailAddress".into()),
            ];
            if !anyone {
                q.push(("sendNotificationEmail", notify.to_string()));
                if let Some(m) = arg(args, "message").filter(|_| notify) {
                    q.push(("emailMessage", m.into()));
                }
            }
            let v = d
                .json(
                    d.http
                        .post(format!("{API}/files/{id}/permissions"))
                        .query(&q)
                        .header("Content-Type", "application/json")
                        .body(body.to_string()),
                )
                .await?;
            Ok(answer(v))
        }
        "unshare" => {
            let id = file_id(args)?;
            let perm = need(args, "permission_id")?;
            if !perm
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                bail!("`permission_id` is not a Drive id");
            }
            d.json(
                d.http
                    .delete(format!("{API}/files/{id}/permissions/{perm}"))
                    .query(&[("supportsAllDrives", "true")]),
            )
            .await?;
            Ok(text("Removed."))
        }
        other => bail!("Drive has no tool named {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_described() {
        let tools = tools();
        assert!(tools.len() >= 12);
        for t in tools {
            assert!(t["name"].as_str().is_some_and(|n| !n.contains('_')));
            assert!(t["inputSchema"]["type"] == "object");
            assert!(t["annotations"]["readOnlyHint"].is_boolean());
        }
        for o in OUTBOUND {
            assert!(tools.iter().any(|t| t["name"] == *o));
        }
    }

    #[test]
    fn ids_and_paths_are_checked() {
        assert!(file_id(&json!({"file_id": "1AbC-d_9"})).is_ok());
        assert!(file_id(&json!({"file_id": "../etc"})).is_err());
        let d = std::env::temp_dir().join(format!("mobimux-test-drive-{}", std::process::id()));
        let state = d.join("state");
        std::fs::create_dir_all(state.join("x")).unwrap();
        std::fs::create_dir_all(d.join(".keys")).unwrap();
        assert!(local_file("relative.txt", &state).is_err());
        assert!(new_file("relative.txt", &state).is_err());
        std::fs::write(d.join("a.txt"), "one").unwrap();
        std::fs::write(d.join(".keys/id"), "key").unwrap();
        std::fs::write(state.join("x/secret"), "s").unwrap();
        assert!(local_file(d.join("a.txt").to_str().unwrap(), &state).is_ok());
        // Hidden files and folders, and mobimux's own, are out of reach, links followed.
        for p in [d.join(".keys/id"), state.join("x/secret")] {
            assert!(local_file(p.to_str().unwrap(), &state).is_err(), "{p:?}");
        }
        std::os::unix::fs::symlink(d.join(".keys/id"), d.join("plain")).unwrap();
        assert!(local_file(d.join("plain").to_str().unwrap(), &state).is_err());
        assert!(new_file(d.join(".keys/new").to_str().unwrap(), &state).is_err());
        assert!(new_file(d.join(".new").to_str().unwrap(), &state).is_err());
        assert!(new_file(state.join("new").to_str().unwrap(), &state).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn downloads_make_only_new_private_files() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("mobimux-test-drive-new-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.txt");
        drop(create_new(&f).await.unwrap());
        let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(create_new(&f).await.is_err(), "never overwrites");
        std::os::unix::fs::symlink(d.join("elsewhere"), d.join("link")).unwrap();
        assert!(
            create_new(&d.join("link")).await.is_err(),
            "never through a link"
        );
        assert!(!d.join("elsewhere").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn google_files_are_read_as_text() {
        assert_eq!(
            read_export("application/vnd.google-apps.spreadsheet"),
            Some("text/csv")
        );
        assert!(is_text("text/markdown"));
        assert!(!is_text("application/pdf"));
    }
}
