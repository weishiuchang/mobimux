//! The tmux connector: agents running in the user's own tmux servers.
//!
//! It finds panes and the agent processes in them, reads their transcripts and screens, and
//! acts by typing into the pane. Its scan state (dead sockets, screen hashes and transcript
//! tails) lives here across refreshes.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::agents::kit::one_line;
use crate::agents::{AgentPlugin, Answered, Ev, INTERRUPTED, LocateCtx, Located, Reported};
use crate::app::App;
use crate::connector::{
    self, Agent, AgentIdentity, BoxFuture, Capabilities, Connector, ConversationRef, Panel, Scan,
    Session, SessionInfo, StartRequest, State, TreeProcess, hash_str, outside_name, unix_secs,
};
use crate::monitor::pane_key;
use crate::procs::{self, ProcTable};
use crate::screen::{self, DialogInput};
use crate::stuck::LoopInfo;
use crate::tmux::{self, PaneInfo, Server};
use anyhow::Result;
use futures_util::StreamExt;
use futures_util::stream;

/// The tmux connector.
pub struct Tmux {
    state: tokio::sync::Mutex<TmuxState>,
}

impl Tmux {
    pub fn new() -> Self {
        let uid = rustix::process::getuid().as_raw();
        Tmux {
            state: tokio::sync::Mutex::new(TmuxState::new(uid)),
        }
    }
}

impl Default for Tmux {
    fn default() -> Self {
        Self::new()
    }
}

impl Connector for Tmux {
    fn id(&self) -> &'static str {
        "tmux"
    }

    fn title(&self) -> &'static str {
        "tmux"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::tmux()
    }

    fn read_conversation<'a>(
        &'a self,
        session: &'a Session,
        subagent: Option<&'a str>,
        _after: Option<&'a str>,
    ) -> BoxFuture<'a, Result<connector::ConversationPage>> {
        Box::pin(async move {
            use anyhow::Context;
            let agent = session.agent.as_ref().context("no agent in that session")?;
            let plugin = agent
                .plugin
                .clone()
                .context("this agent has no transcript parser")?;
            let path = match subagent {
                Some(id) => agent
                    .subagents
                    .iter()
                    .find(|s| s.id == id)
                    .and_then(|s| s.conversation.path()),
                None => agent.transcript(),
            }
            .context("this session has no transcript file")?
            .to_path_buf();
            let events = tokio::task::spawn_blocking(move || {
                let text = std::fs::read_to_string(path)?;
                let mut parser = plugin.transcript();
                for line in text.lines() {
                    parser.feed(line);
                }
                Ok::<_, std::io::Error>(parser.events().to_vec())
            })
            .await??;
            Ok(connector::ConversationPage {
                events,
                epoch: 0,
                usage: None,
                next: None,
            })
        })
    }

    fn scan<'a>(&'a self, app: &'a Arc<App>) -> BoxFuture<'a, Result<Scan>> {
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let (panes, outside, subprocesses) = scan(app, &mut state).await;
            let mut sessions: Vec<Session> = panes.into_values().collect();
            for (key, agent) in outside {
                let connector = app
                    .connector("tmux")
                    .expect("the tmux connector is registered");
                let info = SessionInfo {
                    id: key.clone(),
                    name: outside_name(&agent),
                    created: 0,
                    owned: false,
                    archived: false,
                    cwd: agent.cwd.clone(),
                    caps: Capabilities::read_only(),
                    labels_key: key.clone(),
                    followups: Default::default(),
                    idle: Default::default(),
                    followup: None,
                    aside: None,
                };
                sessions.push(Session {
                    key,
                    connector,
                    info,
                    location: connector::Location::Process,
                    agent: Some(agent),
                });
            }
            Ok(Scan {
                sessions,
                subprocesses,
            })
        })
    }

    fn start<'a>(
        &'a self,
        app: &'a Arc<App>,
        request: StartRequest<'a>,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move { crate::actions::start_tmux(app, request).await })
    }

    fn prompt<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        text: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::prompt_tmux(app, session, text).await })
    }

    fn answer<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        input: DialogInput<'a>,
        signature: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::answer_tmux(app, session, input, signature).await })
    }

    fn interrupt<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::interrupt_tmux(app, session).await })
    }

    fn close<'a>(&'a self, app: &'a Arc<App>, session: &'a Session) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::close_tmux(app, session).await })
    }

    fn rename<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        name: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::rename_tmux(app, session, name).await })
    }

    fn set_archived<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        archived: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::archive_tmux(app, session, archived).await })
    }

    fn set_labels<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        labels: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::labels_tmux(app, session, labels).await })
    }

    fn aside<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        request: connector::AsideRequest<'a>,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move { app.asides.start_aside(app, session, request).await })
    }

    fn stop_task<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        task: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { crate::actions::stop_task_tmux(app, session, task).await })
    }
}

