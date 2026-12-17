//! Finding stored conversations and resuming each at most once, whether it is already in tmux,
//! outside tmux, or being started by another request.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::agents::SessionSummary;
use crate::app::App;

const RESUMING_MAX: usize = 32;
const RESUMING_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Serialize)]
pub struct PastSession {
    #[serde(flatten)]
    pub summary: SessionSummary,
    pub session_name: Option<String>,
}

/// Lists non-live stored conversations across all plugins (`all = false` limits to the last 30
/// days), newest first. Acquires an app-wide scan permit moved into the blocking task so reconnects
/// or superseded requests cannot stack concurrent filesystem scans, and snapshots live transcripts
/// and remembered tmux names once inside the worker for O(past + live) work.
pub async fn list(app: &Arc<App>, all: bool) -> Vec<PastSession> {
    let Ok(permit) = app.past_scan.clone().acquire_owned().await else {
        return Vec::new();
    };
    let app = app.clone();
    let since = (!all).then(|| SystemTime::now() - Duration::from_secs(30 * 86400));
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut summaries = Vec::new();
        for plugin in &app.plugins {
            summaries.extend(plugin.list_sessions(since));
        }
        build_list(&app, summaries)
    })
    .await
    .unwrap_or_default()
}

fn build_list(app: &App, summaries: Vec<SessionSummary>) -> Vec<PastSession> {
    let live: HashSet<PathBuf> = app
        .sessions()
        .values()
        .filter_map(|rec| rec.agent.as_ref().and_then(|a| a.transcript()))
        .map(canonical)
        .collect();
    let names: HashMap<PathBuf, String> = app
        .recovery
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_sessions();
    let mut dedup = BTreeMap::new();
    for summary in summaries {
        dedup.insert(canonical(&summary.transcript), summary);
    }
    let mut ordered: Vec<(PathBuf, SessionSummary)> = dedup.into_iter().collect();
    ordered.sort_by_key(|(_, s)| std::cmp::Reverse(s.modified));
    ordered
        .into_iter()
        .filter_map(|(path, summary)| {
            if live.contains(&path) {
                return None;
            }
            let session_name = names.get(&path).cloned();
            Some(PastSession {
                summary,
                session_name,
            })
        })
        .collect()
}

#[derive(Clone, Debug, Serialize)]
pub struct Resumed {
    pub pane: String,
    pub read_only: bool,
}

/// RAII guard that releases an `App.resuming` reservation unless disarmed once the resumed pane
/// is created and tracked by `reconcile`.
struct ResumeGuard {
    app: Arc<App>,
    path: PathBuf,
    armed: bool,
}

