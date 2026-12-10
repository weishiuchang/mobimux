//! Shell bells as notifications: tmux's session-local `alert-bell` hook runs the `mobimux bell`
//! command, which leaves a datagram on this server's private socket. The hook is installed only
//! for terminal sessions (no supported agent) that a browser wants bells from, and remembered so
//! it can be removed again, including after a restart.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::monitor::pane_key;
use crate::push::{Kind, Note};
use crate::store::session_key;
use crate::tmux::Server;

/// One session's hook, as remembered in `bell-hooks.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Hooked {
    server: PathBuf,
    session: String,
    command: String,
}

/// The hooks mobimux set, so they can be changed or removed after a restart.
#[derive(Default, Serialize, Deserialize)]
pub struct Hooks {
    #[serde(skip)]
    path: PathBuf,
    #[serde(default)]
    installed: Vec<Hooked>,
}

impl Hooks {
    /// Reads the hooks remembered beside the state file. None remembered if it cannot be read.
    pub fn open(store: &crate::store::Store) -> Self {
        let path = store.path().with_file_name("bell-hooks.json");
        let mut hooks: Self = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        hooks.path = path;
        hooks
    }

    /// Saves the list, or removes the file when no hooks are set.
    fn save(&self) {
        if self.installed.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        let Ok(json) = serde_json::to_vec_pretty(self) else {
            return;
        };
        if std::fs::write(&self.path, json).is_ok() {
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
    }

    fn find(&self, server: &Path, session: &str) -> Option<&Hooked> {
        self.installed
            .iter()
            .find(|h| h.server == server && h.session == session)
    }
}

/// What the tmux hook tells the running server.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BellEvent {
    pub server: PathBuf,
    pub session: String,
    pub pane: String,
}

/// `mobimux bell`: leaves one event on the server's socket. A failure is silent: the hook runs
/// while mobimux may be stopped, and there is nothing useful to tell a terminal.
pub fn send(socket: &Path, event: &BellEvent) -> Result<()> {
    let data = serde_json::to_vec(event)?;
    let sender = std::os::unix::net::UnixDatagram::unbound()?;
    sender.send_to(&data, socket)?;
    Ok(())
}

