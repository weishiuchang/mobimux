//! Which changes in the agents are worth a notification: an agent starting to wait on the user, a
//! new reply, and an agent that stopped working. Watches each scan's panes and hands notes to push.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::app::App;
use crate::monitor::{PaneRec, State, hash_str};
use crate::push::{Kind, Note};
use crate::screen::Dialog;
use crate::store::AutoFix;
use crate::stuck::{Alert, AlertKind};

/// The session key (`store::session_key`) of the session holding the pane, for its own
/// notification settings.
pub fn session_of(panes: &HashMap<String, PaneRec>, pane: &str) -> Option<String> {
    panes
        .get(pane)
        .map(|r| crate::store::session_key(&r.server.name(), &r.info.session_name))
}

/// How long an agent must stay idle after working before it counts as stopped, so a pause
/// between tool calls does not. Shared with follow-ups, which use the same stop.
pub(crate) const STOP_QUIET: Duration = Duration::from_secs(4);

/// What was last seen of one agent pane.
struct Seen {
    state: State,
    /// A hash of the agent's latest reply.
    reply: Option<u64>,
    /// The latest reply when the agent last started working.
    reply_at_start: Option<u64>,
    /// The reply last sent as a `Reply` note.
    announced: Option<u64>,
    /// The agent worked since it last stopped.
    worked: bool,
    idle_since: Option<Instant>,
    /// The stuck/loop alert last seen, by signature.
    alert: Option<u64>,
}

#[derive(Default)]
pub struct Watch {
    panes: HashMap<String, Seen>,
}

/// What one agent pane looks like in a scan, as far as notifications care.
pub struct Snap<'a> {
    pub key: &'a str,
    /// The session's name: who messages come from.
    pub title: &'a str,
    pub agent: &'a str,
    pub state: State,
    pub reply: Option<&'a str>,
    pub preview: Option<&'a str>,
    /// A question or permission prompt on screen.
    pub dialog: Option<&'a Dialog>,
    /// A stuck/loop warning, when the user's auto-fix setting is Prompt.
    pub alert: Option<&'a Alert>,
}

impl Watch {
    /// Compares a scan with the last one and sends what changed.
    pub fn observe(&mut self, app: &App, panes: &HashMap<String, PaneRec>) {
        let prompt_alerts = app.store.settings().auto_fix == AutoFix::Prompt;
        let snaps: Vec<Snap> = panes
            .iter()
            .filter_map(|(key, rec)| {
                let agent = rec.agent.as_ref()?;
                Some(Snap {
                    key,
                    title: &rec.info.session_name,
                    agent: agent.plugin.id(),
                    state: agent.state,
                    reply: agent.reply.as_deref(),
                    preview: agent.preview.as_deref(),
                    dialog: agent.dialog.as_ref(),
                    alert: if prompt_alerts {
                        agent.alert.as_ref()
                    } else {
                        None
                    },
                })
            })
            .collect();
        let notes = self.step(&snaps, Instant::now());
        if let Some(push) = &app.push {
            for note in notes {
                let session = session_of(panes, &note.pane);
                push.notify(note, session.as_deref());
            }
        }
    }

