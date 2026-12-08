//! Stuck and looping agents: no transcript progress for a while, or the same tool calls with the
//! same results again and again. Watches each scan, marks the agent, and makes the one corrective
//! prompt the user's auto-fix setting allows.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::agents::Ev;
use crate::agents::kit::one_line;
use crate::monitor::{AgentRec, Outside, PaneRec, State};
use crate::store::AutoFix;

/// How long a working agent's transcript may stay unchanged before it looks stuck.
pub const STUCK_AFTER: Duration = Duration::from_secs(10 * 60);
/// How long the same repeated tool cycle must keep being the latest one before it is a loop.
pub const LOOP_CONFIRM: Duration = Duration::from_secs(30);
/// The same cycle this many times is a loop.
const LOOP_CYCLES: usize = 3;
/// The longest cycle of tool calls considered.
const LOOP_MAX_PERIOD: usize = 4;
/// The most recent completed tool calls examined.
const LOOP_ACTIONS_MAX: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertKind {
    Stuck,
    Loop,
}

/// What the page shows for an agent that looks stuck or looping.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Alert {
    pub kind: AlertKind,
    /// When the condition began, in seconds since the epoch.
    pub since: u64,
    pub detail: String,
    /// Identifies this condition for dismissal and one auto-fix; not needed by the page.
    #[serde(skip)]
    pub signature: u64,
}

impl Alert {
    /// The corrective prompt sent by auto-fix, or by the user's Fix button.
    pub fn fix_text(&self) -> String {
        match self.kind {
            AlertKind::Stuck => format!(
                "You have made no visible progress for {} minutes. Stop and reassess: say what you are trying and what is blocking you, then continue with a different approach if needed.",
                STUCK_AFTER.as_secs() / 60
            ),
            AlertKind::Loop => "You appear to be repeating the same actions without progress. Stop, explain what is failing, and try a different approach.".to_string(),
        }
    }
}

/// A repeated tool cycle found at the end of a transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopInfo {
    pub signature: u64,
    pub detail: String,
}

/// A corrective prompt to send to the agent in `key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    pub key: String,
    pub signature: u64,
    pub text: String,
}

#[derive(Default)]
pub struct Detector {
    tracks: HashMap<String, Track>,
}

struct Track {
    state: State,
    progress: u64,
    last_progress: Instant,
    loop_sig: Option<u64>,
    loop_since: Instant,
    alert: Option<Alert>,
    /// The alert the user dismissed; it stays away until progress or a different condition.
    dismissed: Option<u64>,
    /// The alert auto-fix (or the user's Fix) already answered, once per condition.
    fixed_for: Option<u64>,
}

impl Track {
    fn new(agent: &AgentRec, now: Instant) -> Self {
        Track {
            state: agent.state,
            progress: agent.progress,
            last_progress: now,
            loop_sig: agent.looped.as_ref().map(|l| l.signature),
            loop_since: now,
            alert: None,
            dismissed: None,
            fixed_for: None,
        }
    }

    /// Updates what is known and returns the alert for this scan, if any.
    fn observe(
        &mut self,
        state: State,
        progress: u64,
        looped: Option<&LoopInfo>,
        has_transcript: bool,
        now: Instant,
        unix: u64,
    ) -> Option<Alert> {
        if self.state != state {
            self.state = state;
            self.last_progress = now;
            self.loop_since = now;
            self.loop_sig = looped.map(|l| l.signature);
            self.dismissed = None;
            self.fixed_for = None;
        }
        if self.progress != progress {
            self.progress = progress;
            self.last_progress = now;
        }
        let loop_sig = looped.map(|l| l.signature);
        if loop_sig != self.loop_sig {
            self.loop_sig = loop_sig;
            self.loop_since = now;
            self.dismissed = None;
            self.fixed_for = None;
        }
        let mut alert = None;
        if has_transcript && state == State::Working {
            if let Some(info) = looped
                && now.duration_since(self.loop_since) >= LOOP_CONFIRM
            {
                alert = Some(Alert {
                    kind: AlertKind::Loop,
                    since: unix.saturating_sub(now.duration_since(self.loop_since).as_secs()),
                    detail: info.detail.clone(),
                    signature: info.signature,
                });
            }
            if alert.is_none() && now.duration_since(self.last_progress) >= STUCK_AFTER {
                alert = Some(Alert {
                    kind: AlertKind::Stuck,
                    since: unix.saturating_sub(now.duration_since(self.last_progress).as_secs()),
                    detail: format!(
                        "No transcript progress for {} minutes",
                        STUCK_AFTER.as_secs() / 60
                    ),
                    signature: self.progress,
                });
            }
        }
        if alert
            .as_ref()
            .is_some_and(|a| self.dismissed == Some(a.signature))
        {
            alert = None;
        }
        self.alert = alert.clone();
        alert
    }
}

