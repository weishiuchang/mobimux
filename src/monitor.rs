//! Keeps the picture of every connector's sessions, agents and state current, and publishes the tree.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::task::JoinSet;

use crate::agents::{AgentPlugin, Subagent, Task};
use crate::app::App;
use crate::connector::{Agent, Capabilities, ConversationRef, Location, Session, TreeProcess};
use crate::notify;
use crate::screen::Dialog;
use crate::store::{Settings, Store, session_key};
use crate::stuck::Alert;
use crate::tmux::Server;

pub use crate::connector::{State, hash_str, outside_name};

/// A pause in working this short (between tool calls) does not restart the agent's working time.
const PAUSE_SECS: u64 = 4;
/// Starts the key of an agent outside tmux: `proc:<pid>-<start time>`.
const OUTSIDE: &str = "proc:";

/// The tmux connector's session, for the modules that only ever deal with tmux.
pub type PaneRec = Session;
/// The tmux connector's agent.
pub type AgentRec = Agent;

const INTERVAL: Duration = Duration::from_millis(1500);
/// How often a session's project folder is checked for uncommitted changes while an agent there
/// works, and while every agent there is idle (or the folder is not a git work tree).
const GIT_ACTIVE: Duration = Duration::from_secs(3);
const GIT_IDLE: Duration = Duration::from_secs(30);
/// The most project folders checked at once, so many sessions never start a burst of git processes.
const GIT_CONCURRENT: usize = 4;

/// The agents outside tmux, by key: the user's agent processes under no tmux pane, most likely
/// run by another application. mobimux only reads their records and conversations.
pub type Outside = HashMap<String, AgentRec>;

/// Each tmux pane's subprocess rows, and whether the walk hit its bounds.
type SubprocessMap = HashMap<String, (Vec<TreeProcess>, bool)>;

/// Whether the key names an agent outside tmux, which mobimux only reads.
pub fn is_outside(key: &str) -> bool {
    key.starts_with(OUTSIDE)
}

/// A pane's key, stable while the pane lives: `<server>:<pane number>`.
pub fn pane_key(server: &Server, pane_id: &str) -> String {
    format!("{}:{}", server.name(), pane_id.trim_start_matches('%'))
}

/// Refreshes forever: every interval, or at once when asked through `App::refresh`.
pub async fn run(app: Arc<App>) {
    let mut watch = notify::Watch::default();
    let mut clock = Clock::default();
    let mut git = GitWatch::default();
    loop {
        let mut sessions = Vec::new();
        let mut subprocesses = HashMap::new();
        for connector in &app.connectors {
            match connector.scan(&app).await {
                Ok(scan) => {
                    sessions.extend(scan.sessions);
                    subprocesses.extend(scan.subprocesses);
                }
                Err(e) => tracing::warn!(connector = connector.id(), "scan failed: {e:#}"),
            }
        }
        let mut panes: HashMap<String, PaneRec> = sessions
            .iter()
            .filter(|s| matches!(s.location, crate::connector::Location::Tmux(_)))
            .map(|s| (s.key.clone(), s.clone()))
            .collect();
        let mut outside: Outside = sessions
            .iter()
            .filter(|s| matches!(s.location, crate::connector::Location::Process))
            .filter_map(|s| Some((s.key.clone(), s.agent.clone()?)))
            .collect();
        clock.stamp(&mut panes, &mut outside, crate::connector::unix_secs());
        mark_unread(&app.store, &mut panes);
        let auto_fix = app.store.settings().auto_fix;
        let fixes = app.stuck.lock().unwrap_or_else(|e| e.into_inner()).observe(
            &mut panes,
            &mut outside,
            Instant::now(),
            crate::connector::unix_secs(),
            auto_fix,
        );
        for fix in fixes {
            let seq = app
                .auto_fix_seq
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Err(e) = crate::actions::prompt(
                &app,
                &fix.key,
                crate::actions::AUTO_FIX_CLIENT,
                seq,
                &fix.text,
            )
            .await
            {
                tracing::warn!(key = fix.key, "auto-fix failed: {e:#}");
                app.stuck
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .undo(&fix.key, fix.signature);
            }
        }
        let followup_defaults = app.store.settings().followup_defaults;
        let usage_waiting = panes
            .keys()
            .filter(|key| {
                (panes[*key]
                    .agent
                    .as_ref()
                    .is_some_and(|a| a.usage_limit.is_some())
                    && !crate::usage::cancelled(&app, key))
                    || crate::usage::waiting(&app, key)
            })
            .cloned()
            .collect();
        let events = app
            .followups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe_holding(&panes, &followup_defaults, Instant::now(), &usage_waiting);
        for event in events {
            match event {
                crate::followups::Event::Baseline { .. } => {
                    crate::followups::capture_baseline(&app, event).await;
                }
                crate::followups::Event::Trigger { .. } => {
                    if let crate::followups::Event::Trigger { pane, baseline } = event {
                        let trigger = crate::followups::Trigger { pane, baseline };
                        if let Err(e) = crate::followups::start_trigger(&app, trigger).await {
                            tracing::warn!("starting follow-up: {e:#}");
                        }
                    }
                }
            }
        }
        let mut notifiable = panes.clone();
        for session in &sessions {
            if matches!(session.location, crate::connector::Location::Managed)
                && session.caps().notify
            {
                notifiable.insert(session.key.clone(), session.clone());
            }
        }
        watch.observe(&app, &notifiable);
        // Keep every connector's sessions; the tmux views carry the state the monitor just
        // updated (times, unread, alerts).
        let mut sessions: HashMap<String, Session> =
            sessions.into_iter().map(|s| (s.key.clone(), s)).collect();
        for (key, rec) in &panes {
            sessions.insert(key.clone(), rec.clone());
        }
        for (key, agent) in &outside {
            match sessions.get_mut(key) {
                Some(session) => session.agent = Some(agent.clone()),
                None => {
                    sessions.insert(key.clone(), app.outside_session(key, agent));
                }
            }
        }
        // Prune instruction files of sessions that have ended, when the set of sessions changes.
        let live_instructions: HashSet<String> = sessions
            .values()
            .filter_map(|s| {
                let tmux = s.tmux()?;
                Some(crate::actions::instruction_key(
                    &tmux.server,
                    &tmux.pane.session_name,
                ))
            })
            .collect();
        let instructions_changed = {
            let last = app
                .instruction_keys
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            last.as_ref() != Some(&live_instructions)
        };
        if instructions_changed && crate::actions::prune_instruction_files(&app, &live_instructions)
        {
            let mut last = app
                .instruction_keys
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *last = Some(live_instructions);
        }
        #[derive(PartialEq)]
        struct ChatSig<'a> {
            state: State,
            progress: u64,
            dialog: Option<(&'a str, &'a str)>,
            model: Option<&'a str>,
            provider: Option<&'a str>,
            title: Option<&'a str>,
            usage_limit: Option<&'a crate::agents::UsageLimit>,
        }
        let changed_chats: Vec<String> = {
            let prev = app.sessions();
            fn sig(s: &Session) -> Option<ChatSig<'_>> {
                s.agent.as_ref().map(|a| ChatSig {
                    state: a.state,
                    progress: a.progress,
                    dialog: a
                        .dialog
                        .as_ref()
                        .map(|d| (d.sig.as_str(), d.question.as_str())),
                    model: a.model.as_deref(),
                    provider: a.provider.as_deref(),
                    title: a.title.as_deref(),
                    usage_limit: a.usage_limit.as_ref(),
                })
            }
            sessions
                .iter()
                .filter(|(key, cur)| prev.get(*key).map(sig) != Some(sig(cur)))
                .map(|(key, _)| key.clone())
                .collect()
        };
        app.set_scan(sessions, panes, outside);
        app.gateway.observe_agents(&app.sessions());
        let sessions = app.sessions();
        app.boards
            .observe(|pane| Some(sessions.get(pane)?.agent.as_ref()?.identity.clone()));
        for key in changed_chats {
            let _ = app.chat_notify.send(key);
        }
        crate::restore::reconcile(&app);
        // The app owns the maps now; these are cheap Arc clones for the tree and follow-ups.
        let panes = app.panes();
        app.recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe(
                &panes,
                &app.store,
                std::time::SystemTime::now(),
                Instant::now(),
            );
        crate::usage::run(&app).await;
        crate::idle::run(&app).await;
        // Usage-limit waits hold queued prompts and their follow-up runs.
        crate::queue::run(&app);
        let outside = app.outside_all();
        let git_states = git.update(&session_git_folders(&panes), Instant::now());
        let tree = build_tree(&app, &panes, &outside, &subprocesses, &git_states);
        app.release_unviewed(&panes);
        app.forget_gone(&panes);
        crate::followups::update(&app, &app.panes(), crate::connector::unix_secs()).await;
        crate::bell::sync_hooks(&app).await;
        app.tree.send_if_modified(|current| {
            let changed = **current != tree;
            if changed {
                *current = Arc::new(tree);
            }
            changed
        });
        tokio::select! {
            _ = tokio::time::sleep(INTERVAL) => {}
            _ = app.refresh.notified() => {}
        }
    }
}

