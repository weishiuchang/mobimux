//! State shared by the monitor and every browser connection.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};

use crate::actions::Ledger;
use crate::agents::{self, AgentPlugin};
use crate::auth::Auth;
use crate::connector::{self, Connector, Session};
use crate::monitor::{AgentRec, Outside, PaneRec, Tree};
use crate::printed::Printed;
use crate::push::Push;
use crate::queue::Queues;
use crate::screen::Dialog;
use crate::store::Store;
use crate::tmux::Server;

pub struct App {
    pub uid: u32,
    pub hostname: String,
    pub plugins: Vec<Arc<dyn AgentPlugin>>,
    /// Where agents run. Every session belongs to one connector.
    pub connectors: Vec<Arc<dyn Connector>>,
    /// Ephemeral local aside subprocesses managed directly by mobimux.
    pub asides: Arc<connector::Asides>,
    /// Every session, by its connector-qualified key.
    sessions: RwLock<Arc<HashMap<String, Session>>>,
    panes: RwLock<Arc<HashMap<String, PaneRec>>>,
    /// Agents outside tmux, kept apart from the panes so no action on a pane can reach them.
    outside: RwLock<Arc<Outside>>,
    /// The latest suggested next prompts of each conversation.
    suggestions: Mutex<crate::suggest::Cache>,
    /// The latest tree, as browsers see it.
    pub tree: watch::Sender<Arc<Tree>>,
    /// Asks the monitor to refresh now rather than at its next tick.
    pub refresh: Notify,
    /// Wakes open chat views immediately when a connector-backed session emits a streaming update.
    pub chat_notify: tokio::sync::broadcast::Sender<String>,
    /// The pages agents fill for their sessions.
    pub boards: crate::boards::Boards,
    /// What became of each browser's recent prompts: none is typed twice, or after it was taken
    /// back.
    pub prompts: Mutex<Ledger>,
    /// The instruction files of the live tmux sessions, as `actions::instruction_key` names them.
    /// `None` until the first scan, which prunes files of sessions that have ended.
    pub instruction_keys: Mutex<Option<HashSet<String>>>,
    /// Prompts waiting for their agents to finish a turn.
    queues: Mutex<Queues>,
    /// The panes whose agents are being interrupted: a press meanwhile does nothing.
    pub interrupting: Mutex<HashSet<String>>,
    /// Web pages rendered to pictures on demand, one at a time.
    pub render: crate::render::Renderer,
    /// How many pages show each window's terminal, fitting it to their screens.
    /// Window key -> pane key -> pages showing that pane's terminal. Per-pane counts let a
    /// single pane be freed into another session without moving its neighbours' views.
    viewers: Mutex<HashMap<WindowKey, HashMap<String, usize>>>,
    /// Held while a window is fitted or given back, so no two of those interleave.
    fitting: tokio::sync::Mutex<()>,
    /// What agents printed on their screens for commands from a chat and kept nowhere, by pane.
    printed: Mutex<HashMap<String, Vec<Printed>>>,
    /// The dialog the user closed in each pane, by its signature, while it stays on screen.
    closed_dialogs: Mutex<HashMap<String, String>>,
    /// When the owner last prompted each pane's agent for certain, which vouches for a short spoken
    /// reply that follows. Memory only: after a restart a short reply is checked like any other.
    owner_prompts: Mutex<HashMap<String, (connector::AgentIdentity, Instant)>>,
    next_printed: AtomicU64,
    /// The background tasks mobimux stopped, by id. Their agents record them as failed (their
    /// process was ended), so mobimux says what happened. Forgotten on restart.
    pub stopped_tasks: Mutex<HashSet<String>>,
    /// Host names the server answers to, besides the loopback ones.
    pub allowed_hosts: Vec<String>,
    /// Whether requests from the public internet, through Tailscale Funnel, are answered.
    pub allow_funnel: bool,
    /// Labels and settings.
    pub store: Store,
    /// The addresses the server listens on, as `http://` and `https://` URLs; none under
    /// `--no-listen`.
    pub listen: Vec<String>,
    /// The relay phones reach mobimux through, when there is one.
    pub relay: Option<Arc<crate::relay::Relay>>,
    /// mobimux's own key, which every page's channel is sealed to.
    pub identity: crate::secure::Identity,
    pub started: Instant,
    /// Notifications on the user's phones, unless their key could not be set up.
    pub push: Option<Arc<Push>>,
    /// The tmux bell hooks mobimux has set, so they can be removed again.
    pub bell_hooks: tokio::sync::Mutex<crate::bell::Hooks>,
    /// Stuck/loop detection state, shared with the monitor that runs it.
    pub stuck: Mutex<crate::stuck::Detector>,
    /// Sequence numbers for corrective prompts mobimux sends itself.
    pub auto_fix_seq: AtomicU64,
    /// Sequence numbers for the first prompts mobimux pastes into sessions it starts.
    pub initial_prompt_seq: AtomicU64,
    /// Follow-up runs and the per-session trigger state.
    pub followups: Mutex<crate::followups::Engine>,
    /// Transcript paths being resumed, with the expected session or pane key and start time.
    pub resuming: Mutex<HashMap<PathBuf, (String, Instant)>>,
    /// Serializes blocking past-session directory scans app-wide so reconnects cannot stack scans.
    pub past_scan: Arc<tokio::sync::Semaphore>,
    /// Debounced snapshots used for host/tmux recovery.
    pub recovery: Mutex<crate::recovery::Journal>,
    /// Persistent usage-limit waits.
    pub usage_limits: Mutex<crate::usage::Limits>,
    /// Idle re-prompt trigger state; configuration itself lives in the store and tmux.
    pub idle: Mutex<crate::idle::Engine>,
    /// A fresh exact-once sequence for every idle re-prompt, independent of circuit resets.
    pub idle_seq: AtomicU64,
    /// Pane keys whose terminal views should clear their local scrollback now.
    pub terminal_clears: tokio::sync::broadcast::Sender<String>,
    /// Sequence numbers for prompts sent by the local voice concierge.
    pub voice_seq: AtomicU64,
    /// Optional loopback client to a local voice concierge daemon (`--voice-url`).
    voice: OnceLock<Arc<crate::voice::VoiceClient>>,
    /// The owner's enrolled speaker samples, kept apart from browser-visible state.
    pub voiceprints: Arc<crate::voiceprint::VoiceprintStore>,
    /// What Jarvis heard and did lately, when the user keeps that.
    pub jarvis_history: crate::jarvishistory::JarvisHistory,
    /// Passkeys and logins.
    pub auth: Arc<Auth>,
    /// The MCP gateway: the agents' way to the owner's accounts elsewhere.
    pub gateway: Arc<crate::gateway::Gateway>,
    /// Connections open now, and the last few that ended.
    pub devices: crate::devices::Devices,
}

