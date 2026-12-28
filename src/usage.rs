//! Persistent, always-on continuation after a verified temporary usage limit.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::agents::UsageLimit;
use crate::app::App;
use crate::connector::AgentIdentity;
use crate::monitor::State;
use crate::screen::Key;

const CLIENT: &str = "usage-limit";
const BACKOFF_SECS: [u64; 3] = [120, 300, 3600];
const RESET_BUFFER_SECS: u64 = 120;
const MATCH_MAX: usize = 300;
const MAX_CUSTOM_WAIT_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const TIMER_CANCEL_SETTLE_MS: u64 = 5_000;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_due_ms: Option<u64>,
    #[serde(default)]
    custom: bool,
    // Short grace window after sending an agent's timer-cancel keys so the resulting footer or
    // status update on the same idle user turn does not wipe a custom schedule or cancellation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settle_until_ms: Option<u64>,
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
    pub custom: bool,
    pub default_reset_at: Option<u64>,
    pub agent_timer: bool,
    pub agent_timer_at: Option<u64>,
    pub can_cancel_agent_timer: bool,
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

    pub fn view(&self, pane: &str, live: Option<&UsageLimit>) -> Option<View> {
        let timer = live.and_then(|u| u.agent_timer.as_ref());
        self.saved
            .panes
            .iter()
            .find(|p| p.pane == pane && !p.sent)
            .map(|p| View {
                reset_at: p.due_ms,
                matched: p.matched.clone(),
                attempt: p.attempts,
                max_attempts: if p.timed_reset || p.custom { 1 } else { 3 },
                timed_reset: p.timed_reset,
                custom: p.custom,
                default_reset_at: p.default_due_ms,
                agent_timer: timer.is_some(),
                agent_timer_at: timer.and_then(|t| t.at).map(millis),
                can_cancel_agent_timer: timer.is_some_and(|t| !t.cancel_keys.is_empty()),
            })
    }

    pub fn waiting(&self, pane: &str) -> bool {
        self.saved.panes.iter().any(|p| p.pane == pane && !p.sent)
    }

    pub fn cancel(&mut self, pane: &str) -> bool {
        let mut changed = false;
        for pending in &mut self.saved.panes {
            if pending.pane == pane && !pending.sent {
                pending.sent = true;
                pending.cancelled = true;
                pending.automatic = Automatic::None;
                pending.settle_until_ms = None;
                changed = true;
            }
        }
        if changed {
            self.save();
        }
        changed
    }

    fn mark_cancelled_expected(
        &mut self,
        expected: &Pending,
        settle_until_ms: Option<u64>,
    ) -> bool {
        let Some(pending) = self.saved.panes.iter_mut().find(|p| {
            p.pane == expected.pane
                && !p.sent
                && p.identity == expected.identity
                && p.transcript == expected.transcript
                && p.user_prompt == expected.user_prompt
        }) else {
            return false;
        };
        pending.sent = true;
        pending.cancelled = true;
        pending.automatic = Automatic::None;
        pending.settle_until_ms = settle_until_ms;
        self.save();
        true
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

    fn arm(&mut self, rec: &crate::monitor::PaneRec, now: SystemTime) -> bool {
        let Some(agent) = &rec.agent else {
            return false;
        };
        if agent.state == State::Working {
            return false;
        }
        let Some(found) = &agent.usage_limit else {
            return false;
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
            return false;
        }
        self.saved.panes.retain(|p| p.pane != rec.key);
        let buffered = found
            .reset_at
            .and_then(|reset| reset.checked_add(Duration::from_secs(RESET_BUFFER_SECS)));
        let timed_reset = buffered.is_some();
        let due = buffered.unwrap_or_else(|| {
            now.checked_add(Duration::from_secs(BACKOFF_SECS[0]))
                .unwrap_or(now)
        });
        let due_ms = millis(due);
        self.saved.panes.push(Pending {
            pane: rec.key.clone(),
            matched,
            identity,
            transcript,
            user_prompt: agent.user_prompt,
            progress: agent.progress,
            automatic: Automatic::None,
            due_ms,
            default_due_ms: Some(due_ms),
            custom: false,
            settle_until_ms: None,
            attempts: 0,
            sent: false,
            cancelled: false,
            timed_reset,
        });
        self.save();
        true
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
        if current.timed_reset || current.custom || current.attempts >= 3 {
            current.sent = true;
        } else {
            let delay = BACKOFF_SECS[usize::from(current.attempts)];
            current.due_ms = millis(now.checked_add(Duration::from_secs(delay)).unwrap_or(now));
        }
    }

    fn note_delivery_error(&mut self, pane: &str, now: SystemTime) {
        let Some(current) = self
            .saved
            .panes
            .iter_mut()
            .find(|p| p.pane == pane && !p.sent)
        else {
            return;
        };
        current.attempts = current.attempts.saturating_add(1);
        current.automatic = Automatic::None;
        if current.attempts >= 3 {
            current.sent = true;
        } else {
            let delay = BACKOFF_SECS[usize::from(current.attempts - 1)];
            current.due_ms = millis(now.checked_add(Duration::from_secs(delay)).unwrap_or(now));
        }
    }

    fn update_schedule(
        &mut self,
        expected: &Pending,
        due_ms: u64,
        settle_until_ms: Option<u64>,
    ) -> bool {
        let Some(current) = self.saved.panes.iter_mut().find(|p| {
            p.pane == expected.pane
                && !p.sent
                && p.identity == expected.identity
                && p.transcript == expected.transcript
                && p.user_prompt == expected.user_prompt
        }) else {
            return false;
        };
        current.due_ms = due_ms;
        current.custom = current.default_due_ms != Some(due_ms);
        current.automatic = Automatic::None;
        if settle_until_ms.is_some() {
            current.settle_until_ms = settle_until_ms;
        }
        self.save();
        true
    }

    fn reap_finished(
        &mut self,
        panes: &HashMap<String, crate::monitor::PaneRec>,
        now: SystemTime,
    ) -> HashSet<String> {
        let before = self.saved.panes.clone();
        self.saved.panes.retain_mut(|pending| {
            let Some(rec) = panes.get(&pending.pane) else {
                return false;
            };
            let Some(agent) = &rec.agent else {
                return false;
            };
            reconcile(pending, agent, now)
        });
        let mut changed = HashSet::new();
        if before != self.saved.panes {
            for p in &before {
                if !self.saved.panes.contains(p) {
                    changed.insert(p.pane.clone());
                }
            }
            for p in &self.saved.panes {
                if !before.contains(p) {
                    changed.insert(p.pane.clone());
                }
            }
            self.save();
        }
        changed
    }
}

