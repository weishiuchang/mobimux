//! Incremental summary index used by each plugin's on-disk session discovery.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, openat, statat, unlinkat};
use serde_json::Value;

use super::SessionSummary;

const READ_CHUNK: usize = 1 << 20;
const FILES_MAX: usize = 2048;
const PREFIX_BYTES: usize = 4096;
/// Maximum bytes buffered for one incomplete JSONL record before discarding until the next newline.
const PARTIAL_MAX: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

struct TranscriptFile {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
    identity: FileIdentity,
}

struct FileIndex {
    identity: FileIdentity,
    prefix: Vec<u8>,
    modified: SystemTime,
    len: u64,
    offset: u64,
    partial: Vec<u8>,
    skip_line: bool,
    summary: SessionSummary,
}

/// A plugin's transcript summary cache. Only complete JSONL records are parsed; append-only files
/// grow from their previous byte offset while their identity (device, inode, anchored prefix)
/// holds, and atomic replacements or truncations rebuild from byte 0.
#[derive(Default)]
pub struct Discovery {
    files: HashMap<PathBuf, FileIndex>,
}

impl Discovery {
    /// Scans transcripts in `roots` modified at or after `since` (`None` scans up to `FILES_MAX`
    /// newest transcripts), skipping unchanged files, rejecting symlink escapes, and evicting
    /// deleted files.
    pub fn scan(
        &mut self,
        roots: &[PathBuf],
        agent: &str,
        since: Option<SystemTime>,
        mut feed: impl FnMut(&Value, &mut SessionSummary),
    ) {
        let mut paths = transcript_files(roots, since);
        paths.truncate(FILES_MAX);
        let wanted: HashSet<PathBuf> = paths.iter().map(|file| file.path.clone()).collect();
        self.files.retain(|path, _| wanted.contains(path));
        for file in paths {
            let rebuild = self.files.get(&file.path).is_some_and(|old| {
                old.identity != file.identity
                    || ((old.modified != file.modified || old.len != file.len)
                        && (old.len > file.len
                            || old.offset > file.len
                            || !prefix_matches(&file.path, file.identity, &old.prefix)))
            });
            if rebuild {
                self.files.remove(&file.path);
            }
            if self
                .files
                .get(&file.path)
                .is_some_and(|old| old.modified == file.modified && old.len == file.len)
            {
                continue;
            }
            let entry = self
                .files
                .entry(file.path.clone())
                .or_insert_with(|| FileIndex {
                    identity: file.identity,
                    prefix: Vec::new(),
                    modified: file.modified,
                    len: 0,
                    offset: 0,
                    partial: Vec::new(),
                    skip_line: false,
                    summary: empty_summary(&file.path, agent, file.modified),
                });
            entry.summary.modified = unix(file.modified);
            if let Err(e) = read_new(file.path.as_path(), entry, &mut feed) {
                tracing::debug!(path = %file.path.display(), "could not index session: {e}");
                continue;
            }
            if entry.prefix.is_empty() {
                entry.prefix =
                    read_prefix(&file.path, file.identity, PREFIX_BYTES).unwrap_or_default();
            }
            entry.modified = file.modified;
            entry.len = file.len;
        }
    }

    pub fn list(&self, since: Option<SystemTime>) -> Vec<SessionSummary> {
        let mut out: Vec<SessionSummary> = self
            .files
            .values()
            .filter(|f| {
                since.is_none_or(|t| {
                    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(f.summary.modified) >= t
                })
            })
            .map(|f| f.summary.clone())
            .collect();
        out.sort_by_key(|s| std::cmp::Reverse(s.modified));
        out
    }