/// When each agent entered its state and last changed what it was doing, as mobimux saw it.
#[derive(Default)]
struct Clock {
    agents: HashMap<String, Times>,
}

struct Times {
    state: State,
    since: u64,
    /// When the agent started working, while it pauses: a pause shorter than `PAUSE_SECS` goes
    /// on counting from there.
    worked_since: Option<u64>,
    preview: Option<u64>,
    active_since: u64,
}

impl Clock {
    /// Sets each agent's `since` and `active_since`, and forgets agents that are gone.
    fn stamp(&mut self, panes: &mut HashMap<String, PaneRec>, outside: &mut Outside, now: u64) {
        let agents = panes
            .iter_mut()
            .filter_map(|(k, r)| Some((k, r.agent.as_mut()?)))
            .chain(outside.iter_mut());
        let mut live = std::collections::HashSet::new();
        for (key, agent) in agents {
            live.insert(key.clone());
            let written = || {
                agent
                    .transcript()
                    .and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(now, |d| d.as_secs().min(now))
            };
            let preview = agent.preview.as_deref().map(hash_str);
            let times = self.agents.entry(key.clone()).or_insert_with(|| {
                // Met for the first time (every agent, when mobimux starts): the conversation's
                // last change is when it last did something, and when an agent not working
                // stopped.
                let written = written();
                Times {
                    state: agent.state,
                    since: if agent.state == State::Working {
                        now
                    } else {
                        written
                    },
                    worked_since: None,
                    preview,
                    active_since: written,
                }
            });
            times.step(agent.state, preview, now);
            agent.since = times.since;
            agent.active_since = times.active_since;
        }
        self.agents.retain(|k, _| live.contains(k));
    }
}

impl Times {
    fn step(&mut self, state: State, preview: Option<u64>, now: u64) {
        if state != self.state {
            let resumed = state == State::Working && now.saturating_sub(self.since) < PAUSE_SECS;
            let worked = (self.state == State::Working).then_some(self.since);
            self.since = match self.worked_since {
                Some(t) if resumed => t,
                _ => now,
            };
            self.worked_since = worked;
            self.state = state;
        }
        if preview != self.preview {
            self.preview = preview;
            self.active_since = now;
        }
    }
}

/// Marks each idle agent whose latest reply the user has not seen, and starts remembering
/// conversations met for the first time. Asides keep what was seen in their own session.
fn mark_unread(store: &Store, panes: &mut HashMap<String, PaneRec>) {
    let live: Vec<(String, Option<String>)> = panes
        .values()
        .filter(|r| r.info.aside.is_none())
        .filter_map(|r| {
            let a = r.agent.as_ref()?;
            let t = a.transcript()?;
            Some((t.to_string_lossy().into_owned(), reply_mark(a)))
        })
        .collect();
    if let Err(e) = store.keep_seen(&live) {
        tracing::warn!("{e:#}");
    }
    for r in panes.values_mut().filter(|r| r.info.aside.is_none()) {
        let Some(a) = r.agent.as_mut() else { continue };
        let Some(t) = a.transcript() else {
            continue;
        };
        a.unread = a.state == State::Idle
            && reply_mark(a)
                .is_some_and(|m| store.seen(&t.to_string_lossy()).is_some_and(|s| s != m));
    }
}

