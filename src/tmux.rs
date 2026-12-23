//! Talking to tmux servers: finding them, reading their panes, and sending input.
//!
//! Every call names its server by socket path (`tmux -S`), so mobimux never depends on `$TMUX`
//! or on which server is the default, and reads tmux's output as UTF-8 (`tmux -u`), so it never
//! depends on the locale it was started with. Arguments are passed as separate argv entries, never
//! through a shell.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// A tmux command that takes longer than this is treated as failed, so a hung server cannot
/// stall mobimux.
const TIMEOUT: Duration = Duration::from_secs(5);

/// The session user option that marks a session mobimux created.
pub const OWNED_OPTION: &str = "@mobimux-owned";
/// The window user option that says mobimux fitted the window to a page's screen, and how to give
/// it back (`FitMark`).
pub const FIT_OPTION: &str = "@mobimux-fit";
/// The session user option that marks a session the user archived: off the home page's list
/// until unarchived, and forgotten when the session ends.
pub const ARCHIVED_OPTION: &str = "@mobimux-archived";
/// The session user option holding this session's follow-up choices.
pub const FOLLOWUPS_OPTION: &str = "@mobimux-followups";
/// The session user option that marks a reviewer session and links it to its run and parent.
pub const FOLLOWUP_OPTION: &str = "@mobimux-followup";
/// The session hook slot that reports a terminal bell to mobimux. An array slot, so the user's
/// own `alert-bell` hooks stay as they are.
pub const BELL_HOOK: &str = "alert-bell[mobimux]";

/// One tmux server, named by its socket.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Server {
    pub socket: PathBuf,
}

/// A session `new_owned_session` created: its first pane's id.
#[derive(Clone, Debug)]
pub struct NewSession {
    pub session: String,
    pub pane: String,
}

/// A pane freed into a session of its own: the session id and its new window index.
#[derive(Clone, Debug)]
pub struct FreedPane {
    pub session: String,
    pub window: u32,
}

/// One pane, with what `list-panes` reports about it.
#[derive(Clone, Debug)]
pub struct PaneInfo {
    pub session_name: String,
    pub session_id: String,
    pub owned: bool,
    pub window_index: u32,
    pub window_name: String,
    /// tmux's exact layout string, reusable with select-layout during recovery.
    pub window_layout: String,
    pub pane_index: u32,
    pub pane_id: String,
    pub pane_pid: u32,
    pub command: String,
    pub path: String,
    pub dead: bool,
    /// The user archived the session.
    pub archived: bool,
    /// When the session was created, in whole seconds since the Unix epoch.
    pub created: u64,
    /// mobimux fitted the pane's window to a page's screen and has not given it back yet.
    pub fitted: bool,
    /// The pane's terminal device, for asking which process group is in front.
    pub pane_tty: String,
    /// When the pane's window last had output, in whole seconds since the Unix epoch; `u64::MAX`
    /// when tmux did not say.
    pub activity: u64,
    /// This session's follow-up choices: reviewers and actions on, and their overrides.
    pub followups: crate::store::SessionFollowups,
    /// This session's opt-in idle re-prompting choices.
    pub idle: crate::idle::SessionConfig,
    /// Set when this is a reviewer or AI remediation session started by a follow-up run.
    pub followup: Option<FollowupInfo>,
}

pub use crate::connector::FollowupInfo;

const SEP: char = '\u{1f}';
const PANE_FORMAT: &[&str] = &[
    "#{session_name}",
    "#{session_id}",
    "#{@mobimux-owned}",
    "#{window_index}",
    "#{window_name}",
    "#{window_layout}",
    "#{pane_index}",
    "#{pane_id}",
    "#{pane_pid}",
    "#{pane_current_command}",
    "#{pane_current_path}",
    "#{pane_dead}",
    "#{window_activity}",
    "#{@mobimux-archived}",
    "#{session_created}",
    "#{@mobimux-fit}",
    "#{pane_tty}",
    "#{@mobimux-followups}",
    "#{@mobimux-idle-reprompt}",
    "#{@mobimux-followup}",
];

/// tmux's program file, found on `PATH` once rather than on every one of the many calls.
fn program() -> &'static std::path::Path {
    static TMUX: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    TMUX.get_or_init(|| crate::procs::find_program("tmux").unwrap_or_else(|| PathBuf::from("tmux")))
}

/// Creates the socket's parent folder with `0700` permissions when it does not exist yet (such as
/// `/tmp/tmux-<uid>` after a fresh reboot before any tmux server has run), matching `tmux -L` and
/// refusing a symlink or a folder owned by another user.
fn ensure_socket_dir(socket: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let Some(dir) = socket.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(dir)
                .with_context(|| format!("inspecting tmux socket folder {}", dir.display()))?;
            if !meta.is_dir() {
                bail!("tmux socket folder {} is not a directory", dir.display());
            }
            if meta.uid() != rustix::process::geteuid().as_raw() {
                bail!(
                    "tmux socket folder {} is not owned by this user",
                    dir.display()
                );
            }
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("creating tmux socket folder {}", dir.display())),
    }
}