/// How phones reach mobimux, and the key their channels are sealed to.
pub struct Net {
    pub allowed_hosts: Vec<String>,
    pub allow_funnel: bool,
    pub listen: Vec<String>,
    pub relay: Option<Arc<crate::relay::Relay>>,
    pub identity: crate::secure::Identity,
}

impl App {
    pub fn new(
        net: Net,
        store: Store,
        push: Option<Push>,
        auth: Arc<Auth>,
        devices: crate::devices::Devices,
    ) -> Arc<Self> {
        Self::new_inner(net, store, push, auth, devices, agents::registry())
    }

    #[cfg(test)]
    pub(crate) fn new_with_plugins(
        net: Net,
        store: Store,
        push: Option<Push>,
        auth: Arc<Auth>,
        devices: crate::devices::Devices,
        plugins: Vec<Arc<dyn AgentPlugin>>,
    ) -> Arc<Self> {
        Self::new_inner(net, store, push, auth, devices, plugins)
    }

    fn new_inner(
        net: Net,
        store: Store,
        push: Option<Push>,
        auth: Arc<Auth>,
        devices: crate::devices::Devices,
        plugins: Vec<Arc<dyn AgentPlugin>>,
    ) -> Arc<Self> {
        let Net {
            allowed_hosts,
            allow_funnel,
            listen,
            relay,
            identity,
        } = net;
        let uid = rustix::process::getuid().as_raw();
        let hostname = hostname().unwrap_or_else(|| "localhost".into());
        let asides = Arc::new(connector::Asides::new(
            store.path().with_file_name("aside-scratch"),
        ));
        let connectors = connector::registry(asides.clone());
        let (tree, _) = watch::channel(Arc::new(Tree::empty(
            &hostname,
            &plugins,
            &connectors,
            &store,
        )));
        let bell_hooks = crate::bell::Hooks::open(&store);
        let followups =
            crate::followups::Engine::open(&store.path().with_file_name("followups.json"));
        let snapshots_file = store.path().with_file_name("snapshots.json");
        let usage_file = store.path().with_file_name("usage-limits.json");
        let (terminal_clears, _) = tokio::sync::broadcast::channel(64);
        let (chat_notify, _) = tokio::sync::broadcast::channel(128);
        let boards = crate::boards::Boards::open(
            &store.path().with_file_name("boards.json"),
            chat_notify.clone(),
        );
        let push = push.map(Arc::new);
        let jarvis_history = crate::jarvishistory::JarvisHistory::open(
            store.path().parent().unwrap_or(std::path::Path::new(".")),
        );
        let voiceprints = Arc::new(crate::voiceprint::VoiceprintStore::open(
            store.path().with_file_name("voiceprints.json"),
        ));
        let gateway = crate::gateway::Gateway::open(
            store.path().parent().unwrap_or(Path::new(".")),
            plugins.clone(),
            push.clone(),
        );
        Arc::new(App {
            uid,
            hostname,
            plugins,
            connectors,
            asides,
            sessions: RwLock::default(),
            panes: RwLock::default(),
            outside: RwLock::default(),
            suggestions: Mutex::default(),
            tree,
            refresh: Notify::new(),
            chat_notify,
            boards,
            prompts: Mutex::default(),
            instruction_keys: Mutex::new(None),
            // Saved beside the state file, so queued prompts outlive a restart.
            queues: Mutex::new(Queues::open(&store.path().with_file_name("queues.json"))),
            interrupting: Mutex::default(),
            render: crate::render::Renderer::default(),
            viewers: Mutex::default(),
            fitting: tokio::sync::Mutex::default(),
            printed: Mutex::default(),
            closed_dialogs: Mutex::default(),
            owner_prompts: Mutex::default(),
            next_printed: AtomicU64::new(1),
            stopped_tasks: Mutex::default(),
            allowed_hosts,
            allow_funnel,
            store,
            listen,
            relay,
            identity,
            started: Instant::now(),
            push,
            bell_hooks: tokio::sync::Mutex::new(bell_hooks),
            stuck: Mutex::default(),
            auto_fix_seq: AtomicU64::new(1),
            initial_prompt_seq: AtomicU64::new(1),
            followups: Mutex::new(followups),
            resuming: Mutex::new(HashMap::new()),
            past_scan: Arc::new(tokio::sync::Semaphore::new(1)),
            recovery: Mutex::new(crate::recovery::Journal::open(&snapshots_file)),
            usage_limits: Mutex::new(crate::usage::Limits::open(&usage_file)),
            idle: Mutex::default(),
            idle_seq: AtomicU64::new(1),
            voice_seq: AtomicU64::new(1),
            voice: OnceLock::new(),
            voiceprints,
            jarvis_history,
            terminal_clears,
            auth,
            gateway,
            devices,
        })
    }