/// What a conversation's asides are doing, for chat mode: each aside forked from `transcript`.
pub fn asides_of(sessions: &HashMap<String, Session>, transcript: &Path) -> Vec<serde_json::Value> {
    let mut out: Vec<(&String, &Session)> = sessions
        .iter()
        .filter(|(_, r)| {
            r.info
                .aside
                .as_ref()
                .is_some_and(|a| a.of.path() == Some(transcript))
        })
        .collect();
    out.sort_by_key(|(_, r)| {
        (
            r.info.created,
            r.info.id.trim_start_matches('$').parse::<u64>().ok(),
            r.info.id.as_str(),
        )
    });
    out.into_iter()
        .map(|(key, r)| {
            let aside = r.info.aside.as_ref().expect("filtered above");
            let agent = r.agent.as_ref();
            serde_json::json!({
                "pane": key,
                "at": aside.at,
                "question": aside.question,
                "state": agent.map_or(State::Idle, |a| a.state),
                "unread": agent.is_some_and(|a| aside_unread(a, &aside.seen)),
            })
        })
        .collect()
}

/// A hash naming an aside's latest reply, so the user having seen it can be remembered.
pub fn reply_mark(agent: &AgentRec) -> Option<String> {
    let preview = agent.preview.as_ref()?;
    // The preview of a conversation whose last word is the user's is a prompt, not a reply.
    (!preview.starts_with(crate::connector::PROMPT_MARK))
        .then(|| format!("{:016x}", hash_str(preview)))
}

fn aside_unread(agent: &AgentRec, seen: &str) -> bool {
    agent.state != State::Working && reply_mark(agent).is_some_and(|m| m != seen)
}

// ---- git status of session project folders ----

/// What a session's project folder says about git, for its status mark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GitState {
    pub repo: bool,
    pub dirty: bool,
}

struct GitEntry {
    state: GitState,
    checked: Instant,
}

/// Checks each session's project folder in the background, at most one `git status` per folder at
/// a time, so building the tree never waits for git.
#[derive(Default)]
struct GitWatch {
    entries: HashMap<PathBuf, GitEntry>,
    inflight: HashSet<PathBuf>,
    /// Folders that came due while their previous check was still running: check again after it.
    again: HashSet<PathBuf>,
    tasks: JoinSet<(PathBuf, Option<bool>)>,
    /// Whether an agent was working in each folder at the last scan.
    active: HashMap<PathBuf, bool>,
}

impl GitWatch {
    /// Starts the checks that are due and gives each wanted session its folder's last known state.
    fn update(
        &mut self,
        wanted: &[(String, PathBuf, bool)],
        now: Instant,
    ) -> HashMap<String, GitState> {
        while let Some(done) = self.tasks.try_join_next() {
            let Ok((folder, dirty)) = done else { continue };
            self.inflight.remove(&folder);
            let state = match dirty {
                Some(dirty) => GitState { repo: true, dirty },
                None => GitState::default(),
            };
            self.entries.insert(
                folder,
                GitEntry {
                    state,
                    checked: now,
                },
            );
        }
        let mut folders: HashMap<PathBuf, bool> = HashMap::new();
        for (_, folder, active) in wanted {
            *folders.entry(folder.clone()).or_default() |= active;
        }
        self.entries
            .retain(|folder, _| folders.contains_key(folder));
        self.again.retain(|folder| folders.contains_key(folder));
        let was_active = std::mem::replace(&mut self.active, folders.clone());
        for (folder, active) in &folders {
            if self.inflight.len() >= GIT_CONCURRENT {
                break;
            }
            let was_active = was_active.get(folder).copied().unwrap_or(false);
            let entry = self.entries.get(folder);
            let interval = if *active { GIT_ACTIVE } else { GIT_IDLE };
            let due = self.again.remove(folder)
                || match entry {
                    None => true,
                    Some(entry) => {
                        (was_active && !active) || now.duration_since(entry.checked) >= interval
                    }
                };
            if !due {
                continue;
            }
            if self.inflight.contains(folder) {
                self.again.insert(folder.clone());
                continue;
            }
            let folder = folder.clone();
            self.inflight.insert(folder.clone());
            self.tasks.spawn(async move {
                let dirty = crate::git::dirty(&folder).await;
                (folder, dirty)
            });
        }
        wanted
            .iter()
            .map(|(key, folder, _)| {
                let state = self
                    .entries
                    .get(folder)
                    .map(|entry| entry.state)
                    .unwrap_or_default();
                (key.clone(), state)
            })
            .collect()
    }
}

/// The order sessions and panes appear in the tree.
fn tree_order(a: &PaneRec, b: &PaneRec) -> Ordering {
    (
        &a.tmux_pane().server.socket,
        &a.info.name,
        a.tmux_pane().pane.window_index,
        a.tmux_pane().pane.pane_index,
    )
        .cmp(&(
            &b.tmux_pane().server.socket,
            &b.info.name,
            b.tmux_pane().pane.window_index,
            b.tmux_pane().pane.pane_index,
        ))
}

/// The configured project folder of every session with an agent that has one, in tree order, and
/// whether an agent of that session is working. Sessions with no project folder, reviewer sessions
/// and remediation sessions are left out: their rows show no git status mark. The folder is the
/// first pane's, whose follow-up choices the session's rows show (see `build_tree`).
fn session_git_folders(panes: &HashMap<String, PaneRec>) -> Vec<(String, PathBuf, bool)> {
    let mut sessions: HashMap<String, (bool, bool)> = HashMap::new();
    for rec in panes.values() {
        let key = session_key(&rec.tmux_pane().server.name(), &rec.info.name);
        let entry = sessions.entry(key).or_default();
        if let Some(agent) = &rec.agent {
            entry.0 = true;
            entry.1 |= agent.state == State::Working;
        }
    }
    let mut recs: Vec<&PaneRec> = panes.values().collect();
    recs.sort_by(|a, b| tree_order(a, b));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for rec in recs {
        let key = session_key(&rec.tmux_pane().server.name(), &rec.info.name);
        if !seen.insert(key.clone()) {
            continue;
        }
        if rec.info.followup.is_some() {
            continue;
        }
        if let Some((true, active)) = sessions.get(&key)
            && let Some(folder) = crate::followups::configured_project_dir(rec)
        {
            out.push((key, folder, *active));
        }
    }
    out
}

