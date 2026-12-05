//! Prompts queued for when an agent finishes its turn, rather than steering it mid-turn. The
//! server holds them, so they go out while the phone sleeps, and works the same for every agent:
//! it types each one as a prompt once the agent has stopped. One goes per turn.
//!
//! A queue is held, and the user notified, when sending could go wrong: the last turn failed (an
//! error or an interruption), sending failed, or the pane's agent is no longer the process the
//! prompts were queued for. Only the user resumes it. Queues live in memory: restarting mobimux
//! drops them.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::actions;
use crate::app::App;
use crate::monitor::{AgentRec, PaneRec, State};
use crate::push::{Kind, Note};

/// How long an agent must stay idle before a queued prompt goes, so a pause between tool calls
/// is not the end of a turn.
const SETTLE: Duration = Duration::from_secs(4);
/// How long a sent prompt has to set the agent working before the next may go (a slash command
/// may never do).
const PICKUP: Duration = Duration::from_secs(15);
/// How long a pane may be missing from scans before its queue is given up.
const GONE_AFTER: Duration = Duration::from_secs(10);
/// The most prompts queued for one pane.
const MAX_ITEMS: usize = 20;
/// The ledger name queued prompts are typed under, so none is typed twice.
const CLIENT: &str = "queue";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Queued {
    pub id: u64,
    pub text: String,
}

/// What a chat shows of its pane's queue.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct View {
    pub items: Vec<Queued>,
    /// Why the queue is held, until the user resumes it.
    pub held: Option<String>,
}

struct PaneQueue {
    items: VecDeque<Queued>,
    /// The agent process the prompts were queued for.
    process: (u32, u64),
    /// Who notifications come from, and their icon: kept for when the pane is gone.
    title: String,
    agent: String,
    held: Option<String>,
    /// The agent has worked since the queue started or last sent.
    worked: bool,
    idle_since: Option<Instant>,
    sent_at: Option<Instant>,
    /// The head is being typed.
    sending: bool,
    missing_since: Option<Instant>,
}

/// A prompt to type now.
pub struct Send {
    pub pane: String,
    pub id: u64,
    pub text: String,
}

#[derive(Default)]
pub struct Queues {
    panes: HashMap<String, PaneQueue>,
    next: u64,
}