    pub fn connector(&self, id: &str) -> Option<Arc<dyn Connector>> {
        self.connectors.iter().find(|c| c.id() == id).cloned()
    }

    pub fn sessions(&self) -> Arc<HashMap<String, Session>> {
        self.sessions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn session(&self, key: &str) -> Option<Session> {
        self.sessions().get(key).cloned()
    }

    pub fn conversation_id(&self, key: &str) -> Option<String> {
        self.sessions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)?
            .agent
            .as_ref()?
            .conversation
            .id()
    }

    pub fn panes(&self) -> Arc<HashMap<String, PaneRec>> {
        self.panes.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn pane(&self, key: &str) -> Option<PaneRec> {
        self.panes().get(key).cloned()
    }

    /// Every agent outside tmux, to read only.
    pub fn outside_all(&self) -> Arc<Outside> {
        self.outside
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces every connector's sessions, deriving the tmux views from them.
    #[cfg(test)]
    pub fn set_sessions(&self, sessions: HashMap<String, Session>) {
        let panes: HashMap<String, PaneRec> = sessions
            .iter()
            .filter(|(_, s)| matches!(s.location, crate::connector::Location::Tmux(_)))
            .map(|(key, s)| (key.clone(), s.clone()))
            .collect();
        let outside: Outside = sessions
            .iter()
            .filter(|(_, s)| matches!(s.location, crate::connector::Location::Process))
            .filter_map(|(key, s)| Some((key.clone(), s.agent.clone()?)))
            .collect();
        self.set_scan(sessions, panes, outside);
    }

    /// Replaces every connector's sessions with the tmux views the monitor already built, so
    /// no session is cloned again just to store it.
    pub fn set_scan(
        &self,
        sessions: HashMap<String, Session>,
        panes: HashMap<String, PaneRec>,
        outside: Outside,
    ) {
        *self.sessions.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(sessions);
        *self.panes.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(panes);
        *self.outside.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(outside);
    }

    pub fn set_voice(&self, client: Arc<crate::voice::VoiceClient>) {
        let _ = self.voice.set(client);
    }

    pub fn voice(&self) -> Option<Arc<crate::voice::VoiceClient>> {
        self.voice.get().cloned()
    }

    /// Publishes one newly created or updated connector session immediately without waiting for
    /// the next monitor scan.
    pub fn upsert_session(&self, session: Session) {
        let mut guard = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        Arc::make_mut(&mut guard).insert(session.key.clone(), session);
    }

    /// Removes one ended connector session immediately from the live session map.
    pub fn remove_session(&self, key: &str) {
        let mut guard = self.sessions.write().unwrap_or_else(|e| e.into_inner());
        Arc::make_mut(&mut guard).remove(key);
    }

    /// A read-only session for an agent process outside tmux.
    pub fn outside_session(&self, key: &str, agent: &AgentRec) -> Session {
        let connector = self
            .connector("tmux")
            .expect("the tmux connector is registered");
        let info = crate::connector::SessionInfo {
            id: key.to_string(),
            name: crate::monitor::outside_name(agent),
            created: 0,
            owned: false,
            archived: false,
            cwd: agent.cwd.clone(),
            caps: crate::connector::Capabilities::read_only(),
            labels_key: key.to_string(),
            followups: Default::default(),
            idle: Default::default(),
            followup: None,
            aside: None,
        };
        Session {
            key: key.to_string(),
            connector,
            info,
            location: crate::connector::Location::Process,
            agent: Some(agent.clone()),
        }
    }

    pub fn suggestions(&self) -> MutexGuard<'_, crate::suggest::Cache> {
        self.suggestions.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn queues(&self) -> MutexGuard<'_, Queues> {
        self.queues.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn plugin(&self, id: &str) -> Option<Arc<dyn AgentPlugin>> {
        self.plugins.iter().find(|p| p.id() == id).cloned()
    }

    /// Environment variables registered agent plugins need on tmux panes mobimux creates.
    pub fn pane_env(&self) -> Vec<(&'static str, &'static str)> {
        self.plugins
            .iter()
            .flat_map(|plugin| plugin.pane_env().iter().copied())
            .collect()
    }

    fn printed_mut(&self) -> MutexGuard<'_, HashMap<String, Vec<Printed>>> {
        self.printed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the agent in pane `key` printed for commands and kept nowhere, in `conversation`,
    /// oldest first.
    pub fn printed(&self, key: &str, conversation: &Path) -> Vec<Printed> {
        self.printed_mut()
            .get(key)
            .map(|kept| {
                kept.iter()
                    .filter(|p| p.conversation == conversation)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Keeps what the agent in pane `key` printed for `command`, after the first `after` events
    /// of `conversation`.
    pub fn add_printed(
        &self,
        key: &str,
        conversation: PathBuf,
        command: String,
        lines: Vec<String>,
        screen: bool,
        after: usize,
    ) {
        let id = self.next_printed.fetch_add(1, Ordering::Relaxed);
        let mut printed = self.printed_mut();
        let kept = printed.entry(key.to_string()).or_default();
        kept.push(Printed {
            id,
            conversation,
            command,
            lines,
            screen,
            after,
        });
        let over = kept.len().saturating_sub(crate::printed::KEPT);
        kept.drain(..over);
    }

    fn owner_prompts_mut(
        &self,
    ) -> MutexGuard<'_, HashMap<String, (connector::AgentIdentity, Instant)>> {
        self.owner_prompts.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn note_owner_prompt(&self, key: &str, agent: connector::AgentIdentity, at: Instant) {
        self.owner_prompts_mut()
            .insert(key.to_string(), (agent, at));
    }

    pub fn forget_owner_prompt(&self, key: &str) {
        self.owner_prompts_mut().remove(key);
    }

    /// How long ago the owner last prompted the agent that is in this pane now.
    pub fn owner_prompt_age(&self, key: &str) -> Option<Duration> {
        let agent = self.session(key)?.agent?.identity;
        self.owner_prompts_mut()
            .get(key)
            .filter(|(prompted, _)| *prompted == agent)
            .map(|(_, at)| at.elapsed())
    }

    /// Forgets what was printed, the dialogs closed, and the owner's prompts, in panes that are
    /// gone.
    pub fn forget_gone(&self, panes: &HashMap<String, PaneRec>) {
        self.printed_mut().retain(|key, _| panes.contains_key(key));
        self.closed_dialogs_mut()
            .retain(|key, _| panes.contains_key(key));
        self.owner_prompts_mut()
            .retain(|key, _| panes.contains_key(key));
    }

    fn closed_dialogs_mut(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.closed_dialogs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps the dialog `sig` in pane `key` from showing again while it stays on screen.
    pub fn close_dialog(&self, key: &str, sig: &str) {
        self.closed_dialogs_mut()
            .insert(key.to_string(), sig.to_string());
    }

    /// Takes back `close_dialog`.
    pub fn reopen_dialog(&self, key: &str) {
        self.closed_dialogs_mut().remove(key);
    }

    /// The dialog on the screen of pane `key`, unless the user closed it. Once another or none is
    /// there, the closed one is forgotten: asked again, it shows again.
    pub fn open_dialog(&self, key: &str, dialog: Option<Dialog>) -> Option<Dialog> {
        let mut closed = self.closed_dialogs_mut();
        let Some(sig) = closed.get(key) else {
            return dialog;
        };
        if dialog.as_ref().is_some_and(|d| d.sig == *sig) {
            return None;
        }
        closed.remove(key);
        dialog
    }

    fn viewers(&self) -> MutexGuard<'_, HashMap<WindowKey, HashMap<String, usize>>> {
        self.viewers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Notes that a page shows the terminal of `rec`, which the page fits to its screen
    /// (`fit`). When the last page showing its window lets go of its `Viewing`, the window goes
    /// back to tmux as mobimux found it.
    pub fn viewing(self: &Arc<Self>, rec: &PaneRec) -> Viewing {
        let key = window_key(rec);
        *self
            .viewers()
            .entry(key.clone())
            .or_default()
            .entry(rec.key.clone())
            .or_default() += 1;
        Viewing {
            app: self.clone(),
            key,
            pane_key: rec.key.clone(),
            pane: rec.tmux_pane().pane.pane_id.clone(),
        }
    }
}

/// A window, by its tmux server, session id and index.
type WindowKey = (Server, String, u32);

fn window_key_at(rec: &PaneRec, session: &str, index: u32) -> WindowKey {
    (rec.tmux_pane().server.clone(), session.into(), index)
}

fn window_key(rec: &PaneRec) -> WindowKey {
    window_key_at(rec, &rec.info.id, rec.tmux_pane().pane.window_index)
}

impl App {
    /// Keeps terminal viewers attached through a window's move to another session on the same
    /// tmux server, so the next refresh does not give the window back while it is still watched.
    pub fn move_window_viewers(&self, source: &PaneRec, target: &PaneRec, index: u32) {
        let from = window_key(source);
        let to = window_key_at(target, &target.info.id, index);
        let mut viewers = self.viewers();
        if let Some(panes) = viewers.remove(&from) {
            let dest = viewers.entry(to).or_default();
            for (pane, count) in panes {
                *dest.entry(pane).or_default() += count;
            }
        }
    }

    /// Keeps the pages showing one freed pane attached when it becomes a window of its own in
    /// another session. Other panes of the old window keep their own counts.
    pub fn move_pane_viewers(&self, source: &PaneRec, session: &str, index: u32) {
        let from = window_key(source);
        let to = window_key_at(source, session, index);
        let mut viewers = self.viewers();
        let Some(panes) = viewers.get_mut(&from) else {
            return;
        };
        let Some(count) = panes.remove(&source.key) else {
            return;
        };
        if panes.is_empty() {
            viewers.remove(&from);
        }
        *viewers
            .entry(to)
            .or_default()
            .entry(source.key.clone())
            .or_default() += count;
    }

    #[cfg(test)]
    pub fn viewing_count(&self, rec: &PaneRec) -> usize {
        self.viewers()
            .get(&window_key(rec))
            .map(|panes| panes.values().sum())
            .unwrap_or(0)
    }

    /// Fits the window of `rec` to a page's screen of `cols` by `rows`.
    pub async fn fit(&self, rec: &PaneRec, cols: u32, rows: u32) -> anyhow::Result<()> {
        let _fitting = self.fitting.lock().await;
        rec.tmux_pane()
            .server
            .fit_window(&rec.tmux_pane().pane.pane_id, cols, rows)
            .await
    }

    /// Gives the window of `rec` back to tmux unless a page shows it.
    async fn release(&self, server: &Server, key: &WindowKey, pane: &str) {
        let _fitting = self.fitting.lock().await;
        if self.viewers().contains_key(key) {
            return;
        }
        if let Err(e) = server.release_window(pane).await {
            tracing::debug!(%pane, "could not give the window back to tmux: {e:#}");
        }
    }

    /// Gives back the windows mobimux fitted that no page shows: those whose page went while
    /// mobimux was not running to give them back (a restart), or failed to.
    pub fn release_unviewed(self: &Arc<Self>, panes: &HashMap<String, PaneRec>) {
        let mut seen = HashSet::new();
        for rec in panes.values().filter(|r| r.tmux_pane().pane.fitted) {
            let key = window_key(rec);
            if self.viewers().contains_key(&key) || !seen.insert(key.clone()) {
                continue;
            }
            let (app, pane) = (self.clone(), rec.tmux_pane().pane.pane_id.clone());
            tokio::spawn(async move { app.release(&key.0, &key, &pane).await });
        }
    }
}

/// A page showing a window's terminal; see `App::viewing`.
pub struct Viewing {
    app: Arc<App>,
    key: WindowKey,
    /// The stable pane key, so a pane that moved while its page was open is found in its new
    /// window when the page lets go.
    pane_key: String,
    pane: String,
}

impl Drop for Viewing {
    fn drop(&mut self) {
        let mut viewers = self.app.viewers();
        // Normally the pane is still under the key this view registered. If a move changed it,
        // find the pane in its new window before decrementing.
        if !viewers
            .get(&self.key)
            .is_some_and(|panes| panes.contains_key(&self.pane_key))
        {
            let found = viewers
                .iter()
                .find(|(_, panes)| panes.contains_key(&self.pane_key))
                .map(|(key, _)| key.clone());
            let Some(found) = found else {
                return;
            };
            self.key = found;
        }
        let release;
        {
            let Some(panes) = viewers.get_mut(&self.key) else {
                return;
            };
            match panes.get_mut(&self.pane_key) {
                Some(n) if *n > 1 => {
                    *n -= 1;
                    return;
                }
                Some(_) => {
                    panes.remove(&self.pane_key);
                }
                None => return,
            }
            release = panes.is_empty();
        }
        if release {
            viewers.remove(&self.key);
        }
        drop(viewers);
        if !release {
            return;
        }
        // Dropped as the page's view ends, often by its task being aborted: release from a task
        // of its own, unless another page has come to show the window meanwhile.
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (app, key, pane) = (self.app.clone(), self.key.clone(), self.pane.clone());
        rt.spawn(async move { app.release(&key.0, &key, &pane).await });
    }
}

/// The machine's name.
fn hostname() -> Option<String> {
    let name = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .trim()
        .to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(dir: &Path) -> Arc<App> {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        App::new(
            Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(Auth::open(dir)),
            crate::devices::Devices::open(dir),
        )
    }

    #[test]
    fn printouts_show_only_with_their_conversation() {
        let dir = std::env::temp_dir().join(format!("mobimux-app-{}", std::process::id()));
        let app = test_app(&dir);
        let (old, new) = (Path::new("/p/old.jsonl"), Path::new("/p/new.jsonl"));
        app.add_printed(
            "s:1",
            old.into(),
            "/session".into(),
            vec!["id".into()],
            false,
            4,
        );
        assert_eq!(app.printed("s:1", old).len(), 1);
        // Once the pane has another conversation open, the card stays with the old one.
        assert!(app.printed("s:1", new).is_empty());
        assert!(app.printed("s:2", old).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_closed_dialog_stays_away_until_it_leaves_the_screen() {
        let dir = std::env::temp_dir().join(format!("mobimux-closed-{}", std::process::id()));
        let app = test_app(&dir);
        let ask = |sig: &str| {
            Some(Dialog {
                sig: sig.into(),
                ..Dialog::default()
            })
        };
        app.close_dialog("a", "q1");
        // Still on screen, scan after scan; other panes are not touched.
        assert_eq!(app.open_dialog("a", ask("q1")), None);
        assert_eq!(app.open_dialog("a", ask("q1")), None);
        assert_eq!(app.open_dialog("b", ask("q1")), ask("q1"));
        // Another question shows, and so does the closed one when it is asked again.
        assert_eq!(app.open_dialog("a", ask("q2")), ask("q2"));
        assert_eq!(app.open_dialog("a", ask("q1")), ask("q1"));
        app.close_dialog("a", "q1");
        assert_eq!(app.open_dialog("a", None), None);
        assert_eq!(app.open_dialog("a", ask("q1")), ask("q1"));
        // Its Esc could not be sent, or its pane is gone.
        app.close_dialog("a", "q1");
        app.reopen_dialog("a");
        assert_eq!(app.open_dialog("a", ask("q1")), ask("q1"));
        app.close_dialog("a", "q1");
        app.forget_gone(&HashMap::new());
        assert_eq!(app.open_dialog("a", ask("q1")), ask("q1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
