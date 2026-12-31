//! Google Drive: Google's own MCP server, with two tools of mobimux's in place of its download
//! tool. They move a file between Drive and this machine's disk, so its content never passes
//! through the agent.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

/// Google's tool behind `download`, which gives the content in its answer.
const FETCH: &str = "download_file_content";
/// The most of a file uploaded: its Base64, a third larger, goes in one message, and Google refuses
/// one of about 10 MB (413).
const FILE_MAX: usize = 7_000_000;

/// The tools that reach other people: they share, or write to someone.
pub const OUTBOUND: &[&str] = &[
    "share_file",
    "request_access",
    "add_comment_reply",
    "resolve_comment_thread",
];

/// The tools the agents see, from those Google's server lists.
pub fn tools(mut listed: Vec<Value>) -> Vec<Value> {
    let own = own_tools();
    listed.retain(|t| t["name"] != FETCH && own.iter().all(|o| o["name"] != t["name"]));
    listed.extend(own);
    listed
}

fn own_tools() -> [Value; 2] {
    let hints = |title: &str, destructive: bool| {
        json!({
            "title": title,
            "readOnlyHint": false,
            "destructiveHint": destructive,
            "openWorldHint": true,
        })
    };
    [
        json!({
            "name": "download",
            "title": "Download a file",
            "description": "Saves a file from Drive to `path` on this machine: an absolute path that must not exist yet, outside hidden folders, readable only by the owner. Google Docs, Sheets and Slides are exported as `exportMimeType` (such as application/pdf), else as plain text.",
            "annotations": hints("Download a file", false),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "fileId": {"type": "string"},
                    "path": {"type": "string", "description": "Absolute path to write; its folder must exist."},
                    "exportMimeType": {"type": "string"},
                    "revisionId": {"type": "string", "description": "An older revision, from `list_file_revisions`."},
                },
                "required": ["fileId", "path"],
            },
        }),
        json!({
            "name": "upload",
            "title": "Upload a file",
            "description": "Puts a file from this machine in Drive (at most 7 MB): as a new file, or with `fileId` as that file's new content. For text you have at hand, use `create_file` or `upload_file_revision`.",
            "annotations": hints("Upload a file", true),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Absolute path of the file, outside hidden folders."},
                    "fileId": {"type": "string", "description": "The file whose content it replaces. Leave out for a new file."},
                    "title": {"type": "string", "description": "A new file's name (default: the name it has here)."},
                    "parentId": {"type": "string", "description": "The folder for a new file (default: My Drive)."},
                    "contentMimeType": {"type": "string", "description": "Its type (default: guessed from its name)."},
                    "convert": {"type": "boolean", "description": "Make a new file a Google Doc, Sheet or Slides (default false)."},
                },
                "required": ["path"],
            },
        }),
    ]
}

fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

fn need<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    arg(args, key).with_context(|| format!("`{key}` is missing"))
}

/// Whether a call's arguments alone say it opens something to others: a folder that takes its
/// parent's sharing again.
pub fn args_reach_others(tool: &str, args: &Value) -> bool {
    tool == "update_file" && args["inheritedPermissionsDisabled"] == false
}

/// The file or folder whose sharing decides whether a call puts something where people other than
/// the owner see it: the folder it goes into, or the file whose content changes. Moving files
/// out, renaming and trashing do not.
pub fn lands_in<'a>(tool: &str, args: &'a Value) -> Option<&'a str> {
    match tool {
        "create_file" | "update_file" => arg(args, "parentId"),
        // A copy with no folder named lands beside the file, and a new version in it.
        "copy_file" => arg(args, "parentId").or_else(|| arg(args, "fileId")),
        "upload_file_revision" => arg(args, "fileId"),
        "upload" => arg(args, "fileId").or_else(|| arg(args, "parentId")),
        _ => None,
    }
}

/// Whether a file's permissions, as `get_file_permissions` gives them, are its owner's alone. Only
/// a clear answer counts.
pub fn only_owner(answer: &Value) -> bool {
    let list = structured(answer).and_then(|v| v.get("permissions").cloned());
    list.as_ref()
        .and_then(|l| l.as_array())
        .is_some_and(|l| !l.is_empty() && l.iter().all(|p| p["role"] == "owner"))
}

/// A tool's answer as data: its structured content, or the JSON in its text.
fn structured(answer: &Value) -> Option<Value> {
    if answer["isError"] == true {
        return None;
    }
    if let Some(v) = answer.get("structuredContent").filter(|v| v.is_object()) {
        return Some(v.clone());
    }
    answer["content"]
        .as_array()?
        .iter()
        .filter_map(|c| c["text"].as_str())
        .find_map(|t| serde_json::from_str(t).ok())
}