impl Queues {
    /// Queues `text` for the agent in `pane`.
    pub fn add(&mut self, pane: &str, rec: &PaneRec, text: &str) -> Result<u64> {
        let Some(agent) = &rec.agent else {
            bail!("There is no agent in this pane");
        };
        let text = text.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            bail!("Nothing to queue");
        }
        // An emptied queue starts afresh: not held, and for whichever agent is there now.
        if self.panes.get(pane).is_some_and(|q| q.items.is_empty()) {
            self.panes.remove(pane);
        }
        let q = self
            .panes
            .entry(pane.to_string())
            .or_insert_with(|| PaneQueue {
                items: VecDeque::new(),
                process: agent.process,
                title: rec.info.session_name.clone(),
                agent: agent.plugin.id().to_string(),
                held: None,
                worked: agent.state != State::Idle,
                idle_since: None,
                sent_at: None,
                sending: false,
                missing_since: None,
            });
        if q.process != agent.process {
            bail!("The agent in this pane changed: send or remove the queued prompts first");
        }
        if q.items.len() >= MAX_ITEMS {
            bail!("At most {MAX_ITEMS} prompts can wait at once");
        }
        self.next += 1;
        q.items.push_back(Queued {
            id: self.next,
            text: text.to_string(),
        });
        Ok(self.next)
    }

    pub fn view(&self, pane: &str) -> Option<View> {
        let q = self.panes.get(pane).filter(|q| !q.items.is_empty())?;
        Some(View {
            items: q.items.iter().cloned().collect(),
            held: q.held.clone(),
        })
    }

    /// Takes a prompt out of the queue, returning its text, unless it is being typed.
    pub fn take(&mut self, pane: &str, id: u64) -> Result<String> {
        let Some(q) = self.panes.get_mut(pane) else {
            bail!("That prompt was sent already");
        };
        if q.sending && q.items.front().is_some_and(|i| i.id == id) {
            bail!("That prompt is being sent");
        }
        let Some(at) = q.items.iter().position(|i| i.id == id) else {
            bail!("That prompt was sent already");
        };
        Ok(q.items.remove(at).map(|i| i.text).unwrap_or_default())
    }

    /// Lets a held queue go on, once the agent is the one it was queued for.
    pub fn resume(&mut self, pane: &str, agent: Option<&AgentRec>) -> Result<()> {
        let Some(q) = self.panes.get_mut(pane) else {
            bail!("Nothing is queued");
        };
        if agent.map(|a| a.process) != Some(q.process) {
            bail!("The agent in this pane changed: edit or remove the queued prompts");
        }
        q.held = None;
        // The failed turn is what held it: only a later turn counts.
        q.worked = false;
        q.idle_since = None;
        Ok(())
    }

    /// Whether `agent` is the one `pane`'s queue was made for (true when nothing is queued).
    pub fn same_agent(&self, pane: &str, agent: Option<&AgentRec>) -> bool {
        self.panes
            .get(pane)
            .is_none_or(|q| agent.map(|a| a.process) == Some(q.process))
    }

    /// Compares a scan with the queues: the prompts to type now, and the notes for queues it
    /// held or gave up.
    pub fn step(
        &mut self,
        panes: &HashMap<String, PaneRec>,
        now: Instant,
    ) -> (Vec<Send>, Vec<Note>) {
        let mut sends = Vec::new();
        let mut notes = Vec::new();
        self.panes.retain(|key, q| {
            if q.items.is_empty() {
                return false;
            }
            let note = |q: &PaneQueue, body: String| Note {
                kind: Kind::Held,
                pane: key.clone(),
                title: q.title.clone(),
                body,
                agent: q.agent.clone(),
                repeats_reply: false,
                dialog: None,
            };
            let Some(rec) = panes.get(key) else {
                let since = *q.missing_since.get_or_insert(now);
                if now.duration_since(since) < GONE_AFTER {
                    return true;
                }
                let first = q.items.front().map(|i| i.text.as_str()).unwrap_or_default();
                notes.push(note(
                    q,
                    format!(
                        "{} not sent: the pane closed. {first}",
                        waiting(q.items.len())
                    ),
                ));
                return false;
            };
            q.missing_since = None;
            if q.sending || q.held.is_some() {
                return true;
            }
            let mut hold = |q: &mut PaneQueue, why: String| {
                notes.push(note(
                    q,
                    format!("Queue held: {why}. {}.", waiting(q.items.len())),
                ));
                q.held = Some(why);
            };
            let agent = match &rec.agent {
                Some(a) if a.process == q.process => a,
                _ => {
                    hold(q, "the agent in this pane changed".into());
                    return true;
                }
            };
            match agent.state {
                State::Working => {
                    q.worked = true;
                    q.idle_since = None;
                }
                State::Asking => q.idle_since = None,
                State::Idle => {
                    let since = *q.idle_since.get_or_insert(now);
                    let waiting_pickup =
                        !q.worked && q.sent_at.is_some_and(|at| now.duration_since(at) < PICKUP);
                    if now.duration_since(since) < SETTLE || waiting_pickup {
                        return true;
                    }
                    if q.worked
                        && let Some(why) = &agent.failed
                    {
                        hold(q, why.clone());
                        return true;
                    }
                    if let Some(head) = q.items.front() {
                        q.sending = true;
                        sends.push(Send {
                            pane: key.clone(),
                            id: head.id,
                            text: head.text.clone(),
                        });
                    }
                }
            }
            true
        });
        (sends, notes)
    }

    /// Records how typing a queued prompt went.
    fn sent(&mut self, pane: &str, id: u64, result: &Result<bool>, now: Instant) -> Option<Note> {
        let q = self.panes.get_mut(pane)?;
        q.sending = false;
        match result {
            Ok(_) => {
                q.items.retain(|i| i.id != id);
                q.sent_at = Some(now);
                q.worked = false;
                q.idle_since = None;
                None
            }
            Err(e) => {
                let why = format!("sending failed: {e}");
                let note = Note {
                    kind: Kind::Held,
                    pane: pane.to_string(),
                    title: q.title.clone(),
                    body: format!("Queue held: {why}. {}.", waiting(q.items.len())),
                    agent: q.agent.clone(),
                    repeats_reply: false,
                    dialog: None,
                };
                q.held = Some(why);
                Some(note)
            }
        }
    }
}

