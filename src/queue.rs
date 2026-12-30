//! Prompts queued for when an agent finishes its turn, rather than steering it mid-turn. The
//! server holds them, so they go out while the phone sleeps, and works the same for every agent:
//! it sends each one as a prompt once the agent has stopped. One goes per turn.
//!
//! A queue is held, and the user notified, when sending could go wrong: the last turn failed (an
//! error or an interruption), sending failed, or the pane's agent is no longer the process the
//! prompts were queued for. Only the user resumes it.
//!
//! Queues are saved to a file at each change, so they outlive a restart of mobimux and go on by
//! themselves: a queue whose agent is still the same process carries on, and one whose agent
//! changed meanwhile is held by the usual check. A prompt that was being sent when mobimux stopped
//! counts as sent (pasting it is one step), and is finished like any sent prompt: Enter is pressed
//! again if it still sits in the agent's input box. None is typed twice.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::actions;
use crate::app::App;
use crate::connector::AgentIdentity;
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Queued {
    pub id: u64,
    pub text: String,
    /// When it was queued, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub at: u64,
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
    /// The agent the prompts were queued for.
    identity: AgentIdentity,
    /// Who notifications come from, and their icon: kept for when the pane is gone.
    title: String,
    agent: String,
    held: Option<String>,
    /// The agent has worked since the queue started or last sent.
    worked: bool,
    idle_since: Option<Instant>,
    sent_at: Option<Instant>,
    /// When the last prompt went, in milliseconds since the epoch: `sent_at` as saved.
    sent_ms: Option<u64>,
    /// The head is being typed.
    sending: bool,
    missing_since: Option<Instant>,
}

/// A queue as saved.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct SavedQueue {
    items: Vec<Queued>,
    process: (u32, u64),
    /// The agent's identity; older files have only `process`.
    #[serde(default)]
    identity: Option<AgentIdentity>,
    title: String,
    agent: String,
    held: Option<String>,
    worked: bool,
    sent_ms: Option<u64>,
    /// Its head was being typed when the file was written.
    sending: bool,
}

/// The queues file.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Saved {
    next: u64,
    panes: BTreeMap<String, SavedQueue>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A note that `q`, the queue of `pane`, is held or given up.
fn held_note(pane: &str, q: &PaneQueue, body: String) -> Note {
    Note {
        kind: Kind::Held,
        pane: pane.to_string(),
        title: q.title.clone(),
        body,
        agent: q.agent.clone(),
        repeats_reply: false,
        dialog: None,
        url: None,
    }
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
    /// The file they are saved in; none in tests.
    file: Option<PathBuf>,
    /// What the file holds, so it is written only when that changes.
    written: Vec<u8>,
    /// Writing the file failed last time: said once, until it works again.
    write_failed: bool,
    /// Prompts that were being sent when mobimux stopped, by pane: to see through.
    unfinished: Vec<(String, String)>,
}

impl Queues {
    /// The queues saved in `path` (none when it is missing or unreadable), saved there from then
    /// on.
    pub fn open(path: &Path) -> Self {
        let saved: Saved = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut queues = Queues {
            file: Some(path.to_path_buf()),
            ..Queues::default()
        };
        queues.restore(saved, Instant::now(), now_ms());
        queues
    }

    /// Takes the queues back from their file's contents, read at `now` (`wall` in milliseconds
    /// since the epoch).
    fn restore(&mut self, saved: Saved, now: Instant, wall: u64) {
        self.next = saved.next;
        for (key, s) in saved.panes {
            if s.items.is_empty() {
                continue;
            }
            self.next = self
                .next
                .max(s.items.iter().map(|i| i.id).max().unwrap_or(0));
            let mut q = PaneQueue {
                items: s.items.into(),
                identity: s.identity.unwrap_or(AgentIdentity::Process {
                    pid: s.process.0,
                    start: s.process.1,
                }),
                title: s.title,
                agent: s.agent,
                held: s.held,
                worked: s.worked,
                idle_since: None,
                // A prompt sent moments before the restart still has its time to be taken up.
                sent_at: s
                    .sent_ms
                    .and_then(|ms| now.checked_sub(Duration::from_millis(wall.saturating_sub(ms)))),
                sent_ms: s.sent_ms,
                sending: false,
                missing_since: None,
            };
            // Its head was being sent: it counts as sent, and the agent has its time to take it up.
            if s.sending
                && let Some(head) = q.items.pop_front()
            {
                q.sent_at = Some(now);
                q.sent_ms = Some(wall);
                q.worked = false;
                self.unfinished.push((key.clone(), head.text));
            }
            self.panes.insert(key, q);
        }
    }

