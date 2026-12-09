//! Keeps the picture of every tmux server, pane, and agent current, and publishes the tree.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream;
use serde::Serialize;
use tokio::task::JoinSet;

use crate::agents::kit::one_line;
use crate::agents::{
    AgentPlugin, Answered, Ev, INTERRUPTED, LocateCtx, Located, Reported, Subagent, Task,
};
use crate::app::App;
use crate::notify;
use crate::procs::{self, ProcTable};
use crate::screen::Dialog;
use crate::store::{Settings, Store, session_key};
use crate::stuck::{Alert, LoopInfo};
use crate::tmux::{self, PaneInfo, Server};

const INTERVAL: Duration = Duration::from_millis(1500);
/// A screen that changed this recently means the agent is working, for agents that do not
/// report their state.
const ACTIVE_WINDOW: Duration = Duration::from_secs(3);
/// How much of the end of a transcript is read for an agent's preview line.
const PREVIEW_TAIL: u64 = 64 << 10;
/// The most of an agent's latest reply kept, for notifications.
const REPLY_MAX: usize = 4000;
/// Starts a preview line that is the user's prompt.
const PROMPT_MARK: &str = "› ";
/// A pause in working this short (between tool calls) does not restart the agent's working time.
const PAUSE_SECS: u64 = 4;
/// Starts the key of an agent outside tmux: `proc:<pid>-<start time>`.
const OUTSIDE: &str = "proc:";
/// An agent outside tmux is listed once it has run this long, so one-off runs never flicker in.
const OUTSIDE_AFTER: f64 = 30.0;
/// The most agents outside tmux listed.
const OUTSIDE_MAX: usize = 20;
/// How many direct children of one agent have their arguments read per scan, for subprocess
/// labels. The rest still show, as tools.
const MAX_INSPECT_CHILDREN: usize = 64;
/// How often a session's project folder is checked for uncommitted changes while an agent there
/// works, and while every agent there is idle (or the folder is not a git work tree).
const GIT_ACTIVE: Duration = Duration::from_secs(3);
const GIT_IDLE: Duration = Duration::from_secs(30);
/// The most project folders checked at once, so many sessions never start a burst of git processes.
const GIT_CONCURRENT: usize = 4;

/// What mobimux knows about one pane.
#[derive(Clone)]
pub struct PaneRec {
    pub server: Server,
    pub info: PaneInfo,
    pub agent: Option<AgentRec>,
}

#[derive(Clone)]
pub struct AgentRec {
    pub plugin: Arc<dyn AgentPlugin>,
    /// The agent process, as `(pid, start time)`: a reused pid is another process.
    pub process: (u32, u64),
    pub located: Located,
    pub state: State,
    pub dialog: Option<Dialog>,
    /// One line on what the agent did last, from its transcript.
    pub preview: Option<String>,
    /// The newest thinking excerpt, from its transcript, for the chat's typing bubble.
    pub thinking: Option<String>,
    /// The agent's latest reply in full (up to `REPLY_MAX`), from its transcript.
    pub reply: Option<String>,
    /// Why the agent's last turn failed, when its transcript ends in an error or an
    /// interruption.
    pub failed: Option<String>,
    /// What the agent shows below its input box, from its screen.
    pub footer: Vec<String>,
    /// What the agent shows in place of its input box (a panel, a picker), from its screen.
    pub panel: Option<Vec<String>>,
    /// The agent's working folder.
    pub cwd: Option<PathBuf>,
    /// How full the model's context is, in percent, from the transcript.
    pub context: Option<u8>,
    /// The model in use on the shown branch, and its provider where the agent names one.
    pub model: Option<String>,
    pub provider: Option<String>,
    /// When the agent entered its state, and when what it last did (its preview line) changed:
    /// whole seconds since the epoch. Set by `Clock`.
    pub since: u64,
    pub active_since: u64,
    /// The agent is idle with a reply the user has not seen.
    pub unread: bool,
    /// A fingerprint of the transcript's progress, for stuck detection.
    pub progress: u64,
    /// The repeated tool cycle at the end of the transcript, when there is one.
    pub looped: Option<LoopInfo>,
    /// Set when the agent looks stuck or looping.
    pub alert: Option<Alert>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Working,
    Idle,
    /// Waiting on a question or permission prompt.
    Asking,
}

/// Whether the key names an agent outside tmux, which mobimux only reads.
pub fn is_outside(key: &str) -> bool {
    key.starts_with(OUTSIDE)
}