/// Keeps one retry sequence through its own automatic turn; any later user turn supersedes it.
fn reconcile(pending: &mut Pending, agent: &crate::connector::Agent, now: SystemTime) -> bool {
    if agent.identity != pending.identity
        || agent.transcript().map(Path::to_path_buf) != pending.transcript
    {
        return false;
    }
    let now_ms = millis(now);
    let settling = match pending.settle_until_ms {
        Some(until) if now_ms <= until => true,
        Some(_) => {
            pending.settle_until_ms = None;
            false
        }
        None => false,
    };
    let user_changed = pending.user_prompt != agent.user_prompt;
    let progress_changed = pending.progress != agent.progress;
    match pending.automatic {
        Automatic::None => {
            if agent.state == State::Working || user_changed {
                return false;
            }
            if progress_changed {
                if settling {
                    pending.progress = agent.progress;
                    if let Some(found) = &agent.usage_limit {
                        pending.matched = found.matched.chars().take(MATCH_MAX).collect();
                    }
                    return true;
                }
                return false;
            }
            if settling && let Some(found) = &agent.usage_limit {
                pending.matched = found.matched.chars().take(MATCH_MAX).collect();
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

async fn send_keys(tmux: &crate::connector::TmuxLocation, keys: &[Key]) -> Result<()> {
    for key in keys {
        match key {
            Key::Text(text) => tmux.server.send_literal(&tmux.pane.pane_id, text).await?,
            Key::Named(name, times) => {
                tmux.server
                    .send_key_times(&tmux.pane.pane_id, name, *times)
                    .await?
            }
        }
    }
    Ok(())
}

/// Verifies the pane still holds the exact same idle agent and turn before any send or change.
fn verify_unchanged(
    app: &App,
    pane: &str,
    pending: &Pending,
) -> Result<(crate::monitor::PaneRec, crate::connector::Agent)> {
    let Some(rec) = app.pane(pane) else {
        cancel(app, pane);
        anyhow::bail!("That pane has closed");
    };
    let Some(agent) = rec.agent.clone() else {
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
    Ok((rec, agent))
}

/// Detects limits and sends overdue continuations after the app's latest scan is installed.
pub async fn run(app: &Arc<App>) {
    let panes = app.panes();
    let now = SystemTime::now();
    let changed = {
        let mut limits = app.usage_limits.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = limits.reap_finished(&panes, now);
        for rec in panes.values() {
            if limits.arm(rec, now) {
                changed.insert(rec.key.clone());
            }
        }
        changed
    };
    for pane in changed {
        let _ = app.chat_notify.send(pane);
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
    let changed = app
        .usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancel(pane);
    if changed {
        let _ = app.chat_notify.send(pane.to_string());
    }
}

pub async fn cancel_with_agent(app: &Arc<App>, pane: &str, cancel_agent_timer: bool) -> Result<()> {
    if !cancel_agent_timer {
        cancel(app, pane);
        return Ok(());
    }
    let pending = {
        app.usage_limits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending(pane)
    };
    let Some(pending) = pending else {
        return Ok(());
    };
    let (rec, agent) = verify_unchanged(app, pane, &pending)?;
    let keys = agent
        .usage_limit
        .as_ref()
        .and_then(|u| u.agent_timer.as_ref())
        .map(|t| t.cancel_keys.clone())
        .unwrap_or_default();
    if !keys.is_empty() {
        send_keys(rec.tmux_pane(), &keys).await?;
    }
    let settle = (!keys.is_empty())
        .then(|| millis(SystemTime::now()).saturating_add(TIMER_CANCEL_SETTLE_MS));
    let changed = app
        .usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .mark_cancelled_expected(&pending, settle);
    if !changed {
        anyhow::bail!("The usage-limit wait changed before it could be cancelled");
    }
    let _ = app.chat_notify.send(pane.to_string());
    Ok(())
}

pub async fn reschedule(
    app: &Arc<App>,
    pane: &str,
    due_ms: u64,
    cancel_agent_timer: bool,
) -> Result<()> {
    let now_ms = millis(SystemTime::now());
    if due_ms <= now_ms {
        anyhow::bail!("Choose a future time, or tap Resume now");
    }
    if due_ms.saturating_sub(now_ms) > MAX_CUSTOM_WAIT_MS {
        anyhow::bail!("Choose a time within 30 days");
    }
    let pending = {
        app.usage_limits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending(pane)
    };
    let Some(pending) = pending else {
        anyhow::bail!("No active usage-limit wait for that session");
    };
    let (rec, agent) = verify_unchanged(app, pane, &pending)?;
    let keys = if cancel_agent_timer {
        agent
            .usage_limit
            .as_ref()
            .and_then(|u| u.agent_timer.as_ref())
            .map(|t| t.cancel_keys.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if !keys.is_empty() {
        send_keys(rec.tmux_pane(), &keys).await?;
    }
    let settle = (!keys.is_empty())
        .then(|| millis(SystemTime::now()).saturating_add(TIMER_CANCEL_SETTLE_MS));
    let updated = app
        .usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .update_schedule(&pending, due_ms, settle);
    if !updated {
        anyhow::bail!("The usage-limit wait changed before it could be updated");
    }
    let _ = app.chat_notify.send(pane.to_string());
    Ok(())
}

pub fn view(app: &App, pane: &str, live: Option<&UsageLimit>) -> Option<View> {
    app.usage_limits
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .view(pane, live)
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
    let (rec, agent) = verify_unchanged(app, pane, &pending)?;
    if let Some(limit) = &agent.usage_limit
        && !limit.dismiss_keys.is_empty()
    {
        send_keys(rec.tmux_pane(), &limit.dismiss_keys).await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let seq = crate::connector::hash_str(&pending.pane)
        ^ u64::from(pending.attempts)
        ^ (pending.due_ms.rotate_left(17));
    let result = crate::actions::prompt(app, pane, CLIENT, seq, "continue").await;
    {
        let mut limits = app.usage_limits.lock().unwrap_or_else(|e| e.into_inner());
        if result.is_ok() {
            limits.note_attempt(pane, SystemTime::now());
        } else {
            limits.note_delivery_error(pane, SystemTime::now());
        }
        limits.save();
    }
    let _ = app.chat_notify.send(pane.to_string());
    result.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{self, AgentTimer, Located};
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
            agent_timer: None,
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
        let view = limits.view("test:1", None).unwrap();
        assert_eq!(view.reset_at, 240_000);
        assert_eq!(view.default_reset_at, Some(240_000));
        assert!(!view.custom);
        let mut reopened = Limits::open(&path);
        assert_eq!(reopened.view("test:1", None).unwrap().reset_at, 240_000);
        reopened.reap_finished(
            &HashMap::from([("test:1".into(), rec(8, Some(reset)))]),
            UNIX_EPOCH,
        );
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
            default_due_ms: Some(0),
            custom: false,
            settle_until_ms: None,
            attempts: 2,
            sent: false,
            cancelled: false,
            timed_reset: false,
        };
        limits.saved.panes.push(pending);
        assert_eq!(limits.view("p", None).unwrap().max_attempts, 3);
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
            limits.reap_finished(
                &HashMap::from([("test:1".into(), next)]),
                UNIX_EPOCH + Duration::from_secs(seconds),
            );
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
        limits.reap_finished(
            &HashMap::from([("test:1".into(), user)]),
            UNIX_EPOCH + Duration::from_secs(5000),
        );
        assert!(limits.saved.panes.is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn reschedule_and_cancel_agent_timer_survive_settle() {
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-reschedule-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let reset = UNIX_EPOCH + Duration::from_secs(3600);
        let mut current = rec(7, Some(reset));
        current
            .agent
            .as_mut()
            .unwrap()
            .usage_limit
            .as_mut()
            .unwrap()
            .agent_timer = Some(AgentTimer {
            at: Some(reset),
            cancel_keys: vec![Key::Named("Escape", 1)],
        });
        let mut limits = Limits::open(&path);
        limits.arm(&current, UNIX_EPOCH);
        let live = current.agent.as_ref().unwrap().usage_limit.as_ref();
        let initial = limits.view("test:1", live).unwrap();
        assert!(initial.agent_timer);
        assert_eq!(initial.agent_timer_at, Some(3_600_000));
        assert!(initial.can_cancel_agent_timer);

        // User chooses a later time and cancels the agent's own timer.
        let pending = limits.pending("test:1").unwrap();
        let custom_due = 7_200_000;
        assert!(limits.update_schedule(&pending, custom_due, Some(5_000)));
        let custom_view = limits.view("test:1", None).unwrap();
        assert_eq!(custom_view.reset_at, custom_due);
        assert!(custom_view.custom);
        assert_eq!(custom_view.default_reset_at, Some(3_720_000));
        assert!(!custom_view.agent_timer);

        // An idle footer/status update inside the settle window keeps the custom schedule and
        // absorbs the new progress/matched text instead of re-arming at the default reset.
        let mut settled = rec(8, Some(reset));
        settled
            .agent
            .as_mut()
            .unwrap()
            .usage_limit
            .as_mut()
            .unwrap()
            .matched = "footer without timer".into();
        limits.reap_finished(
            &HashMap::from([("test:1".into(), settled.clone())]),
            UNIX_EPOCH + Duration::from_secs(2),
        );
        assert!(!limits.arm(&settled, UNIX_EPOCH + Duration::from_secs(2)));
        assert_eq!(limits.view("test:1", None).unwrap().reset_at, custom_due);

        // Cancelling with an agent timer must reject a stale/superseded pending snapshot, and
        // when committed against the live snapshot it survives a settle-window footer/status change
        // without re-arming.
        let mut stale = limits.pending("test:1").unwrap();
        stale.user_prompt = Some(crate::connector::UserPrompt {
            at: Some(99),
            digest: crate::connector::hash_str("different"),
        });
        assert!(!limits.mark_cancelled_expected(&stale, Some(8_000)));
        assert!(limits.waiting("test:1"));

        let live_pending = limits.pending("test:1").unwrap();
        assert!(limits.mark_cancelled_expected(&live_pending, Some(8_000)));
        assert!(limits.cancelled("test:1"));
        assert!(!limits.waiting("test:1"));

        let mut after_cancel = settled.clone();
        after_cancel.agent.as_mut().unwrap().progress = 9;
        after_cancel
            .agent
            .as_mut()
            .unwrap()
            .usage_limit
            .as_mut()
            .unwrap()
            .matched = "footer after cancel".into();
        limits.reap_finished(
            &HashMap::from([("test:1".into(), after_cancel.clone())]),
            UNIX_EPOCH + Duration::from_secs(6),
        );
        assert!(!limits.arm(&after_cancel, UNIX_EPOCH + Duration::from_secs(6)));
        assert!(limits.cancelled("test:1"));

        // After the settle window ends, a real user prompt clears the cancelled wait.
        let mut moved = after_cancel;
        moved.agent.as_mut().unwrap().user_prompt = Some(crate::connector::UserPrompt {
            at: Some(10),
            digest: crate::connector::hash_str("new prompt"),
        });
        limits.reap_finished(
            &HashMap::from([("test:1".into(), moved)]),
            UNIX_EPOCH + Duration::from_secs(10),
        );
        assert!(!limits.waiting("test:1"));
        assert!(!limits.cancelled("test:1"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn failed_custom_delivery_backs_off_instead_of_dropping() {
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-delivery-err-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let reset = UNIX_EPOCH + Duration::from_secs(3600);
        let mut limits = Limits::open(&path);
        limits.arm(&rec(7, Some(reset)), UNIX_EPOCH);
        let pending = limits.pending("test:1").unwrap();
        assert!(limits.update_schedule(&pending, 5_000_000, None));

        // First two failed deliveries back off rather than dropping the custom schedule.
        limits.note_delivery_error("test:1", UNIX_EPOCH + Duration::from_secs(5000));
        assert!(limits.waiting("test:1"));
        assert_eq!(limits.view("test:1", None).unwrap().reset_at, 5_120_000);
        limits.note_delivery_error("test:1", UNIX_EPOCH + Duration::from_secs(5120));
        assert!(limits.waiting("test:1"));
        assert_eq!(limits.view("test:1", None).unwrap().reset_at, 5_420_000);
        // Third consecutive failure stops the sequence.
        limits.note_delivery_error("test:1", UNIX_EPOCH + Duration::from_secs(5420));
        assert!(!limits.waiting("test:1"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn overflowing_reset_timestamp_falls_back_to_backoff() {
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-overflow-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        // Construct a valid SystemTime within 60 seconds of the platform ceiling if reachable.
        let near_max = UNIX_EPOCH
            .checked_add(Duration::from_secs(u64::MAX - 30))
            .unwrap_or(UNIX_EPOCH + Duration::from_secs(1_000_000));
        let mut limits = Limits::open(&path);
        assert!(limits.arm(&rec(1, Some(near_max)), UNIX_EPOCH));
        assert!(limits.waiting("test:1"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn working_agent_does_not_arm_usage_limit() {
        let path = std::env::temp_dir().join(format!(
            "mobimux-usage-working-{}-{:?}/limits.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut current = rec(7, Some(UNIX_EPOCH + Duration::from_secs(120)));
        current.agent.as_mut().unwrap().state = State::Working;
        let mut limits = Limits::open(&path);
        assert!(!limits.arm(&current, UNIX_EPOCH));
        assert!(!limits.waiting("test:1"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn persisted_due_time_uses_wall_clock_milliseconds() {
        let at = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
        assert_eq!(system(millis(at)), at);
    }
}