    /// The prompts that were being sent when mobimux stopped, by pane, once: `run` sees them
    /// through.
    pub fn take_unfinished(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.unfinished)
    }

    /// What the file holds for the queues as they are.
    fn saved(&self) -> Saved {
        Saved {
            next: self.next,
            panes: self
                .panes
                .iter()
                .filter(|(_, q)| !q.items.is_empty())
                .map(|(key, q)| {
                    let s = SavedQueue {
                        items: q.items.iter().cloned().collect(),
                        process: q.identity.process().unwrap_or((0, 0)),
                        identity: Some(q.identity.clone()),
                        title: q.title.clone(),
                        agent: q.agent.clone(),
                        held: q.held.clone(),
                        worked: q.worked,
                        sent_ms: q.sent_ms,
                        sending: q.sending,
                    };
                    (key.clone(), s)
                })
                .collect(),
        }
    }

    /// Writes the queues to their file, if what it holds has changed.
    fn save(&mut self) {
        let Some(path) = &self.file else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(&self.saved()) else {
            return;
        };
        if bytes == self.written {
            return;
        }
        match crate::store::write_private(path, &bytes) {
            Ok(()) => {
                self.written = bytes;
                self.write_failed = false;
            }
            Err(e) => {
                if !self.write_failed {
                    tracing::warn!(path = %path.display(), "queued prompts not saved: {e:#}");
                }
                self.write_failed = true;
            }
        }
    }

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
                identity: agent.identity.clone(),
                title: rec.info.name.clone(),
                agent: agent.harness.clone(),
                held: None,
                worked: agent.state != State::Idle,
                idle_since: None,
                sent_at: None,
                sent_ms: None,
                sending: false,
                missing_since: None,
            });
        if q.identity != agent.identity {
            bail!("The agent in this pane changed: send or remove the queued prompts first");
        }
        if q.items.len() >= MAX_ITEMS {
            bail!("At most {MAX_ITEMS} prompts can wait at once");
        }
        self.next += 1;
        q.items.push_back(Queued {
            id: self.next,
            text: text.to_string(),
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        });
        let id = self.next;
        self.save();
        Ok(id)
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
        let text = q.items.remove(at).map(|i| i.text).unwrap_or_default();
        self.save();
        Ok(text)
    }

    /// Lets a held queue go on, once the agent is the one it was queued for.
    pub fn resume(&mut self, pane: &str, agent: Option<&AgentRec>) -> Result<()> {
        let Some(q) = self.panes.get_mut(pane) else {
            bail!("Nothing is queued");
        };
        if agent.map(|a| a.identity.clone()) != Some(q.identity.clone()) {
            bail!("The agent in this pane changed: edit or remove the queued prompts");
        }
        q.held = None;
        // The failed turn is what held it: only a later turn counts.
        q.worked = false;
        q.idle_since = None;
        self.save();
        Ok(())
    }

    /// Whether `agent` is the one `pane`'s queue was made for (true when nothing is queued).
    pub fn same_agent(&self, pane: &str, agent: Option<&AgentRec>) -> bool {
        self.panes
            .get(pane)
            .is_none_or(|q| agent.map(|a| a.identity.clone()) == Some(q.identity.clone()))
    }

    /// Compares a scan with the queues: the prompts to type now, and the notes for queues it
    /// held or gave up.
    #[cfg(test)]
    pub fn step(
        &mut self,
        panes: &HashMap<String, PaneRec>,
        now: Instant,
    ) -> (Vec<Send>, Vec<Note>) {
        self.step_holding(panes, now, &HashSet::new())
    }

    /// The same step with sessions paused for usage-limit continuation. Their queues stay intact.
    pub fn step_holding(
        &mut self,
        panes: &HashMap<String, PaneRec>,
        now: Instant,
        usage_waiting: &HashSet<String>,
    ) -> (Vec<Send>, Vec<Note>) {
        let mut sends = Vec::new();
        let mut notes = Vec::new();
        self.panes.retain(|key, q| {
            if q.items.is_empty() {
                return false;
            }
            let note = |q: &PaneQueue, body: String| held_note(key, q, body);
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
            if usage_waiting.contains(key) || q.sending || q.held.is_some() {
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
                Some(a) if a.identity == q.identity => a,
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
        // Written before any of `sends` is typed, so a restart meanwhile knows it was under way.
        self.save();
        (sends, notes)
    }

    /// Records how typing a queued prompt went.
    fn sent(&mut self, pane: &str, id: u64, result: &Result<bool>, now: Instant) -> Option<Note> {
        let q = self.panes.get_mut(pane)?;
        q.sending = false;
        let note = match result {
            Ok(_) => {
                q.items.retain(|i| i.id != id);
                q.sent_at = Some(now);
                q.sent_ms = Some(now_ms());
                q.worked = false;
                q.idle_since = None;
                None
            }
            Err(e) => {
                let why = format!("sending failed: {e}");
                let body = format!("Queue held: {why}. {}.", waiting(q.items.len()));
                let note = held_note(pane, q, body);
                q.held = Some(why);
                Some(note)
            }
        };
        self.save();
        note
    }
}

fn waiting(n: usize) -> String {
    match n {
        1 => "1 prompt waiting".into(),
        n => format!("{n} prompts waiting"),
    }
}

/// Runs a scan's step: sends what is due and sends the notes.
pub fn run(app: &Arc<App>) {
    // Prompts being sent when mobimux last stopped: Enter again if one still waits to be sent.
    for (pane, text) in app.queues().take_unfinished() {
        tracing::info!(pane, "finishing a queued prompt sent as mobimux stopped");
        actions::finish_prompt(app, &pane, &text);
    }
    let sessions = app.sessions();
    let waiting = sessions
        .keys()
        .filter(|key| crate::usage::waiting(app, key))
        .cloned()
        .collect();
    let (sends, notes) = app
        .queues()
        .step_holding(&sessions, Instant::now(), &waiting);
    notify(app, notes);
    for s in sends {
        let app = app.clone();
        tokio::spawn(async move {
            let r = actions::prompt(&app, &s.pane, CLIENT, s.id, &s.text).await;
            if matches!(&r, Ok(true)) {
                crate::voice::clear_voice_gate_for_prompt(&app, &s.pane);
            }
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
        let rec = app.session(pane);
        let mut queues = app.queues();
        if !queues.same_agent(pane, rec.as_ref().and_then(|r| r.agent.as_ref())) {
            return Err((
                anyhow::anyhow!("The agent in this pane changed: nothing was sent"),
                None,
            ));
        }
        queues.take(pane, id).map_err(|e| (e, None))?
    };
    crate::usage::cancel(app, pane);
    crate::idle::note_user_prompt(app, pane);
    match actions::prompt(app, pane, CLIENT, id, &text).await {
        Ok(true) => {
            crate::voice::clear_voice_gate_for_prompt(app, pane);
            Ok(())
        }
        Ok(false) => Ok(()),
        Err(e) => Err((e, Some(text))),
    }
}

fn notify(app: &App, notes: Vec<Note>) {
    if let Some(push) = &app.push {
        let sessions = app.sessions();
        for n in notes {
            let session = crate::notify::session_of(&sessions, &n.pane);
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
        let connector: Arc<dyn crate::connector::Connector> =
            Arc::new(crate::connector::Tmux::new());
        let mut agent = crate::connector::Agent::local(
            agents::registry()[0].clone(),
            process,
            Located::default(),
            state,
        );
        agent.failed = failed.map(str::to_string);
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
                followups: crate::store::SessionFollowups::default(),
                idle: Default::default(),
                followup: None,
            },
            Some(agent),
        )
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
    fn a_usage_limit_wait_holds_but_preserves_the_queue() {
        let mut q = Queues::default();
        let t0 = Instant::now();
        let id = q.add("p", &rec(State::Working, P, None), "next").unwrap();
        let waiting = HashSet::from(["p".to_string()]);
        let panes = scan(rec(State::Idle, P, None));
        assert!(q.step_holding(&panes, t0, &waiting).0.is_empty());
        assert!(
            q.step_holding(&panes, t0 + Duration::from_secs(10), &waiting)
                .0
                .is_empty()
        );
        assert_eq!(q.view("p").unwrap().items[0].id, id);
        // The first unheld scan starts the ordinary four-second settle; it does not send yet.
        assert!(
            q.step_holding(&panes, t0 + Duration::from_secs(16), &HashSet::new())
                .0
                .is_empty()
        );
        let (sends, notes) = q.step_holding(&panes, t0 + Duration::from_secs(21), &HashSet::new());
        assert_eq!(sends.len(), 1);
        assert!(notes.is_empty());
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
    fn queues_outlive_a_restart() {
        let path =
            std::env::temp_dir().join(format!("mobimux-queues-{}/queues.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut q = Queues::open(&path);
        let a = q.add("p", &rec(State::Working, P, None), "first").unwrap();
        q.add("p", &rec(State::Working, P, None), "second").unwrap();
        // Read back: the same prompts, and new ones numbered after them.
        let mut back = Queues::open(&path);
        assert_eq!(back.view("p"), q.view("p"));
        assert_eq!(
            back.add("p", &rec(State::Working, P, None), "third")
                .unwrap(),
            a + 2
        );
        // The same agent, finished: it goes on, sending the first.
        back.step(&scan(rec(State::Idle, P, None)), at(0));
        let (sends, notes) = back.step(&scan(rec(State::Idle, P, None)), at(5));
        assert_eq!(
            sends.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            ["first"]
        );
        assert!(notes.is_empty());
        // Stopped while sending it: it counts as sent, to be seen through, and the queue goes on
        // without the user: the next waits for the agent to take the first up.
        let mut after = Queues::open(&path);
        assert_eq!(
            after.take_unfinished(),
            [("p".to_string(), "first".to_string())]
        );
        assert!(after.take_unfinished().is_empty());
        let view = after.view("p").unwrap();
        assert!(view.held.is_none());
        assert_eq!(
            view.items
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>(),
            ["second", "third"]
        );
        let (sends, notes) = after.step(&scan(rec(State::Idle, P, None)), Instant::now());
        assert!(sends.is_empty() && notes.is_empty());
        let soon = Instant::now() + SETTLE;
        assert!(
            after
                .step(&scan(rec(State::Idle, P, None)), soon)
                .0
                .is_empty()
        );
        let (sends, _) = after.step(&scan(rec(State::Idle, P, None)), Instant::now() + PICKUP);
        assert_eq!(
            sends.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(),
            ["second"]
        );
        // Another agent in the pane by then: held by the usual check.
        let mut q = Queues::default();
        q.restore(
            Saved {
                next: 1,
                panes: BTreeMap::from([(
                    "p".to_string(),
                    SavedQueue {
                        items: vec![Queued {
                            id: 1,
                            text: "x".into(),
                            at: 0,
                        }],
                        process: P,
                        identity: None,
                        title: "alpha".into(),
                        agent: "pi".into(),
                        held: None,
                        worked: true,
                        sent_ms: None,
                        sending: false,
                    },
                )]),
            },
            t0,
            0,
        );
        let (_, notes) = q.step(&scan(rec(State::Idle, (11, 5), None)), t0);
        assert!(notes[0].body.contains("the agent in this pane changed"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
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