/// Builds a tmux session record from the connector's scan.
pub(crate) fn session(
    connector: Arc<dyn Connector>,
    key: String,
    server: crate::tmux::Server,
    pane: crate::tmux::PaneInfo,
    agent: Option<crate::connector::Agent>,
) -> Session {
    let info = SessionInfo {
        id: pane.session_id.clone(),
        name: pane.session_name.clone(),
        created: pane.created,
        owned: pane.owned,
        archived: pane.archived,
        cwd: (!pane.path.is_empty()).then(|| std::path::PathBuf::from(&pane.path)),
        caps: Capabilities::tmux(),
        labels_key: crate::store::session_key(&server.name(), &pane.session_name),
        followups: pane.followups.clone(),
        idle: pane.idle.clone(),
        followup: pane.followup.clone(),
        aside: None,
    };
    Session {
        key,
        connector,
        info,
        location: connector::Location::Tmux(Box::new(connector::TmuxLocation { server, pane })),
        agent,
    }
}

/// A screen that changed this recently means the agent is working, for agents that do not
/// report their state.
const ACTIVE_WINDOW: Duration = Duration::from_secs(3);
/// How much of the end of a transcript is read for an agent's preview line.
const PREVIEW_TAIL: u64 = 64 << 10;
/// The most of an agent's latest reply kept, for notifications.
const REPLY_MAX: usize = 4000;
/// Starts a preview line that is the user's prompt.
const PROMPT_MARK: &str = "› ";
/// Starts the key of an agent outside tmux: `proc:<pid>-<start time>`.
const OUTSIDE: &str = "proc:";
/// An agent outside tmux is listed once it has run this long, so one-off runs never flicker in.
const OUTSIDE_AFTER: f64 = 30.0;
/// The most agents outside tmux listed.
const OUTSIDE_MAX: usize = 20;
/// How many direct children of one agent have their arguments read per scan, for subprocess
/// labels. The rest still show, as tools.
const MAX_INSPECT_CHILDREN: usize = 64;

pub(crate) struct ScreenTrack {
    text_hash: u64,
    changed: Instant,
    /// The screen as last read, and when that read started (whole seconds since the epoch).
    text: String,
    read_at: u64,
    /// The panel on that screen in its colours, for an agent that draws for a light background.
    light_panel: Option<Vec<String>>,
}

/// The tmux connector's state across scans.
pub(crate) struct TmuxState {
    pub sockets: tmux::Sockets,
    pub screens: HashMap<String, ScreenTrack>,
    pub previews: Previews,
}

impl TmuxState {
    pub fn new(uid: u32) -> Self {
        TmuxState {
            sockets: tmux::Sockets::new(tmux::socket_dir(uid)),
            screens: HashMap::new(),
            previews: HashMap::new(),
        }
    }
}

struct Found {
    key: String,
    server: Server,
    info: PaneInfo,
    agent: Option<(Arc<dyn AgentPlugin>, procs::Proc, Option<PathBuf>)>,
}

/// What was last read from the end of each transcript, and the transcript's length then.
type Previews = HashMap<PathBuf, (u64, Tail)>;
/// Each pane's subprocess rows, and whether the walk hit its bounds.
type SubprocessMap = HashMap<String, (Vec<TreeProcess>, bool)>;

/// What the end of a transcript says.
#[derive(Clone, Default)]
pub(crate) struct Tail {
    /// The preview line.
    line: Option<String>,
    /// The newest thinking excerpt.
    thinking: Option<String>,
    /// The last reply.
    reply: Option<String>,
    /// Why the last turn failed, if it did.
    failed: Option<String>,
    /// The latest structured error, before shortening it for display.
    error: Option<String>,
    /// Tool calls in the latest user turn, for idle re-prompting's circuit breaker.
    turn_tools: usize,
    /// Time/hash of the latest user prompt, without retaining its text.
    user_prompt: Option<crate::connector::UserPrompt>,
    /// The conversation's title, as its file names it.
    title: Option<String>,
    /// How full the model's context is, in percent.
    context: Option<u8>,
    /// The model in use on the shown branch, and its provider where the agent names one.
    model: Option<String>,
    provider: Option<String>,
    /// A fingerprint of the transcript's progress, for stuck detection.
    progress: u64,
    /// The repeated tool cycle at the end of the transcript, when there is one.
    looped: Option<LoopInfo>,
}