/// What one of mobimux's own tools asks of Google's server.
pub struct Request {
    pub tool: &'static str,
    pub args: Value,
    /// Where the answer's content goes.
    save: Option<PathBuf>,
}

/// The request behind one of mobimux's own tools; None for Google's. `state`: mobimux's state
/// folder, which no tool reads or writes.
pub async fn request(tool: &str, args: &Value, state: &Path) -> Result<Option<Request>> {
    match tool {
        "download" => {
            let mut ask = json!({"fileId": need(args, "fileId")?});
            for key in ["exportMimeType", "revisionId"] {
                if let Some(v) = arg(args, key) {
                    ask[key] = json!(v);
                }
            }
            Ok(Some(Request {
                tool: FETCH,
                args: ask,
                save: Some(new_file(need(args, "path")?, state)?),
            }))
        }
        "upload" => {
            let path = local_file(need(args, "path")?, state)?;
            let mime = arg(args, "contentMimeType").map_or_else(
                || {
                    mime_guess::from_path(&path)
                        .first_or_octet_stream()
                        .to_string()
                },
                str::to_string,
            );
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let content = tokio::task::spawn_blocking(move || read(&path)).await??;
            let mut ask = json!({"contentMimeType": mime, "base64Content": content});
            let tool = if let Some(id) = arg(args, "fileId") {
                ask["fileId"] = json!(id);
                "upload_file_revision"
            } else {
                ask["title"] = json!(arg(args, "title").unwrap_or(&name));
                ask["disableConversionToGoogleType"] = json!(args["convert"] != true);
                if let Some(p) = arg(args, "parentId") {
                    ask["parentId"] = json!(p);
                }
                "create_file"
            };
            Ok(Some(Request {
                tool,
                args: ask,
                save: None,
            }))
        }
        _ => Ok(None),
    }
}

impl Request {
    /// The tool's result from Google's answer: a download's content goes to its file.
    pub async fn finish(self, answer: Value) -> Result<Value> {
        let Some(path) = self.save else {
            return Ok(answer);
        };
        if answer["isError"] == true {
            return Ok(answer);
        }
        let said = tokio::task::spawn_blocking(move || {
            let bytes = content(&answer)?;
            write_new(&path, &bytes)?;
            anyhow::Ok(format!("Saved {} bytes to {}", bytes.len(), path.display()))
        })
        .await??;
        Ok(json!({"content": [{"type": "text", "text": said}]}))
    }
}

/// The file in `download_file_content`'s answer, whichever way it is given.
fn content(answer: &Value) -> Result<Vec<u8>> {
    let blob = answer["content"]
        .as_array()
        .and_then(|l| l.iter().find_map(|c| c.pointer("/resource/blob")?.as_str()));
    let whole;
    let encoded = match blob {
        Some(b) => b,
        None => {
            whole = structured(answer).context("Google's answer holds no file")?;
            // An empty file's content is left out.
            whole["content"].as_str().unwrap_or("")
        }
    };
    STANDARD
        .decode(encoded)
        .context("the file in Google's answer is not readable")
}

/// A file's content as Base64.
fn read(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(FILE_MAX as u64 + 1).read_to_end(&mut data))
        .with_context(|| format!("cannot read {}", path.display()))?;
    if data.len() > FILE_MAX {
        bail!(
            "{} is larger than 7 MB, the most Google's server takes",
            path.display()
        );
    }
    Ok(STANDARD.encode(data))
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
        bail!("`path` must be an absolute path");
    }
    let real = std::fs::canonicalize(&path).with_context(|| format!("cannot read {p}"))?;
    keep_out(&real, state)?;
    let meta = std::fs::metadata(&real).with_context(|| format!("cannot read {p}"))?;
    if !meta.is_file() {
        bail!("{p} is not a file");
    }
    if meta.len() > FILE_MAX as u64 {
        bail!("{p} is larger than 7 MB, the most Google's server takes");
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
    if std::fs::symlink_metadata(&real).is_ok() {
        bail!("{} exists already: name a new file", real.display());
    }
    Ok(real)
}