fn waiting(n: usize) -> String {
    match n {
        1 => "1 prompt waiting".into(),
        n => format!("{n} prompts waiting"),
    }
}

/// Runs a scan's step: types what is due and sends the notes.
pub fn run(app: &Arc<App>, panes: &HashMap<String, PaneRec>) {
    let (sends, notes) = app.queues().step(panes, Instant::now());
    notify(app, notes);
    for s in sends {
        let app = app.clone();
        tokio::spawn(async move {
            let r = actions::prompt(&app, &s.pane, CLIENT, s.id, &s.text).await;
            if let Err(e) = &r {
                tracing::warn!(pane = s.pane, "queued prompt not sent: {e:#}");
            }
            let note = app.queues().sent(&s.pane, s.id, &r, Instant::now());
            notify(&app, note.into_iter().collect());
        });
    }
}

/// Types a queued prompt now, steering the agent if it is working. On failure the error comes
/// with the prompt's text, which is no longer queued.
pub async fn send_now(
    app: &Arc<App>,
    pane: &str,
    id: u64,
) -> Result<(), (anyhow::Error, Option<String>)> {
    let text = {
        let rec = app.pane(pane);
        let mut queues = app.queues();
        if !queues.same_agent(pane, rec.as_ref().and_then(|r| r.agent.as_ref())) {
            return Err((
                anyhow::anyhow!("The agent in this pane changed: nothing was sent"),
                None,
            ));
        }
        queues.take(pane, id).map_err(|e| (e, None))?
    };
    match actions::prompt(app, pane, CLIENT, id, &text).await {
        Ok(_) => Ok(()),
        Err(e) => Err((e, Some(text))),
    }
}

