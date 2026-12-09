//! The git and shell steps a follow-up can run after its reviewers finish. Commands are argv,
//! never a shell string, and pushes name one branch explicitly.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

/// What a folder's git state looked like, for deciding whether work changed files and whether
/// it is safe to run post-review git actions.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    pub repo: bool,
    pub head: Option<String>,
    /// Paths changed in the working tree, for the reviewers' context.
    pub files: Vec<String>,
    /// A content fingerprint per changed path, so one run's changes can be told from earlier ones.
    #[serde(default)]
    pub entries: BTreeMap<String, u64>,
    pub fingerprint: u64,
}

impl Baseline {
    /// The paths whose content differs between two snapshots (added, removed or changed).
    pub fn changed_files(&self, other: &Baseline) -> Vec<String> {
        let keys: BTreeSet<&String> = self.entries.keys().chain(other.entries.keys()).collect();
        keys.into_iter()
            .filter(|k| self.entries.get(*k) != other.entries.get(*k))
            .cloned()
            .collect()
    }
}

async fn run(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    tokio::time::timeout(
        Duration::from_secs(60),
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("git timed out")?
    .context("starting git")
}

fn text(out: &std::process::Output) -> String {
    String::from_utf8_lossy(if out.stdout.is_empty() {
        &out.stderr
    } else {
        &out.stdout
    })
    .trim()
    .to_string()
}

fn hash<T: Hash>(value: T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// Whether `dir` is a git work tree with uncommitted changes: staged, unstaged, or untracked.
/// `None` when it is not a work tree, or git cannot say. Optional locks are off, so a background
/// check never interferes with the user's own git commands.
pub async fn dirty(dir: &Path) -> Option<bool> {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["status", "--porcelain=v1", "--untracked-files=normal"])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    out.status.success().then_some(!out.stdout.is_empty())
}

/// The folder's git state: HEAD, changed paths, and a fingerprint of each changed path's content.
/// A folder that is not a repository gives `repo: false`.
pub async fn snapshot(dir: &Path) -> Baseline {
    let Ok(inside) = run(dir, &["rev-parse", "--is-inside-work-tree"]).await else {
        return Baseline::default();
    };
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return Baseline::default();
    }
    let head = run(dir, &["rev-parse", "HEAD"])
        .await
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty());
    let Ok(status) = run(
        dir,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .await
    else {
        return Baseline::default();
    };
    if !status.status.success() {
        return Baseline::default();
    }
    let raw = String::from_utf8_lossy(&status.stdout);
    let parts: Vec<&str> = raw.split('\0').collect();
    let mut entries: BTreeMap<String, u64> = BTreeMap::new();
    let mut untracked = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let entry = parts[i];
        if entry.len() >= 3 {
            let code = &entry[..2];
            let path = entry[3..].to_string();
            entries.insert(path.clone(), hash((code, &path)));
            if code == "??" {
                untracked.push(path);
            }
            // A rename or copy has a second path after the NUL.
            if (code.starts_with('R') || code.starts_with('C')) && i + 1 < parts.len() {
                i += 1;
                let other = parts[i].to_string();
                entries.insert(other.clone(), hash((code, &other)));
            }
        }
        i += 1;
    }
    let (diff, names) = if head.is_some() {
        (
            run(dir, &["diff", "--no-ext-diff", "--binary", "HEAD"]).await,
            run(dir, &["diff", "--name-only", "-z", "HEAD"]).await,
        )
    } else {
        (
            run(dir, &["diff", "--no-ext-diff", "--binary", "--cached"]).await,
            run(dir, &["diff", "--name-only", "-z", "--cached"]).await,
        )
    };
    let mut diff_bytes = diff.map(|d| d.stdout).unwrap_or_default();
    let mut name_bytes = names.map(|n| n.stdout).unwrap_or_default();
    if head.is_none() {
        if let Ok(worktree) = run(dir, &["diff", "--no-ext-diff", "--binary"]).await {
            diff_bytes.extend_from_slice(&worktree.stdout);
        }
        if let Ok(worktree) = run(dir, &["diff", "--name-only", "-z"]).await {
            name_bytes.extend_from_slice(&worktree.stdout);
        }
    }
    // One section per file, in the same order as --name-only, so a later run's changes can be
    // told from files already dirty.
    let text = String::from_utf8_lossy(&diff_bytes);
    let mut sections: Vec<String> = Vec::new();
    for line in text.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            sections.push(String::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push_str(line);
        }
    }
    let names = String::from_utf8_lossy(&name_bytes);
    let paths: Vec<&str> = names.split('\0').filter(|p| !p.is_empty()).collect();
    for (path, section) in paths.into_iter().zip(sections) {
        entries.insert(path.to_string(), hash(&section));
    }
    for path in &untracked {
        if let Ok(meta) = std::fs::symlink_metadata(dir.join(path)) {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            path.hash(&mut h);
            meta.len().hash(&mut h);
            meta.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .hash(&mut h);
            entries.insert(path.clone(), h.finish());
        }
    }
    let files: Vec<String> = entries.keys().cloned().collect();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    head.hash(&mut h);
    entries.hash(&mut h);
    Baseline {
        repo: true,
        head,
        files,
        entries,
        fingerprint: h.finish(),
    }
}