/// The directory holding this user's tmux sockets.
pub fn socket_dir(uid: u32) -> PathBuf {
    let base = std::env::var_os("TMUX_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join(format!("tmux-{uid}"))
}

/// How many tmux commands one scan runs at once. Each holds two pipes while it runs, so a folder
/// of many servers (or of dead sockets) asked all at once could use up the open files every other
/// command needs.
pub const MAX_AT_ONCE: usize = 8;

/// How old a dead socket must be before it is removed: a starting server binds its socket a
/// moment before it listens, so a younger one that refuses may be a server on its way up.
const DEAD_SOCKET_AGE: Duration = Duration::from_secs(60);

/// A socket file's identity: a server started again on the same path makes a new file.
type FileId = (u64, std::time::SystemTime);

fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.ino(), meta.modified().ok()?))
}

/// Whether nothing listens on the socket: its server has ended and left the file behind. A busy
/// or slow server is not dead. A listener that has just closed can still accept a connection on
/// some systems, so a connect that succeeds is retried before the socket counts as live.
async fn refused(path: &Path) -> bool {
    for attempt in 0..3 {
        match tokio::time::timeout(
            Duration::from_secs(1),
            tokio::net::UnixStream::connect(path),
        )
        .await
        {
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => return true,
            Ok(Ok(_)) if attempt < 2 => tokio::time::sleep(Duration::from_millis(1)).await,
            _ => return false,
        }
    }
    false
}

/// The user's tmux sockets, kept across scans. A socket whose server failed a command and refuses
/// connections is dead: it is skipped until its file changes, and removed once it is old enough
/// and still refuses, as tmux itself removes a stale socket before starting a server on it.
pub struct Sockets {
    dir: PathBuf,
    /// Dead sockets by path: the file found dead, and whether removing it already failed (then it
    /// is only skipped).
    dead: std::collections::HashMap<PathBuf, (FileId, bool)>,
    min_age: Duration,
}

impl Sockets {
    pub fn new(dir: PathBuf) -> Self {
        Sockets {
            dir,
            dead: Default::default(),
            min_age: DEAD_SOCKET_AGE,
        }
    }

    /// Every socket in the folder but the dead ones, sorted. Removes dead ones old enough.
    pub async fn servers(&mut self) -> Vec<Server> {
        use std::os::unix::fs::FileTypeExt;
        let mut found: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .map(|dir| {
                dir.flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        self.dead.retain(|path, _| found.contains(path));
        let mut servers = Vec::new();
        for path in found {
            let Some(id) = file_id(&path) else { continue };
            let Some(&(dead_id, kept)) = self.dead.get(&path) else {
                servers.push(Server { socket: path });
                continue;
            };
            if dead_id != id {
                self.dead.remove(&path);
                servers.push(Server { socket: path });
                continue;
            }
            let age = id.1.elapsed().unwrap_or_default();
            if kept || age < self.min_age {
                continue;
            }
            if !refused(&path).await {
                // A server answers on it after all.
                self.dead.remove(&path);
                servers.push(Server { socket: path });
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    tracing::info!(socket = %path.display(), "removed a dead tmux socket");
                    self.dead.remove(&path);
                }
                Err(e) => {
                    tracing::warn!(socket = %path.display(), "removing a dead tmux socket: {e}");
                    self.dead.insert(path, (id, true));
                }
            }
        }
        servers
    }

    /// Notes that a command against `server` failed: its socket is dead if nothing listens on it.
    pub async fn failed(&mut self, server: &Server) {
        if refused(&server.socket).await
            && let Some(id) = file_id(&server.socket)
        {
            self.dead.insert(server.socket.clone(), (id, false));
        }
    }
}

/// Formats `(key, value)` environment pairs for tmux's `-e KEY=VALUE` option.
fn format_env_args(env: &[(&str, &str)]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(env.len());
    for &(key, value) in env {
        if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
            bail!("invalid environment variable name or value");
        }
        out.push(format!("{key}={value}"));
    }
    Ok(out)
}