    /// Removes one verified transcript file from disk and evicts it from the cache, opening the
    /// verified parent directory with `O_DIRECTORY | O_NOFOLLOW`, checking `still_allowed`
    /// immediately before `unlinkat` so neither a concurrent lock/disconnect nor a parent-directory
    /// symlink swap can touch any file outside the plugin's canonical root.
    pub fn delete(
        &mut self,
        roots: &[PathBuf],
        transcript: &Path,
        still_allowed: impl Fn() -> bool,
    ) -> Result<()> {
        let canonical_roots: Vec<PathBuf> = roots
            .iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .collect();
        let canonical = std::fs::canonicalize(transcript)
            .with_context(|| "That conversation is no longer in this agent's session directory")?;
        if canonical.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            bail!("That conversation is not in this agent's session directory");
        }
        // Require canonical to sit at `<canonical_root>/<group>/<file>.jsonl` with no extra depth.
        let Some((root_path, group_name, file_name)) = canonical_roots.iter().find_map(|base| {
            let rel = canonical.strip_prefix(base).ok()?;
            let mut comps = rel.components();
            let Component::Normal(group) = comps.next()? else {
                return None;
            };
            let Component::Normal(file) = comps.next()? else {
                return None;
            };
            if comps.next().is_some() {
                return None;
            }
            Some((base.as_path(), group, file))
        }) else {
            bail!("That conversation is not in this agent's session directory");
        };
        let root_fd = open_dir_nofollow_walk(root_path)
            .with_context(|| "Could not open session root directory")?;
        let group_fd = openat(
            &root_fd,
            group_name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .with_context(|| "That conversation is not in a real session directory")?;
        let st = statat(&group_fd, file_name, AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| "That conversation is no longer in this agent's session directory")?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            bail!("That conversation is not a regular file in this agent's session directory");
        }
        if !still_allowed() {
            bail!("Locked");
        }
        unlinkat(&group_fd, file_name, AtFlags::empty())
            .with_context(|| format!("Could not delete {}", canonical.display()))?;
        self.files.remove(&canonical);
        Ok(())
    }
}

fn read_new(
    path: &Path,
    index: &mut FileIndex,
    feed: &mut impl FnMut(&Value, &mut SessionSummary),
) -> std::io::Result<()> {
    if index.len == 0 && index.offset > 0 {
        index.offset = 0;
        index.partial.clear();
        index.skip_line = false;
        let modified =
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(index.summary.modified);
        index.summary = empty_summary(&index.summary.transcript, &index.summary.agent, modified);
    }
    let mut file = open_regular_nofollow(path, index.identity)?;
    file.seek(SeekFrom::Start(index.offset))?;
    let len = file.metadata()?.len();
    while index.offset < len {
        let mut chunk = Vec::new();
        let n = file
            .by_ref()
            .take(READ_CHUNK as u64)
            .read_to_end(&mut chunk)?;
        if n == 0 {
            break;
        }
        index.offset += n as u64;
        let mut slice = chunk.as_slice();
        if index.skip_line {
            if let Some(nl) = slice.iter().position(|b| *b == b'\n') {
                slice = &slice[nl + 1..];
                index.skip_line = false;
            } else {
                continue;
            }
        }
        let mut start = 0;
        while let Some(rel) = slice[start..].iter().position(|b| *b == b'\n') {
            let line_end = start + rel;
            if index.partial.is_empty() {
                parse_line(&slice[start..line_end], &mut index.summary, feed);
            } else if index.partial.len() + (line_end - start) <= PARTIAL_MAX {
                index.partial.extend_from_slice(&slice[start..line_end]);
                parse_line(&index.partial, &mut index.summary, feed);
                index.partial.clear();
                if index.partial.capacity() > PREFIX_BYTES {
                    index.partial.shrink_to(PREFIX_BYTES);
                }
            } else {
                index.partial.clear();
                index.partial.shrink_to(PREFIX_BYTES);
            }
            start = line_end + 1;
        }
        let tail = &slice[start..];
        if !tail.is_empty() {
            if index.partial.len() + tail.len() > PARTIAL_MAX {
                index.partial.clear();
                index.partial.shrink_to(PREFIX_BYTES);
                index.skip_line = true;
            } else {
                index.partial.extend_from_slice(tail);
            }
        }
    }
    Ok(())
}

fn parse_line(
    line: &[u8],
    summary: &mut SessionSummary,
    feed: &mut impl FnMut(&Value, &mut SessionSummary),
) {
    if line.is_empty() {
        return;
    }
    if let Ok(value) = serde_json::from_slice::<Value>(line) {
        feed(&value, summary);
    }
}

fn transcript_files(roots: &[PathBuf], since: Option<SystemTime>) -> Vec<TranscriptFile> {
    let canonical_roots: Vec<PathBuf> = roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .collect();
    let mut out = Vec::new();
    for root in &canonical_roots {
        let Ok(groups) = std::fs::read_dir(root) else {
            continue;
        };
        for group in groups.flatten() {
            // Never follow symlinked subdirectories outside the plugin's canonical session root.
            let Ok(gtype) = group.file_type() else {
                continue;
            };
            if !gtype.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(group.path()) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                // Check lstat mtime before canonicalizing so 30d scans skip old transcripts cheaply.
                if let Some(cutoff) = since {
                    let Ok(entry_meta) = file.metadata() else {
                        continue;
                    };
                    if entry_meta.file_type().is_file()
                        && entry_meta.modified().is_ok_and(|m| m < cutoff)
                    {
                        continue;
                    }
                }
                let Ok(canonical) = std::fs::canonicalize(&path) else {
                    continue;
                };
                if !canonical_roots
                    .iter()
                    .any(|base| canonical.starts_with(base))
                {
                    continue;
                }
                let Ok(meta) = std::fs::metadata(&canonical) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let Ok(modified) = meta.modified() else {
                    continue;
                };
                if since.is_some_and(|cutoff| modified < cutoff) {
                    continue;
                }
                out.push(TranscriptFile {
                    path: canonical,
                    modified,
                    len: meta.len(),
                    identity: FileIdentity {
                        device: meta.dev(),
                        inode: meta.ino(),
                    },
                });
            }
        }
    }
    out.sort_by_key(|file| std::cmp::Reverse(file.modified));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