// ---- the tree sent to browsers ----

#[derive(Serialize, PartialEq)]
pub struct Tree {
    t: &'static str,
    host: String,
    /// The user's home folder, shown as `~`.
    home: String,
    servers: Vec<TreeServer>,
    /// Folders offered when starting an agent.
    folders: Vec<String>,
    /// Agent programs that can be started.
    agents: Vec<&'static str>,
    /// Where agents run, and what each can do.
    connectors: Vec<TreeConnector>,
    /// The saved prompts every list includes, after the user's own.
    default_prompts: Vec<String>,
    /// Every label, sorted.
    labels: Vec<String>,
    /// What each label tells the agents started with it, for labels that have instructions.
    instructions: std::collections::BTreeMap<String, String>,
    /// The project folder each label gives sessions when applied, by label.
    label_projects: std::collections::BTreeMap<String, String>,
    /// The labels whose sessions Jarvis attaches to when the user opens them.
    label_jarvis: std::collections::BTreeSet<String>,
    settings: Settings,
    /// Local voice concierge status, present only when `--voice-url` is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    voice: Option<crate::voice::TreeVoice>,
    /// Recovery is offered when a recent snapshot survives an apparent host or tmux restart.
    recovery_offer: bool,
    /// Agents outside tmux, to read only, oldest first.
    outside: Vec<TreeOutside>,
    /// Follow-up runs, newest first.
    followups: Vec<crate::followups::RunView>,
}

#[derive(Serialize, PartialEq)]
struct TreeConnector {
    id: &'static str,
    title: &'static str,
    capabilities: Capabilities,
}

#[derive(Serialize, PartialEq)]
struct TreeServer {
    name: String,
    connector: &'static str,
    sessions: Vec<TreeSession>,
}

#[derive(Serialize, PartialEq)]
struct TreeOutside {
    key: String,
    name: String,
    cwd: String,
    agent: TreeAgent,
}

#[derive(Serialize, PartialEq)]
struct TreeSession {
    name: String,
    connector: &'static str,
    /// The key its labels, pins and per-device settings are kept under.
    key: String,
    /// tmux's session id, for matching reviewer sessions to their parent; not sent to the page.
    #[serde(skip)]
    id: String,
    /// Set for a reviewer session: the parent session's key, when that session is still here.
    parent: Option<String>,
    /// The parent session id from the reviewer's option, used to resolve `parent`.
    #[serde(skip)]
    parent_id: Option<String>,
    /// The parent pane the reviewer belongs under.
    parent_pane: Option<String>,
    /// Set for a reviewer session: its run and reviewer name.
    reviewer: Option<ReviewerTag>,
    /// This session's follow-up choices.
    followups: crate::store::SessionFollowups,
    /// This session's opt-in idle re-prompt choices and overrides.
    idle: crate::idle::SessionConfig,
    /// Its project folder is a git work tree with uncommitted changes.
    git_dirty: bool,
    owned: bool,
    /// An aside nested under the conversation it was forked from (which is open), rather than
    /// shown on its own.
    aside: bool,
    labels: Vec<String>,
    /// Pinned to the top of the home page.
    pinned: bool,
    /// Its own choice about Jarvis attaching when it is opened; none follows its labels.
    jarvis_open: Option<bool>,
    /// Archived: off the home page's list until unarchived.
    archived: bool,
    /// When the tmux session was created, in seconds since the epoch.
    created: u64,
    windows: Vec<TreeWindow>,
}

#[derive(Serialize, PartialEq)]
struct ReviewerTag {
    run: String,
    name: String,
}

#[derive(Serialize, PartialEq)]
struct TreeWindow {
    index: u32,
    name: String,
    panes: Vec<TreePane>,
}

#[derive(Serialize, PartialEq)]
struct TreePane {
    key: String,
    connector: &'static str,
    caps: Capabilities,
    index: u32,
    cmd: String,
    cwd: String,
    /// The pane is a shell waiting at its prompt: the shell settings' Reset can reach it.
    at_prompt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<TreeAgent>,
    /// Asides forked from this pane's conversation, shown nested under it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    asides: Vec<serde_json::Value>,
    /// The pane process's descendants, for its collapsed subprocess tree.
    subprocesses: Vec<TreeProcess>,
    /// The process walk hit its bounds, so the page marks the list partial.
    subprocesses_truncated: bool,
}

/// One agent, as the page sees it.
#[derive(Serialize, PartialEq)]
pub struct TreeAgent {
    pub kind: String,
    pub title: Option<String>,
    pub state: State,
    /// `transcript` or `screen`: where chat mode reads the conversation from.
    pub source: &'static str,
    /// Canonical verified transcript path, used to avoid restoring a conversation twice.
    pub transcript: Option<PathBuf>,
    pub subagents: Vec<Subagent>,
    /// Its background tasks: those running, and the latest that ended.
    pub tasks: Vec<Task>,
    pub preview: Option<String>,
    /// The newest thinking excerpt, for the chat's typing bubble.
    pub thinking: Option<String>,
    /// The question or permission prompt it waits on, for the home page's Needs you list.
    pub dialog: Option<Dialog>,
    /// How full the model's context is, in percent.
    pub context: Option<u8>,
    /// The model in use on the shown branch, and its provider where the agent names one.
    pub model: Option<String>,
    pub provider: Option<String>,
    /// When it entered its state, and when what it last did changed (seconds since the epoch).
    pub since: u64,
    pub active_since: u64,
    /// Idle with a reply the user has not seen.
    pub unread: bool,
    /// The agent's command that reloads its program, for Reload harness on several sessions.
    pub reload: Option<&'static str>,
    /// Set when the agent looks stuck or looping.
    pub alert: Option<Alert>,
    /// A persistent usage-limit wait, for home and chat countdowns.
    pub usage_limit: Option<crate::usage::View>,
    /// Idle re-prompt configuration and trigger state.
    pub idle: Option<crate::idle::View>,
}

/// How many ended background tasks the page is told of, the latest.
const TASKS_ENDED_SHOWN: usize = 20;