impl Detector {
    /// Marks each agent with what this scan says, and returns the fixes auto mode should send.
    pub fn observe(
        &mut self,
        panes: &mut HashMap<String, PaneRec>,
        outside: &mut Outside,
        now: Instant,
        unix: u64,
        auto: AutoFix,
    ) -> Vec<Fix> {
        let mut fixes = Vec::new();
        let mut live = HashSet::new();
        for (key, rec) in panes.iter_mut() {
            let Some(agent) = rec.agent.as_mut() else {
                continue;
            };
            live.insert(key.clone());
            let has_transcript = agent.located.transcript.is_some() && agent.progress != 0;
            let track = self
                .tracks
                .entry(key.clone())
                .or_insert_with(|| Track::new(agent, now));
            let alert = track.observe(
                agent.state,
                agent.progress,
                agent.looped.as_ref(),
                has_transcript,
                now,
                unix,
            );
            if let Some(alert) = alert {
                if auto == AutoFix::Auto && track.fixed_for != Some(alert.signature) {
                    track.fixed_for = Some(alert.signature);
                    track.dismissed = Some(alert.signature);
                    track.alert = None;
                    fixes.push(Fix {
                        key: key.clone(),
                        signature: alert.signature,
                        text: alert.fix_text(),
                    });
                } else {
                    agent.alert = Some(alert);
                }
            } else {
                agent.alert = None;
            }
        }
        for (key, agent) in outside.iter_mut() {
            live.insert(key.clone());
            let has_transcript = agent.located.transcript.is_some() && agent.progress != 0;
            let track = self
                .tracks
                .entry(key.clone())
                .or_insert_with(|| Track::new(agent, now));
            agent.alert = track.observe(
                agent.state,
                agent.progress,
                agent.looped.as_ref(),
                has_transcript,
                now,
                unix,
            );
        }
        self.tracks.retain(|k, _| live.contains(k));
        fixes
    }

    /// The fix for the agent's current alert, marked answered so it is not sent twice. The caller
    /// sends it, and calls `undo` if sending fails.
    pub fn fix(&mut self, key: &str) -> Option<Fix> {
        let track = self.tracks.get_mut(key)?;
        let alert = track.alert.clone()?;
        track.fixed_for = Some(alert.signature);
        track.dismissed = Some(alert.signature);
        track.alert = None;
        Some(Fix {
            key: key.to_string(),
            signature: alert.signature,
            text: alert.fix_text(),
        })
    }

    /// Puts back an alert whose fix could not be sent. It stays answered for auto-fix, so a
    /// failing send is not retried every scan; the user can still press Fix.
    pub fn undo(&mut self, key: &str, signature: u64) {
        let Some(track) = self.tracks.get_mut(key) else {
            return;
        };
        if track.dismissed == Some(signature) {
            track.dismissed = None;
        }
    }

    /// Hides the current alert until the agent makes progress or shows a different condition.
    pub fn dismiss(&mut self, key: &str) {
        let Some(track) = self.tracks.get_mut(key) else {
            return;
        };
        if let Some(alert) = &track.alert {
            track.dismissed = Some(alert.signature);
        }
        track.alert = None;
    }
}