/// The agents outside tmux, by key: the user's agent processes under no tmux pane, most likely
/// run by another application. mobimux only reads their records and conversations; nothing that
/// types, answers or opens a terminal can reach them, as every such action looks in the panes.
pub type Outside = HashMap<String, AgentRec>;

/// A pane's key, stable while the pane lives: `<server>:<pane number>`.
pub fn pane_key(server: &Server, pane_id: &str) -> String {
    format!("{}:{}", server.name(), pane_id.trim_start_matches('%'))
}

struct ScreenTrack {
    text_hash: u64,
    changed: Instant,
    /// The screen as last read, and when that read started (whole seconds since the epoch).
    text: String,
    read_at: u64,
}

/// Refreshes forever: every interval, or at once when asked through `App::refresh`.
pub async fn run(app: Arc<App>) {
    let mut screens: HashMap<String, ScreenTrack> = HashMap::new();
    let mut previews: Previews = HashMap::new();
    let mut watch = notify::Watch::default();
    let mut clock = Clock::default();
    let mut sockets = tmux::Sockets::new(tmux::socket_dir(app.uid));
    let mut git = GitWatch::default();
    loop {
        let (mut panes, mut outside, subprocesses);
        (panes, outside, previews, subprocesses) =
            scan(&app, &mut sockets, &mut screens, previews).await;
        clock.stamp(&mut panes, &mut outside, unix_secs());
        mark_unread(&app.store, &mut panes);
        let auto_fix = app.store.settings().auto_fix;
        let fixes = app.stuck.lock().unwrap_or_else(|e| e.into_inner()).observe(
            &mut panes,
            &mut outside,
            Instant::now(),
            unix_secs(),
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
        let events = app
            .followups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe(&panes, &followup_defaults, Instant::now());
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
        watch.observe(&app, &panes);
        crate::queue::run(&app, &panes);
        let git_states = git.update(&session_git_folders(&panes), Instant::now());
        let tree = build_tree(&app, &panes, &outside, &subprocesses, &git_states);
        app.release_unviewed(&panes);
        app.forget_printed(&panes);
        app.set_panes(panes, outside);
        crate::followups::update(&app, &app.panes(), unix_secs()).await;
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
struct Tail {
    /// The preview line.
    line: Option<String>,
    /// The newest thinking excerpt.
    thinking: Option<String>,
    /// The last reply.
    reply: Option<String>,
    /// Why the last turn failed, if it did.
    failed: Option<String>,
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

/// Runs the tmux calls at most `tmux::MAX_AT_ONCE` at a time, with their results in order.
async fn bounded<F: std::future::Future>(calls: Vec<F>) -> Vec<F::Output> {
    stream::iter(calls)
        .buffered(tmux::MAX_AT_ONCE)
        .collect()
        .await
}

async fn scan(
    app: &App,
    sockets: &mut tmux::Sockets,
    screens: &mut HashMap<String, ScreenTrack>,
    previews: Previews,
) -> (HashMap<String, PaneRec>, Outside, Previews, SubprocessMap) {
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
    let (located, outside, previews) = tokio::task::spawn_blocking(move || {
        let mut old = previews;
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
                Some((
                    key,
                    AgentRec {
                        plugin,
                        process: (proc.pid, proc.start),
                        located,
                        state,
                        dialog: None,
                        progress: tail.progress,
                        looped: tail.looped,
                        alert: None,
                        preview: tail.line,
                        thinking: tail.thinking,
                        reply: tail.reply,
                        failed: tail.failed,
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

    let read_at = unix_secs();
    let texts = bounded(
        found
            .iter()
            .map(|f| async {
                f.agent.as_ref()?;
                match screens.get(&f.key) {
                    Some(t) if !output_since(f.info.activity, t.read_at) => {
                        Some((t.text.clone(), false))
                    }
                    _ => f
                        .server
                        .screen_text(&f.info.pane_id)
                        .await
                        .ok()
                        .map(|t| (t, true)),
                }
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
                let (text, fresh) = text.unwrap_or_default();
                let hash = hash_str(&text);
                let track = screens.entry(f.key.clone()).or_insert(ScreenTrack {
                    text_hash: hash,
                    changed: now - ACTIVE_WINDOW,
                    text: String::new(),
                    read_at: 0,
                });
                if fresh {
                    track.text.clone_from(&text);
                    track.read_at = read_at;
                }
                if track.text_hash != hash {
                    track.text_hash = hash;
                    track.changed = now;
                }
                let dialog = plugin.dialog(&text);
                let footer = plugin.footer(&text);
                let panel = plugin.panel(&text);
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
                Some(AgentRec {
                    plugin,
                    process: (proc.pid, proc.start),
                    located,
                    state,
                    dialog,
                    progress: tail.progress,
                    looped: tail.looped,
                    alert: None,
                    preview: tail.line,
                    thinking: tail.thinking,
                    reply: tail.reply,
                    failed: tail.failed,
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
        out.insert(
            f.key,
            PaneRec {
                server: f.server,
                info: f.info,
                agent,
            },
        );
    }
    screens.retain(|k, _| out.contains_key(k));
    let subprocesses = out
        .iter()
        .map(|(key, rec)| (key.clone(), subprocess_rows(app, &table, rec)))
        .collect();
    (out, outside, previews, subprocesses)
}

/// The pane process's descendants, labeled where mobimux recognizes them. Only direct children
/// of the agent have their arguments read, and only up to `MAX_INSPECT_CHILDREN`, so a busy
/// process tree does not make every scan expensive.
fn subprocess_rows(app: &App, table: &ProcTable, rec: &PaneRec) -> (Vec<TreeProcess>, bool) {
    let (walk, truncated) = table.subtree_with_depth(rec.info.pane_pid);
    let agent = rec.agent.as_ref();
    let mut inspected = 0;
    let mut rows = Vec::new();
    for (p, depth) in walk.into_iter().skip(1) {
        // The session's own agent is not a subprocess of itself, even when a shell wraps it.
        if agent.is_some_and(|a| a.process.0 == p.pid) {
            continue;
        }
        let direct = agent.is_some_and(|a| p.ppid == a.process.0);
        let (kind, label) =
            classify_process(app, p, rec.info.pane_pid, agent, direct, &mut inspected);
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
    agent: Option<&AgentRec>,
    direct_child: bool,
    inspected: &mut usize,
) -> (&'static str, Option<String>) {
    if let Some(plugin) = app.plugins.iter().find(|plugin| plugin.matches(p)) {
        let main = agent.map_or(p.ppid == root, |a| a.process.0 == p.pid);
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
    if let Some(task) = agent
        .located
        .tasks
        .iter()
        .find(|task| agent.plugin.runs_task(task, &args))
    {
        let label = (!task.description.trim().is_empty()).then(|| task.description.clone());
        return ("task", label);
    }
    ("tool", None)
}

/// Whether a direct child's arguments are a pi subagent runner, including the async runner the
/// pi-subagents extension starts.
fn is_subagent_runner(args: &[String]) -> bool {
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
fn tail(plugin: &dyn AgentPlugin, path: &Path, cached: Option<(u64, Tail)>) -> (u64, Tail) {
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
        Ev::Assistant { text } => Some(one_line(text)),
        Ev::Error { text } => Some(format!("Error: {}", one_line(text))),
        Ev::Tool { name, summary, .. } => Some(format!("{name} {summary}")),
        Ev::User { text } => Some(format!("{PROMPT_MARK}{}", one_line(text))),
        Ev::Answer { answers } => Some(format!("{PROMPT_MARK}{}", Answered::line(answers))),
        _ => None,
    });
    let thinking = latest_thinking(events);
    // What a notification says: the last reply, or why the turn failed after it.
    let reply = events.iter().rev().find_map(|ev| match ev {
        Ev::Assistant { text } => Some(text.chars().take(REPLY_MAX).collect()),
        Ev::Error { text } => Some(format!("Error: {text}").chars().take(REPLY_MAX).collect()),
        _ => None,
    });
    // The turn's end: its last event that is not thinking or a note.
    let failed = events
        .iter()
        .rev()
        .find_map(|ev| match ev {
            Ev::Error { text } => Some(Some(format!(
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
            title,
            context,
            model,
            provider,
            progress,
            looped,
        },
    )
}

/// The newest thinking in `events`, as the chat's typing bubble shows it.
fn latest_thinking(events: &[Ev]) -> Option<String> {
    events.iter().rev().find_map(|ev| match ev {
        Ev::Thinking { text } if !text.trim().is_empty() => Some(one_line(text)),
        _ => None,
    })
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
                    .located
                    .transcript
                    .as_ref()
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
            let t = a.located.transcript.as_ref()?;
            Some((t.to_string_lossy().into_owned(), reply_mark(a)))
        })
        .collect();
    if let Err(e) = store.keep_seen(&live) {
        tracing::warn!("{e:#}");
    }
    for r in panes.values_mut().filter(|r| r.info.aside.is_none()) {
        let Some(a) = r.agent.as_mut() else { continue };
        let Some(t) = a.located.transcript.as_ref() else {
            continue;
        };
        a.unread = a.state == State::Idle
            && reply_mark(a)
                .is_some_and(|m| store.seen(&t.to_string_lossy()).is_some_and(|s| s != m));
    }
}

/// What a conversation's asides are doing, for chat mode: each aside forked from `transcript`.
pub fn asides_of(panes: &HashMap<String, PaneRec>, transcript: &Path) -> Vec<serde_json::Value> {
    let mut out: Vec<(&String, &PaneRec)> = panes
        .iter()
        .filter(|(_, r)| r.info.aside.as_ref().is_some_and(|a| a.of == transcript))
        .collect();
    out.sort_by_key(|(_, r)| {
        r.info
            .session_id
            .trim_start_matches('$')
            .parse::<u64>()
            .ok()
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
    (!preview.starts_with(PROMPT_MARK)).then(|| format!("{:016x}", hash_str(preview)))
}

fn aside_unread(agent: &AgentRec, seen: &str) -> bool {
    agent.state != State::Working && reply_mark(agent).is_some_and(|m| m != seen)
}

pub fn hash_str(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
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
        &a.server.socket,
        &a.info.session_name,
        a.info.window_index,
        a.info.pane_index,
    )
        .cmp(&(
            &b.server.socket,
            &b.info.session_name,
            b.info.window_index,
            b.info.pane_index,
        ))
}

/// The configured project folder of every session with an agent that has one, in tree order, and
/// whether an agent of that session is working. Sessions with no project folder, reviewer sessions
/// and remediation sessions are left out: their rows show no git status mark. The folder is the
/// first pane's, whose follow-up choices the session's rows show (see `build_tree`).
fn session_git_folders(panes: &HashMap<String, PaneRec>) -> Vec<(String, PathBuf, bool)> {
    let mut sessions: HashMap<String, (bool, bool)> = HashMap::new();
    for rec in panes.values() {
        let key = session_key(&rec.server.name(), &rec.info.session_name);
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
        let key = session_key(&rec.server.name(), &rec.info.session_name);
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
    /// Each agent's default command line for suggesting next prompts.
    suggest_defaults: std::collections::BTreeMap<&'static str, &'static str>,
    /// The saved prompts every list includes, after the user's own.
    default_prompts: Vec<String>,
    /// Every label, sorted.
    labels: Vec<String>,
    /// What each label tells the agents started with it, for labels that have instructions.
    instructions: std::collections::BTreeMap<String, String>,
    /// The project folder each label gives sessions when applied, by label.
    label_projects: std::collections::BTreeMap<String, String>,
    settings: Settings,
    /// Agents outside tmux, to read only, oldest first.
    outside: Vec<TreeOutside>,
    /// Follow-up runs, newest first.
    followups: Vec<crate::followups::RunView>,
}

#[derive(Serialize, PartialEq)]
struct TreeServer {
    name: String,
    sessions: Vec<TreeSession>,
}

#[derive(Serialize, PartialEq)]
struct TreeSession {
    name: String,
    /// The key its labels, pins and per-device settings are kept under (`store::session_key`).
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
    /// Its project folder is a git work tree with uncommitted changes.
    git_dirty: bool,
    owned: bool,
    /// An aside nested under the conversation it was forked from (which is open), rather than
    /// shown on its own.
    aside: bool,
    labels: Vec<String>,
    /// Pinned to the top of the home page.
    pinned: bool,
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

/// One OS process below a pane, with a label when mobimux recognizes what runs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct TreeProcess {
    pid: u32,
    ppid: u32,
    /// Levels below the pane's direct children, which are depth 0.
    depth: u8,
    /// The process's own name (`comm`).
    name: String,
    /// `agent`, `subagent`, `tool`, `task` or `process`.
    kind: &'static str,
    /// A subagent's agent id, or a background task's description.
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

#[derive(Serialize, PartialEq)]
struct TreeOutside {
    key: String,
    /// What to call it: the agent's own title, else its folder.
    name: String,
    cwd: String,
    agent: TreeAgent,
}

/// What an agent outside tmux is called: its own title for the conversation, else its folder.
pub fn outside_name(a: &AgentRec) -> String {
    a.located
        .title
        .clone()
        .or_else(|| {
            a.cwd
                .as_ref()
                .and_then(|c| c.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| a.plugin.id().to_string())
}

#[derive(Serialize, PartialEq)]
pub struct TreeAgent {
    pub kind: &'static str,
    pub title: Option<String>,
    pub state: State,
    /// `transcript` or `screen`: where chat mode reads the conversation from.
    pub source: &'static str,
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
}

/// Says "stopped" for the tasks mobimux stopped that ended after: their agents record a failure.
fn stopped_here(app: &App, tasks: &mut [Task]) {
    let stopped = app.stopped_tasks.lock().unwrap_or_else(|e| e.into_inner());
    for t in tasks
        .iter_mut()
        .filter(|t| t.ended.is_some() && stopped.contains(&t.id))
    {
        t.ended = Some("stopped".to_string());
        t.latest = Some("Stopped from mobimux".to_string());
    }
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

impl TreeAgent {
    pub fn of(a: &AgentRec) -> Self {
        TreeAgent {
            kind: a.plugin.id(),
            title: a.located.title.clone(),
            state: a.state,
            source: if a.located.transcript.is_some() {
                "transcript"
            } else {
                "screen"
            },
            subagents: a.located.subagents.clone(),
            tasks: shown_tasks(&a.located.tasks),
            preview: a.preview.clone(),
            thinking: a.thinking.clone(),
            dialog: a.dialog.clone(),
            context: a.context,
            model: a.model.clone(),
            provider: a.provider.clone(),
            since: a.since,
            active_since: a.active_since,
            unread: a.unread,
            reload: a.plugin.reload_command(),
            alert: a.alert.clone(),
        }
    }
}

impl Tree {
    pub fn empty(host: &str, plugins: &[Arc<dyn AgentPlugin>], store: &Store) -> Self {
        Tree {
            t: "tree",
            host: host.to_string(),
            home: home(),
            servers: Vec::new(),
            folders: Vec::new(),
            agents: plugins.iter().map(|p| p.id()).collect(),
            suggest_defaults: plugins
                .iter()
                .map(|p| (p.id(), p.suggest_command()))
                .collect(),
            default_prompts: crate::store::default_prompts(),
            labels: store.labels(),
            instructions: store.instructions(),
            label_projects: store.label_projects(),
            settings: store.settings(),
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
    // Conversations open in a pane that is not itself an aside: their asides nest under them.
    let mains: std::collections::HashSet<&Path> = panes
        .values()
        .filter(|r| r.info.aside.is_none())
        .filter_map(|r| r.agent.as_ref()?.located.transcript.as_deref())
        .collect();
    let mut recs: Vec<(&String, &PaneRec)> = panes.iter().collect();
    recs.sort_by(|(_, a), (_, b)| tree_order(a, b));
    let mut servers: Vec<TreeServer> = Vec::new();
    for (key, rec) in recs {
        let name = rec.server.name();
        if servers.last().is_none_or(|s| s.name != name) {
            servers.push(TreeServer {
                name: name.clone(),
                sessions: Vec::new(),
            });
        }
        let sessions = &mut servers.last_mut().expect("pushed above").sessions;
        if sessions
            .last()
            .is_none_or(|s| s.name != rec.info.session_name)
        {
            let skey = session_key(&name, &rec.info.session_name);
            let git_dirty = git
                .get(&skey)
                .is_some_and(|state| state.repo && state.dirty);
            sessions.push(TreeSession {
                name: rec.info.session_name.clone(),
                id: rec.info.session_id.clone(),
                parent: None,
                parent_id: rec.info.followup.as_ref().map(|f| f.parent.clone()),
                parent_pane: rec.info.followup.as_ref().map(|f| f.parent_pane.clone()),
                reviewer: rec.info.followup.as_ref().map(|f| ReviewerTag {
                    run: f.run.clone(),
                    name: f.name.clone(),
                }),
                followups: rec.info.followups.clone(),
                git_dirty,
                owned: rec.info.owned,
                aside: rec
                    .info
                    .aside
                    .as_ref()
                    .is_some_and(|a| mains.contains(a.of.as_path())),
                labels: app.store.session_labels(&skey),
                pinned: app.store.pinned(&skey),
                key: skey,
                archived: rec.info.archived,
                created: rec.info.created,
                windows: Vec::new(),
            });
        }
        let windows = &mut sessions.last_mut().expect("pushed above").windows;
        if windows
            .last()
            .is_none_or(|w| w.index != rec.info.window_index)
        {
            windows.push(TreeWindow {
                index: rec.info.window_index,
                name: rec.info.window_name.clone(),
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
                index: rec.info.pane_index,
                cmd: rec.info.command.clone(),
                cwd: rec.info.path.clone(),
                at_prompt: rec.agent.is_none() && crate::tmux::at_shell_prompt(&rec.info),
                agent: rec.agent.as_ref().map(TreeAgent::of),
                asides: match (&rec.info.aside, rec.agent.as_ref()) {
                    (None, Some(a)) => a
                        .located
                        .transcript
                        .as_ref()
                        .map(|t| asides_of(panes, t))
                        .unwrap_or_default(),
                    _ => Vec::new(),
                },
                subprocesses: pane_subprocesses,
                subprocesses_truncated,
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
        .map(|p| p.info.path.clone())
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
        suggest_defaults: app
            .plugins
            .iter()
            .map(|p| (p.id(), p.suggest_command()))
            .collect(),
        default_prompts: crate::store::default_prompts(),
        labels: app.store.labels(),
        instructions: app.store.instructions(),
        label_projects: app.store.label_projects(),
        settings: app.store.settings(),
        outside: {
            let mut list: Vec<(&String, &AgentRec)> = outside.iter().collect();
            list.sort_by_key(|(_, a)| (a.process.1, a.process.0));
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

/// Whether a window may have had output since a read of its screen that started at `read_at`. A
/// window without output still shows the screen last read, so it needs no tmux call. Both are whole
/// seconds, so output in the same second as the read counts as after it.
fn output_since(activity: u64, read_at: u64) -> bool {
    activity >= read_at
}

/// Now, in whole seconds since the Unix epoch.
fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::{
        GIT_IDLE, GitState, GitWatch, State, Times, build_tree, is_subagent_runner,
        latest_thinking, output_since, session_git_folders,
    };
    use crate::agents::{Ev, Located};
    use crate::app::{App, Net};
    use crate::auth::Auth;
    use crate::devices::Devices;
    use crate::secure::Identity;
    use crate::store::Store;
    use crate::tmux::{FollowupInfo, PaneInfo, Server};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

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
            let rec = crate::monitor::PaneRec {
                server: server.clone(),
                info: PaneInfo {
                    session_name: session.into(),
                    session_id: if session == "api" {
                        "$1".into()
                    } else {
                        "$2".into()
                    },
                    owned: true,
                    window_index: 0,
                    window_name: "w".into(),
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
                    aside: None,
                    activity: 0,
                    followups: crate::store::SessionFollowups::default(),
                    followup,
                },
                agent: Some(crate::monitor::AgentRec {
                    plugin: app.plugins[0].clone(),
                    process: (1, 1),
                    located: Located::default(),
                    state: State::Idle,
                    dialog: None,
                    preview: None,
                    thinking: None,
                    reply: None,
                    failed: None,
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
            };
            (format!("default:{}", pane.trim_start_matches('%')), rec)
        };
        let (parent_key, mut parent) = agent("%1", "api", None);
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
        let states = rt.block_on(async { watch.update(&wanted, Instant::now()) });
        assert_eq!(states["default/api"], GitState::default());
        rt.block_on(async { tokio::time::sleep(Duration::from_millis(300)).await });
        let states = rt.block_on(async { watch.update(&wanted, Instant::now()) });
        assert_eq!(
            states["default/api"],
            GitState {
                repo: true,
                dirty: false
            }
        );
        std::fs::write(dir.join("a.txt"), "uncommitted\n").unwrap();
        // Make the folder due at once rather than waiting out the idle interval.
        watch.entries.get_mut(&dir).unwrap().checked = Instant::now() - GIT_IDLE;
        rt.block_on(async { watch.update(&wanted, Instant::now()) });
        rt.block_on(async { tokio::time::sleep(Duration::from_millis(300)).await });
        let states = rt.block_on(async { watch.update(&wanted, Instant::now()) });
        assert_eq!(
            states["default/api"],
            GitState {
                repo: true,
                dirty: true
            }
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
                thinking,
                tool,
            ])
            .as_deref(),
            Some("first line")
        );
        assert!(
            latest_thinking(&[Ev::Assistant {
                text: "done".into()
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
}