/// Stages `files`, or everything with `all` (`git add -A`).
pub async fn add(dir: &Path, files: &[String], all: bool) -> Result<String> {
    if !all && files.is_empty() {
        return Ok("no changed files to stage".to_string());
    }
    let mut args = vec!["add"];
    if all {
        args.push("-A");
    } else {
        args.push("--");
        args.extend(files.iter().map(String::as_str));
    }
    let out = run(dir, &args).await?;
    if !out.status.success() {
        bail!("{}", text(&out));
    }
    Ok(if all {
        "staged all changes".to_string()
    } else {
        format!("staged {} file(s)", files.len())
    })
}

/// Commits what is staged. Nothing staged is a successful no-op, not an error.
pub async fn commit(dir: &Path, message: &str) -> Result<String> {
    let staged = run(dir, &["diff", "--cached", "--quiet"]).await?;
    if staged.status.success() {
        return Ok("nothing staged to commit".to_string());
    }
    if staged.status.code() != Some(1) {
        bail!("{}", text(&staged));
    }
    let out = run(dir, &["commit", "-m", message]).await?;
    if !out.status.success() {
        bail!("{}", text(&out));
    }
    Ok(text(&out))
}

/// Creates and switches to `name`, which must be a valid, unused branch name.
pub async fn branch(dir: &Path, name: &str) -> Result<String> {
    let valid = run(dir, &["check-ref-format", "--branch", name]).await?;
    if !valid.status.success() {
        bail!("{}", text(&valid));
    }
    let out = run(dir, &["switch", "-c", name]).await?;
    if !out.status.success() {
        bail!("{}", text(&out));
    }
    Ok(format!("switched to {name}"))
}

