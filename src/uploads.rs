//! Files and screenshots sent from the chat's composer: saved in mobimux's data folder, so the
//! prompt can name them and the agent read them with its own tools.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};

use crate::store::write_private;

/// The largest file taken: a phone photo fits, a video does not.
pub const MAX_BYTES: usize = 25 * 1024 * 1024;
/// Uploads older than this are deleted when the next one arrives.
const KEEP: Duration = Duration::from_secs(14 * 24 * 3600);
/// The longest file name kept from the phone's, before the unique prefix.
const NAME_MAX: usize = 80;

/// Saves an upload in `dir` under a unique name ending in its own (made safe), and returns where.
pub fn save(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    if bytes.is_empty() {
        bail!("The file is empty");
    }
    if bytes.len() > MAX_BYTES {
        bail!("The file is larger than {} MB", MAX_BYTES / 1024 / 1024);
    }
    prune(dir);
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let path = dir.join(format!(
        "{}-{}-{}",
        now.as_secs(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        safe_name(name)
    ));
    write_private(&path, bytes)?;
    Ok(path)
}

/// A file name with only letters, digits, `.`, `-` and `_`, never hidden or empty.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut s: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    // Keep the extension when cutting a long name.
    if s.len() > NAME_MAX {
        let ext = s
            .rfind('.')
            .filter(|&i| s.len() - i <= 10)
            .map(|i| s[i..].to_string())
            .unwrap_or_default();
        s.truncate(NAME_MAX - ext.len());
        s.push_str(&ext);
    }
    let s = s.trim_start_matches('.').to_string();
    if s.is_empty() { "file".into() } else { s }
}

/// Deletes uploads older than `KEEP`.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > KEEP);
        if old && let Err(err) = std::fs::remove_file(e.path()) {
            tracing::warn!(path = %e.path().display(), %err, "could not delete an old upload");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(
            safe_name("Screenshot 2026-12-04 at 10.31.png"),
            "Screenshot_2026-12-04_at_10.31.png"
        );
        assert_eq!(safe_name("../../.bashrc"), "bashrc");
        assert_eq!(safe_name("a\\b/c.txt"), "c.txt");
        assert_eq!(safe_name(""), "file");
        let long = safe_name(&format!("{}.jpeg", "x".repeat(200)));
        assert_eq!(long.len(), NAME_MAX);
        assert!(long.ends_with(".jpeg"));
    }

    #[test]
    fn saved_privately_with_a_unique_name() {
        let dir = std::env::temp_dir().join(format!("mobimux-upload-test-{}", std::process::id()));
        let a = save(&dir, "shot.png", b"one").unwrap();
        let b = save(&dir, "shot.png", b"two").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&b).unwrap(), b"two");
        assert!(
            a.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("-shot.png")
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&a).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(save(&dir, "empty", b"").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