impl Server {
    /// The socket file's name, used as the server's name in the UI and in pane keys.
    pub fn name(&self) -> String {
        self.socket
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Runs one tmux command and returns its standard output.
    pub async fn run(&self, args: &[&str]) -> Result<String> {
        self.run_with_input(args, None).await
    }

    /// A tmux command line for this server. `-u` says the client reads UTF-8 whatever the locale:
    /// without it, a mobimux started with none (launchd and cron set no `LANG`) gets every
    /// character outside printable ASCII back as `_`, the field separator included, and reads no
    /// panes at all.
    fn command(&self) -> Command {
        let mut cmd = Command::new(program());
        cmd.arg("-u").arg("-S").arg(&self.socket);
        cmd
    }

    /// Runs one tmux command with `input` on its standard input.
    pub async fn run_with_input(&self, args: &[&str], input: Option<&[u8]>) -> Result<String> {
        let mut cmd = self.command();
        cmd.args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().context("starting tmux")?;
        if let Some(data) = input {
            let mut stdin = child.stdin.take().context("tmux stdin")?;
            stdin.write_all(data).await?;
            drop(stdin);
        }
        let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .context("tmux timed out")??;
        if !out.status.success() {
            bail!(
                "tmux {}: {}",
                args.first().unwrap_or(&""),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Every pane on the server.
    pub async fn panes(&self) -> Result<Vec<PaneInfo>> {
        let format = PANE_FORMAT.join(&SEP.to_string());
        let out = self.run(&["list-panes", "-a", "-F", &format]).await?;
        Ok(out.lines().filter_map(parse_pane_line).collect())
    }

    /// The visible screen of a pane as plain text, with wrapped lines joined.
    pub async fn screen_text(&self, pane: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-J", "-t", pane]).await
    }

    /// The visible screen with colours, one row per line, plus the cursor and pane size.
    pub async fn screen_frame(&self, pane: &str) -> Result<Frame> {
        let out = self
            .run(&[
                "capture-pane",
                "-p",
                "-e",
                "-N",
                "-t",
                pane,
                ";",
                "display-message",
                "-p",
                "-t",
                pane,
                "#{cursor_x} #{cursor_y} #{pane_width} #{pane_height} #{cursor_flag} #{pane_in_mode}",
            ])
            .await?;
        let mut lines: Vec<&str> = out.split('\n').collect();
        // The output ends with a newline, so the last element is empty; the one before it is the
        // display-message line.
        if lines.last() == Some(&"") {
            lines.pop();
        }
        let meta = lines.pop().context("no pane metadata")?;
        let nums: Vec<u32> = meta
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect();
        if nums.len() < 5 {
            bail!("bad pane metadata: {meta}");
        }
        Ok(Frame {
            rows: lines.into_iter().map(str::to_string).collect(),
            cursor_x: nums[0],
            cursor_y: nums[1],
            width: nums[2],
            height: nums[3],
            cursor_visible: nums[4] == 1,
            in_mode: nums.get(5) == Some(&1),
        })
    }

    /// The pane's scrollback above the visible screen, with colours, oldest first.
    pub async fn history(&self, pane: &str, lines: u32) -> Result<String> {
        let start = format!("-{lines}");
        self.run(&[
            "capture-pane",
            "-p",
            "-e",
            "-S",
            &start,
            "-E",
            "-1",
            "-t",
            pane,
        ])
        .await
    }

    /// The last `lines` lines of the pane's history and its visible screen, plain, wrapped lines
    /// joined.
    pub async fn recent_text(&self, pane: &str, lines: u32) -> Result<String> {
        let start = format!("-{lines}");
        self.run(&["capture-pane", "-p", "-J", "-S", &start, "-t", pane])
            .await
    }

    /// Pastes `text` into the pane as one bracketed paste, as if the user pasted it.
    pub async fn paste(&self, pane: &str, text: &str) -> Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let buffer = format!("mobimux-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        self.run_with_input(&["load-buffer", "-b", &buffer, "-"], Some(text.as_bytes()))
            .await?;
        self.run(&["paste-buffer", "-p", "-d", "-b", &buffer, "-t", pane])
            .await?;
        Ok(())
    }

    /// Clears the pane's scrollback history. The visible screen is left to the caller.
    pub async fn clear_history(&self, pane: &str) -> Result<()> {
        self.run(&["clear-history", "-t", pane]).await.map(drop)
    }

    /// Sends named keys (tmux key names such as `Enter`, `Escape`, `BTab`, `C-c`).
    pub async fn send_keys(&self, pane: &str, keys: &[&str]) -> Result<()> {
        let mut args = vec!["send-keys", "-t", pane];
        args.extend_from_slice(keys);
        self.run(&args).await.map(drop)
    }

    /// Types literal text, one key per character.
    /// Presses the named key `times` times.
    pub async fn send_key_times(&self, pane: &str, key: &str, times: u32) -> Result<()> {
        let n = times.to_string();
        self.run(&["send-keys", "-t", pane, "-N", &n, key])
            .await
            .map(drop)
    }

    pub async fn send_literal(&self, pane: &str, text: &str) -> Result<()> {
        self.run(&["send-keys", "-t", pane, "-l", text])
            .await
            .map(drop)
    }

    /// Sends raw bytes, exactly as a terminal would.
    pub async fn send_bytes(&self, pane: &str, bytes: &[u8]) -> Result<()> {
        let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut args = vec!["send-keys", "-t", pane, "-H"];
        args.extend(hex.iter().map(String::as_str));
        self.run(&args).await.map(drop)
    }

    /// Creates a detached session running `argv` in `dir`, marked as owned by mobimux, with
    /// `env` set on the session and initial pane (`-e KEY=VALUE`) and the session `options` given.
    /// Its window is sized by tmux until a page fits it to its screen (`fit_window`). Returns the
    /// new session's id and pane id.
    pub async fn new_owned_session(
        &self,
        name: &str,
        dir: &Path,
        argv: &[String],
        env: &[(&str, &str)],
        options: &[(&str, &str)],
    ) -> Result<NewSession> {
        ensure_socket_dir(&self.socket)?;
        let env_args = format_env_args(env)?;
        let dir = dir.to_string_lossy();
        let mut args = vec![
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{session_id} #{pane_id}",
            "-s",
            name,
            "-c",
            &dir,
        ];
        for pair in &env_args {
            args.extend(["-e", pair.as_str()]);
        }
        args.push("--");
        args.extend(argv.iter().map(String::as_str));
        let out = self.run(&args).await?;
        let (session, pane) = out
            .trim()
            .split_once(' ')
            .context("tmux did not report the new session")?;
        self.set_session_option(session, OWNED_OPTION, "1").await?;
        for (option, value) in options {
            self.set_session_option(session, option, value).await?;
        }
        Ok(NewSession {
            session: session.to_string(),
            pane: pane.to_string(),
        })
    }

    /// Sets a session user option. Control characters become spaces, so the value reads back on
    /// one line of `list-panes`.
    pub async fn session_option(&self, session: &str, option: &str) -> Option<String> {
        self.run(&["show-options", "-v", "-t", session, option])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub async fn set_session_option(&self, session: &str, option: &str, value: &str) -> Result<()> {
        let value: String = value
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.run(&["set-option", "-t", session, option, &value])
            .await
            .map(drop)
    }

    /// Takes a session user option away.
    pub async fn unset_session_option(&self, session: &str, option: &str) -> Result<()> {
        self.run(&["set-option", "-u", "-t", session, option])
            .await
            .map(drop)
    }

    /// Sets mobimux's bell hook on a session, leaving the user's other hooks alone. The hook runs
    /// `shell_command` in the background; tmux stores the command as one argument.
    pub async fn set_bell_hook(&self, session_id: &str, shell_command: &str) -> Result<()> {
        let command = format!("run-shell -b \"{shell_command}\"");
        self.run(&["set-hook", "-t", session_id, BELL_HOOK, &command])
            .await
            .map(drop)
    }

    /// Removes mobimux's bell hook from a session.
    pub async fn unset_bell_hook(&self, session_id: &str) -> Result<()> {
        self.run(&["set-hook", "-u", "-t", session_id, BELL_HOOK])
            .await
            .map(drop)
    }

    /// Adds a detached window running `argv` with `env` set on its pane (`-e KEY=VALUE`),
    /// returning its pane id. When `name` is empty, tmux names the window automatically from what
    /// runs in it.
    pub async fn new_window(
        &self,
        session: &str,
        name: &str,
        dir: &Path,
        argv: &[String],
        env: &[(&str, &str)],
    ) -> Result<String> {
        let env_args = format_env_args(env)?;
        let target = format!("{session}:");
        let dir = dir.to_string_lossy();
        let mut args = vec!["new-window", "-d", "-P", "-F", "#{pane_id}", "-t", &target];
        if !name.is_empty() {
            args.extend(["-n", name]);
        }
        args.extend(["-c", &dir]);
        for pair in &env_args {
            args.extend(["-e", pair.as_str()]);
        }
        args.push("--");
        args.extend(argv.iter().map(String::as_str));
        let out = self.run(&args).await?;
        Ok(out.trim().to_string())
    }

    /// Splits the window holding `pane`, running only `argv` in the new pane with `env` set
    /// (`-e KEY=VALUE`).
    pub async fn split_window(
        &self,
        pane: &str,
        dir: &Path,
        argv: &[String],
        env: &[(&str, &str)],
    ) -> Result<String> {
        let env_args = format_env_args(env)?;
        let dir = dir.to_string_lossy();
        let mut args = vec![
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            pane,
            "-c",
            &dir,
        ];
        for pair in &env_args {
            args.extend(["-e", pair.as_str()]);
        }
        args.push("--");
        args.extend(argv.iter().map(String::as_str));
        let out = self.run(&args).await?;
        Ok(out.trim().to_string())
    }

    /// Reapplies a saved layout and window name, both addressed by tmux ids rather than a shell.
    pub async fn restore_window(&self, pane: &str, name: &str, layout: &str) -> Result<()> {
        self.run(&["rename-window", "-t", pane, "--", name]).await?;
        self.run(&["select-layout", "-t", pane, "--", layout])
            .await?;
        Ok(())
    }

    /// Renames a session.
    pub async fn rename_session(&self, session_id: &str, name: &str) -> Result<()> {
        self.run(&["rename-session", "-t", session_id, "--", name])
            .await
            .map(drop)
    }

    /// Breaks `pane` out of its window into a new session named `name`, leaving every other
    /// pane where it was. A short-lived placeholder makes the session (with `env` in its session
    /// environment); it is removed once the freed pane is in. The shell is never killed.
    pub async fn free_pane(
        &self,
        source_session: &str,
        pane: &str,
        name: &str,
        dir: &Path,
        env: &[(&str, &str)],
    ) -> Result<FreedPane> {
        let placeholder = self
            .new_owned_session(name, dir, &["sleep".into(), "300".into()], env, &[])
            .await?;
        let target = format!("{}:", placeholder.session);
        let broken = self
            .run(&["break-pane", "-d", "-s", pane, "-t", &target])
            .await;
        let panes = self
            .run(&[
                "list-panes",
                "-s",
                "-t",
                &placeholder.session,
                "-F",
                "#{pane_id} #{window_index}",
            ])
            .await;
        let window = panes.ok().and_then(|panes| {
            panes.lines().find_map(|line| {
                let (id, index) = line.split_once(' ')?;
                (id == pane).then(|| index.parse().ok())?
            })
        });
        let Some(window) = window else {
            // Clean up the placeholder only when the break failed and the shell is still in its
            // source session. If anything is uncertain, the shell is left alone.
            if broken.is_err() {
                let still_in_source = self
                    .run(&["list-panes", "-s", "-t", source_session, "-F", "#{pane_id}"])
                    .await
                    .is_ok_and(|panes| panes.lines().any(|id| id == pane));
                if still_in_source {
                    let _ = self.kill_session(&placeholder.session).await;
                }
            }
            return Err(match broken {
                Err(e) => e,
                Ok(_) => anyhow::anyhow!("tmux did not move the shell into its new session"),
            });
        };
        if let Err(e) = broken {
            tracing::warn!(session = %name, "tmux reported an error after freeing a pane: {e:#}");
        }
        if let Err(e) = self.run(&["kill-pane", "-t", &placeholder.pane]).await {
            tracing::warn!(session = %name, "could not remove the new session's placeholder: {e:#}");
        }
        Ok(FreedPane {
            session: placeholder.session,
            window,
        })
    }

    /// Moves the window holding `pane` into `session_id`, at the next free window index. The
    /// pane keeps running. Returns its index in the destination session.
    pub async fn move_window(&self, pane: &str, session_id: &str) -> Result<u32> {
        self.run(&[
            "move-window",
            "-d",
            "-s",
            pane,
            "-t",
            &format!("{session_id}:"),
        ])
        .await?;
        let out = self
            .run(&["display-message", "-p", "-t", pane, "#{window_index}"])
            .await?;
        out.trim()
            .parse()
            .context("tmux did not report the moved window")
    }

    /// Ends a session. Already being gone is success: ending a session also ends its asides, so a
    /// caller may name one that another end just took away.
    pub async fn kill_session(&self, session_id: &str) -> Result<()> {
        let result = self.run(&["kill-session", "-t", session_id]).await;
        if result.is_ok() || self.run(&["has-session", "-t", session_id]).await.is_err() {
            return Ok(());
        }
        result.map(drop)
    }

    /// Ends one pane (and its window if it was the last pane in it). Already being gone is
    /// success, matching `kill_session`.
    pub async fn kill_pane(&self, pane_id: &str) -> Result<()> {
        let result = self.run(&["kill-pane", "-t", pane_id]).await;
        // tmux exits 0 with empty output from `display-message -p -t <gone> #{pane_id}`, so
        // compare the printed id rather than checking only the exit status.
        if result.is_ok()
            || !matches!(
                self.run(&["display-message", "-p", "-t", pane_id, "#{pane_id}"])
                    .await,
                Ok(ref out) if out.trim() == pane_id
            )
        {
            return Ok(());
        }
        result.map(drop)
    }

    /// The window holding `pane`: how many panes it has, whether one is zoomed, mobimux's fit mark
    /// (`FIT_OPTION`), and its own `window-size` (empty when it follows the server's).
    async fn window_state(&self, pane: &str) -> Result<(u32, bool, String, String)> {
        let out = self
            .run(&[
                "display-message",
                "-p",
                "-t",
                pane,
                &format!("#{{window_panes}} #{{window_zoomed_flag}} #{{{FIT_OPTION}}}"),
                ";",
                "show-options",
                "-wqv",
                "-t",
                pane,
                "window-size",
            ])
            .await?;
        let mut lines = out.lines();
        let state = lines.next().context("no window state")?;
        let mut f = state.splitn(3, ' ');
        let panes = f
            .next()
            .and_then(|n| n.parse().ok())
            .context("no pane count")?;
        let zoomed = f.next() == Some("1");
        let mark = f.next().unwrap_or("").to_string();
        Ok((
            panes,
            zoomed,
            mark,
            lines.next().unwrap_or("").trim().to_string(),
        ))
    }

    /// Fits the window holding `pane` to a page's screen of `cols` by `rows`: zooms the pane if
    /// the window has others, so it fills the screen, and resizes the window, which keeps that size
    /// (tmux sets its `window-size` to `manual`) until `release_window`. The first fit marks the
    /// window with what to give back. Callers do not fit or release one window at once.
    pub async fn fit_window(&self, pane: &str, cols: u32, rows: u32) -> Result<()> {
        let (panes, zoomed, mark, window_size) = self.window_state(pane).await?;
        let zoom = panes > 1 && !zoomed;
        let mut mark = FitMark::parse(&mark).unwrap_or(FitMark {
            zoomed: false,
            window_size: (!window_size.is_empty()).then_some(window_size),
        });
        mark.zoomed |= zoom;
        let mark = mark.to_string();
        let (cols, rows) = (cols.to_string(), rows.to_string());
        let mut args = vec!["set-option", "-w", "-t", pane, FIT_OPTION, &mark, ";"];
        if zoom {
            args.extend(["resize-pane", "-Z", "-t", pane, ";"]);
        }
        args.extend(["resize-window", "-t", pane, "-x", &cols, "-y", &rows]);
        self.run(&args).await.map(drop)
    }

    /// Gives the window holding `pane` back as mobimux found it, as a terminal detaching would:
    /// its own `window-size` again (so it follows the terminals attached to it, or keeps its size
    /// while none is), and the pane unzoomed if mobimux zoomed it. Does nothing to a window
    /// mobimux has not fitted.
    pub async fn release_window(&self, pane: &str) -> Result<()> {
        let (_, zoomed, mark, _) = self.window_state(pane).await?;
        let Some(mark) = FitMark::parse(&mark) else {
            return Ok(());
        };
        let mut args = vec!["set-option", "-w", "-u", "-t", pane, FIT_OPTION, ";"];
        match &mark.window_size {
            Some(size) => args.extend(["set-option", "-w", "-t", pane, "window-size", size]),
            None => args.extend(["set-option", "-w", "-u", "-t", pane, "window-size"]),
        }
        if mark.zoomed && zoomed {
            args.extend([";", "resize-pane", "-Z", "-t", pane]);
        }
        self.run(&args).await.map(drop)
    }
}

/// What mobimux changed to fit a window, kept in the window's `FIT_OPTION` so it is given back even
/// after a restart: whether it zoomed the pane, and the window's own `window-size` before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FitMark {
    pub zoomed: bool,
    pub window_size: Option<String>,
}

impl FitMark {
    fn parse(s: &str) -> Option<FitMark> {
        let (zoomed, size) = s.split_once(' ')?;
        Some(FitMark {
            zoomed: zoomed == "zoomed",
            window_size: (size != "-").then(|| size.to_string()),
        })
    }
}

impl std::fmt::Display for FitMark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let zoomed = if self.zoomed { "zoomed" } else { "-" };
        write!(f, "{zoomed} {}", self.window_size.as_deref().unwrap_or("-"))
    }
}

/// A pane's visible screen at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub rows: Vec<String>,
    pub cursor_x: u32,
    pub cursor_y: u32,
    pub width: u32,
    pub height: u32,
    pub cursor_visible: bool,
    /// tmux is showing one of its own modes (copy, choose, clock), where the cursor is tmux's.
    pub in_mode: bool,
}

/// A shell's program name, as tmux reports it. A login shell's leading dash is ignored.
pub fn is_shell_command(command: &str) -> bool {
    let name = command
        .trim()
        .trim_start_matches('-')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "ash"
            | "ksh"
            | "mksh"
            | "pdksh"
            | "csh"
            | "tcsh"
            | "nu"
            | "xonsh"
            | "elvish"
            | "yash"
            | "posh"
            | "oil"
            | "osh"
            | "pwsh"
            | "powershell"
    )
}