/// Walks an absolute canonical directory from `/` one component at a time with
/// `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, refusing any symlink anywhere in its ancestor chain.
fn open_dir_nofollow_walk(path: &Path) -> std::io::Result<OwnedFd> {
    let mut comps = path.components();
    if !matches!(comps.next(), Some(Component::RootDir)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "session root must be absolute",
        ));
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = openat(CWD, "/", flags, Mode::empty()).map_err(std::io::Error::from)?;
    for comp in comps {
        let Component::Normal(name) = comp else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "non-normal path component in session root",
            ));
        };
        dir = openat(&dir, name, flags, Mode::empty()).map_err(std::io::Error::from)?;
    }
    Ok(dir)
}

/// Opens `path` without following a final symlink and verifies its opened `(dev, ino)` still
/// matches the discovered `FileIdentity` so a concurrent file replacement cannot be read.
fn open_regular_nofollow(path: &Path, expected: FileIdentity) -> std::io::Result<File> {
    let fd = openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.dev() != expected.device || meta.ino() != expected.inode {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "transcript identity changed",
        ));
    }
    Ok(file)
}

fn read_prefix(path: &Path, expected: FileIdentity, len: usize) -> std::io::Result<Vec<u8>> {
    let mut prefix = Vec::new();
    open_regular_nofollow(path, expected)?
        .take(len as u64)
        .read_to_end(&mut prefix)?;
    Ok(prefix)
}

fn prefix_matches(path: &Path, expected: FileIdentity, prefix: &[u8]) -> bool {
    prefix.is_empty()
        || read_prefix(path, expected, prefix.len()).is_ok_and(|current| current == prefix)
}