fn hash<T: Hash>(value: T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// The last completed tool calls: a cycle of one to four of them, with the same results, repeated
/// three times. A changing result is progress, not a loop.
pub fn detect_loop(events: &[Ev]) -> Option<LoopInfo> {
    let results: HashMap<&str, (u64, bool)> = events
        .iter()
        .filter_map(|e| match e {
            Ev::Result { id, text, error } => Some((id.as_str(), (hash(text), *error))),
            _ => None,
        })
        .collect();
    let mut actions: Vec<(u64, String)> = Vec::new();
    for ev in events {
        let Ev::Tool {
            id,
            name,
            summary,
            input,
            diff,
        } = ev
        else {
            continue;
        };
        let Some((text, error)) = results.get(id.as_str()) else {
            continue;
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        name.hash(&mut h);
        summary.hash(&mut h);
        input.hash(&mut h);
        if let Some(d) = diff {
            d.path.hash(&mut h);
            d.old.hash(&mut h);
            d.new.hash(&mut h);
        }
        text.hash(&mut h);
        error.hash(&mut h);
        let description = if summary.trim().is_empty() {
            name.clone()
        } else {
            format!("{name} {}", one_line(summary))
        };
        actions.push((h.finish(), description));
    }
    if actions.len() > LOOP_ACTIONS_MAX {
        actions.drain(..actions.len() - LOOP_ACTIONS_MAX);
    }
    for period in 1..=LOOP_MAX_PERIOD {
        let need = period * LOOP_CYCLES;
        if actions.len() < need {
            continue;
        }
        let n = actions.len();
        let last = &actions[n - period..];
        let same =
            |slice: &[(u64, String)]| slice.iter().map(|(h, _)| h).eq(last.iter().map(|(h, _)| h));
        if same(&actions[n - 2 * period..n - period])
            && same(&actions[n - 3 * period..n - 2 * period])
        {
            let signature = hash((period, last.iter().map(|(h, _)| *h).collect::<Vec<_>>()));
            let what = if period == 1 {
                "the same action".to_string()
            } else {
                format!("the same {period} actions")
            };
            let mut detail = format!(
                "{what} three times: {}",
                last.iter()
                    .map(|(_, d)| d.as_str())
                    .collect::<Vec<_>>()
                    .join(" → ")
            );
            detail = one_line(&detail);
            if detail.chars().count() > 160 {
                detail = detail.chars().take(159).collect::<String>() + "…";
            }
            return Some(LoopInfo { signature, detail });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(id: &str, name: &str, summary: &str, input: &str) -> Ev {
        Ev::Tool {
            id: id.into(),
            name: name.into(),
            summary: summary.into(),
            input: Some(input.into()),
            diff: None,
        }
    }

    fn result(id: &str, text: &str, error: bool) -> Ev {
        Ev::Result {
            id: id.into(),
            text: text.into(),
            error,
        }
    }

    #[test]
    fn a_repeated_tool_cycle_is_a_loop_and_a_changing_result_is_not() {
        let mut events = Vec::new();
        for i in 0..3 {
            events.push(tool(&format!("t{i}"), "Bash", "cargo test", "cargo test"));
            events.push(result(&format!("t{i}"), "the same failure", true));
        }
        let looped = detect_loop(&events).expect("three identical cycles");
        assert_eq!(
            looped.detail,
            "the same action three times: Bash cargo test"
        );
        events.push(tool("t3", "Bash", "cargo test", "cargo test"));
        events.push(result("t3", "a different failure", true));
        assert!(detect_loop(&events).is_none());
    }

    #[test]
    fn a_two_action_cycle_is_found() {
        let mut events = Vec::new();
        for i in 0..3 {
            events.push(tool(&format!("e{i}"), "Edit", "src/lib.rs", "one"));
            events.push(result(&format!("e{i}"), "edited", false));
            events.push(tool(&format!("t{i}"), "Bash", "cargo test", "cargo test"));
            events.push(result(&format!("t{i}"), "failed", true));
        }
        let looped = detect_loop(&events).expect("three edit/test cycles");
        assert!(looped.detail.starts_with("the same 2 actions three times:"));
    }

    #[test]
    fn stuck_needs_ten_minutes_and_progress_restarts_it() {
        let mut track = Track {
            state: State::Working,
            progress: 1,
            last_progress: Instant::now(),
            loop_sig: None,
            loop_since: Instant::now(),
            alert: None,
            dismissed: None,
            fixed_for: None,
        };
        let start = Instant::now();
        assert!(
            track
                .observe(
                    State::Working,
                    1,
                    None,
                    true,
                    start + STUCK_AFTER - Duration::from_secs(1),
                    1000
                )
                .is_none()
        );
        let alert = track
            .observe(State::Working, 1, None, true, start + STUCK_AFTER, 1000)
            .expect("stuck");
        assert_eq!(alert.kind, AlertKind::Stuck);
        assert!(
            track
                .observe(State::Working, 2, None, true, start + STUCK_AFTER, 1000)
                .is_none()
        );
        assert!(
            track
                .observe(
                    State::Working,
                    2,
                    None,
                    true,
                    start + STUCK_AFTER + STUCK_AFTER - Duration::from_secs(1),
                    1000
                )
                .is_none()
        );
    }

    #[test]
    fn a_loop_alerts_after_it_persists_and_dismissal_holds_until_progress() {
        let info = LoopInfo {
            signature: 42,
            detail: "the same action three times: Bash cargo test".into(),
        };
        let start = Instant::now();
        let mut track = Track {
            state: State::Working,
            progress: 1,
            last_progress: start,
            loop_sig: Some(42),
            loop_since: start,
            alert: None,
            dismissed: None,
            fixed_for: None,
        };
        assert!(
            track
                .observe(
                    State::Working,
                    1,
                    Some(&info),
                    true,
                    start + LOOP_CONFIRM - Duration::from_secs(1),
                    1000
                )
                .is_none()
        );
        let alert = track
            .observe(
                State::Working,
                1,
                Some(&info),
                true,
                start + LOOP_CONFIRM,
                1000,
            )
            .expect("loop");
        assert_eq!(alert.kind, AlertKind::Loop);
        track.alert = Some(alert);
        track.dismissed = Some(42);
        assert!(
            track
                .observe(
                    State::Working,
                    1,
                    Some(&info),
                    true,
                    start + LOOP_CONFIRM,
                    1000
                )
                .is_none()
        );
        assert!(
            track
                .observe(
                    State::Working,
                    2,
                    Some(&info),
                    true,
                    start + LOOP_CONFIRM,
                    1000
                )
                .is_none()
        );
    }
}
