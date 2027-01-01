//! An hourly, topology-change journal of tmux sessions, and explicit recovery from a snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::connector::Session;
use crate::store::{SessionFollowups, Store};

const DEBOUNCE: Duration = Duration::from_secs(5);
const MIN_INTERVAL: u64 = 3600;
const MAX_SNAPSHOTS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupOutcome {
    Saved,
    Unchanged,
    Empty,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: u64,
    pub servers: Vec<SnapshotServer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotServer {
    pub name: String,
    pub sessions: Vec<SnapshotSession>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotSession {
    pub name: String,
    pub owned: bool,
    pub archived: bool,
    pub labels: Vec<String>,
    pub pinned: bool,
    #[serde(default)]
    pub jarvis_open: Option<bool>,
    pub followups: SessionFollowups,
    pub reviewer: bool,
    pub aside: bool,
    pub windows: Vec<SnapshotWindow>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotWindow {
    pub index: u32,
    pub name: String,
    pub layout: String,
    pub panes: Vec<SnapshotPane>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotPane {
    pub index: u32,
    pub cwd: PathBuf,
    /// Present only for an agent whose plugin and transcript were both verified live.
    pub agent: Option<SnapshotAgent>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapshotAgent {
    pub agent_id: String,
    pub transcript: PathBuf,
    pub model: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    snapshots: Vec<Snapshot>,
}

/// How often to re-check unchanged topology once the latest saved snapshot is older than
/// `MIN_INTERVAL`, avoiding per-tick work on steady-state servers while still catching changes
/// well within a minute.
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(30);
const CANONICAL_CACHE_MAX: usize = 256;

pub struct Journal {
    path: PathBuf,
    saved: Saved,
    pending: Option<(Snapshot, Instant)>,
    written: Vec<u8>,
    dismissed: Option<u64>,
    last_observed: Option<Instant>,
    canonical_cache: HashMap<PathBuf, PathBuf>,
}

impl Journal {
    pub fn open(path: &Path) -> Self {
        let bytes = std::fs::read(path).unwrap_or_default();
        let saved = serde_json::from_slice(&bytes).unwrap_or_default();
        Journal {
            path: path.to_path_buf(),
            saved,
            pending: None,
            written: bytes,
            dismissed: None,
            last_observed: None,
            canonical_cache: HashMap::new(),
        }
    }

    /// Records a snapshot at most once an hour and only when the tmux topology changed from the
    /// previous saved snapshot. An empty scan never replaces the last useful snapshot, so a host
    /// or tmux restart cannot erase recovery information.
    pub fn observe(
        &mut self,
        panes: &HashMap<String, crate::monitor::PaneRec>,
        store: &Store,
        now: SystemTime,
        tick: Instant,
    ) {
        if panes.is_empty() {
            return;
        }
        if self.pending.is_none() {
            if self
                .saved
                .snapshots
                .last()
                .is_some_and(|last| unix(now).saturating_sub(last.at) < MIN_INTERVAL)
            {
                return;
            }
            if self
                .last_observed
                .is_some_and(|last| tick.duration_since(last) < IDLE_CHECK_INTERVAL)
            {
                return;
            }
        }
        let snapshot = snapshot_of(panes, store, now, &mut self.canonical_cache);
        self.observe_snapshot(snapshot, tick);
    }

    fn observe_snapshot(&mut self, snapshot: Snapshot, tick: Instant) {
        if snapshot.servers.is_empty() {
            return;
        }
        if let Some(last) = self.saved.snapshots.last() {
            if last.servers == snapshot.servers {
                self.pending = None;
                self.last_observed = Some(tick);
                return;
            }
            if snapshot.at.saturating_sub(last.at) < MIN_INTERVAL {
                self.pending = None;
                return;
            }
        }
        if self.pending.as_ref().is_some_and(|(pending, changed)| {
            pending.servers == snapshot.servers && tick.duration_since(*changed) >= DEBOUNCE
        }) {
            self.flush();
            return;
        }
        match &mut self.pending {
            Some((pending, changed)) if pending.servers != snapshot.servers => {
                *pending = snapshot;
                *changed = tick;
            }
            Some(_) => {}
            None => self.pending = Some((snapshot, tick)),
        }
    }

    pub fn flush(&mut self) {
        let Some((snapshot, changed)) = self.pending.take() else {
            return;
        };
        if snapshot.servers.is_empty() {
            return;
        }
        if let Some(last) = self.saved.snapshots.last()
            && (last.servers == snapshot.servers
                || snapshot.at.saturating_sub(last.at) < MIN_INTERVAL)
        {
            return;
        }
        let before = self.saved.snapshots.clone();
        self.saved.snapshots.push(snapshot.clone());
        trim(&mut self.saved.snapshots);
        let Ok(bytes) = serde_json::to_vec_pretty(&self.saved) else {
            return;
        };
        if bytes == self.written {
            return;
        }
        match crate::store::write_private(&self.path, &bytes) {
            Ok(()) => self.written = bytes,
            Err(e) => {
                self.saved.snapshots = before;
                self.pending = Some((snapshot, changed));
                tracing::warn!(path = %self.path.display(), "recovery journal not saved: {e:#}");
            }
        }
    }

    /// Saves the current tmux topology immediately, bypassing the hourly interval and settle
    /// window. Unchanged topologies write nothing; empty scans never overwrite saved history.
    pub fn backup_now(
        &mut self,
        panes: &HashMap<String, crate::monitor::PaneRec>,
        store: &Store,
        now: SystemTime,
        tick: Instant,
    ) -> Result<BackupOutcome> {
        if panes.is_empty() {
            return Ok(BackupOutcome::Empty);
        }
        let snapshot = snapshot_of(panes, store, now, &mut self.canonical_cache);
        self.backup_snapshot(snapshot, tick)
    }

    fn backup_snapshot(&mut self, mut snapshot: Snapshot, tick: Instant) -> Result<BackupOutcome> {
        if snapshot.servers.is_empty() {
            return Ok(BackupOutcome::Empty);
        }
        self.pending = None;
        self.last_observed = Some(tick);
        if let Some(last) = self.saved.snapshots.last() {
            if last.servers == snapshot.servers {
                return Ok(BackupOutcome::Unchanged);
            }
            if snapshot.at <= last.at {
                snapshot.at = last.at.saturating_add(1);
            }
        }
        let before = self.saved.snapshots.clone();
        self.saved.snapshots.push(snapshot);
        trim(&mut self.saved.snapshots);
        let bytes =
            serde_json::to_vec_pretty(&self.saved).context("serialize recovery snapshots")?;
        if bytes != self.written
            && let Err(e) = crate::store::write_private(&self.path, &bytes)
        {
            self.saved.snapshots = before;
            return Err(e);
        }
        self.written = bytes;
        Ok(BackupOutcome::Saved)
    }

    pub fn snapshots(&self) -> Vec<Snapshot> {
        let len = self.saved.snapshots.len();
        self.saved.snapshots[len.saturating_sub(MAX_SNAPSHOTS)..].to_vec()
    }

    pub fn last_session_for(&self, transcript: &Path) -> Option<String> {
        let wanted = crate::restore::canonical(transcript);
        self.saved.snapshots.iter().rev().find_map(|snapshot| {
            snapshot.servers.iter().find_map(|server| {
                server.sessions.iter().find_map(|session| {
                    session.windows.iter().find_map(|window| {
                        window.panes.iter().find_map(|pane| {
                            let agent = pane.agent.as_ref()?;
                            (crate::restore::canonical(&agent.transcript) == wanted)
                                .then(|| session.name.clone())
                        })
                    })
                })
            })
        })
    }

    /// Maps each remembered canonical transcript path to its most recent tmux session name once,
    /// avoiding repeated snapshot walks and canonicalization calls when listing past sessions.
    pub fn last_sessions(&self) -> HashMap<PathBuf, String> {
        let mut names = HashMap::new();
        for snapshot in self.saved.snapshots.iter().rev() {
            for server in &snapshot.servers {
                for session in &server.sessions {
                    for window in &session.windows {
                        for pane in &window.panes {
                            let Some(agent) = pane.agent.as_ref() else {
                                continue;
                            };
                            names
                                .entry(crate::restore::canonical(&agent.transcript))
                                .or_insert_with(|| session.name.clone());
                        }
                    }
                }
            }
        }
        names
    }

    /// A saved non-empty snapshot with no live panes means the host or tmux may have restarted.
    pub fn offer(&self, live_panes: usize) -> bool {
        if live_panes != 0 {
            return false;
        }
        let Some(latest) = self.saved.snapshots.last() else {
            return false;
        };
        !latest.servers.is_empty() && self.dismissed != Some(latest.at)
    }

    pub fn dismiss(&mut self) {
        self.dismissed = self.saved.snapshots.last().map(|s| s.at);
    }
}

fn unix(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn snapshot_of(
    panes: &HashMap<String, crate::monitor::PaneRec>,
    store: &Store,
    now: SystemTime,
    canonical_cache: &mut HashMap<PathBuf, PathBuf>,
) -> Snapshot {
    if canonical_cache.len() > CANONICAL_CACHE_MAX {
        canonical_cache.clear();
    }
    let mut servers: BTreeMap<String, BTreeMap<String, Vec<&Session>>> = BTreeMap::new();
    let mut records: Vec<&Session> = panes.values().collect();
    records.sort_by_key(|rec| {
        (
            rec.tmux_pane().server.name(),
            rec.info.name.clone(),
            rec.tmux_pane().pane.window_index,
            rec.tmux_pane().pane.pane_index,
        )
    });
    for rec in records {
        servers
            .entry(rec.tmux_pane().server.name())
            .or_default()
            .entry(rec.info.name.clone())
            .or_default()
            .push(rec);
    }
    Snapshot {
        at: unix(now),
        servers: servers
            .into_iter()
            .map(|(name, sessions)| SnapshotServer {
                name,
                sessions: sessions
                    .into_iter()
                    .map(|(name, panes)| {
                        let first = panes[0];
                        let key = &first.info.labels_key;
                        let mut windows: BTreeMap<u32, Vec<&Session>> = BTreeMap::new();
                        for rec in panes {
                            windows
                                .entry(rec.tmux_pane().pane.window_index)
                                .or_default()
                                .push(rec);
                        }
                        SnapshotSession {
                            name,
                            owned: first.info.owned,
                            archived: first.info.archived,
                            labels: store.session_labels(key),
                            pinned: store.pinned(key),
                            jarvis_open: store.jarvis_open(key),
                            followups: first.info.followups.clone(),
                            reviewer: first.info.followup.is_some(),
                            aside: first.info.aside.is_some(),
                            windows: windows
                                .into_iter()
                                .map(|(index, panes)| SnapshotWindow {
                                    index,
                                    name: panes[0].tmux_pane().pane.window_name.clone(),
                                    layout: panes[0].tmux_pane().pane.window_layout.clone(),
                                    panes: panes
                                        .into_iter()
                                        .map(|rec| SnapshotPane {
                                            index: rec.tmux_pane().pane.pane_index,
                                            cwd: PathBuf::from(&rec.tmux_pane().pane.path),
                                            agent: rec.agent.as_ref().and_then(|agent| {
                                                Some(SnapshotAgent {
                                                    agent_id: agent
                                                        .plugin
                                                        .as_ref()?
                                                        .id()
                                                        .to_string(),
                                                    transcript: {
                                                        let raw = agent.transcript()?;
                                                        canonical_cache
                                                            .entry(raw.to_path_buf())
                                                            .or_insert_with(|| {
                                                                crate::restore::canonical(raw)
                                                            })
                                                            .clone()
                                                    },
                                                    model: agent.model.clone(),
                                                })
                                            }),
                                        })
                                        .collect(),
                                })
                                .collect(),
                        }
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Keeps only the most recent `MAX_SNAPSHOTS` snapshots.
fn trim(snapshots: &mut Vec<Snapshot>) {
    let excess = snapshots.len().saturating_sub(MAX_SNAPSHOTS);
    if excess > 0 {
        snapshots.drain(..excess);
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Choice {
    pub server: String,
    pub name: String,
    pub new_name: String,
}

#[derive(Serialize)]
pub struct Outcome {
    pub server: String,
    pub name: String,
    pub pane: Option<String>,
    pub terminal: bool,
    pub error: Option<String>,
}

struct RecoveredPane {
    pane: String,
    terminal: bool,
}

struct RecoveryResumes<'a> {
    app: &'a App,
    paths: Vec<PathBuf>,
    keep: bool,
}

impl<'a> RecoveryResumes<'a> {
    fn new(app: &'a App) -> Self {
        RecoveryResumes {
            app,
            paths: Vec::new(),
            keep: false,
        }
    }

    fn track(&mut self, path: PathBuf) {
        self.paths.push(path);
    }

    fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for RecoveryResumes<'_> {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let mut resuming = self.app.resuming.lock().unwrap_or_else(|e| e.into_inner());
        for path in &self.paths {
            resuming.remove(path);
        }
    }
}

pub async fn recover(app: &Arc<App>, at: u64, choices: Vec<Choice>) -> Vec<Outcome> {
    let snapshot = app
        .recovery
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .snapshots()
        .into_iter()
        .rfind(|s| s.at <= at);
    let Some(snapshot) = snapshot else {
        return choices
            .into_iter()
            .map(|c| Outcome {
                server: c.server,
                name: c.name,
                pane: None,
                terminal: false,
                error: Some("No snapshot exists at or before that time".into()),
            })
            .collect();
    };
    let mut used_names: HashSet<(String, String)> = app
        .panes()
        .values()
        .map(|rec| (rec.tmux_pane().server.name(), rec.info.name.clone()))
        .collect();
    let mut outcomes = Vec::new();
    for choice in choices {
        let result = recover_one(app, &snapshot, &choice, &mut used_names).await;
        let (pane, terminal, error) = match result {
            Ok(pane) => {
                let terminal = pane.as_ref().is_some_and(|pane| pane.terminal);
                (pane.map(|pane| pane.pane), terminal, None)
            }
            Err(e) => (None, false, Some(e.to_string())),
        };
        outcomes.push(Outcome {
            server: choice.server,
            name: choice.name,
            pane,
            terminal,
            error,
        });
    }
    outcomes
}

fn resolve_recovery_name(raw: &str, in_use: impl Fn(&str) -> bool) -> Result<String> {
    const SUFFIX: &str = "-restored";
    let base = raw.trim();
    if base.is_empty()
        || base.chars().count() > 64
        || base.chars().any(|c| c == ':' || c == '.' || c.is_control())
    {
        bail!("Choose a valid name for the restored session");
    }
    if !in_use(base) {
        return Ok(base.to_string());
    }
    if base.ends_with(SUFFIX) {
        bail!("That restored name is already in use");
    }
    let prefix: String = base.chars().take(64 - SUFFIX.len()).collect();
    let candidate = format!("{prefix}{SUFFIX}");
    if in_use(&candidate) {
        bail!("That restored name is already in use");
    }
    Ok(candidate)
}

async fn recover_one(
    app: &Arc<App>,
    snapshot: &Snapshot,
    choice: &Choice,
    used_names: &mut HashSet<(String, String)>,
) -> Result<Option<RecoveredPane>> {
    let mut resumes = RecoveryResumes::new(app);
    let result = recover_one_inner(app, snapshot, choice, &mut resumes, used_names).await;
    if result.is_ok() {
        resumes.keep();
    }
    result
}

async fn recover_one_inner(
    app: &Arc<App>,
    snapshot: &Snapshot,
    choice: &Choice,
    resumes: &mut RecoveryResumes<'_>,
    used_names: &mut HashSet<(String, String)>,
) -> Result<Option<RecoveredPane>> {
    let saved = snapshot
        .servers
        .iter()
        .find(|s| s.name == choice.server)
        .and_then(|s| s.sessions.iter().find(|s| s.name == choice.name))
        .context("That session is not in the selected snapshot")?;
    if saved.aside {
        bail!("Asides are ephemeral and cannot be restored");
    }
    if saved
        .name
        .chars()
        .any(|c| c == ':' || c == '.' || c.is_control())
    {
        bail!("That saved session name cannot be restored");
    }
    if choice.server.is_empty()
        || choice.server == "."
        || choice.server == ".."
        || choice
            .server
            .chars()
            .any(|c| c == '/' || c == '\0' || c.is_control())
    {
        bail!("That saved tmux server name cannot be restored");
    }
    let name = resolve_recovery_name(&choice.new_name, |candidate| {
        used_names.contains(&(choice.server.clone(), candidate.to_string()))
    })?;
    let server = crate::tmux::Server {
        socket: crate::tmux::socket_dir(app.uid).join(&choice.server),
    };
    recover_one_on(
        app,
        &server,
        saved,
        &choice.server,
        &name,
        resumes,
        used_names,
    )
    .await
}

async fn recover_one_on(
    app: &Arc<App>,
    server: &crate::tmux::Server,
    saved: &SnapshotSession,
    server_name: &str,
    name: &str,
    resumes: &mut RecoveryResumes<'_>,
    used_names: &mut HashSet<(String, String)>,
) -> Result<Option<RecoveredPane>> {
    let mut windows = Vec::new();
    let mut first_pane = None;
    for window in &saved.windows {
        let mut restored = Vec::new();
        for pane in &window.panes {
            if !pane.cwd.is_absolute() || !pane.cwd.is_dir() {
                bail!("Saved folder {} is not available", pane.cwd.display());
            }
            let argv = if let Some(agent) = &pane.agent {
                let canonical = crate::restore::canonical(&agent.transcript);
                let mut resuming = app.resuming.lock().unwrap_or_else(|e| e.into_inner());
                if let (Some(live), _) = crate::restore::live_info(app, &canonical) {
                    resuming.remove(&canonical);
                    if first_pane.is_none() {
                        first_pane = Some(RecoveredPane {
                            pane: live,
                            terminal: false,
                        });
                    }
                    continue;
                }
                if resuming.contains_key(&canonical) {
                    bail!("A saved conversation is already being resumed");
                }
                if resuming.len() >= 32 {
                    bail!("Too many conversations are still being resumed");
                }
                resuming.insert(
                    canonical.clone(),
                    (name.to_string(), std::time::Instant::now()),
                );
                drop(resuming);
                resumes.track(canonical);
                let plugin = app
                    .plugin(&agent.agent_id)
                    .context("That agent is no longer supported")?;
                let args = plugin
                    .resume_args(&agent.transcript)
                    .context("That agent cannot resume its saved conversation")?;
                let program = crate::procs::find_program(plugin.command())
                    .with_context(|| format!("`{}` is not installed", plugin.command()))?;
                let mut argv = vec![program.to_string_lossy().into_owned()];
                argv.extend(args);
                argv
            } else {
                vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())]
            };
            restored.push((pane, argv));
        }
        windows.push((window, restored));
    }
    if windows.iter().all(|(_, panes)| panes.is_empty()) {
        return Ok(first_pane);
    }

    let env = app.pane_env();
    let mut target = None;
    let mut layouts = Vec::new();
    for (window, panes) in windows {
        let mut window_target: Option<String> = None;
        for (saved_pane, argv) in panes {
            let pane_id = match window_target.take() {
                None => match target {
                    None => {
                        let new = server
                            .new_owned_session(name, &saved_pane.cwd, &argv, &env, &[])
                            .await?;
                        used_names.insert((server_name.to_string(), name.to_string()));
                        target = Some(new.session.clone());
                        apply_metadata(app, server, &new.session, name, saved).await?;
                        new.pane
                    }
                    Some(ref session) => {
                        server
                            .new_window(session, &window.name, &saved_pane.cwd, &argv, &env)
                            .await?
                    }
                },
                Some(previous) => {
                    server
                        .split_window(&previous, &saved_pane.cwd, &argv, &env)
                        .await?
                }
            };
            if first_pane.is_none() {
                first_pane = Some(RecoveredPane {
                    pane: crate::monitor::pane_key(server, &pane_id),
                    terminal: saved_pane.agent.is_none(),
                });
            }
            layouts.push((pane_id.clone(), window));
            window_target = Some(pane_id);
        }
    }
    for (pane, window) in layouts {
        server
            .restore_window(&pane, &window.name, &window.layout)
            .await?;
    }
    app.refresh.notify_one();
    Ok(first_pane)
}

async fn apply_metadata(
    app: &App,
    server: &crate::tmux::Server,
    session_id: &str,
    name: &str,
    saved: &SnapshotSession,
) -> Result<()> {
    server
        .set_session_option(
            session_id,
            crate::tmux::FOLLOWUPS_OPTION,
            &serde_json::to_string(&saved.followups)?,
        )
        .await?;
    if saved.archived {
        server
            .set_session_option(session_id, crate::tmux::ARCHIVED_OPTION, "1")
            .await?;
    }
    let key = crate::store::session_key(&server.name(), name);
    app.store.set_session_labels(&key, &saved.labels)?;
    app.store.set_pinned(&key, saved.pinned)?;
    app.store.set_jarvis_open(&key, saved.jarvis_open)?;
    if !saved.owned {
        server
            .unset_session_option(session_id, crate::tmux::OWNED_OPTION)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(at: u64) -> Snapshot {
        Snapshot {
            at,
            servers: vec![SnapshotServer {
                name: "default".into(),
                sessions: Vec::new(),
            }],
        }
    }

    #[test]
    fn failed_recovery_releases_registered_transcripts() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-recovery-guard-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::new(
            crate::app::Net {
                allowed_hosts: Vec::new(),
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(&dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&dir)),
            crate::devices::Devices::open(&dir),
        );
        let transcript = dir.join("conversation.jsonl");
        app.resuming
            .lock()
            .unwrap()
            .insert(transcript.clone(), ("session".into(), Instant::now()));
        let mut resumes = RecoveryResumes::new(&app);
        resumes.track(transcript.clone());
        drop(resumes);
        assert!(app.resuming.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn snap_named(at: u64, session: &str) -> Snapshot {
        Snapshot {
            at,
            servers: vec![SnapshotServer {
                name: "default".into(),
                sessions: vec![SnapshotSession {
                    name: session.into(),
                    owned: false,
                    archived: false,
                    labels: Vec::new(),
                    pinned: false,
                    jarvis_open: None,
                    followups: SessionFollowups::default(),
                    reviewer: false,
                    aside: false,
                    windows: Vec::new(),
                }],
            }],
        }
    }

    #[test]
    fn retention_keeps_only_the_most_recent_twenty_snapshots() {
        let mut snapshots: Vec<Snapshot> = (1..=25).map(|i| snap(i * 3600)).collect();
        trim(&mut snapshots);
        assert_eq!(snapshots.len(), MAX_SNAPSHOTS);
        assert_eq!(snapshots.first().map(|s| s.at), Some(6 * 3600));
        assert_eq!(snapshots.last().map(|s| s.at), Some(25 * 3600));
    }

    #[test]
    fn snapshots_save_at_most_hourly_and_only_on_layout_change() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-recovery-hourly-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("snapshots.json");
        let mut journal = Journal::open(&path);
        let t0 = Instant::now();

        // First non-empty layout saves once it settles past DEBOUNCE.
        journal.observe_snapshot(snap_named(10_000, "alpha"), t0);
        journal.observe_snapshot(snap_named(10_006, "alpha"), t0 + DEBOUNCE);
        assert_eq!(journal.snapshots().len(), 1);
        assert_eq!(journal.snapshots()[0].at, 10_000);

        // Changed layout within the same hour is ignored.
        journal.observe_snapshot(snap_named(11_000, "bravo"), t0 + DEBOUNCE);
        journal.observe_snapshot(snap_named(11_006, "bravo"), t0 + DEBOUNCE * 2);
        assert_eq!(journal.snapshots().len(), 1);

        // Same layout after an hour does not write a duplicate snapshot.
        journal.observe_snapshot(
            snap_named(10_000 + MIN_INTERVAL, "alpha"),
            t0 + DEBOUNCE * 3,
        );
        journal.observe_snapshot(
            snap_named(10_006 + MIN_INTERVAL, "alpha"),
            t0 + DEBOUNCE * 4,
        );
        assert_eq!(journal.snapshots().len(), 1);

        // Changed layout after an hour settles and writes a second snapshot.
        journal.observe_snapshot(
            snap_named(10_000 + MIN_INTERVAL, "bravo"),
            t0 + DEBOUNCE * 5,
        );
        journal.observe_snapshot(
            snap_named(10_006 + MIN_INTERVAL, "bravo"),
            t0 + DEBOUNCE * 6,
        );
        assert_eq!(journal.snapshots().len(), 2);
        assert_eq!(journal.snapshots()[1].servers[0].sessions[0].name, "bravo");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn journal_never_replaces_nonempty_history_with_empty_scans() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-recovery-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("snapshots.json");
        let mut journal = Journal::open(&path);
        journal.saved.snapshots.push(snap(100));
        journal.observe(
            &HashMap::new(),
            &Store::open(&dir.join("state.json")),
            UNIX_EPOCH + Duration::from_secs(200),
            Instant::now(),
        );
        journal.flush();
        assert_eq!(journal.saved.snapshots.len(), 1);
        assert_eq!(journal.last_session_for(Path::new("/not-there")), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn backup_now_bypasses_hourly_interval_and_preserves_invariants() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-recovery-backup-now-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("snapshots.json");
        let mut journal = Journal::open(&path);
        let t0 = Instant::now();

        // Empty live scan returns Empty without touching disk.
        assert_eq!(
            journal
                .backup_now(
                    &HashMap::new(),
                    &Store::open(&dir.join("state.json")),
                    UNIX_EPOCH + Duration::from_secs(10_000),
                    t0,
                )
                .unwrap(),
            BackupOutcome::Empty
        );
        assert!(!path.exists());

        // First manual backup saves immediately without waiting for DEBOUNCE.
        assert_eq!(
            journal
                .backup_snapshot(snap_named(10_000, "alpha"), t0)
                .unwrap(),
            BackupOutcome::Saved
        );
        assert_eq!(journal.snapshots().len(), 1);
        assert!(path.exists());

        // Identical topology returns Unchanged and writes no duplicate.
        assert_eq!(
            journal
                .backup_snapshot(snap_named(10_010, "alpha"), t0 + Duration::from_secs(10))
                .unwrap(),
            BackupOutcome::Unchanged
        );
        assert_eq!(journal.snapshots().len(), 1);

        // Changed topology saves immediately within the same second/hour with monotonic timestamp.
        assert_eq!(
            journal
                .backup_snapshot(snap_named(10_000, "bravo"), t0 + Duration::from_secs(12))
                .unwrap(),
            BackupOutcome::Saved
        );
        assert_eq!(journal.snapshots().len(), 2);
        assert_eq!(journal.snapshots()[1].at, 10_001);
        assert_eq!(journal.snapshots()[1].servers[0].sessions[0].name, "bravo");

        // Subsequent empty backup preserves the two recorded snapshots.
        assert_eq!(
            journal
                .backup_now(
                    &HashMap::new(),
                    &Store::open(&dir.join("state.json")),
                    UNIX_EPOCH + Duration::from_secs(10_020),
                    t0 + Duration::from_secs(20),
                )
                .unwrap(),
            BackupOutcome::Empty
        );
        assert_eq!(journal.snapshots().len(), 2);

        // Persisted JSON reloads both snapshots intact.
        let reloaded = Journal::open(&path);
        assert_eq!(reloaded.snapshots().len(), 2);
        assert_eq!(reloaded.snapshots()[1].servers[0].sessions[0].name, "bravo");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn recovery_name_auto_appends_restored_only_on_collision() {
        let mut live = HashSet::from([
            "alpha".to_string(),
            "gamma".to_string(),
            "gamma-restored".to_string(),
        ]);
        assert_eq!(
            resolve_recovery_name("beta", |n| live.contains(n)).unwrap(),
            "beta"
        );
        assert_eq!(
            resolve_recovery_name("alpha", |n| live.contains(n)).unwrap(),
            "alpha-restored"
        );
        assert!(resolve_recovery_name("gamma", |n| live.contains(n)).is_err());
        assert!(resolve_recovery_name("gamma-restored", |n| live.contains(n)).is_err());
        assert!(resolve_recovery_name("bad:name", |n| live.contains(n)).is_err());

        // A 64-char colliding name truncates the base cleanly to stay within 64 chars.
        let long = "a".repeat(64);
        live.insert(long.clone());
        let resolved = resolve_recovery_name(&long, |n| live.contains(n)).unwrap();
        assert_eq!(resolved.chars().count(), 64);
        assert!(resolved.ends_with("-restored"));
    }

    #[tokio::test]
    async fn recover_applies_plugin_pane_env_to_every_restored_pane() {
        let dir = PathBuf::from(format!("/tmp/mobimux-test-rec-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let server = crate::tmux::Server {
            socket: dir.join("s"),
        };
        struct Cleanup {
            dir: PathBuf,
            socket: PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::process::Command::new("tmux")
                    .args(["-S", &self.socket.to_string_lossy(), "kill-server"])
                    .output();
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
        let _cleanup = Cleanup {
            dir: dir.clone(),
            socket: server.socket.clone(),
        };

        let app = App::new(
            crate::app::Net {
                allowed_hosts: Vec::new(),
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(&dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&dir)),
            crate::devices::Devices::open(&dir),
        );
        let expected_env = app.pane_env();
        assert!(!expected_env.is_empty());

        let saved = SnapshotSession {
            name: "work".into(),
            owned: false,
            archived: false,
            labels: Vec::new(),
            pinned: false,
            jarvis_open: None,
            followups: SessionFollowups::default(),
            reviewer: false,
            aside: false,
            windows: vec![
                SnapshotWindow {
                    index: 0,
                    name: "main".into(),
                    layout: "even-horizontal".into(),
                    panes: vec![
                        SnapshotPane {
                            index: 0,
                            cwd: dir.clone(),
                            agent: None,
                        },
                        SnapshotPane {
                            index: 1,
                            cwd: dir.clone(),
                            agent: None,
                        },
                    ],
                },
                SnapshotWindow {
                    index: 1,
                    name: "extra".into(),
                    layout: "even-horizontal".into(),
                    panes: vec![SnapshotPane {
                        index: 0,
                        cwd: dir.clone(),
                        agent: None,
                    }],
                },
            ],
        };

        let mut resumes = RecoveryResumes::new(&app);
        let mut used_names = HashSet::new();
        let recovered = recover_one_on(
            &app,
            &server,
            &saved,
            "s",
            "work",
            &mut resumes,
            &mut used_names,
        )
        .await
        .unwrap();
        assert!(recovered.is_some());

        let panes = server.panes().await.unwrap();
        assert_eq!(panes.len(), 3);
        // Read env from inside each recovered shell rather than sysctl/proc so macOS SIP-protected
        // system shells work on CI too.
        for (p_idx, pane) in panes.iter().enumerate() {
            for (k_idx, (key, value)) in expected_env.iter().enumerate() {
                let name = format!("rec-env-{p_idx}-{k_idx}.txt");
                let out = dir.join(&name);
                server
                    .send_literal(
                        &pane.pane_id,
                        &format!("printenv {key} > {name}.tmp && mv {name}.tmp {name}"),
                    )
                    .await
                    .unwrap();
                server.send_keys(&pane.pane_id, &["Enter"]).await.unwrap();
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                let got = loop {
                    if let Ok(text) = std::fs::read_to_string(&out) {
                        break Some(text.trim_end_matches(['\r', '\n']).to_string());
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break None;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                };
                assert_eq!(
                    got.as_deref(),
                    Some(*value),
                    "recovered pane {} missing {key}={value}",
                    pane.pane_id
                );
            }
        }
    }
}