/// Writes a new file at `path`, only the owner's to read: never over an existing one, nor through
/// a link. One that could not be written whole is removed.
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written.with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobimuxs_file_tools_stand_in_for_googles_download() {
        let listed = ["search_files", FETCH, "share_file"].map(|n| json!({"name": n}));
        let names: Vec<_> = tools(listed.to_vec())
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, ["search_files", "share_file", "download", "upload"]);
    }

    #[test]
    fn a_call_lands_where_its_folder_or_file_is() {
        let args = json!({"fileId": "f", "parentId": "p"});
        let file = json!({"fileId": "f"});
        for (tool, both, alone) in [
            ("create_file", Some("p"), None),
            ("update_file", Some("p"), None),
            ("copy_file", Some("p"), Some("f")),
            ("upload_file_revision", Some("f"), Some("f")),
            ("upload", Some("f"), Some("f")),
            ("trash_file", None, None),
        ] {
            assert_eq!(lands_in(tool, &args), both, "{tool}");
            assert_eq!(lands_in(tool, &file), alone, "{tool}");
        }
        let inherit = |off: bool| json!({"inheritedPermissionsDisabled": off});
        assert!(args_reach_others("update_file", &inherit(false)));
        assert!(!args_reach_others("update_file", &inherit(true)));
        assert!(!args_reach_others("update_file", &file));
    }

    #[test]
    fn only_a_clear_answer_makes_a_file_the_owners_alone() {
        let owner = json!({"role": "owner", "type": "user"});
        let data = |p: Value| json!({"structuredContent": {"permissions": p}});
        assert!(only_owner(&data(json!([owner]))));
        let text = json!({"permissions": [owner]}).to_string();
        assert!(only_owner(
            &json!({"content": [{"type": "text", "text": text}]})
        ));
        let shared = json!([owner, {"role": "reader", "type": "user"}]);
        for other in [
            data(shared),
            data(json!([{"role": "reader", "type": "anyone"}])),
            data(json!([])),
            json!({"content": [{"type": "text", "text": "No such file"}]}),
            json!({"isError": true, "structuredContent": {"permissions": [owner]}}),
        ] {
            assert!(!only_owner(&other), "{other}");
        }
    }

    #[test]
    fn paths_are_checked() {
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
        assert!(new_file(d.join("new").to_str().unwrap(), &state).is_ok());
        assert!(new_file(d.join("a.txt").to_str().unwrap(), &state).is_err());
        assert!(new_file(d.join(".new").to_str().unwrap(), &state).is_err());
        assert!(new_file(state.join("new").to_str().unwrap(), &state).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_download_makes_only_a_new_private_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("mobimux-test-drive-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let state = d.join("state");
        let get = async |name: &str, answer: Value| {
            let path = d.join(name);
            let args = json!({"fileId": "f", "path": path, "exportMimeType": "application/pdf"});
            let r = request("download", &args, &state).await?.unwrap();
            assert_eq!(r.tool, FETCH);
            assert_eq!(
                r.args,
                json!({"fileId": "f", "exportMimeType": "application/pdf"})
            );
            r.finish(answer).await
        };
        // Google gives the content as data, as JSON text, or as a resource.
        let file = json!({"id": "f", "content": STANDARD.encode("one")});
        for (name, answer) in [
            ("a", json!({"structuredContent": file})),
            (
                "b",
                json!({"content": [{"type": "text", "text": file.to_string()}]}),
            ),
            (
                "c",
                json!({"content": [{"type": "resource", "resource": {"blob": STANDARD.encode("one")}}]}),
            ),
        ] {
            let said = get(name, answer).await.unwrap();
            assert!(!said.to_string().contains(&STANDARD.encode("one")));
            assert_eq!(std::fs::read(d.join(name)).unwrap(), b"one");
            let mode = std::fs::metadata(d.join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Never over a file or through a link; a refusal leaves nothing.
        assert!(get("a", json!({"structuredContent": file})).await.is_err());
        std::os::unix::fs::symlink(d.join("elsewhere"), d.join("link")).unwrap();
        assert!(write_new(&d.join("link"), b"x").is_err());
        assert!(!d.join("elsewhere").exists());
        let no = json!({"isError": true, "content": [{"type": "text", "text": "No"}]});
        assert_eq!(get("d", no.clone()).await.unwrap(), no);
        assert!(!d.join("d").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[tokio::test]
    async fn an_upload_makes_a_file_or_a_new_version() {
        let d = std::env::temp_dir().join(format!("mobimux-test-drive-up-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (path, state) = (d.join("notes.csv"), d.join("state"));
        std::fs::write(&path, "a,b").unwrap();
        let content = STANDARD.encode("a,b");
        let r = request("upload", &json!({"path": path, "parentId": "p"}), &state)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.tool, "create_file");
        assert_eq!(
            r.args,
            json!({"title": "notes.csv", "parentId": "p", "contentMimeType": "text/csv", "base64Content": content, "disableConversionToGoogleType": true})
        );
        let r = request("upload", &json!({"path": path, "fileId": "f"}), &state)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.tool, "upload_file_revision");
        assert_eq!(
            r.args,
            json!({"fileId": "f", "contentMimeType": "text/csv", "base64Content": content})
        );
        let big = std::fs::File::create(d.join("big")).unwrap();
        big.set_len(FILE_MAX as u64 + 1).unwrap();
        let too_big = request("upload", &json!({"path": d.join("big")}), &state).await;
        assert!(too_big.is_err());
        assert!(
            request("search_files", &json!({}), &state)
                .await
                .unwrap()
                .is_none()
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