    /// The notes one scan calls for. A pane seen for the first time (every pane, when mobimux
    /// starts) only sets what later scans compare with.
    fn step(&mut self, snaps: &[Snap], now: Instant) -> Vec<Note> {
        self.panes.retain(|k, _| snaps.iter().any(|s| s.key == k));
        let mut notes = Vec::new();
        for snap in snaps {
            let reply = snap.reply.map(hash_str);
            let Some(seen) = self.panes.get_mut(snap.key) else {
                self.panes.insert(
                    snap.key.to_string(),
                    Seen {
                        state: snap.state,
                        reply,
                        reply_at_start: reply,
                        announced: None,
                        worked: snap.state == State::Working,
                        idle_since: None,
                        // An alert already there when mobimux starts is not news.
                        alert: snap.alert.map(|a| a.signature),
                    },
                );
                continue;
            };
            let note = |kind, body: String, repeats_reply| Note {
                kind,
                pane: snap.key.to_string(),
                title: snap.title.to_string(),
                body,
                agent: snap.agent.to_string(),
                repeats_reply,
                dialog: None,
                url: None,
            };
            let latest = || snap.reply.or(snap.preview).unwrap_or_default().to_string();

            let alert_sig = snap.alert.map(|a| a.signature);
            if alert_sig != seen.alert {
                seen.alert = alert_sig;
                if let Some(alert) = snap.alert {
                    let body = match alert.kind {
                        AlertKind::Stuck => {
                            format!("Needs you: {} looks stuck: {}", snap.title, alert.detail)
                        }
                        AlertKind::Loop => {
                            format!("Needs you: {} may be looping: {}", snap.title, alert.detail)
                        }
                    };
                    notes.push(note(Kind::Asking, body, false));
                }
            }

            if snap.state == State::Asking && seen.state != State::Asking {
                let question = snap
                    .dialog
                    .map(|d| d.question.as_str())
                    .filter(|q| !q.trim().is_empty())
                    .map_or_else(latest, str::to_string);
                notes.push(Note {
                    dialog: snap.dialog.cloned(),
                    ..note(Kind::Asking, format!("Needs you: {question}"), false)
                });
            }
            if reply.is_some() && reply != seen.reply {
                seen.reply = reply;
                seen.announced = reply;
                notes.push(note(Kind::Reply, latest(), false));
            }
            match snap.state {
                State::Working => {
                    if !seen.worked {
                        seen.reply_at_start = reply;
                    }
                    seen.worked = true;
                    seen.idle_since = None;
                }
                State::Asking => {
                    seen.worked = false;
                    seen.idle_since = None;
                }
                State::Idle if seen.worked => {
                    let since = *seen.idle_since.get_or_insert(now);
                    if now.duration_since(since) >= STOP_QUIET {
                        seen.worked = false;
                        seen.idle_since = None;
                        // The turn's reply if it wrote one; otherwise what it did last.
                        let body = if reply != seen.reply_at_start {
                            latest()
                        } else {
                            snap.preview.unwrap_or("Finished working").to_string()
                        };
                        let repeats = reply.is_some() && reply == seen.announced;
                        notes.push(note(Kind::Stopped, body, repeats));
                    }
                }
                State::Idle => {}
            }
            seen.state = snap.state;
        }
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap<'a>(state: State, reply: Option<&'a str>, question: Option<&'a str>) -> Snap<'a> {
        Snap {
            key: "default:1",
            title: "api",
            agent: "claude",
            state,
            reply,
            preview: Some("Bash cargo test"),
            dialog: question.map(|q| {
                &*Box::leak(Box::new(Dialog {
                    question: q.to_string(),
                    sig: "s".into(),
                    ..Default::default()
                }))
            }),
            alert: None,
        }
    }

    fn kinds(notes: &[Note]) -> Vec<(Kind, String, bool)> {
        notes
            .iter()
            .map(|n| (n.kind, n.body.clone(), n.repeats_reply))
            .collect()
    }

    #[test]
    fn a_stuck_alert_at_start_is_not_news_but_a_new_one_is() {
        let alert = Alert {
            kind: AlertKind::Stuck,
            since: 1,
            detail: "No transcript progress for 10 minutes".into(),
            signature: 7,
        };
        let mut w = Watch::default();
        let t = Instant::now();
        let mut s = snap(State::Working, Some("old"), None);
        s.alert = Some(&alert);
        assert!(w.step(&[s], t).is_empty());
        let mut s = snap(State::Working, Some("old"), None);
        s.alert = Some(&alert);
        assert!(w.step(&[s], t + Duration::from_secs(1)).is_empty());
        let mut w = Watch::default();
        assert!(
            w.step(&[snap(State::Working, Some("old"), None)], t)
                .is_empty()
        );
        let mut s = snap(State::Working, Some("old"), None);
        s.alert = Some(&alert);
        let notes = w.step(&[s], t + Duration::from_secs(1));
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].kind, Kind::Asking);
        assert!(notes[0].body.contains("looks stuck"));
    }

    #[test]
    fn what_was_there_at_start_is_not_news() {
        let mut w = Watch::default();
        let t = Instant::now();
        assert!(
            w.step(&[snap(State::Asking, Some("old"), Some("Allow?"))], t)
                .is_empty()
        );
        assert!(
            w.step(&[snap(State::Asking, Some("old"), Some("Allow?"))], t)
                .is_empty()
        );
    }

    #[test]
    fn a_turn_brings_its_replies_and_one_stop() {
        let mut w = Watch::default();
        let t = Instant::now();
        let s = Duration::from_secs(1);
        w.step(&[snap(State::Idle, Some("old"), None)], t);
        assert!(
            w.step(&[snap(State::Working, Some("old"), None)], t + s)
                .is_empty()
        );
        let n = w.step(&[snap(State::Working, Some("Looking."), None)], t + 2 * s);
        assert_eq!(kinds(&n), [(Kind::Reply, "Looking.".into(), false)]);
        // A short pause between tool calls is not a stop.
        assert!(
            w.step(&[snap(State::Idle, Some("Looking."), None)], t + 3 * s)
                .is_empty()
        );
        assert!(
            w.step(&[snap(State::Working, Some("Looking."), None)], t + 4 * s)
                .is_empty()
        );
        let n = w.step(&[snap(State::Working, Some("Done."), None)], t + 5 * s);
        assert_eq!(kinds(&n), [(Kind::Reply, "Done.".into(), false)]);
        assert!(
            w.step(&[snap(State::Idle, Some("Done."), None)], t + 6 * s)
                .is_empty()
        );
        let n = w.step(&[snap(State::Idle, Some("Done."), None)], t + 11 * s);
        assert_eq!(kinds(&n), [(Kind::Stopped, "Done.".into(), true)]);
        assert!(
            w.step(&[snap(State::Idle, Some("Done."), None)], t + 20 * s)
                .is_empty()
        );
    }

    #[test]
    fn a_turn_without_a_reply_stops_with_what_it_did() {
        let mut w = Watch::default();
        let t = Instant::now();
        let s = Duration::from_secs(1);
        w.step(&[snap(State::Idle, Some("old"), None)], t);
        w.step(&[snap(State::Working, Some("old"), None)], t + s);
        w.step(&[snap(State::Idle, Some("old"), None)], t + 2 * s);
        let n = w.step(&[snap(State::Idle, Some("old"), None)], t + 7 * s);
        assert_eq!(
            kinds(&n),
            [(Kind::Stopped, "Bash cargo test".into(), false)]
        );
    }

    #[test]
    fn waiting_on_the_user_is_told_once_with_the_question() {
        let mut w = Watch::default();
        let t = Instant::now();
        w.step(&[snap(State::Working, Some("old"), None)], t);
        let n = w.step(
            &[snap(State::Asking, Some("old"), Some("Run rm -rf build?"))],
            t,
        );
        assert_eq!(
            kinds(&n),
            [(Kind::Asking, "Needs you: Run rm -rf build?".into(), false)]
        );
        assert!(
            w.step(
                &[snap(State::Asking, Some("old"), Some("Run rm -rf build?"))],
                t
            )
            .is_empty()
        );
        // Answered and back to work, then done: no stop for the time it was waiting.
        w.step(&[snap(State::Working, Some("old"), None)], t);
        let later = t + Duration::from_secs(10);
        w.step(&[snap(State::Idle, Some("old"), None)], later);
        let n = w.step(&[snap(State::Idle, Some("old"), None)], later + STOP_QUIET);
        assert_eq!(kinds(&n)[0].0, Kind::Stopped);
    }
}