/// Pushes only the current branch. With `new_branch`, pushes that branch to `origin` and sets its
/// upstream; otherwise pushes the current branch to its existing upstream. Never `--all`.
pub async fn push(dir: &Path, new_branch: Option<&str>, force: bool) -> Result<String> {
    let current = run(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).await?;
    if !current.status.success() {
        bail!("not on a branch");
    }
    let current = String::from_utf8_lossy(&current.stdout).trim().to_string();
    let mut args: Vec<String> = vec!["push".to_string()];
    if force {
        // Refuses when the remote moved, rather than overwriting it blind.
        args.push("--force-with-lease".to_string());
    }
    if let Some(name) = new_branch {
        args.push("-u".to_string());
        args.push("origin".to_string());
        args.push(format!("{name}:{name}"));
    } else {
        let upstream = run(
            dir,
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )
        .await?;
        if !upstream.status.success() {
            bail!("this branch has no upstream");
        }
        let upstream = String::from_utf8_lossy(&upstream.stdout).trim().to_string();
        let (remote, remote_branch) = upstream
            .split_once('/')
            .context("cannot read this branch's upstream")?;
        args.push(remote.to_string());
        args.push(format!("{current}:{remote_branch}"));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(dir, &args).await?;
    if !out.status.success() {
        bail!("{}", text(&out));
    }
    Ok(text(&out))
}

/// Runs a shell command in `dir`, without a terminal, and returns its output (at most 64 KiB).
pub async fn shell(dir: &Path, command: &str, timeout_secs: u64) -> Result<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let child = Command::new(shell)
        .arg("-c")
        .arg(command)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting the shell")?;
    let out = tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output())
        .await
        .context("the shell command timed out")??;
    let mut bytes = out.stdout;
    bytes.extend_from_slice(&out.stderr);
    let mut text = String::from_utf8_lossy(&bytes).trim().to_string();
    if text.len() > 64 * 1024 {
        text = text.chars().take(64 * 1024).collect::<String>() + "\n…";
    }
    if !out.status.success() {
        bail!(
            "{}",
            if text.is_empty() {
                "the command failed"
            } else {
                &text
            }
        );
    }
    Ok(if text.is_empty() {
        "command finished".to_string()
    } else {
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_non_repository_has_no_baseline() {
        let dir = std::env::temp_dir().join(format!("mobimux-git-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let base = rt.block_on(snapshot(&dir));
        assert!(!base.repo);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dirty_tracks_uncommitted_changes_and_ignores_other_folders() {
        let dir = std::env::temp_dir().join(format!("mobimux-git-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert_eq!(rt.block_on(dirty(&dir)), None);
        assert!(git(&["init", "-q"]).status.success());
        assert!(
            git(&["config", "user.email", "mobimux@example.invalid"])
                .status
                .success()
        );
        assert!(
            git(&["config", "user.name", "mobimux test"])
                .status
                .success()
        );
        assert_eq!(rt.block_on(dirty(&dir)), Some(false));
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        // Untracked files are uncommitted changes too.
        assert_eq!(rt.block_on(dirty(&dir)), Some(true));
        assert!(git(&["add", "a.txt"]).status.success());
        assert_eq!(rt.block_on(dirty(&dir)), Some(true));
        assert!(git(&["commit", "-q", "-m", "first"]).status.success());
        assert_eq!(rt.block_on(dirty(&dir)), Some(false));
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        assert_eq!(rt.block_on(dirty(&dir)), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_repository_baseline_changes_with_files_and_stages_them() {
        let dir = std::env::temp_dir().join(format!("mobimux-git-repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        assert!(
            git(&["config", "user.email", "mobimux@example.invalid"])
                .status
                .success()
        );
        assert!(
            git(&["config", "user.name", "mobimux test"])
                .status
                .success()
        );
        std::fs::write(
            dir.join("a.txt"),
            "one
",
        )
        .unwrap();
        assert!(git(&["add", "a.txt"]).status.success());
        assert!(git(&["commit", "-q", "-m", "first"]).status.success());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let base = rt.block_on(snapshot(&dir));
        assert!(base.repo);
        assert!(base.files.is_empty());
        std::fs::write(
            dir.join("a.txt"),
            "two
",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.txt"),
            "new
",
        )
        .unwrap();
        let changed = rt.block_on(snapshot(&dir));
        assert_ne!(base.fingerprint, changed.fingerprint);
        assert!(changed.files.contains(&"a.txt".to_string()));
        assert!(changed.files.contains(&"b.txt".to_string()));
        let changed_files = base.changed_files(&changed);
        assert!(changed_files.contains(&"a.txt".to_string()));
        assert!(changed_files.contains(&"b.txt".to_string()));
        assert!(!base.changed_files(&base).contains(&"a.txt".to_string()));
        rt.block_on(add(&dir, &["a.txt".to_string()], false))
            .unwrap();
        let staged = git(&["diff", "--cached", "--name-only"]);
        assert_eq!(String::from_utf8_lossy(&staged.stdout).trim(), "a.txt");
        let msg = rt.block_on(commit(&dir, "second")).unwrap();
        assert!(msg.contains("second"));
        let branch = rt.block_on(branch(&dir, "mobimux/test")).unwrap();
        assert!(branch.contains("mobimux/test"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_names_one_branch_and_never_all_of_them() {
        let root = std::env::temp_dir().join(format!("mobimux-git-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work = root.join("work");
        let bare = root.join("remote.git");
        std::fs::create_dir_all(&work).unwrap();
        let run = |dir: &std::path::Path, args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(
            std::process::Command::new("git")
                .args(["init", "--bare", "-q"])
                .arg(&bare)
                .status()
                .unwrap()
                .success()
        );
        assert!(run(&work, &["init", "-q"]).status.success());
        assert!(
            run(&work, &["config", "user.email", "mobimux@example.invalid"])
                .status
                .success()
        );
        assert!(
            run(&work, &["config", "user.name", "mobimux test"])
                .status
                .success()
        );
        std::fs::write(work.join("a.txt"), "one\n").unwrap();
        assert!(run(&work, &["add", "a.txt"]).status.success());
        assert!(
            run(&work, &["commit", "-q", "-m", "first"])
                .status
                .success()
        );
        let current =
            String::from_utf8_lossy(&run(&work, &["symbolic-ref", "--short", "HEAD"]).stdout)
                .trim()
                .to_string();
        assert!(
            run(&work, &["remote", "add", "origin", &bare.to_string_lossy()])
                .status
                .success()
        );
        assert!(
            run(&work, &["push", "-q", "-u", "origin", &current])
                .status
                .success()
        );
        // Another branch with a commit of its own must not be pushed by our one-branch push.
        assert!(
            run(&work, &["switch", "-q", "-c", "other"])
                .status
                .success()
        );
        std::fs::write(work.join("other.txt"), "other\n").unwrap();
        assert!(run(&work, &["add", "other.txt"]).status.success());
        assert!(
            run(&work, &["commit", "-q", "-m", "other"])
                .status
                .success()
        );
        assert!(run(&work, &["switch", "-q", &current]).status.success());
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(push(&work, None, false)).unwrap();
        let branches = |dir: &std::path::Path| {
            let out = std::process::Command::new("git")
                .arg("--git-dir")
                .arg(dir)
                .args(["for-each-ref", "--format=%(refname:short)", "refs/heads"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let remote = branches(&bare);
        assert!(remote.lines().any(|b| b == current));
        assert!(!remote.lines().any(|b| b == "other"));
        // A new branch is pushed to origin and given an upstream, and still nothing else is.
        assert!(run(&work, &["branch", "mobimux/new"]).status.success());
        rt.block_on(push(&work, Some("mobimux/new"), false))
            .unwrap();
        let remote = branches(&bare);
        assert!(remote.lines().any(|b| b == "mobimux/new"));
        assert!(!remote.lines().any(|b| b == "other"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
