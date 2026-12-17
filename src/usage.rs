//! Persistent, always-on continuation after a verified temporary usage limit.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::connector::AgentIdentity;
use crate::monitor::State;
use crate::screen::Key;

const CLIENT: &str = "usage-limit";
const BACKOFF_SECS: [u64; 3] = [120, 300, 3600];
const RESET_BUFFER_SECS: u64 = 120;
const MATCH_MAX: usize = 300;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
enum Automatic {
    #[default]
    None,
    AwaitingPrompt,
    InTurn,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pending {
    pane: String,
    matched: String,
    identity: AgentIdentity,
    transcript: Option<PathBuf>,
    user_prompt: Option<crate::connector::UserPrompt>,
    progress: u64,
    #[serde(default)]
    automatic: Automatic,
    due_ms: u64,
    attempts: u8,
    /// A completed attempt sequence is retained until the agent starts another turn, so the
    /// same unchanged limit cannot arm afresh.
    sent: bool,
    /// A user cancellation suppresses this exact screen/turn until its agent makes progress.
    #[serde(default)]
    cancelled: bool,
    timed_reset: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    panes: Vec<Pending>,
}

pub struct Limits {
    path: PathBuf,
    saved: Saved,
    written: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct View {
    pub reset_at: u64,
    pub matched: String,
    pub attempt: u8,
    pub max_attempts: u8,
    pub timed_reset: bool,
}

impl Limits {
    pub fn open(path: &Path) -> Self {
        let bytes = std::fs::read(path).unwrap_or_default();
        let saved = serde_json::from_slice(&bytes).unwrap_or_default();
        Limits {
            path: path.to_path_buf(),
            saved,
            written: bytes,
        }
    }

    fn save(&mut self) {
        let Ok(bytes) = serde_json::to_vec(&self.saved) else {
            return;
        };
        if bytes == self.written {
            return;
        }
        match crate::store::write_private(&self.path, &bytes) {
            Ok(()) => self.written = bytes,
            Err(e) => {
                tracing::warn!(path = %self.path.display(), "usage-limit waits not saved: {e:#}")
            }
        }
    }

    pub fn view(&self, pane: &str) -> Option<View> {
        self.saved
            .panes
            .iter()
            .find(|p| p.pane == pane && !p.sent)
            .map(|p| View {
                reset_at: p.due_ms,
                matched: p.matched.clone(),
                attempt: p.attempts,
                max_attempts: if p.timed_reset { 1 } else { 3 },
                timed_reset: p.timed_reset,
            })
    }

    pub fn waiting(&self, pane: &str) -> bool {
        self.view(pane).is_some()
    }