impl ResumeGuard {
    fn new(app: &Arc<App>, path: PathBuf) -> Self {
        Self {
            app: app.clone(),
            path,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ResumeGuard {
    fn drop(&mut self) {
        if self.armed {
            self.app
                .resuming
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.path);
        }
    }
}

pub async fn resume(app: &Arc<App>, agent: &str, transcript: &Path) -> Result<Resumed> {
    reconcile(app);
    let canonical = canonical(transcript);
    let plugin = app.plugin(agent).context("Unknown agent")?;
    {
        let mut resuming = app.resuming.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(pane), read_only) = live_info(app, &canonical) {
            resuming.remove(&canonical);
            return Ok(Resumed { pane, read_only });
        }
        if resuming.contains_key(&canonical) {
            bail!("That conversation is already being resumed or deleted");
        }
        if resuming.len() >= RESUMING_MAX {
            bail!("Too many conversations are still being resumed; try again after one is ready");
        }
        resuming.insert(canonical.clone(), ("starting".into(), Instant::now()));
    }
    let mut guard = ResumeGuard::new(app, canonical.clone());
    let expected = canonical.clone();
    let find = plugin.clone();
    let summary = tokio::task::spawn_blocking(move || {
        find.list_sessions(None)
            .into_iter()
            .find(|s| self::canonical(&s.transcript) == expected)
    })
    .await?
    .context("That conversation is no longer in this agent's session directory")?;
    if summary.cwd.as_os_str().is_empty() || !summary.cwd.is_dir() {
        bail!("The conversation's original folder is not available");
    }
    // Re-check live sessions after the blocking scan in case an agent opened it externally.
    if let (Some(pane), read_only) = live_info(app, &canonical) {
        return Ok(Resumed { pane, read_only });
    }
    let name = preferred_session_name(app, &summary, &canonical);
    let args = plugin
        .resume_args(&canonical)
        .context("This agent cannot resume that conversation")?;
    app.resuming
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(canonical.clone(), (name.clone(), Instant::now()));
    let created = crate::actions::create_resumed(app, &summary, &name, args).await?;
    app.resuming
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(canonical, (created.pane.clone(), Instant::now()));
    guard.disarm();
    tracing::info!(pane = created.pane, "resumed a stored conversation");
    Ok(Resumed {
        pane: created.pane,
        read_only: false,
    })
}

/// Deletes one stored transcript on disk if it is not currently open, being resumed, or already
/// being deleted. Holds a reservation in `app.resuming` across the blocking unlink so a concurrent
/// `resume` cannot race with deletion, and re-checks `still_allowed` immediately before unlinking
/// so a lock or disconnect occurring after dispatch leaves the file untouched.
pub async fn delete_if(
    app: &Arc<App>,
    agent: &str,
    transcript: &Path,
    still_allowed: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<PathBuf> {
    reconcile(app);
    let canonical = canonical(transcript);
    let plugin = app.plugin(agent).context("Unknown agent")?;
    {
        let mut resuming = app.resuming.lock().unwrap_or_else(|e| e.into_inner());
        if live_info(app, &canonical).0.is_some() {
            bail!(
                "That conversation is currently open; end its session before deleting the transcript"
            );
        }
        if resuming.contains_key(&canonical) {
            bail!("That conversation is currently being resumed or deleted");
        }
        resuming.insert(canonical.clone(), ("deleting".into(), Instant::now()));
    }
    let _guard = ResumeGuard::new(app, canonical.clone());
    let target = canonical.clone();
    tokio::task::spawn_blocking(move || {
        if !still_allowed() {
            bail!("Locked");
        }
        plugin.delete_session(&target, &still_allowed)
    })
    .await??;
    tracing::info!(path = %canonical.display(), agent, "deleted a stored transcript");
    Ok(canonical)
}

fn preferred_session_name(app: &App, summary: &SessionSummary, canonical: &Path) -> String {
    let taken = |candidate: &str| {
        app.panes()
            .values()
            .any(|rec| rec.tmux_pane().server.name() == "default" && rec.info.name == candidate)
    };
    let previous = app
        .recovery
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_session_for(canonical);
    for wanted in [previous.as_deref(), summary.title.as_deref()]
        .into_iter()
        .flatten()
    {
        let candidate =
            crate::actions::session_name(wanted, summary.agent.as_str(), summary.cwd.as_path());
        if !taken(&candidate) {
            return candidate;
        }
    }
    crate::actions::session_name("", summary.agent.as_str(), summary.cwd.as_path())
}

/// Forgets starts that are now live safely, or that never produced their verified transcript.
pub fn reconcile(app: &App) {
    let mut resuming = app.resuming.lock().unwrap_or_else(|e| e.into_inner());
    resuming.retain(|path, (_, started)| {
        started.elapsed() < RESUMING_TTL && live_info(app, path).0.is_none()
    });
}

pub(crate) fn live_info(app: &App, transcript: &Path) -> (Option<String>, bool) {
    let wanted = canonical(transcript);
    for rec in app.sessions().values() {
        let Some(path) = rec.agent.as_ref().and_then(|a| a.transcript()) else {
            continue;
        };
        if canonical(path) != wanted {
            continue;
        }
        let read_only =
            matches!(rec.location, crate::connector::Location::Process) || !rec.caps().prompt;
        return (Some(rec.key.clone()), read_only);
    }
    (None, false)
}

pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{self, Located};
    use crate::app::Net;
    use crate::auth::Auth;
    use crate::connector::{Agent, Capabilities, Location, Session, SessionInfo};
    use crate::devices::Devices;
    use crate::secure::Identity;
    use crate::store::Store;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn test_app(dir: &Path) -> Arc<App> {
        App::new(
            Net {
                allowed_hosts: Vec::new(),
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: Identity::open(dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(Auth::open(dir)),
            Devices::open(dir),
        )
    }

    fn outside_session(dir: &Path, transcript: &Path) -> Session {
        let agent = Agent::local(
            agents::registry().pop().unwrap(),
            (1, 1),
            Located {
                transcript: Some(transcript.to_path_buf()),
                ..Located::default()
            },
            crate::monitor::State::Idle,
        );
        Session {
            key: "proc:1-1".into(),
            connector: Arc::new(crate::connector::Tmux::new()),
            info: SessionInfo {
                id: "proc:1-1".into(),
                name: "stored".into(),
                created: 0,
                owned: false,
                archived: false,
                cwd: Some(dir.to_path_buf()),
                caps: Capabilities::read_only(),
                labels_key: "proc:1-1".into(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: Location::Process,
            agent: Some(agent),
        }
    }

    #[test]
    fn a_live_transcript_opens_read_only_instead_of_resuming() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-restore-live-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("conversation.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let app = test_app(&dir);
        app.set_sessions(HashMap::from([(
            "proc:1-1".into(),
            outside_session(&dir, &transcript),
        )]));
        let linked = dir.join("linked.jsonl");
        std::os::unix::fs::symlink(&transcript, &linked).unwrap();
        assert_eq!(live_info(&app, &linked), (Some("proc:1-1".into()), true));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resume_registry_forgets_live_expired_and_exited_panes() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-restore-registry-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("conversation.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let app = test_app(&dir);
        app.resuming
            .lock()
            .unwrap()
            .insert(transcript.clone(), ("new".into(), Instant::now()));
        app.set_sessions(HashMap::from([(
            "proc:1-1".into(),
            outside_session(&dir, &transcript),
        )]));
        reconcile(&app);
        assert!(app.resuming.lock().unwrap().is_empty());

        app.set_sessions(HashMap::new());
        app.resuming.lock().unwrap().insert(
            transcript.clone(),
            (
                "gone".into(),
                Instant::now() - RESUMING_TTL - Duration::from_secs(1),
            ),
        );
        reconcile(&app);
        assert!(app.resuming.lock().unwrap().is_empty());
        app.resuming
            .lock()
            .unwrap()
            .insert(transcript.clone(), ("again".into(), Instant::now()));
        reconcile(&app);
        assert_eq!(app.resuming.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn list_dedups_sorts_newest_first_and_excludes_live() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-restore-list-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let live_path = dir.join("live.jsonl");
        let older_path = dir.join("older.jsonl");
        let newer_path = dir.join("newer.jsonl");
        std::fs::write(&live_path, "").unwrap();
        std::fs::write(&older_path, "").unwrap();
        std::fs::write(&newer_path, "").unwrap();
        let app = test_app(&dir);
        app.set_sessions(HashMap::from([(
            "proc:1-1".into(),
            outside_session(&dir, &live_path),
        )]));
        let mk = |path: &Path, modified: u64| SessionSummary {
            transcript: path.to_path_buf(),
            session_id: path.file_stem().unwrap().to_string_lossy().into_owned(),
            agent: "pi".into(),
            cwd: dir.clone(),
            title: Some("Billing".into()),
            last_prompt: None,
            modified,
        };
        let list = build_list(
            &app,
            vec![
                mk(&older_path, 10),
                mk(&live_path, 30),
                mk(&newer_path, 20),
                mk(&older_path, 10),
            ],
        );
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].summary.transcript, newer_path);
        assert_eq!(list[1].summary.transcript, older_path);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn delete_refuses_live_or_resuming_transcript() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-restore-delete-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("conversation.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let app = test_app(&dir);
        app.set_sessions(HashMap::from([(
            "proc:1-1".into(),
            outside_session(&dir, &transcript),
        )]));
        assert!(delete_if(&app, "pi", &transcript, || true).await.is_err());
        app.set_sessions(HashMap::new());
        app.resuming
            .lock()
            .unwrap()
            .insert(canonical(&transcript), ("resuming".into(), Instant::now()));
        assert!(delete_if(&app, "pi", &transcript, || true).await.is_err());
        assert!(transcript.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preferred_session_name_falls_back_to_transcript_title() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-restore-name-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = test_app(&dir);
        let summary = SessionSummary {
            transcript: dir.join("c.jsonl"),
            session_id: "c".into(),
            agent: "pi".into(),
            cwd: dir.clone(),
            title: Some("Billing Cleanup".into()),
            last_prompt: None,
            modified: 1,
        };
        assert_eq!(
            preferred_session_name(&app, &summary, &summary.transcript),
            "Billing-Cleanup"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn resume_opens_existing_live_session_without_spawning() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-restore-resume-live-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("live.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let app = test_app(&dir);
        app.set_sessions(HashMap::from([(
            "proc:1-1".into(),
            outside_session(&dir, &transcript),
        )]));
        let resumed = resume(&app, "pi", &transcript).await.unwrap();
        assert_eq!(resumed.pane, "proc:1-1");
        assert!(resumed.read_only);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn delete_if_leaves_transcript_untouched_when_phase_closes() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-restore-delete-guard-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("keep.jsonl");
        std::fs::write(&transcript, "{\"type\":\"session\"}\n").unwrap();
        let app = test_app(&dir);
        let err = delete_if(&app, "pi", &transcript, || false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Locked"));
        assert!(transcript.exists());
        assert!(app.resuming.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