#[cfg(test)]
impl Tail {
    pub(crate) fn structured_error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// Runs the tmux calls at most `tmux::MAX_AT_ONCE` at a time, with their results in order.
async fn bounded<F: std::future::Future>(calls: Vec<F>) -> Vec<F::Output> {
    stream::iter(calls)
        .buffered(tmux::MAX_AT_ONCE)
        .collect()
        .await
}

pub(crate) async fn scan(
    app: &App,
    state: &mut TmuxState,
) -> (
    HashMap<String, Session>,
    HashMap<String, Agent>,
    SubprocessMap,
) {
    let TmuxState {
        sockets,
        screens,
        previews,
    } = state;
    let servers = sockets.servers().await;
    let listed = bounded(servers.iter().map(|s| s.panes()).collect()).await;
    for (server, panes) in servers.iter().zip(&listed) {
        if panes.is_err() {
            sockets.failed(server).await;
        }
    }
    let table = tokio::task::spawn_blocking(ProcTable::scan)
        .await
        .unwrap_or_default();

    let mut found: Vec<Found> = Vec::new();
    let mut roots = std::collections::HashSet::new();
    for (server, panes) in servers.iter().zip(listed) {
        let Ok(panes) = panes else { continue };
        roots.extend(panes.iter().map(|p| p.pane_pid));
        for info in panes.into_iter().filter(|p| !p.dead) {
            // tmux already knows the pane's folder. Reading the process's cwd through
            // proc_pidinfo would make macOS ask for Downloads/Documents/Desktop access and block
            // the scan until the user answers, so the agent's own receipt is the fallback for a
            // folder that differs.
            let cwd = (!info.path.is_empty()).then(|| PathBuf::from(&info.path));
            let agent = table.subtree(info.pane_pid).into_iter().find_map(|p| {
                app.plugins
                    .iter()
                    .find(|plugin| plugin.matches(p))
                    .map(|plugin| (plugin.clone(), p.clone(), cwd.clone()))
            });
            found.push(Found {
                key: pane_key(server, &info.pane_id),
                server: server.clone(),
                info,
                agent,
            });
        }
    }

    // Locating reads files; do it off the async threads, all agents in one go.
    let mut peers: HashMap<(&'static str, Option<PathBuf>), usize> = HashMap::new();
    for (plugin, _, cwd) in found.iter().filter_map(|f| f.agent.as_ref()) {
        *peers.entry((plugin.id(), cwd.clone())).or_default() += 1;
    }
    let jobs: Vec<_> = found
        .iter()
        .map(|f| {
            f.agent.as_ref().map(|(plugin, proc, cwd)| {
                let n = peers[&(plugin.id(), cwd.clone())];
                (plugin.clone(), proc.clone(), cwd.clone(), n - 1)
            })
        })
        .collect();
    let outside_jobs = outside_agents(app, &table, &roots);
    let old_previews = std::mem::take(previews);
    let (located, outside, new_previews) = tokio::task::spawn_blocking(move || {
        let mut old = old_previews;
        let mut new = Previews::new();
        let located: Vec<Option<(Located, Tail)>> = jobs
            .into_iter()
            .map(|job| {
                job.map(|(plugin, proc, cwd, peers_in_cwd)| {
                    let located = plugin.locate(&LocateCtx {
                        proc: &proc,
                        cwd,
                        peers_in_cwd,
                        records_only: false,
                    });
                    let tail = located
                        .transcript
                        .as_ref()
                        .map(|path| {
                            let entry = tail(plugin.as_ref(), path, old.remove(path));
                            let tail = entry.1.clone();
                            new.insert(path.clone(), entry);
                            tail
                        })
                        .unwrap_or_default();
                    (located, tail)
                })
            })
            .collect();
        let outside = outside_jobs
            .into_iter()
            .filter_map(|(plugin, proc, cwd)| {
                let located = plugin.locate(&LocateCtx {
                    proc: &proc,
                    cwd: cwd.clone(),
                    peers_in_cwd: 0,
                    records_only: true,
                });
                // Listed once there is a conversation to show: none for an agent not yet asked.
                let path = located.transcript.clone().filter(|p| p.is_file())?;
                let entry = tail(plugin.as_ref(), &path, old.remove(&path));
                let tail = entry.1.clone();
                new.insert(path.clone(), entry);
                let located = Located {
                    title: located.title.or(tail.title.clone()),
                    ..located
                };
                // Without a state of its own, the conversation growing just now means working.
                let grown = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age < ACTIVE_WINDOW);
                let state = match located.reported {
                    Some(Reported::Asking) => State::Asking,
                    Some(Reported::Working) => State::Working,
                    Some(Reported::Idle) => State::Idle,
                    None if grown => State::Working,
                    None => State::Idle,
                };
                let key = format!("{OUTSIDE}{}-{}", proc.pid, proc.start);
                let harness = plugin.id().to_string();
                let usage_limit =
                    plugin.usage_limit("", tail.error.as_deref(), std::time::SystemTime::now());
                Some((
                    key,
                    Agent {
                        plugin: Some(plugin),
                        harness,
                        can_rename: located.can_rename,
                        identity: AgentIdentity::Process {
                            pid: proc.pid,
                            start: proc.start,
                        },
                        conversation: ConversationRef::File(path),
                        title: located.title,
                        subagents: located.subagents,
                        tasks: located.tasks,
                        state,
                        dialog: None,
                        progress: tail.progress,
                        looped: tail.looped,
                        alert: None,
                        preview: tail.line,
                        thinking: tail.thinking,
                        usage_limit,
                        reply: tail.reply,
                        failed: tail.failed,
                        turn_tools: tail.turn_tools,
                        user_prompt: tail.user_prompt,
                        footer: Vec::new(),
                        panel: None,
                        cwd,
                        context: tail.context,
                        model: tail.model,
                        provider: tail.provider,
                        since: 0,
                        active_since: 0,
                        unread: false,
                    },
                ))
            })
            .collect();
        (located, outside, new)
    })
    .await
    .unwrap_or_default();
    *previews = new_previews;

    let read_at = unix_secs();
    let texts = bounded(
        found
            .iter()
            .map(|f| async {
                let (plugin, proc, _) = f.agent.as_ref()?;
                if let Some(t) = screens.get(&f.key)
                    && !output_since(f.info.activity, t.read_at)
                {
                    return Some((t.text.clone(), t.light_panel.clone(), false));
                }
                let pane = &f.info.pane_id;
                let text = f.server.screen_text(pane).await.ok()?;
                let light = match plugin.panel(&text) {
                    Some(panel) if plugin.light_screen(proc.pid) => f
                        .server
                        .screen_frame(pane)
                        .await
                        .ok()
                        .and_then(|frame| screen::panel_colours(&panel, &frame.rows)),
                    _ => None,
                };
                Some((text, light, true))
            })
            .collect(),
    )
    .await;

    let now = Instant::now();
    let mut out = HashMap::new();
    for ((f, located), text) in found.into_iter().zip(located).zip(texts) {
        let agent = match (f.agent, located) {
            (Some((plugin, proc, cwd)), Some((located, tail))) => {
                // The agent's own name for the conversation, else the title its file names.
                let mut located = Located {
                    title: located.title.or(tail.title.clone()),
                    ..located
                };
                stopped_here(app, &mut located.tasks);
                let (text, light_panel, fresh) = text.unwrap_or_default();
                let hash = hash_str(&text);
                let track = screens.entry(f.key.clone()).or_insert(ScreenTrack {
                    text_hash: hash,
                    changed: now - ACTIVE_WINDOW,
                    text: String::new(),
                    read_at: 0,
                    light_panel: None,
                });
                if fresh {
                    track.text.clone_from(&text);
                    track.light_panel.clone_from(&light_panel);
                    track.read_at = read_at;
                }
                if track.text_hash != hash {
                    track.text_hash = hash;
                    track.changed = now;
                }
                // With a closed one still on screen, the state is what the agent reports.
                let dialog = app.open_dialog(&f.key, plugin.dialog(&text));
                let footer = plugin.footer(&text);
                let panel = plugin.panel(&text).map(|lines| Panel {
                    lines,
                    light: light_panel,
                });
                // A new session has no transcript yet: fall back to the model on its screen.
                let (model, provider) = match tail.model {
                    Some(model) => (Some(model), tail.provider),
                    None => plugin
                        .screen_model(&text)
                        .map_or((None, None), |(model, provider)| (Some(model), provider)),
                };
                let recently_changed = now.duration_since(track.changed) < ACTIVE_WINDOW;
                let state = match (&dialog, located.reported) {
                    (Some(_), _) | (None, Some(Reported::Asking)) => State::Asking,
                    (None, Some(Reported::Working)) => State::Working,
                    (None, Some(Reported::Idle)) => State::Idle,
                    (None, None) if recently_changed => State::Working,
                    (None, None) => State::Idle,
                };
                let usage_limit =
                    plugin.usage_limit(&text, tail.error.as_deref(), std::time::SystemTime::now());
                // With no transcript, the screen is the same-turn fingerprint used by usage-limit
                // guards. Transcript followers keep their progress hash instead.
                let progress = if located.transcript.is_none() {
                    hash_str(&text)
                } else {
                    tail.progress
                };
                let conversation = match &located.transcript {
                    Some(path) => ConversationRef::File(path.clone()),
                    None => ConversationRef::None,
                };
                let harness = plugin.id().to_string();
                Some(Agent {
                    plugin: Some(plugin),
                    harness,
                    can_rename: located.can_rename,
                    identity: AgentIdentity::Process {
                        pid: proc.pid,
                        start: proc.start,
                    },
                    conversation,
                    title: located.title,
                    subagents: located.subagents,
                    tasks: located.tasks,
                    state,
                    dialog,
                    progress,
                    looped: tail.looped,
                    alert: None,
                    preview: tail.line,
                    thinking: tail.thinking,
                    reply: tail.reply,
                    failed: tail.failed,
                    usage_limit,
                    turn_tools: tail.turn_tools,
                    user_prompt: tail.user_prompt,
                    footer,
                    panel,
                    cwd,
                    context: tail.context,
                    model,
                    provider,
                    since: 0,
                    active_since: 0,
                    unread: false,
                })
            }
            _ => None,
        };
        let connector = app
            .connector("tmux")
            .expect("the tmux connector is registered");
        let rec = crate::connector::tmux::session(connector, f.key, f.server, f.info, agent);
        out.insert(rec.key.clone(), rec);
    }
    screens.retain(|k, _| out.contains_key(k));
    let subprocesses = out
        .iter()
        .map(|(key, rec)| (key.clone(), subprocess_rows(app, &table, rec)))
        .collect();
    (out, outside, subprocesses)
}

/// The pane process's descendants, labeled where mobimux recognizes them. Only direct children
/// of the agent have their arguments read, and only up to `MAX_INSPECT_CHILDREN`, so a busy
/// process tree does not make every scan expensive.
pub(crate) fn subprocess_rows(
    app: &App,
    table: &ProcTable,
    rec: &Session,
) -> (Vec<TreeProcess>, bool) {
    let (walk, truncated) = table.subtree_with_depth(rec.tmux_pane().pane.pane_pid);
    let agent = rec.agent.as_ref();
    // A wrapper that launched the agent (a shell script, npm, a supervisor) is not work the
    // agent spawned. Hide the agent and every process between it and the pane; siblings and the
    // agent's own descendants stay.
    let launchers = agent
        .and_then(|a| a.process())
        .map(|proc| table.ancestor_pids(proc.0))
        .unwrap_or_default();
    let mut inspected = 0;
    let mut rows = Vec::new();
    for (p, depth) in walk.into_iter().skip(1) {
        if launchers.contains(&p.pid) || procs::is_own_helper(p) {
            continue;
        }
        let direct = agent.is_some_and(|a| a.process().is_some_and(|proc| p.ppid == proc.0));
        let (kind, label) = classify_process(
            app,
            p,
            rec.tmux_pane().pane.pane_pid,
            agent,
            direct,
            &mut inspected,
        );
        rows.push(TreeProcess {
            pid: p.pid,
            ppid: p.ppid,
            depth: depth.saturating_sub(1).min(u8::MAX as usize) as u8,
            name: p.comm.clone(),
            kind,
            label,
        });
    }
    (rows, truncated)
}

/// What one descendant is: the pane's own agent, a nested agent, a direct tool of the agent, a
/// background task mobimux knows, or an ordinary process.
fn classify_process(
    app: &App,
    p: &procs::Proc,
    root: u32,
    agent: Option<&Agent>,
    direct_child: bool,
    inspected: &mut usize,
) -> (&'static str, Option<String>) {
    if let Some(plugin) = app.plugins.iter().find(|plugin| plugin.matches(p)) {
        let main = agent.map_or(p.ppid == root, |a| {
            a.process().is_some_and(|proc| proc.0 == p.pid)
        });
        return if main {
            ("agent", Some(plugin.id().to_string()))
        } else {
            ("subagent", Some(plugin.id().to_string()))
        };
    }
    let Some(agent) = agent else {
        return ("process", None);
    };
    if !direct_child {
        return ("process", None);
    }
    if *inspected >= MAX_INSPECT_CHILDREN {
        return ("tool", None);
    }
    *inspected += 1;
    let args = procs::args(p.pid).unwrap_or_default();
    if is_subagent_runner(&args) {
        return ("subagent", Some("pi".into()));
    }
    let Some(plugin) = agent.plugin.as_ref() else {
        return ("tool", None);
    };
    if let Some(task) = agent
        .tasks
        .iter()
        .find(|task| plugin.runs_task(task, &args))
    {
        let label = (!task.description.trim().is_empty()).then(|| task.description.clone());
        return ("task", label);
    }
    ("tool", None)
}

/// Whether a direct child's arguments are a pi subagent runner, including the async runner the
/// pi-subagents extension starts.
pub(crate) fn is_subagent_runner(args: &[String]) -> bool {
    args.iter().any(|a| {
        a.contains("pi-subagents") || a.contains("subagent-runner") || a.contains("pi-coding-agent")
    })
}

/// The user's agent processes that run under no tmux pane and have run a while, oldest first.
fn outside_agents(
    app: &App,
    table: &ProcTable,
    roots: &std::collections::HashSet<u32>,
) -> Vec<(Arc<dyn AgentPlugin>, procs::Proc, Option<PathBuf>)> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let mut out: Vec<_> = table
        .all()
        .filter_map(|p| Some((app.plugins.iter().find(|plugin| plugin.matches(p))?, p)))
        .filter(|(_, p)| now - procs::start_unix_secs(p.start) >= OUTSIDE_AFTER)
        .filter(|(_, p)| {
            // In a pane, or below a tmux server whose panes were not listed: not outside.
            !table.has_ancestor(p.pid, |a| {
                roots.contains(&a.pid) || a.comm.starts_with("tmux")
            })
        })
        .filter(|(_, p)| procs::owner(p.pid) == Some(app.uid))
        // An outside agent's cwd would need proc_pidinfo, which can block on a macOS privacy
        // prompt. Its receipt names its conversation; without one there is no safe fallback.
        .map(|(plugin, p)| (plugin.clone(), p.clone(), None))
        .collect();
    out.sort_by_key(|(_, p, _)| (p.start, p.pid));
    out.truncate(OUTSIDE_MAX);
    out
}