    pub fn cancel(&mut self, pane: &str) {
        let mut changed = false;
        for pending in &mut self.saved.panes {
            if pending.pane == pane && !pending.sent {
                pending.sent = true;
                pending.cancelled = true;
                pending.automatic = Automatic::None;
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    pub fn cancelled(&self, pane: &str) -> bool {
        self.saved
            .panes
            .iter()
            .any(|p| p.pane == pane && p.sent && p.cancelled)
    }

    fn pending(&self, pane: &str) -> Option<Pending> {
        self.saved
            .panes
            .iter()
            .find(|p| p.pane == pane && !p.sent)
            .cloned()
    }

    fn arm(&mut self, rec: &crate::monitor::PaneRec, now: SystemTime) {
        let Some(agent) = &rec.agent else { return };
        let Some(found) = &agent.usage_limit else {
            return;
        };
        let identity = agent.identity.clone();
        let transcript = agent.transcript().map(Path::to_path_buf);
        let matched: String = found.matched.chars().take(MATCH_MAX).collect();
        if self.saved.panes.iter().any(|p| {
            p.pane == rec.key
                && p.matched == matched
                && p.identity == identity
                && p.transcript == transcript
        }) {
            return;
        }
        self.saved.panes.retain(|p| p.pane != rec.key);
        let timed_reset = found.reset_at.is_some();
        let due = match found.reset_at {
            Some(reset) => reset + Duration::from_secs(RESET_BUFFER_SECS),
            None => now + Duration::from_secs(BACKOFF_SECS[0]),
        };
        self.saved.panes.push(Pending {
            pane: rec.key.clone(),
            matched,
            identity,
            transcript,
            user_prompt: agent.user_prompt,
            progress: agent.progress,
            automatic: Automatic::None,
            due_ms: millis(due),
            attempts: 0,
            sent: false,
            cancelled: false,
            timed_reset,
        });
        self.save();
    }

    fn note_attempt(&mut self, pane: &str, now: SystemTime) {
        let Some(current) = self
            .saved
            .panes
            .iter_mut()
            .find(|p| p.pane == pane && !p.sent)
        else {
            return;
        };
        current.attempts = current.attempts.saturating_add(1);
        current.automatic = Automatic::AwaitingPrompt;
        if current.timed_reset || current.attempts >= 3 {
            current.sent = true;
        } else {
            let delay = BACKOFF_SECS[usize::from(current.attempts)];
            current.due_ms = millis(now + Duration::from_secs(delay));
        }
    }

    fn reap_finished(&mut self, panes: &HashMap<String, crate::monitor::PaneRec>) {
        let before = self.saved.panes.clone();
        self.saved.panes.retain_mut(|pending| {
            let Some(rec) = panes.get(&pending.pane) else {
                return false;
            };
            let Some(agent) = &rec.agent else {
                return false;
            };
            reconcile(pending, agent)
        });
        if before != self.saved.panes {
            self.save();
        }
    }
}

/// Keeps one retry sequence through its own automatic turn; any later user turn supersedes it.
fn reconcile(pending: &mut Pending, agent: &crate::connector::Agent) -> bool {
    if agent.identity != pending.identity
        || agent.transcript().map(Path::to_path_buf) != pending.transcript
    {
        return false;
    }
    let user_changed = pending.user_prompt != agent.user_prompt;
    let progress_changed = pending.progress != agent.progress;
    match pending.automatic {
        Automatic::None => {
            if agent.state == State::Working || user_changed || progress_changed {
                return false;
            }
        }
        Automatic::AwaitingPrompt => {
            if user_changed {
                let own = agent
                    .user_prompt
                    .is_some_and(|prompt| prompt.digest == crate::connector::hash_str("continue"));
                if !own {
                    return false;
                }
                pending.user_prompt = agent.user_prompt;
                pending.automatic = Automatic::InTurn;
            } else if pending.transcript.is_none()
                && agent.state == State::Working
                && progress_changed
            {
                pending.automatic = Automatic::InTurn;
            } else if progress_changed {
                return false;
            }
        }
        Automatic::InTurn => {
            if user_changed {
                return false;
            }
        }
    }
    if pending.automatic == Automatic::InTurn && agent.state != State::Working {
        let Some(found) = &agent.usage_limit else {
            return !progress_changed;
        };
        // The automatic turn ended at another limit. Later progress is a new user turn, not a
        // reason to start this retry sequence over.
        pending.automatic = Automatic::None;
        pending.matched = found.matched.chars().take(MATCH_MAX).collect();
    }
    if agent.state != State::Working {
        pending.progress = agent.progress;
    }
    true
}

fn millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
fn system(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis)
}

/// Detects limits and sends overdue continuations after the app's latest scan is installed.
pub async fn run(app: &Arc<App>) {
    let panes = app.panes();
    let now = SystemTime::now();
    {
        let mut limits = app.usage_limits.lock().unwrap_or_else(|e| e.into_inner());
        limits.reap_finished(&panes);
        for rec in panes.values() {
            limits.arm(rec, now);
        }
    }
    let due: Vec<String> = {
        let limits = app.usage_limits.lock().unwrap_or_else(|e| e.into_inner());
        limits
            .saved
            .panes
            .iter()
            .filter(|p| !p.sent && p.due_ms <= millis(now))
            .map(|p| p.pane.clone())
            .collect()
    };
    for pane in due {
        if let Err(e) = resume_now(app, &pane).await {
            tracing::warn!(pane, "usage-limit continuation failed: {e:#}");
        }
    }
}

pub fn cancel(app: &App, pane: &str) {
    app.usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancel(pane);
}

pub fn view(app: &App, pane: &str) -> Option<View> {
    app.usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .view(pane)
}

pub fn waiting(app: &App, pane: &str) -> bool {
    app.usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .waiting(pane)
}

pub fn cancelled(app: &App, pane: &str) -> bool {
    app.usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancelled(pane)
}

/// Sends a pending continuation now (or at its due time), after proving nothing changed while it
/// waited. A user-facing Resume now button follows exactly the same guards.
pub async fn resume_now(app: &Arc<App>, pane: &str) -> Result<()> {
    let pending = {
        app.usage_limits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending(pane)
    };
    let Some(pending) = pending else {
        return Ok(());
    };
    let Some(rec) = app.pane(pane) else {
        cancel(app, pane);
        anyhow::bail!("That pane has closed");
    };
    let Some(agent) = &rec.agent else {
        cancel(app, pane);
        anyhow::bail!("That agent has ended");
    };
    if agent.identity != pending.identity
        || agent.transcript().map(Path::to_path_buf) != pending.transcript
        || agent.user_prompt != pending.user_prompt
        || agent.progress != pending.progress
    {
        cancel(app, pane);
        anyhow::bail!("The agent moved on after the limit was noticed; nothing was sent");
    }
    if agent.state == State::Working {
        cancel(app, pane);
        anyhow::bail!("The agent is working again; nothing was sent");
    }
    let tmux = rec.tmux_pane();
    if let Some(limit) = &agent.usage_limit {
        for key in &limit.dismiss_keys {
            match key {
                Key::Text(text) => tmux.server.send_literal(&tmux.pane.pane_id, text).await?,
                Key::Named(name, times) => {
                    tmux.server
                        .send_key_times(&tmux.pane.pane_id, name, *times)
                        .await?
                }
            }
        }
        if !limit.dismiss_keys.is_empty() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let seq = crate::connector::hash_str(&pending.pane)
        ^ u64::from(pending.attempts)
        ^ (pending.due_ms.rotate_left(17));
    let result = crate::actions::prompt(app, pane, CLIENT, seq, "continue").await;
    let mut limits = app.usage_limits.lock().unwrap_or_else(|e| e.into_inner());
    limits.note_attempt(pane, SystemTime::now());
    limits.save();
    result.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{self, Located};
    use crate::tmux::{PaneInfo, Server};

    fn rec(progress: u64, reset_at: Option<SystemTime>) -> crate::monitor::PaneRec {
        let connector: Arc<dyn crate::connector::Connector> =
            Arc::new(crate::connector::Tmux::new());
        let mut agent = crate::connector::Agent::local(
            agents::registry()[0].clone(),
            (10, 99),
            Located {
                transcript: Some("/tmp/conversation.jsonl".into()),
                ..Located::default()
            },
            State::Idle,
        );
        agent.progress = progress;
        agent.usage_limit = Some(crate::agents::UsageLimit {
            reset_at,
            matched: "429 rate_limit_error".into(),
            dismiss_keys: Vec::new(),
        });
        crate::connector::tmux::session(
            connector,
            "test:1".into(),
            Server {
                socket: "/nowhere".into(),
            },
            PaneInfo {
                session_name: "alpha".into(),
                session_id: "$1".into(),
                owned: true,
                window_index: 0,
                window_name: "w".into(),
                window_layout: String::new(),
                pane_index: 0,
                pane_id: "%1".into(),
                pane_pid: 1,
                command: "x".into(),
                path: "/".into(),
                dead: false,
                archived: false,
                created: 0,
                fitted: false,
                activity: 0,
                pane_tty: String::new(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
            },
            Some(agent),
        )
    }

    #[test]
    fn timed_reset_is_persisted_and_progress_reopens_the_turn() {
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-schedule-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let reset = UNIX_EPOCH + Duration::from_secs(120);
        let current = rec(7, Some(reset));
        let mut limits = Limits::open(&path);
        limits.arm(&current, UNIX_EPOCH);
        assert_eq!(limits.view("test:1").unwrap().reset_at, 240_000);
        let mut reopened = Limits::open(&path);
        assert_eq!(reopened.view("test:1").unwrap().reset_at, 240_000);
        reopened.reap_finished(&HashMap::from([("test:1".into(), rec(8, Some(reset)))]));
        assert!(!reopened.waiting("test:1"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn cancel_is_not_rearmed_by_the_unchanged_limit_screen() {
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-cancel-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let current = rec(3, None);
        let mut limits = Limits::open(&path);
        limits.arm(&current, UNIX_EPOCH);
        limits.cancel("test:1");
        assert!(limits.cancelled("test:1"));
        limits.arm(&current, UNIX_EPOCH + Duration::from_secs(20));
        assert!(!limits.waiting("test:1"));
        assert!(Limits::open(&path).cancelled("test:1"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn generic_backoff_has_three_bounded_retries() {
        assert_eq!(BACKOFF_SECS, [120, 300, 3600]);
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut limits = Limits::open(&path);
        let pending = Pending {
            pane: "p".into(),
            matched: "429".into(),
            identity: AgentIdentity::Process { pid: 1, start: 2 },
            transcript: None,
            user_prompt: None,
            progress: 3,
            automatic: Automatic::None,
            due_ms: 0,
            attempts: 2,
            sent: false,
            cancelled: false,
            timed_reset: false,
        };
        limits.saved.panes.push(pending);
        assert_eq!(limits.view("p").unwrap().max_attempts, 3);
        limits.cancel("p");
        assert!(!limits.waiting("p"));
        let reopened = Limits::open(&path);
        assert!(!reopened.waiting("p"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn generic_retries_keep_their_sequence_through_three_automatic_failures() {
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-sequence-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut limits = Limits::open(&path);
        limits.arm(&rec(7, None), UNIX_EPOCH);
        for (attempt, progress, seconds, next_delay) in
            [(1, 8, 120, 300), (2, 9, 420, 3600), (3, 10, 4020, 0)]
        {
            limits.note_attempt("test:1", UNIX_EPOCH + Duration::from_secs(seconds));
            assert_eq!(limits.saved.panes[0].attempts, attempt);
            if attempt < 3 {
                assert_eq!(limits.saved.panes[0].due_ms, (seconds + next_delay) * 1000);
            } else {
                assert!(limits.saved.panes[0].sent);
            }
            let mut next = rec(progress, None);
            next.agent.as_mut().unwrap().user_prompt = Some(crate::connector::UserPrompt {
                at: Some(seconds as i64),
                digest: crate::connector::hash_str("continue"),
            });
            limits.reap_finished(&HashMap::from([("test:1".into(), next)]));
            assert_eq!(limits.saved.panes.len(), 1);
            assert_eq!(limits.saved.panes[0].attempts, attempt);
            assert_eq!(limits.saved.panes[0].progress, progress);
            assert_eq!(limits.saved.panes[0].automatic, Automatic::None);
        }
        let mut user = rec(11, None);
        user.agent.as_mut().unwrap().user_prompt = Some(crate::connector::UserPrompt {
            at: Some(5000),
            digest: crate::connector::hash_str("a different user prompt"),
        });
        limits.reap_finished(&HashMap::from([("test:1".into(), user)]));
        assert!(limits.saved.panes.is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn persisted_due_time_uses_wall_clock_milliseconds() {
        let at = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
        assert_eq!(system(millis(at)), at);
    }
}