/// The tasks the page is told of: every one running, and the latest ended ones, oldest first.
fn shown_tasks(tasks: &[Task]) -> Vec<Task> {
    let ended = tasks.iter().filter(|t| t.ended.is_some()).count();
    let mut skip = ended.saturating_sub(TASKS_ENDED_SHOWN);
    tasks
        .iter()
        .filter(|t| {
            let drop = t.ended.is_some() && skip > 0;
            skip -= usize::from(drop);
            !drop
        })
        .cloned()
        .collect()
}

/// An agent's tree view, enriched with the pane's live automation state.
pub fn agent_for_pane(app: &App, key: &str, a: &AgentRec) -> TreeAgent {
    let mut view = TreeAgent::of(a);
    view.usage_limit = crate::usage::view(app, key, a.usage_limit.as_ref());
    view.idle = app.pane(key).map(|rec| crate::idle::view(app, key, &rec));
    view
}

impl TreeAgent {
    pub fn of(a: &AgentRec) -> Self {
        TreeAgent {
            kind: a.harness.clone(),
            title: a.title.clone(),
            state: a.state,
            transcript: a.transcript().map(crate::restore::canonical),
            source: match a.conversation {
                ConversationRef::File(_) | ConversationRef::Connector { .. } => "transcript",
                ConversationRef::None => "screen",
            },
            subagents: a.subagents.clone(),
            tasks: shown_tasks(&a.tasks),
            preview: a.preview.clone(),
            thinking: a.thinking.clone(),
            dialog: a.dialog.clone(),
            context: a.context,
            model: a.model.clone(),
            provider: a.provider.clone(),
            since: a.since,
            active_since: a.active_since,
            unread: a.unread,
            reload: a.plugin.as_ref().and_then(|p| p.reload_command()),
            alert: a.alert.clone(),
            usage_limit: None,
            idle: None,
        }
    }
}

impl Tree {
    pub fn empty(
        host: &str,
        plugins: &[Arc<dyn AgentPlugin>],
        connectors: &[Arc<dyn crate::connector::Connector>],
        store: &Store,
    ) -> Self {
        Tree {
            t: "tree",
            host: host.to_string(),
            home: home(),
            servers: Vec::new(),
            folders: Vec::new(),
            agents: plugins.iter().map(|p| p.id()).collect(),
            connectors: connectors
                .iter()
                .map(|c| TreeConnector {
                    id: c.id(),
                    title: c.title(),
                    capabilities: c.capabilities(),
                })
                .collect(),
            default_prompts: crate::store::default_prompts(),
            labels: store.labels(),
            instructions: store.instructions(),
            label_projects: store.label_projects(),
            label_jarvis: store.label_jarvis(),
            settings: store.settings(),
            voice: None,
            recovery_offer: false,
            outside: Vec::new(),
            followups: Vec::new(),
        }
    }
}