/// What the end of a transcript says: the preview line (what the last answer, tool call, or
/// prompt in its last stretch was) and the last reply. Read again only when the file's length
/// changed.
pub(crate) fn tail(
    plugin: &dyn AgentPlugin,
    path: &Path,
    cached: Option<(u64, Tail)>,
) -> (u64, Tail) {
    let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else {
        return (0, Tail::default());
    };
    // A title stays known when the end of the file read this time names none.
    let kept = cached.as_ref().and_then(|c| c.1.title.clone());
    if let Some(c) = cached.filter(|c| c.0 == len) {
        return c;
    }
    let mut buf = Vec::new();
    let start = len.saturating_sub(PREVIEW_TAIL);
    let read = File::open(path).and_then(|mut f| {
        f.seek(SeekFrom::Start(start))?;
        f.take(PREVIEW_TAIL).read_to_end(&mut buf)
    });
    if read.is_err() {
        return (len, Tail::default());
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if start > 0 {
        lines.next(); // the first line is cut off
    }
    let mut transcript = plugin.transcript();
    for line in lines {
        transcript.feed(line);
    }
    let events = transcript.events();
    let line = events.iter().rev().find_map(|ev| match ev {
        Ev::Assistant { text, .. } => Some(one_line(text)),
        Ev::Error { text, .. } => Some(format!("Error: {}", one_line(text))),
        Ev::Tool { name, summary, .. } => Some(format!("{name} {summary}")),
        Ev::User { text, .. } => Some(format!("{PROMPT_MARK}{}", one_line(text))),
        Ev::Answer { answers, .. } => Some(format!("{PROMPT_MARK}{}", Answered::line(answers))),
        _ => None,
    });
    let thinking = latest_thinking(events);
    // What a notification says: the last reply, or why the turn failed after it.
    let reply = events.iter().rev().find_map(|ev| match ev {
        Ev::Assistant { text, .. } => Some(text.chars().take(REPLY_MAX).collect()),
        Ev::Error { text, .. } => Some(format!("Error: {text}").chars().take(REPLY_MAX).collect()),
        _ => None,
    });
    let error = events
        .iter()
        .rev()
        .find_map(|ev| match ev {
            Ev::Error { text, raw } => Some(Some(raw.clone().unwrap_or_else(|| text.clone()))),
            Ev::Thinking { .. } | Ev::Status { .. } | Ev::Note { .. } => None,
            _ => Some(None),
        })
        .flatten();
    let user_prompt = events.iter().rev().find_map(|ev| match ev {
        Ev::User { text, at } => Some(crate::connector::UserPrompt {
            at: *at,
            digest: hash_str(text),
        }),
        _ => None,
    });
    let turn_tools = events
        .iter()
        .rposition(|ev| matches!(ev, Ev::User { .. }))
        .map_or(0, |at| {
            events[at + 1..]
                .iter()
                .filter(|ev| matches!(ev, Ev::Tool { .. }))
                .count()
        });
    // The turn's end: its last event that is not thinking or a note.
    let failed = events
        .iter()
        .rev()
        .find_map(|ev| match ev {
            Ev::Error { text, .. } => Some(Some(format!(
                "the last turn ended in an error: {}",
                one_line(text)
            ))),
            Ev::Status { text } if text == INTERRUPTED => {
                Some(Some("the last turn was interrupted".to_string()))
            }
            Ev::Thinking { .. } | Ev::Status { .. } | Ev::Note { .. } => None,
            _ => Some(None),
        })
        .flatten();
    let usage = transcript.usage();
    let context = match (usage.context, usage.window) {
        (Some(c), Some(w)) if w > 0 => Some((c.saturating_mul(100) / w).min(100) as u8),
        _ => None,
    };
    let title = transcript.title().map(str::to_string).or(kept);
    let model = usage.model.clone();
    let provider = usage.provider.clone();
    let looped = crate::stuck::detect_loop(events);
    let progress = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        len.hash(&mut h);
        line.hash(&mut h);
        reply.hash(&mut h);
        failed.hash(&mut h);
        title.hash(&mut h);
        context.hash(&mut h);
        looped.as_ref().map(|l| l.signature).hash(&mut h);
        h.finish()
    };
    (
        len,
        Tail {
            line,
            thinking,
            reply,
            failed,
            error,
            turn_tools,
            user_prompt,
            title,
            context,
            model,
            provider,
            progress,
            looped,
        },
    )
}

/// The newest thinking in the current turn of `events`, as the chat's typing bubble shows it.
/// Stops at a user prompt or dialog answer so a new turn never inherits thinking from an earlier one.
pub(crate) fn latest_thinking(events: &[Ev]) -> Option<String> {
    for ev in events.iter().rev() {
        match ev {
            Ev::Thinking { text } if !text.trim().is_empty() => return Some(one_line(text)),
            Ev::User { .. } | Ev::Answer { .. } => return None,
            _ => {}
        }
    }
    None
}

/// Says "stopped" for tasks mobimux stopped that ended after.
fn stopped_here(app: &App, tasks: &mut [crate::connector::Task]) {
    let stopped = app.stopped_tasks.lock().unwrap_or_else(|e| e.into_inner());
    for t in tasks
        .iter_mut()
        .filter(|t| t.ended.is_some() && stopped.contains(&t.id))
    {
        t.ended = Some("stopped".to_string());
        t.latest = Some("Stopped from mobimux".to_string());
    }
}

/// Whether a window may have had output since a read of its screen that started at `read_at`.
pub(crate) fn output_since(activity: u64, read_at: u64) -> bool {
    activity >= read_at
}