fn empty_summary(path: &Path, agent: &str, modified: SystemTime) -> SessionSummary {
    SessionSummary {
        transcript: path.to_path_buf(),
        session_id: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        agent: agent.to_string(),
        cwd: PathBuf::new(),
        title: None,
        last_prompt: None,
        modified: unix(modified),
    }
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;
    use std::io::Write;
    use std::time::Duration;

    fn test_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "mobimux-discovery-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("group")).unwrap();
        root
    }

    fn feed(value: &Value, summary: &mut SessionSummary) {
        if let Some(title) = value.get("title").and_then(Value::as_str) {
            summary.title = Some(title.to_string());
        }
        if let Some(text) = value.get("prompt").and_then(Value::as_str) {
            summary.last_prompt = Some(super::super::kit::one_line(text));
        }
    }

    fn set_modified(path: &Path, secs: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(secs)))
            .unwrap();
    }

    #[test]
    fn skips_cutoff_follows_appends_and_rebuilds_atomic_replacements() {
        let root = test_root("cutoff-and-replace");
        let old = root.join("group/old.jsonl");
        let fresh = root.join("group/fresh.jsonl");
        std::fs::write(&old, "{\"title\":\"Old session\",\"prompt\":\"earlier\"}\n").unwrap();
        std::fs::write(
            &fresh,
            "{\"title\":\"Fresh session\",\"prompt\":\"first\"}\n",
        )
        .unwrap();
        set_modified(&old, 1_000);
        set_modified(&fresh, 10_000);

        let mut index = Discovery::default();
        let cutoff = UNIX_EPOCH + Duration::from_secs(5_000);
        index.scan(std::slice::from_ref(&root), "test", Some(cutoff), feed);
        let recent = index.list(Some(cutoff));
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].title.as_deref(), Some("Fresh session"));
        assert!(
            !index
                .files
                .contains_key(&std::fs::canonicalize(&old).unwrap())
        );

        // Scanning all loads the older file too without losing the cached fresh one.
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        let all = index.list(None);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].title.as_deref(), Some("Fresh session"));
        assert_eq!(all[1].title.as_deref(), Some("Old session"));

        // Switching back to a cutoff scan evicts entries older than the cutoff.
        index.scan(std::slice::from_ref(&root), "test", Some(cutoff), feed);
        assert_eq!(index.files.len(), 1);
        assert!(
            !index
                .files
                .contains_key(&std::fs::canonicalize(&old).unwrap())
        );
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        assert_eq!(index.files.len(), 2);

        // Incremental append updates last_prompt without rebuilding.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&fresh)
            .unwrap();
        writeln!(f, "{{\"prompt\":\"second\"}}").unwrap();
        set_modified(&fresh, 10_001);
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        assert_eq!(index.list(None)[0].last_prompt.as_deref(), Some("second"));

        // Equal-size atomic replacement (new inode via rename) rebuilds summary cleanly.
        let before_len = std::fs::metadata(&fresh).unwrap().len();
        let tmp = root.join("group/fresh.tmp");
        let mut equal = "{\"title\":\"Equal repl\",\"prompt\":\"eq\"}".to_string();
        while (equal.len() + 1) < before_len as usize {
            equal.push(' ');
        }
        equal.push('\n');
        std::fs::write(&tmp, &equal[..before_len as usize - 1]).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&tmp)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        std::fs::rename(&tmp, &fresh).unwrap();
        set_modified(&fresh, 10_002);
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        assert_eq!(index.list(None)[0].title.as_deref(), Some("Equal repl"));

        // Larger atomic replacement rebuilds cleanly too.
        let larger = format!(
            "{{\"title\":\"Larger replacement\",\"prompt\":\"{}\"}}\n",
            "x".repeat(200)
        );
        std::fs::write(&tmp, &larger).unwrap();
        std::fs::rename(&tmp, &fresh).unwrap();
        set_modified(&fresh, 10_003);
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        assert_eq!(
            index.list(None)[0].title.as_deref(),
            Some("Larger replacement")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn caps_oversized_incomplete_lines_and_resyncs_at_next_newline() {
        let root = test_root("partial-cap");
        let path = root.join("group/big.jsonl");
        // Write > PARTIAL_MAX bytes with no newline.
        let mut f = File::create(&path).unwrap();
        f.write_all(&vec![b'a'; PARTIAL_MAX + 64]).unwrap();
        drop(f);
        set_modified(&path, 1_000);

        let mut index = Discovery::default();
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        let canonical = std::fs::canonicalize(&path).unwrap();
        assert!(index.files[&canonical].partial.is_empty());
        assert!(index.files[&canonical].skip_line);

        // Terminating the oversized line and appending a valid record resynchronizes cleanly.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"\n{\"title\":\"Recovered\",\"prompt\":\"after huge line\"}\n")
            .unwrap();
        drop(f);
        set_modified(&path, 1_001);
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        assert!(!index.files[&canonical].skip_line);
        assert_eq!(index.list(None)[0].title.as_deref(), Some("Recovered"));
        assert_eq!(
            index.list(None)[0].last_prompt.as_deref(),
            Some("after huge line")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ignores_symlink_escapes_and_deletes_only_verified_transcripts() {
        let root = test_root("delete-and-symlinks");
        let path = root.join("group/titled.jsonl");
        std::fs::write(&path, "{\"title\":\"Billing migration\"}\n").unwrap();

        let outside_dir = root.parent().unwrap().join(format!(
            "mobimux-outside-dir-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&outside_dir);
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside = outside_dir.join("escape.jsonl");
        std::fs::write(&outside, "{\"title\":\"Outside\"}\n").unwrap();

        // Both a symlinked file AND a symlinked group directory pointing outside must be ignored.
        let file_link = root.join("group/escape-file.jsonl");
        let dir_link = root.join("escape-group");
        std::os::unix::fs::symlink(&outside, &file_link).unwrap();
        std::os::unix::fs::symlink(&outside_dir, &dir_link).unwrap();

        let mut index = Discovery::default();
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        let listed = index.list(None);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title.as_deref(), Some("Billing migration"));

        assert!(
            index
                .delete(std::slice::from_ref(&root), &outside, || true)
                .is_err()
        );
        assert!(
            index
                .delete(std::slice::from_ref(&root), &file_link, || true)
                .is_err()
        );
        assert!(
            index
                .delete(
                    std::slice::from_ref(&root),
                    &dir_link.join("escape.jsonl"),
                    || true
                )
                .is_err()
        );
        assert!(outside.exists());

        // Closing the phase right after validation leaves the verified transcript intact.
        assert!(
            index
                .delete(std::slice::from_ref(&root), &path, || false)
                .is_err()
        );
        assert!(path.exists());

        index
            .delete(std::slice::from_ref(&root), &path, || true)
            .unwrap();
        assert!(!path.exists());
        assert!(index.list(None).is_empty());

        // A cached transcript later replaced by an escaping symlink is evicted on the next scan.
        let replaced = root.join("group/replaced.jsonl");
        std::fs::write(&replaced, "{\"title\":\"Before swap\"}\n").unwrap();
        index.scan(std::slice::from_ref(&root), "test", None, feed);
        assert_eq!(index.list(None).len(), 1);
        std::fs::remove_file(&replaced).unwrap();
        std::os::unix::fs::symlink(&outside, &replaced).unwrap();
        index.scan(std::slice::from_ref(&root), "test", Some(UNIX_EPOCH), feed);
        assert!(index.list(None).is_empty());
        // Swapping the parent group directory to a symlink pointing outside INSIDE still_allowed
        // right before unlinkat must unlink only inside the already-pinned original directory,
        // leaving the outside same-named file untouched.
        let swap_root = test_root("parent-swap");
        let swap_file = swap_root.join("group/same.jsonl");
        std::fs::write(&swap_file, "{\"title\":\"Inside\"}\n").unwrap();
        let outside_same = outside_dir.join("same.jsonl");
        std::fs::write(&outside_same, "{\"title\":\"Outside victim\"}\n").unwrap();
        let moved_group = swap_root.join("moved-group");
        let group_dir = swap_root.join("group");
        index
            .delete(std::slice::from_ref(&swap_root), &swap_file, || {
                std::fs::rename(&group_dir, &moved_group).unwrap();
                std::os::unix::fs::symlink(&outside_dir, &group_dir).unwrap();
                true
            })
            .unwrap();
        assert!(outside_same.exists());
        assert!(!moved_group.join("same.jsonl").exists());

        // Replacing a file with a different inode between stat and read_prefix fails safely.
        let race_file = swap_root.join("moved-group/race.jsonl");
        std::fs::write(&race_file, "{\"title\":\"Original\"}\n").unwrap();
        let meta = std::fs::metadata(&race_file).unwrap();
        let orig_id = FileIdentity {
            device: meta.dev(),
            inode: meta.ino(),
        };
        let replacement = swap_root.join("moved-group/race.new");
        std::fs::write(&replacement, "{\"title\":\"Swapped\"}\n").unwrap();
        std::fs::rename(&replacement, &race_file).unwrap();
        assert!(read_prefix(&race_file, orig_id, PREFIX_BYTES).is_err());

        // Swapping the root directory itself to a symlink during still_allowed still unlinks only
        // inside the already-pinned original directory, leaving the outside file intact.
        let root_swap = test_root("root-swap");
        let root_swap_file = root_swap.join("group/same.jsonl");
        std::fs::write(&root_swap_file, "{\"title\":\"Inside root\"}\n").unwrap();
        let outside_root_parent = root_swap.parent().unwrap().join(format!(
            "mobimux-outside-root-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&outside_root_parent);
        std::fs::create_dir_all(outside_root_parent.join("group")).unwrap();
        let outside_root_victim = outside_root_parent.join("group/same.jsonl");
        std::fs::write(&outside_root_victim, "{\"title\":\"Outside root\"}\n").unwrap();
        let moved_root = root_swap.parent().unwrap().join(format!(
            "mobimux-moved-root-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&moved_root);
        index
            .delete(std::slice::from_ref(&root_swap), &root_swap_file, || {
                std::fs::rename(&root_swap, &moved_root).unwrap();
                std::os::unix::fs::symlink(&outside_root_parent, &root_swap).unwrap();
                true
            })
            .unwrap();
        assert!(outside_root_victim.exists());
        assert!(!moved_root.join("group/same.jsonl").exists());

        // An ancestor symlink anywhere above the session root is rejected by the walk.
        let anc_parent = test_root("ancestor-swap");
        let anc_link = anc_parent.join("linked-anc");
        std::os::unix::fs::symlink(&outside_root_parent, &anc_link).unwrap();
        assert!(open_dir_nofollow_walk(&anc_link.join("group")).is_err());

        let _ = std::fs::remove_dir_all(anc_parent);
        let _ = std::fs::remove_file(&root_swap);
        let _ = std::fs::remove_dir_all(moved_root);
        let _ = std::fs::remove_dir_all(outside_root_parent);
        let _ = std::fs::remove_dir_all(swap_root);
        let _ = std::fs::remove_dir_all(outside_dir);
        let _ = std::fs::remove_dir_all(root);
    }
}