/// Whether the pane's shell is the terminal's foreground process: a prompt rather than a command
/// it started. Background jobs do not matter, because they are not the foreground group.
pub fn at_shell_prompt(info: &PaneInfo) -> bool {
    if !is_shell_command(&info.command) || info.pane_pid == 0 {
        return false;
    }
    let Ok(pid) = i32::try_from(info.pane_pid).map(rustix::process::Pid::from_raw) else {
        return false;
    };
    let Some(pid) = pid else {
        return false;
    };
    let Ok(pgid) = rustix::process::getpgid(Some(pid)) else {
        return false;
    };
    foreground_group(&info.pane_tty).is_some_and(|foreground| foreground == pgid.as_raw_pid())
}

/// The terminal's foreground process group, as `ps` reports it for the tty. `tcgetpgrp` on a
/// freshly opened pty slave is refused on macOS (ENOTTY), while `ps` reads the same kernel value.
fn foreground_group(tty: &str) -> Option<i32> {
    let name = tty.strip_prefix("/dev/").unwrap_or(tty);
    if name.is_empty() {
        return None;
    }
    let out = std::process::Command::new("ps")
        .args(["-t", name, "-o", "tpgid="])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn parse_pane_line(line: &str) -> Option<PaneInfo> {
    let f: Vec<&str> = line.split(SEP).collect();
    if f.len() != PANE_FORMAT.len() {
        return None;
    }
    Some(PaneInfo {
        session_name: f[0].to_string(),
        session_id: f[1].to_string(),
        owned: f[2] == "1",
        window_index: f[3].parse().ok()?,
        window_name: f[4].to_string(),
        window_layout: f[5].to_string(),
        pane_index: f[6].parse().ok()?,
        pane_id: f[7].to_string(),
        pane_pid: f[8].parse().ok()?,
        command: f[9].to_string(),
        path: f[10].to_string(),
        dead: f[11] == "1",
        // Unknown means "maybe just now", so the screen is read again.
        activity: f[12].parse().unwrap_or(u64::MAX),
        archived: f[13] == "1",
        created: f[14].parse().unwrap_or(0),
        fitted: !f[15].is_empty(),
        pane_tty: f[16].to_string(),
        followups: serde_json::from_str(f[17]).unwrap_or_default(),
        idle: serde_json::from_str(f[18]).unwrap_or_default(),
        followup: serde_json::from_str(f[19]).ok(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_call_reads_tmux_as_utf8() {
        let server = Server {
            socket: PathBuf::from("/tmp/tmux-1/default"),
        };
        let cmd = server.command();
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert_eq!(args, ["-u", "-S", "/tmp/tmux-1/default"]);
    }

    #[test]
    fn parses_a_pane_line() {
        let line = [
            "work",
            "$1",
            "1",
            "0",
            "zsh",
            "layout",
            "0",
            "%3",
            "123",
            "claude",
            "/home/u/p",
            "0",
            "1796431846",
            "1",
            "1796420000",
            "",
            "/dev/ttys001",
            "",
            "",
            "",
        ]
        .join(&SEP.to_string());
        let p = parse_pane_line(&line).unwrap();
        assert_eq!(p.session_name, "work");
        assert!(p.owned);
        assert_eq!(p.pane_id, "%3");
        assert_eq!(p.pane_pid, 123);
        assert!(!p.dead);
        assert_eq!(p.activity, 1_796_431_846);
        assert!(p.archived);
        assert_eq!(p.created, 1_796_420_000);
        assert!(!p.fitted);
        assert_eq!(p.pane_tty, "/dev/ttys001");
    }

    #[test]
    fn recognises_shell_programs() {
        for name in ["bash", "-zsh", "/opt/homebrew/bin/fish", "ksh", "pwsh"] {
            assert!(is_shell_command(name), "{name}");
        }
        for name in ["vim", "node", "ssh", "tmux", ""] {
            assert!(!is_shell_command(name), "{name}");
        }
    }

    #[test]
    fn a_fit_mark_says_what_to_give_back() {
        let mark = FitMark {
            zoomed: true,
            window_size: None,
        };
        assert_eq!(mark.to_string(), "zoomed -");
        assert_eq!(FitMark::parse("zoomed -"), Some(mark));
        let mark = FitMark {
            zoomed: false,
            window_size: Some("largest".into()),
        };
        assert_eq!(mark.to_string(), "- largest");
        assert_eq!(FitMark::parse("- largest"), Some(mark));
        assert_eq!(FitMark::parse(""), None);
    }

    /// A short private folder, removed with everything in it when dropped: a test's tmux server
    /// lives here, out of the sight of the user's own mobimux, which watches their socket folder.
    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(name: &str) -> Self {
            let dir = PathBuf::from(format!("/tmp/mobimux-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            ScratchDir(dir)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A socket file nothing listens on, as an ended server leaves behind.
    fn dead_socket(path: &Path) {
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
    }

    #[tokio::test]
    async fn a_dead_socket_is_skipped_then_removed() {
        let dir = ScratchDir::new("dead");
        let path = dir.0.join("gone");
        dead_socket(&path);
        let mut sockets = Sockets::new(dir.0.clone());
        let servers = sockets.servers().await;
        assert_eq!(servers.len(), 1);
        sockets.failed(&servers[0]).await;
        // Too young to be sure of: skipped, but kept.
        assert!(sockets.servers().await.is_empty());
        assert!(path.exists());
        sockets.min_age = Duration::ZERO;
        assert!(sockets.servers().await.is_empty());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_listening_socket_is_never_dead() {
        let dir = ScratchDir::new("live");
        let path = dir.0.join("up");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let mut sockets = Sockets::new(dir.0.clone());
        sockets.min_age = Duration::ZERO;
        let servers = sockets.servers().await;
        sockets.failed(&servers[0]).await;
        assert_eq!(sockets.servers().await.len(), 1);
        assert!(path.exists());
    }

    #[tokio::test]
    async fn a_server_started_again_on_a_dead_socket_is_asked_again() {
        let dir = ScratchDir::new("again");
        let path = dir.0.join("back");
        dead_socket(&path);
        let mut sockets = Sockets::new(dir.0.clone());
        let servers = sockets.servers().await;
        sockets.failed(&servers[0]).await;
        assert!(sockets.servers().await.is_empty());
        // A new server makes a new socket file in its place. Bind alongside the dead socket before
        // replacing it so Linux cannot immediately reuse the same inode in the same mtime tick.
        let replacement = dir.0.join("back-new");
        let _listener = std::os::unix::net::UnixListener::bind(&replacement).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert_eq!(sockets.servers().await.len(), 1);
    }

    #[test]
    fn a_shell_prompt_is_when_the_shell_is_the_foreground_process() {
        let dir = ScratchDir::new("prompt");
        let socket = dir.0.join("s");
        struct KillServer(PathBuf);
        impl Drop for KillServer {
            fn drop(&mut self) {
                let _ = std::process::Command::new("tmux")
                    .arg("-S")
                    .arg(&self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let server_guard = KillServer(socket.clone());
        let ok = std::process::Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .args(["new-session", "-d", "-s", "probe", "sh"])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let server = Server { socket };
        let rt = tokio::runtime::Runtime::new().unwrap();
        // tmux answers before the pane's child has exec'd the shell, so wait for the state
        // instead of reading it once. `sleep` and Ctrl-C likewise take a moment to show.
        let wait_for = |want: bool| {
            let mut pane = rt.block_on(server.panes()).unwrap().remove(0);
            let reached = crate::testutil::until_sync(std::time::Duration::from_secs(10), || {
                pane = rt.block_on(server.panes()).unwrap().remove(0);
                at_shell_prompt(&pane) == want
            });
            assert!(
                reached,
                "timed out waiting for at_shell_prompt={want}: {pane:?}"
            );
            pane
        };
        let pane = wait_for(true);
        rt.block_on(server.send_literal(&pane.pane_id, "sleep 20"))
            .unwrap();
        rt.block_on(server.send_keys(&pane.pane_id, &["Enter"]))
            .unwrap();
        let pane = wait_for(false);
        rt.block_on(server.send_keys(&pane.pane_id, &["C-c"]))
            .unwrap();
        wait_for(true);
        drop(server_guard);
    }

    #[test]
    fn rejects_a_short_line() {
        assert!(parse_pane_line("a\u{1f}b").is_none());
    }

    #[tokio::test]
    async fn new_owned_session_creates_missing_socket_dir_for_tmux() {
        use std::os::unix::fs::PermissionsExt;
        let base = ScratchDir::new("reboot-sockdir");
        let uid = rustix::process::getuid().as_raw();
        let sock_dir = base.0.join(format!("tmux-{uid}"));
        assert!(!sock_dir.exists());
        let socket = sock_dir.join("default");
        struct KillServer(PathBuf);
        impl Drop for KillServer {
            fn drop(&mut self) {
                let _ = std::process::Command::new("tmux")
                    .arg("-S")
                    .arg(&self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let _guard = KillServer(socket.clone());
        let server = Server { socket };
        let created = server
            .new_owned_session("boot", &base.0, &["sleep".into(), "60".into()], &[], &[])
            .await
            .unwrap();
        assert!(!created.session.is_empty());
        let mode = std::fs::symlink_metadata(&sock_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        // Plain `tmux -L default` (without `-S`) must accept the folder mobimux created.
        let out = std::process::Command::new("tmux")
            .env("TMUX_TMPDIR", &base.0)
            .args(["-L", "default", "list-sessions", "-F", "#{session_name}"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tmux -L rejected mobimux's socket dir: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "boot");
    }

    #[test]
    fn ensure_socket_dir_rejects_symlink() {
        let base = ScratchDir::new("symlink-sockdir");
        let real = base.0.join("real");
        std::fs::create_dir(&real).unwrap();
        let link = base.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(ensure_socket_dir(&link.join("default")).is_err());
    }

    #[test]
    fn format_env_args_rejects_invalid_entries() {
        assert_eq!(
            format_env_args(&[("MOBIMUX_TEST_ENV", "1"), ("EMPTY", "")]).unwrap(),
            ["MOBIMUX_TEST_ENV=1", "EMPTY="]
        );
        assert!(format_env_args(&[("", "1")]).is_err());
        assert!(format_env_args(&[("A=B", "1")]).is_err());
        assert!(format_env_args(&[("A\0B", "1")]).is_err());
        assert!(format_env_args(&[("A", "a\0b")]).is_err());
    }

    #[tokio::test]
    async fn pane_creation_applies_env_without_mutating_existing_session_env() {
        let base = ScratchDir::new("pane-env");
        let socket = base.0.join("s");
        struct KillServer(PathBuf);
        impl Drop for KillServer {
            fn drop(&mut self) {
                let _ = std::process::Command::new("tmux")
                    .arg("-S")
                    .arg(&self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let _guard = KillServer(socket.clone());
        let server = Server { socket };
        let env = [("MOBIMUX_TEST_ENV", "1")];
        let dump = |name: &str| {
            let out = base.0.join(name);
            let argv = vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf '%s' \"$MOBIMUX_TEST_ENV\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; exec sleep 60"
                    .to_string(),
                "sh".to_string(),
                out.to_string_lossy().into_owned(),
            ];
            (out, argv)
        };

        // A mobimux-created session sets env on both the initial pane and the session environment
        // so later windows inherit it too.
        let (owned_out, owned_argv) = dump("owned.txt");
        let owned = server
            .new_owned_session("owned", &base.0, &owned_argv, &env, &[])
            .await
            .unwrap();
        let (inherited_out, inherited_argv) = dump("inherited.txt");
        let _inherited_pane = server
            .new_window(&owned.session, "", &base.0, &inherited_argv, &[])
            .await
            .unwrap();

        // A user-created session (started without -e) keeps its own session environment clean when
        // mobimux adds a window or split with -e, while those new panes still receive the env.
        server
            .run(&[
                "new-session",
                "-d",
                "-s",
                "attached",
                "-c",
                &base.0.to_string_lossy(),
                "--",
                "sleep",
                "60",
            ])
            .await
            .unwrap();
        let attached_pane = server
            .panes()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.session_name == "attached")
            .unwrap()
            .pane_id;
        let (win_out, win_argv) = dump("win.txt");
        let _win_pane = server
            .new_window("attached", "sh", &base.0, &win_argv, &env)
            .await
            .unwrap();
        let (split_out, split_argv) = dump("split.txt");
        let _split_pane = server
            .split_window(&attached_pane, &base.0, &split_argv, &env)
            .await
            .unwrap();

        let wait_file = |path: PathBuf| async move {
            for _ in 0..100 {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    return Some(text);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            None
        };

        assert_eq!(wait_file(owned_out).await.as_deref(), Some("1"));
        assert_eq!(wait_file(inherited_out).await.as_deref(), Some("1"));
        assert_eq!(wait_file(win_out).await.as_deref(), Some("1"));
        assert_eq!(wait_file(split_out).await.as_deref(), Some("1"));

        let attached_env = server
            .run(&["show-environment", "-t", "attached"])
            .await
            .unwrap();
        assert!(
            !attached_env
                .lines()
                .any(|l| l.starts_with("MOBIMUX_TEST_ENV=")),
            "new-window/split-window -e must not alter an existing session's environment"
        );
    }
}