fn build_tree(
    app: &App,
    panes: &HashMap<String, PaneRec>,
    outside: &Outside,
    subprocesses: &SubprocessMap,
    git: &HashMap<String, GitState>,
) -> Tree {
    let all_sessions = app.sessions();
    // Conversations open in a pane that is not itself an aside: their asides nest under them.
    let mains: std::collections::HashSet<&Path> = panes
        .values()
        .filter(|r| r.info.aside.is_none())
        .filter_map(|r| r.agent.as_ref()?.transcript())
        .collect();
    let mut recs: Vec<(&String, &PaneRec)> = panes.iter().collect();
    recs.sort_by(|(_, a), (_, b)| tree_order(a, b));
    let mut servers: Vec<TreeServer> = Vec::new();
    for (key, rec) in recs {
        let name = rec.tmux_pane().server.name();
        if servers.last().is_none_or(|s| s.name != name) {
            servers.push(TreeServer {
                name: name.clone(),
                connector: "tmux",
                sessions: Vec::new(),
            });
        }
        let sessions = &mut servers.last_mut().expect("pushed above").sessions;
        if sessions.last().is_none_or(|s| s.name != rec.info.name) {
            let skey = rec.info.labels_key.clone();
            let git_dirty = git
                .get(&skey)
                .is_some_and(|state| state.repo && state.dirty);
            sessions.push(TreeSession {
                name: rec.info.name.clone(),
                connector: "tmux",
                id: rec.info.id.clone(),
                parent: None,
                parent_id: rec.info.followup.as_ref().map(|f| f.parent.clone()),
                parent_pane: rec.info.followup.as_ref().map(|f| f.parent_pane.clone()),
                reviewer: rec.info.followup.as_ref().map(|f| ReviewerTag {
                    run: f.run.clone(),
                    name: f.name.clone(),
                }),
                followups: rec.info.followups.clone(),
                idle: rec.info.idle.clone(),
                git_dirty,
                owned: rec.info.owned,
                aside: rec
                    .info
                    .aside
                    .as_ref()
                    .is_some_and(|a| a.of.path().is_some_and(|p| mains.contains(p))),
                labels: app.store.session_labels(&skey),
                pinned: app.store.pinned(&skey),
                jarvis_open: app.store.jarvis_open(&skey),
                key: skey,
                archived: rec.info.archived,
                created: rec.info.created,
                windows: Vec::new(),
            });
        }
        let windows = &mut sessions.last_mut().expect("pushed above").windows;
        if windows
            .last()
            .is_none_or(|w| w.index != rec.tmux_pane().pane.window_index)
        {
            windows.push(TreeWindow {
                index: rec.tmux_pane().pane.window_index,
                name: rec.tmux_pane().pane.window_name.clone(),
                panes: Vec::new(),
            });
        }
        let (pane_subprocesses, subprocesses_truncated) =
            subprocesses.get(key).cloned().unwrap_or_default();
        windows
            .last_mut()
            .expect("pushed above")
            .panes
            .push(TreePane {
                key: key.clone(),
                connector: "tmux",
                caps: rec.caps(),
                index: rec.tmux_pane().pane.pane_index,
                cmd: rec.tmux_pane().pane.command.clone(),
                cwd: rec.tmux_pane().pane.path.clone(),
                at_prompt: rec.agent.is_none()
                    && crate::tmux::at_shell_prompt(&rec.tmux_pane().pane),
                agent: rec.agent.as_ref().map(|a| agent_for_pane(app, key, a)),
                asides: match (&rec.info.aside, rec.agent.as_ref()) {
                    (None, Some(a)) => a
                        .transcript()
                        .map(|t| asides_of(&all_sessions, t))
                        .unwrap_or_default(),
                    _ => Vec::new(),
                },
                subprocesses: pane_subprocesses,
                subprocesses_truncated,
            });
    }
    // Hosted and mobimux-managed sessions (such as ephemeral asides): one server per connector,
    // one session each. Live-parent asides stay nested under their parent conversation.
    for session in all_sessions.values() {
        if !matches!(session.location, Location::Remote | Location::Managed) {
            continue;
        }
        let connector = &session.connector;
        let server_name = connector.title().to_string();
        if !servers
            .iter()
            .any(|s| s.connector == connector.id() && s.name == server_name)
        {
            servers.push(TreeServer {
                name: server_name,
                connector: connector.id(),
                sessions: Vec::new(),
            });
        }
        let server = servers
            .iter_mut()
            .find(|s| s.connector == connector.id())
            .expect("inserted above");
        let info = &session.info;
        let skey = info.labels_key.clone();
        let agent = session.agent.as_ref().map(TreeAgent::of);
        let nested_aside = info
            .aside
            .as_ref()
            .is_some_and(|a| a.of.path().is_some_and(|p| mains.contains(p)));
        server.sessions.push(TreeSession {
            name: info.name.clone(),
            connector: connector.id(),
            id: info.id.clone(),
            parent: None,
            parent_id: info.followup.as_ref().map(|f| f.parent.clone()),
            parent_pane: info.followup.as_ref().map(|f| f.parent_pane.clone()),
            reviewer: info.followup.as_ref().map(|f| ReviewerTag {
                run: f.run.clone(),
                name: f.name.clone(),
            }),
            followups: info.followups.clone(),
            idle: info.idle.clone(),
            git_dirty: false,
            owned: info.owned,
            aside: nested_aside,
            labels: app.store.session_labels(&skey),
            pinned: app.store.pinned(&skey),
            jarvis_open: app.store.jarvis_open(&skey),
            key: skey,
            archived: info.archived,
            created: info.created,
            windows: vec![TreeWindow {
                index: 0,
                name: String::new(),
                panes: vec![TreePane {
                    key: session.key.clone(),
                    connector: connector.id(),
                    caps: info.caps,
                    index: 0,
                    cmd: String::new(),
                    cwd: info
                        .cwd
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    at_prompt: false,
                    agent,
                    asides: Vec::new(),
                    subprocesses: Vec::new(),
                    subprocesses_truncated: false,
                }],
            }],
        });
    }
    // Reviewers nest under the session that started them, by tmux session id (a rename keeps
    // it). A reviewer whose parent is gone stays at the top level, marked, rather than vanishing.
    let session_keys: std::collections::HashMap<(String, String), String> = servers
        .iter()
        .flat_map(|s| {
            s.sessions
                .iter()
                .map(move |session| ((s.name.clone(), session.id.clone()), session.key.clone()))
        })
        .collect();
    for server in &mut servers {
        for session in &mut server.sessions {
            if let Some(parent_id) = &session.parent_id {
                session.parent = session_keys
                    .get(&(server.name.clone(), parent_id.clone()))
                    .cloned();
            }
        }
    }
    let mut folders: Vec<String> = panes
        .values()
        .filter(|p| p.agent.is_some())
        .map(|p| p.tmux_pane().pane.path.clone())
        .collect();
    folders.push(home());
    folders.sort();
    folders.dedup();
    Tree {
        t: "tree",
        host: app.hostname.clone(),
        home: home(),
        servers,
        folders,
        agents: app.plugins.iter().map(|p| p.id()).collect(),
        connectors: app
            .connectors
            .iter()
            .map(|c| TreeConnector {
                id: c.id(),
                title: c.title(),
                capabilities: c.capabilities(),
            })
            .collect(),
        default_prompts: crate::store::default_prompts(),
        labels: app.store.labels(),
        instructions: app.store.instructions(),
        label_projects: app.store.label_projects(),
        label_jarvis: app.store.label_jarvis(),
        settings: app.store.settings(),
        voice: app.voice().map(|v| v.tree_view(&app.voiceprints)),
        recovery_offer: app
            .recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .offer(panes.len()),
        outside: {
            let mut list: Vec<(&String, &AgentRec)> = outside.iter().collect();
            list.sort_by_key(|(_, a)| a.process().map_or((0, 0), |p| (p.1, p.0)));
            list.into_iter()
                .map(|(key, a)| TreeOutside {
                    key: key.clone(),
                    name: outside_name(a),
                    cwd: a
                        .cwd
                        .as_ref()
                        .map(|c| c.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    agent: TreeAgent::of(a),
                })
                .collect()
        },
        followups: app
            .followups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .view(),
    }
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{GIT_IDLE, GitState, GitWatch, State, Times, build_tree, session_git_folders};
    use crate::agents::{Ev, Located};
    use crate::app::{App, Net};
    use crate::auth::Auth;
    use crate::connector::tmux::{is_subagent_runner, latest_thinking, output_since};
    use crate::connector::{
        self, Agent, AgentIdentity, BoxFuture, Capabilities, ConversationRef, Location, Scan,
        Session, SessionInfo, StartRequest,
    };
    use crate::devices::Devices;
    use crate::secure::Identity;
    use crate::store::Store;
    use crate::tmux::{FollowupInfo, PaneInfo, Server};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct FakeHosted;

    macro_rules! no {
        ($name:ident($($arg:ident : $ty:ty),* $(,)?) -> $ret:ty) => {
            fn $name<'a>(
                &'a self,
                $($arg: $ty),*
            ) -> BoxFuture<'a, anyhow::Result<$ret>> {
                let _ = ($($arg,)*);
                Box::pin(async move { unreachable!("not used by this test") })
            }
        };
    }

    impl connector::Connector for FakeHosted {
        fn id(&self) -> &'static str {
            "fake"
        }

        fn title(&self) -> &'static str {
            "Fake hosted"
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities {
                start: true,
                prompt: true,
                steer: true,
                answer: true,
                interrupt: true,
                close: true,
                rename: true,
                archive: true,
                labels: true,
                terminal: false,
                screen: false,
                files: true,
                asides: true,
                tasks: false,
                model: false,
                followups: false,
                notify: true,
            }
        }

        fn scan<'a>(&'a self, _app: &'a Arc<App>) -> BoxFuture<'a, anyhow::Result<Scan>> {
            Box::pin(async { Ok(Scan::default()) })
        }

        no!(start(app: &'a Arc<App>, request: StartRequest<'a>) -> String);
        no!(prompt(app: &'a Arc<App>, session: &'a Session, text: &'a str) -> ());
        no!(
            answer(
                app: &'a Arc<App>,
                session: &'a Session,
                input: crate::screen::DialogInput<'a>,
                signature: &'a str,
            ) -> ()
        );
        no!(interrupt(app: &'a Arc<App>, session: &'a Session) -> ());
        no!(close(app: &'a Arc<App>, session: &'a Session) -> ());
        no!(rename(app: &'a Arc<App>, session: &'a Session, name: &'a str) -> ());
        no!(set_archived(app: &'a Arc<App>, session: &'a Session, archived: bool) -> ());
        no!(set_labels(app: &'a Arc<App>, session: &'a Session, labels: &'a [String]) -> ());
        no!(
            aside(
                app: &'a Arc<App>,
                session: &'a Session,
                request: connector::AsideRequest<'a>,
            ) -> String
        );
        no!(stop_task(app: &'a Arc<App>, session: &'a Session, task: &'a str) -> ());
    }

    fn hosted_session() -> Session {
        let connector: Arc<dyn connector::Connector> = Arc::new(FakeHosted);
        let caps = connector.capabilities();
        Session {
            key: "fake:s1".into(),
            connector,
            info: SessionInfo {
                id: "s1".into(),
                name: "review".into(),
                created: 1,
                owned: true,
                archived: false,
                cwd: Some("/tmp".into()),
                caps,
                labels_key: "fake:s1".into(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: Location::Remote,
            agent: Some(Agent {
                plugin: None,
                harness: "claude".into(),
                can_rename: false,
                identity: AgentIdentity::Remote {
                    connector: "fake".into(),
                    session: "s1".into(),
                    id: "a1".into(),
                },
                conversation: ConversationRef::Connector {
                    session: "s1".into(),
                    subagent: None,
                },
                title: Some("Review".into()),
                subagents: Vec::new(),
                tasks: Vec::new(),
                state: State::Working,
                dialog: None,
                preview: Some("reading".into()),
                thinking: None,
                reply: None,
                failed: None,
                usage_limit: None,
                turn_tools: 0,
                user_prompt: None,
                footer: Vec::new(),
                panel: None,
                cwd: Some("/tmp".into()),
                context: None,
                model: None,
                provider: None,
                since: 0,
                active_since: 0,
                unread: false,
                progress: 0,
                looped: None,
                alert: None,
            }),
        }
    }

    #[test]
    fn recognizes_pi_subagent_runners_by_their_arguments() {
        assert!(is_subagent_runner(&[
            "node".into(),
            "/Users/x/.pi/agent/npm/node_modules/pi-subagents/runner.js".into(),
        ]));
        assert!(is_subagent_runner(&[
            "node".into(),
            "/tmp/subagent-runner-bootstrap.js".into(),
        ]));
        assert!(is_subagent_runner(&[
            "node".into(),
            "/usr/local/lib/node_modules/@mariozechner/pi-coding-agent/cli.js".into(),
        ]));
        assert!(!is_subagent_runner(&["node".into(), "server.js".into()]));
        assert!(!is_subagent_runner(&[
            "bash".into(),
            "-c".into(),
            "cargo test".into()
        ]));
    }

    #[test]
    fn reviewer_sessions_nest_under_the_agent_that_started_them() {
        let dir = std::env::temp_dir().join(format!("mobimux-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::new(
            Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: Identity::open(&dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(Auth::open(&dir)),
            Devices::open(&dir),
        );
        let server = Server {
            socket: crate::tmux::socket_dir(app.uid).join("default"),
        };
        let agent = |pane: &str, session: &str, followup: Option<FollowupInfo>| {
            let key = format!("default:{}", pane.trim_start_matches('%'));
            let rec = crate::connector::tmux::session(
                app.connector("tmux").unwrap(),
                key.clone(),
                server.clone(),
                PaneInfo {
                    session_name: session.into(),
                    session_id: if session == "api" {
                        "$1".into()
                    } else {
                        "$2".into()
                    },
                    owned: true,
                    window_index: 0,
                    window_name: "w".into(),
                    window_layout: String::new(),
                    pane_index: 0,
                    pane_id: pane.into(),
                    pane_pid: 1,
                    command: "claude".into(),
                    path: "/tmp".into(),
                    dead: false,
                    archived: false,
                    created: 0,
                    fitted: false,
                    pane_tty: String::new(),
                    activity: 0,
                    followups: crate::store::SessionFollowups::default(),
                    idle: Default::default(),
                    followup,
                },
                Some(crate::monitor::Agent::local(
                    app.plugins[0].clone(),
                    (1, 1),
                    Located::default(),
                    State::Idle,
                )),
            );
            (key, rec)
        };
        let (parent_key, mut parent) = agent("%1", "api", None);
        assert!(parent.tmux().is_some());
        assert_eq!(parent.caps(), Capabilities::tmux());
        parent.info.followups.project_dir = "/tmp".into();
        let (reviewer_key, reviewer) = agent(
            "%2",
            "api-review",
            Some(FollowupInfo {
                run: "f1-1".into(),
                reviewer: "r0".into(),
                name: "Code reviewer".into(),
                parent: "$1".into(),
                parent_pane: parent_key.clone(),
                cwd: "/tmp".into(),
            }),
        );
        let mut panes = HashMap::from([(parent_key.clone(), parent), (reviewer_key, reviewer)]);
        let git = HashMap::from([(
            "default/api".to_string(),
            GitState {
                repo: true,
                dirty: true,
            },
        )]);
        let tree = build_tree(&app, &panes, &HashMap::new(), &HashMap::new(), &git);
        assert_eq!(tree.settings.followup_defaults.reviewers.len(), 3);
        let folders = session_git_folders(&panes);
        assert_eq!(
            folders,
            vec![("default/api".to_string(), PathBuf::from("/tmp"), false)]
        );
        // No project folder: no git status check, so no mark.
        panes
            .get_mut(&parent_key)
            .unwrap()
            .info
            .followups
            .project_dir = String::new();
        assert!(session_git_folders(&panes).is_empty());
        let json = serde_json::to_value(&tree).unwrap();
        assert_eq!(
            json["settings"]["followup_defaults"]["reviewers"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let sessions = &tree.servers[0].sessions;
        let reviewer = sessions.iter().find(|s| s.name == "api-review").unwrap();
        assert_eq!(reviewer.parent.as_deref(), Some("default/api"));
        assert_eq!(reviewer.parent_pane.as_deref(), Some("default:1"));
        assert_eq!(reviewer.reviewer.as_ref().unwrap().name, "Code reviewer");
        let parent = sessions.iter().find(|s| s.name == "api").unwrap();
        assert!(parent.parent.is_none());
        assert!(parent.git_dirty);
        assert!(!reviewer.git_dirty);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_watch_checks_a_project_folder_in_the_background() {
        let dir = std::env::temp_dir().join(format!("mobimux-git-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut watch = GitWatch::default();
        let wanted = vec![("default/api".to_string(), dir.clone(), false)];
        let wait_for = |watch: &mut GitWatch, want: GitState| {
            rt.block_on(async {
                let reached = crate::testutil::until(Duration::from_secs(10), async || {
                    watch.update(&wanted, Instant::now())["default/api"] == want
                })
                .await;
                assert!(reached, "git state did not become {want:?}");
            });
        };
        let states = rt.block_on(async { watch.update(&wanted, Instant::now()) });
        assert_eq!(states["default/api"], GitState::default());
        wait_for(
            &mut watch,
            GitState {
                repo: true,
                dirty: false,
            },
        );
        std::fs::write(dir.join("a.txt"), "uncommitted\n").unwrap();
        // Make the folder due at once rather than waiting out the idle interval.
        watch.entries.get_mut(&dir).unwrap().checked = Instant::now() - GIT_IDLE;
        wait_for(
            &mut watch,
            GitState {
                repo: true,
                dirty: true,
            },
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn times(state: State, since: u64) -> Times {
        Times {
            state,
            since,
            worked_since: None,
            preview: None,
            active_since: since,
        }
    }

    #[test]
    fn a_short_pause_keeps_the_working_time_and_a_long_one_restarts_it() {
        let mut t = times(State::Working, 100);
        t.step(State::Idle, None, 160);
        assert_eq!(t.since, 160);
        t.step(State::Working, None, 162);
        assert_eq!(t.since, 100);
        t.step(State::Idle, None, 200);
        t.step(State::Working, None, 230);
        assert_eq!(t.since, 230);
    }

    #[test]
    fn activity_time_follows_the_preview_line() {
        let mut t = times(State::Working, 100);
        t.step(State::Working, Some(1), 110);
        assert_eq!(t.active_since, 110);
        t.step(State::Working, Some(1), 120);
        assert_eq!(t.active_since, 110);
        assert_eq!(t.since, 100);
    }

    #[test]
    fn the_bubble_follows_the_newest_thinking_and_ignores_tools() {
        let tool = Ev::Tool {
            id: "t1".into(),
            name: "Bash".into(),
            summary: "cargo test".into(),
            input: None,
            diff: None,
        };
        let thinking = Ev::Thinking {
            text: "first line\nmore".into(),
        };
        assert_eq!(
            latest_thinking(&[
                Ev::Thinking {
                    text: "older".into()
                },
                tool.clone(),
                thinking.clone(),
                tool.clone(),
            ])
            .as_deref(),
            Some("first line")
        );
        // A new user prompt or dialog answer starts a fresh turn: stale earlier thinking is hidden.
        assert!(
            latest_thinking(&[
                thinking.clone(),
                Ev::User {
                    text: "next question".into(),
                    at: None,
                },
                tool.clone(),
            ])
            .is_none()
        );
        assert!(
            latest_thinking(&[
                thinking,
                Ev::Answer {
                    answers: vec![],
                    at: None,
                },
                tool,
            ])
            .is_none()
        );
        assert!(
            latest_thinking(&[Ev::Assistant {
                text: "done".into(),
                at: None,
            }])
            .is_none()
        );
    }

    #[test]
    fn a_screen_is_read_again_only_after_output() {
        // Read at second 100: output at 99 was in that read.
        assert!(!output_since(99, 100));
        // Output in the same second may have come after the read started.
        assert!(output_since(100, 100));
        assert!(output_since(101, 100));
        // tmux did not say when: read it.
        assert!(output_since(u64::MAX, 100));
    }
    #[test]
    fn hosted_sessions_mix_into_the_tree_with_their_connector_and_capabilities() {
        let dir = std::env::temp_dir().join(format!("mobimux-hosted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::new(
            Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: Identity::open(&dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(Auth::open(&dir)),
            Devices::open(&dir),
        );
        let session = hosted_session();
        app.store
            .set_session_labels("fake:s1", &["work".to_string()])
            .unwrap();
        app.set_sessions(HashMap::from([("fake:s1".to_string(), session)]));
        let tree = build_tree(
            &app,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
        );
        let server = tree
            .servers
            .iter()
            .find(|s| s.connector == "fake")
            .expect("hosted server");
        assert_eq!(server.name, "Fake hosted");
        let session = &server.sessions[0];
        assert_eq!(session.key, "fake:s1");
        assert_eq!(session.labels, ["work"]);
        let pane = &session.windows[0].panes[0];
        assert_eq!(pane.connector, "fake");
        assert!(pane.caps.prompt);
        assert!(!pane.caps.terminal);
        let agent = pane.agent.as_ref().unwrap();
        assert_eq!(agent.kind, "claude");
        assert_eq!(agent.source, "transcript");
        // Without --voice-url, `voice` is omitted from serialized Tree JSON.
        assert!(serde_json::to_value(&tree).unwrap().get("voice").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
