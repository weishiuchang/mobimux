//! Completing file and folder names typed in the chat's composer, from the agent's working folder
//! (`projects/mo` offers `projects/mobimux/`), and folder names typed in the start sheet, from the
//! home folder.

use std::path::Path;

use serde::Serialize;

/// The most names offered at once.
const MAX_ITEMS: usize = 40;
/// The most entries read from one folder, so a huge folder cannot stall the answer.
const MAX_SCAN: usize = 5000;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    /// What replaces the typed word: the folder part as typed, then the name (and `/` for a
    /// folder).
    pub text: String,
    pub dir: bool,
}

/// Names in the folder `typed` points into that start with its last part; with `folders_only`,
/// only folders. Relative words are read from `cwd`, `~/` from `home`. Hidden names only when the
/// last part starts with a dot. Matching is case-sensitive, or case-insensitive when that finds
/// nothing.
pub fn complete(cwd: &Path, home: Option<&Path>, typed: &str, folders_only: bool) -> Vec<Item> {
    let (dir_part, base) = match typed.rfind('/') {
        Some(at) => typed.split_at(at + 1),
        None => ("", typed),
    };
    let Some(folder) = crate::files::resolve(cwd, home, dir_part) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };
    let names: Vec<(String, bool)> = entries
        .take(MAX_SCAN)
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if name.starts_with('.') && !base.starts_with('.') {
                return None;
            }
            // Follows links, so a link to a folder completes as one.
            let dir = std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir());
            (dir || !folders_only).then_some((name, dir))
        })
        .collect();
    let pick = |exact: bool| {
        let lower = base.to_lowercase();
        let mut found: Vec<&(String, bool)> = names
            .iter()
            .filter(|(n, _)| {
                if exact {
                    n.starts_with(base)
                } else {
                    n.to_lowercase().starts_with(&lower)
                }
            })
            .collect();
        found.sort_by_key(|(n, _)| (n.to_lowercase(), n.clone()));
        found
    };
    let mut found = pick(true);
    if found.is_empty() {
        found = pick(false);
    }
    let items: Vec<Item> = found
        .into_iter()
        .take(MAX_ITEMS)
        .map(|(n, dir)| Item {
            text: format!("{dir_part}{n}{}", if *dir { "/" } else { "" }),
            dir: *dir,
        })
        .collect();
    // A name typed out in full has nothing left to complete.
    match items.as_slice() {
        [only] if only.text == typed => Vec::new(),
        _ => items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_folders_and_files() {
        let root = std::env::temp_dir().join(format!("mobimux-complete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in [
            "projects/mobimux",
            "projects/Monday",
            "projects/other",
            "projects/.hidden",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("projects/mobile.txt"), "").unwrap();
        let texts = |typed: &str| -> Vec<String> {
            complete(&root, Some(&root), typed, false)
                .into_iter()
                .map(|i| i.text)
                .collect()
        };
        let folders = |typed: &str| -> Vec<String> {
            complete(&root, Some(&root), typed, true)
                .into_iter()
                .map(|i| i.text)
                .collect()
        };
        assert_eq!(
            texts("projects/mo"),
            ["projects/mobile.txt", "projects/mobimux/"]
        );
        assert_eq!(
            texts("projects/MO"),
            [
                "projects/mobile.txt",
                "projects/mobimux/",
                "projects/Monday/"
            ]
        );
        assert_eq!(texts("projects/."), ["projects/.hidden/"]);
        assert_eq!(texts("~/projects/oth"), ["~/projects/other/"]);
        assert_eq!(
            texts(&format!("{}/projects/oth", root.display())),
            [format!("{}/projects/other/", root.display())]
        );
        assert_eq!(texts("pro"), ["projects/"]);
        assert_eq!(folders("projects/mo"), ["projects/mobimux/"]);
        assert_eq!(folders("~/projects/M"), ["~/projects/Monday/"]);
        assert!(texts("projects/mobile.txt").is_empty());
        assert!(texts("nowhere/x").is_empty());
        assert!(
            complete(&root, Some(&root), "projects/", false)
                .iter()
                .any(|i| i.dir)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