fn notify(app: &App, notes: Vec<Note>) {
    if let Some(push) = &app.push {
        let panes = app.panes();
        for n in notes {
            let session = crate::notify::session_of(&panes, &n.pane);
            push.notify(n, session.as_deref());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{self, Located};
    use crate::tmux::{PaneInfo, Server};

    fn rec(state: State, process: (u32, u64), failed: Option<&str>) -> PaneRec {
        PaneRec {
            server: Server {
                socket: "/nowhere".into(),
            },
            info: PaneInfo {
                session_name: "alpha".into(),
                session_id: "$1".into(),
                owned: true,
                window_index: 0,
                window_name: "w".into(),
                pane_index: 0,
                pane_id: "%1".into(),
                pane_pid: 1,
                command: "x".into(),
                path: "/".into(),
                width: 80,
                height: 24,
                dead: false,
                archived: false,
                created: 0,
                aside: None,
                activity: 0,
            },
            agent: Some(AgentRec {
                plugin: agents::registry()[0].clone(),
                process,
                located: Located::default(),
                state,
                dialog: None,
                preview: None,
                reply: None,
                failed: failed.map(str::to_string),
                footer: Vec::new(),
                cwd: None,
                context: None,
                since: 0,
                active_since: 0,
                unread: false,
            }),
        }
    }

    fn scan(r: PaneRec) -> HashMap<String, PaneRec> {
        HashMap::from([("p".to_string(), r)])
    }

    const P: (u32, u64) = (10, 99);

    #[test]
    fn sends_one_prompt_per_finished_turn() {
        let mut q = Queues::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let a = q.add("p", &rec(State::Working, P, None), "first").unwrap();
        q.add("p", &rec(State::Working, P, None), "second").unwrap();
        // Working, then a short pause between tool calls: nothing goes.
        assert!(
            q.step(&scan(rec(State::Working, P, None)), at(0))
                .0
                .is_empty()
        );
        assert!(q.step(&scan(rec(State::Idle, P, None)), at(1)).0.is_empty());
        assert!(
            q.step(&scan(rec(State::Working, P, None)), at(2))
                .0
                .is_empty()
        );
        // Settled idle: the first goes, once.
        assert!(q.step(&scan(rec(State::Idle, P, None)), at(3)).0.is_empty());
        let (sends, notes) = q.step(&scan(rec(State::Idle, P, None)), at(8));
        assert_eq!(sends.iter().map(|s| s.id).collect::<Vec<_>>(), [a]);
        assert!(notes.is_empty());
        assert!(q.step(&scan(rec(State::Idle, P, None)), at(9)).0.is_empty());
        assert!(q.take("p", a).is_err(), "being sent");
        q.sent("p", a, &Ok(true), at(9));
        assert_eq!(q.view("p").unwrap().items.len(), 1);
        // The second waits for the agent to take up the first and finish it.
        assert!(
            q.step(&scan(rec(State::Idle, P, None)), at(14))
                .0
                .is_empty()
        );
        q.step(&scan(rec(State::Working, P, None)), at(15));
        q.step(&scan(rec(State::Idle, P, None)), at(20));
        let (sends, _) = q.step(&scan(rec(State::Idle, P, None)), at(25));
        assert_eq!(sends[0].text, "second");
    }

    #[test]
    fn a_prompt_that_sets_no_work_going_lets_the_next_go_later() {
        let mut q = Queues::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let a = q.add("p", &rec(State::Idle, P, None), "/model").unwrap();
        q.add("p", &rec(State::Idle, P, None), "next").unwrap();
        q.step(&scan(rec(State::Idle, P, None)), at(0));
        assert_eq!(q.step(&scan(rec(State::Idle, P, None)), at(5)).0.len(), 1);
        q.sent("p", a, &Ok(true), at(5));
        q.step(&scan(rec(State::Idle, P, None)), at(6));
        assert!(
            q.step(&scan(rec(State::Idle, P, None)), at(12))
                .0
                .is_empty()
        );
        assert_eq!(q.step(&scan(rec(State::Idle, P, None)), at(21)).0.len(), 1);
    }

    #[test]
    fn a_failed_turn_holds_the_queue_until_resumed() {
        let mut q = Queues::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        q.add("p", &rec(State::Working, P, None), "next").unwrap();
        let failed = Some("the last turn ended in an error: overloaded");
        q.step(&scan(rec(State::Idle, P, failed)), at(0));
        let (sends, notes) = q.step(&scan(rec(State::Idle, P, failed)), at(5));
        assert!(sends.is_empty());
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].kind, Kind::Held);
        assert!(notes[0].body.contains("overloaded"), "{}", notes[0].body);
        assert!(q.view("p").unwrap().held.is_some());
        // Held: no more notes, nothing sent.
        let (sends, notes) = q.step(&scan(rec(State::Idle, P, failed)), at(20));
        assert!(sends.is_empty() && notes.is_empty());
        let r = rec(State::Idle, P, failed);
        q.resume("p", r.agent.as_ref()).unwrap();
        q.step(&scan(rec(State::Idle, P, failed)), at(21));
        assert_eq!(
            q.step(&scan(rec(State::Idle, P, failed)), at(26)).0.len(),
            1
        );
    }

    #[test]
    fn another_agent_in_the_pane_holds_the_queue_for_good() {
        let mut q = Queues::default();
        let t0 = Instant::now();
        let a = q.add("p", &rec(State::Working, P, None), "next").unwrap();
        let other = rec(State::Idle, (11, 5), None);
        let (_, notes) = q.step(&scan(other.clone()), t0);
        assert_eq!(notes.len(), 1);
        assert!(q.resume("p", other.agent.as_ref()).is_err());
        assert!(!q.same_agent("p", other.agent.as_ref()));
        assert!(q.add("p", &other, "more").is_err());
        assert_eq!(q.take("p", a).unwrap(), "next");
        // Emptied, it starts afresh for the agent there now.
        q.add("p", &other, "more").unwrap();
        assert!(q.view("p").unwrap().held.is_none());
    }

    #[test]
    fn a_closed_pane_gives_its_queue_up_with_a_note() {
        let mut q = Queues::default();
        let t0 = Instant::now();
        q.add("p", &rec(State::Working, P, None), "next").unwrap();
        let none = HashMap::new();
        assert!(q.step(&none, t0).1.is_empty());
        let (_, notes) = q.step(&none, t0 + GONE_AFTER);
        assert!(
            notes[0]
                .body
                .starts_with("1 prompt waiting not sent: the pane closed. next")
        );
        assert!(q.view("p").is_none());
    }
}