/// Receives bell events for as long as the server runs.
pub async fn serve(app: Arc<App>, dir: PathBuf) {
    let path = dir.join("bell.sock");
    let _ = std::fs::remove_file(&path);
    let socket = match tokio::net::UnixDatagram::bind(&path) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("no bell socket at {}: {e:#}", path.display());
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let mut buf = vec![0u8; 4096];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((n, _)) => {
                if let Ok(event) = serde_json::from_slice::<BellEvent>(&buf[..n]) {
                    deliver(&app, event);
                }
            }
            Err(e) => {
                tracing::debug!("bell socket: {e:#}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

/// Sends a bell to the browsers that want one from this session. Only terminal sessions: a
/// session with a supported agent is not a shell, and its own notifications are the agent's.
fn deliver(app: &Arc<App>, event: BellEvent) {
    let Some(push) = &app.push else {
        return;
    };
    let panes = app.panes();
    let mut found = None;
    for rec in panes.values() {
        if rec.tmux_pane().server.socket != event.server || rec.info.id != event.session {
            continue;
        }
        if rec.agent.is_some() {
            return;
        }
        if rec.tmux_pane().pane.pane_id == event.pane {
            found = Some(rec.clone());
            break;
        }
        found.get_or_insert_with(|| rec.clone());
    }
    let Some(rec) = found else {
        return;
    };
    let session = session_key(&rec.tmux_pane().server.name(), &rec.info.name);
    push.notify(
        Note {
            kind: Kind::Bell,
            pane: pane_key(&rec.tmux_pane().server, &rec.tmux_pane().pane.pane_id),
            title: rec.info.name.clone(),
            body: "Terminal bell".into(),
            agent: "shell".into(),
            repeats_reply: false,
            dialog: None,
            url: None,
        },
        Some(&session),
    );
}

/// Installs and removes bell hooks to match what browsers want now. Called by the monitor after
/// each scan; it only runs tmux commands when something changed.
pub async fn sync_hooks(app: &Arc<App>) {
    let mut hooks = app.bell_hooks.lock().await;
    let panes = app.panes();
    // (server, session id) -> (session name, no pane has a supported agent)
    let mut sessions: HashMap<(PathBuf, String), (String, bool)> = HashMap::new();
    for rec in panes.values() {
        let entry = sessions
            .entry((rec.tmux_pane().server.socket.clone(), rec.info.id.clone()))
            .or_insert_with(|| (rec.info.name.clone(), true));
        entry.1 &= rec.agent.is_none();
    }
    let Some(exe) = std::env::current_exe().ok() else {
        return;
    };
    let bell_socket = app.store.path().with_file_name("bell.sock");
    let desired = || hook_command(&exe, &bell_socket);
    let mut changed = false;

    // Hooks remembered from before: keep wanted ones (updating the command if it changed), take
    // away the rest. A session that ended took its hook with it.
    let before = hooks.installed.clone();
    for old in before {
        let key = (old.server.clone(), old.session.clone());
        let still = sessions.get(&key);
        let want = still.is_some_and(|(name, shell)| {
            let server = Server {
                socket: old.server.clone(),
            };
            *shell
                && app
                    .push
                    .as_ref()
                    .is_some_and(|p| p.wants_bell(&session_key(&server.name(), name)))
        });
        let wanted_command = if want { Some(desired()) } else { None };
        match wanted_command {
            Some(command) if command == old.command => {}
            Some(command) => {
                let server = Server {
                    socket: old.server.clone(),
                };
                match server.set_bell_hook(&old.session, &command).await {
                    Ok(()) => {
                        if let Some(h) = hooks
                            .installed
                            .iter_mut()
                            .find(|h| h.server == old.server && h.session == old.session)
                        {
                            h.command = command;
                            changed = true;
                        }
                    }
                    Err(e) => tracing::warn!("could not update a bell hook: {e:#}"),
                }
            }
            None => {
                let server = Server {
                    socket: old.server.clone(),
                };
                if let Err(e) = server.unset_bell_hook(&old.session).await {
                    tracing::debug!("could not remove a bell hook: {e:#}");
                }
                hooks
                    .installed
                    .retain(|h| !(h.server == old.server && h.session == old.session));
                changed = true;
            }
        }
    }

    // Newly wanted sessions.
    for ((server_path, session), (name, shell)) in &sessions {
        let server = Server {
            socket: server_path.clone(),
        };
        let want = *shell
            && app
                .push
                .as_ref()
                .is_some_and(|p| p.wants_bell(&session_key(&server.name(), name)));
        if !want || hooks.find(server_path, session).is_some() {
            continue;
        }
        let command = desired();
        match server.set_bell_hook(session, &command).await {
            Ok(()) => {
                hooks.installed.push(Hooked {
                    server: server_path.clone(),
                    session: session.clone(),
                    command,
                });
                changed = true;
            }
            Err(e) => tracing::warn!("could not set a bell hook on {name}: {e:#}"),
        }
    }
    if changed {
        hooks.save();
    }
}

/// The shell command the tmux hook runs in the background: the session and pane the bell was in.
/// tmux formats are substituted before the shell runs, so `#{session_id}` (which starts with `$`)
/// is single-quoted against shell expansion.
fn hook_command(exe: &Path, bell_socket: &Path) -> String {
    format!(
        "{} bell --socket {} --server '#{{socket_path}}' --session '#{{session_id}}' --pane '#{{pane_id}}'",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(&bell_socket.to_string_lossy()),
    )
}

/// Quotes one argument for the `/bin/sh` tmux uses for `run-shell`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_commands_are_quoted_and_named() {
        let cmd = hook_command(
            Path::new("/Users/me/.local/bin/mobimux"),
            Path::new("/Users/me/.local/state/mobimux/bell.sock"),
        );
        assert_eq!(
            cmd,
            "'/Users/me/.local/bin/mobimux' bell --socket '/Users/me/.local/state/mobimux/bell.sock' --server '#{socket_path}' --session '#{session_id}' --pane '#{pane_id}'"
        );
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
        assert!(crate::tmux::BELL_HOOK.starts_with("alert-bell["));
    }

    #[test]
    fn events_round_trip() {
        let event = BellEvent {
            server: PathBuf::from("/tmp/tmux-501/default"),
            session: "$3".into(),
            pane: "%4".into(),
        };
        let json = serde_json::to_vec(&event).unwrap();
        let back: BellEvent = serde_json::from_slice(&json).unwrap();
        assert_eq!(back.session, "$3");
        assert_eq!(back.pane, "%4");
    }

    #[test]
    fn hooks_file_is_private_and_removes_itself_when_empty() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mobimux-bell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::open(&dir.join("state.json"));
        let mut hooks = Hooks::open(&store);
        hooks.path = dir.join("bell-hooks.json");
        hooks.installed.push(Hooked {
            server: PathBuf::from("/tmp/tmux/default"),
            session: "$1".into(),
            command: "true".into(),
        });
        hooks.save();
        let mode = std::fs::metadata(&hooks.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(Hooks::open(&store).installed.len(), 1);
        hooks.installed.clear();
        hooks.save();
        assert!(!hooks.path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
