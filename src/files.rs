//! Files on the server's disk, for the phone: where a typed path points, what kind of file it is,
//! and which part of it a request asks for.
//!
//! The kind is read from the file's first bytes (its signature, or whether it is text) and only
//! then guessed from the extension: `.ts` is TypeScript as often as it is an MPEG stream, and a
//! file without an extension is still an image or a PDF.

use std::io::Read;
use std::path::{Path, PathBuf};

/// How much of a file is read to tell its kind.
const HEAD: usize = 8192;

/// Kinds that are text even though their MIME type does not start with `text/`.
const TEXT_KINDS: &[&str] = &[
    "application/json",
    "application/xml",
    "application/javascript",
    "application/toml",
    "application/yaml",
    "application/x-yaml",
    "application/x-sh",
    "application/sql",
    "image/svg+xml",
];

/// Where a path typed in a pane points: `~` and `~/…` from `home`, absolute as it is, anything else
/// from `cwd`.
pub fn resolve(cwd: &Path, home: Option<&Path>, typed: &str) -> Option<PathBuf> {
    if typed == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = typed.strip_prefix("~/") {
        return home.map(|h| h.join(rest));
    }
    // An absolute path replaces `cwd` when joined.
    Some(cwd.join(typed))
}

/// A regular file (links followed) and what it is.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct Found {
    pub mime: String,
    pub size: u64,
}

/// Looks at `path`: None unless it is a regular file this user can read. Never opens a device or a
/// pipe, which could block.
pub fn look(path: &Path) -> Option<Found> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut head = Vec::with_capacity(HEAD);
    std::fs::File::open(path)
        .ok()?
        .take(HEAD as u64)
        .read_to_end(&mut head)
        .ok()?;
    Some(Found {
        mime: mime_of(&head, path),
        size: meta.len(),
    })
}

/// The MIME type of a file from its first bytes, then its name.
pub fn mime_of(head: &[u8], path: &Path) -> String {
    if let Some(t) = infer::get(head) {
        return t.mime_type().to_string();
    }
    let guess = mime_guess::from_path(path).first_raw();
    if is_text(head) {
        let kind = guess
            .filter(|g| g.starts_with("text/") || TEXT_KINDS.contains(g))
            .unwrap_or("text/plain");
        return if kind.starts_with("text/") {
            format!("{kind}; charset=utf-8")
        } else {
            kind.to_string()
        };
    }
    guess.unwrap_or("application/octet-stream").to_string()
}

/// Whether bytes read from the start of a file are UTF-8 text: no NUL, and valid but perhaps for a
/// character cut off at the end of what was read.
fn is_text(head: &[u8]) -> bool {
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none() && head.len() == HEAD,
    }
}

/// The part of a `len`-byte file a `Range` header asks for, as `(start, end)` with `end` exclusive:
/// Ok(None) for the whole file (no header, or one this does not handle, such as several ranges),
/// Err for a range outside the file.
pub fn range(header: Option<&str>, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let Some((a, b)) = spec.split_once('-') else {
        return Ok(None);
    };
    let (a, b) = (a.trim(), b.trim());
    let (start, end) = if a.is_empty() {
        // The last `b` bytes.
        let n: u64 = b.parse().map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        (len.saturating_sub(n), len)
    } else {
        let start: u64 = a.parse().map_err(|_| ())?;
        let end = if b.is_empty() {
            len
        } else {
            b.parse::<u64>().map_err(|_| ())?.saturating_add(1).min(len)
        };
        (start, end)
    };
    if start >= len || start >= end {
        return Err(());
    }
    Ok(Some((start, end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_come_from_content_first() {
        let png = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D,
        ];
        assert_eq!(mime_of(&png, Path::new("shot")), "image/png");
        assert_eq!(mime_of(&png, Path::new("notes.txt")), "image/png");
        assert_eq!(mime_of(b"%PDF-1.7\n", Path::new("x")), "application/pdf");
        // Text wins over an extension that names a binary kind.
        assert_eq!(
            mime_of(b"export const a = 1;\n", Path::new("a.ts")),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            mime_of(b"# Title\n", Path::new("README.md")),
            "text/markdown; charset=utf-8"
        );
        assert_eq!(
            mime_of(b"{\"a\": 1}", Path::new("a.json")),
            "application/json"
        );
        assert_eq!(
            mime_of(
                b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
                Path::new("i.svg")
            ),
            "image/svg+xml"
        );
        assert_eq!(
            mime_of("héllo".as_bytes(), Path::new("Makefile")),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            mime_of(b"", Path::new("empty")),
            "text/plain; charset=utf-8"
        );
        // Not text, no signature: the extension, else nothing known.
        assert_eq!(
            mime_of(&[0, 1, 2, 0xff], Path::new("a.docx")),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        );
        assert_eq!(
            mime_of(&[0, 1, 2, 0xff], Path::new("blob")),
            "application/octet-stream"
        );
    }

    #[test]
    fn a_character_cut_at_the_end_of_the_head_is_still_text() {
        let mut head = vec![b'a'; HEAD - 1];
        head.push(0xC3); // the first byte of "é"
        assert!(is_text(&head));
        assert!(!is_text(&[b'a', 0xC3]));
        assert!(!is_text(&[0xff, 0xfe]));
    }

    #[test]
    fn ranges() {
        assert_eq!(range(None, 100), Ok(None));
        assert_eq!(range(Some("bytes=0-9"), 100), Ok(Some((0, 10))));
        assert_eq!(range(Some("bytes=90-"), 100), Ok(Some((90, 100))));
        assert_eq!(range(Some("bytes=-10"), 100), Ok(Some((90, 100))));
        assert_eq!(range(Some("bytes=50-1000"), 100), Ok(Some((50, 100))));
        assert_eq!(range(Some("bytes=0-1,5-6"), 100), Ok(None));
        assert_eq!(range(Some("bytes=100-"), 100), Err(()));
        assert_eq!(range(Some("bytes=-0"), 100), Err(()));
        assert_eq!(range(Some("bytes=x-"), 100), Err(()));
    }

    #[test]
    fn paths_resolve_like_a_shell() {
        let cwd = Path::new("/w");
        let home = Some(Path::new("/h"));
        assert_eq!(
            resolve(cwd, home, "a/b.png"),
            Some(PathBuf::from("/w/a/b.png"))
        );
        assert_eq!(
            resolve(cwd, home, "/etc/hosts"),
            Some(PathBuf::from("/etc/hosts"))
        );
        assert_eq!(resolve(cwd, home, "~/x"), Some(PathBuf::from("/h/x")));
        assert_eq!(resolve(cwd, home, "~"), Some(PathBuf::from("/h")));
        assert_eq!(resolve(cwd, None, "~/x"), None);
    }

    #[test]
    fn only_regular_files_are_found() {
        let dir = std::env::temp_dir().join(format!("mobimux-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "# hi\n").unwrap();
        assert_eq!(
            look(&dir.join("a.md")),
            Some(Found {
                mime: "text/markdown; charset=utf-8".into(),
                size: 5
            })
        );
        assert_eq!(look(&dir), None);
        assert_eq!(look(&dir.join("missing")), None);
        assert_eq!(look(Path::new("/dev/null")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
