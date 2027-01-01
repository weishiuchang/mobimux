//! Connectors: where an agent runs, and how mobimux reaches it.
//!
//! A connector discovers sessions, reports what can be done with each one, and performs those
//! actions. Agent plugins (`crate::agents`) are the other axis: they know one harness's records
//! and screen. A local tmux session has both; a hosted session may have only a connector until
//! its harness's event format is known.
//!
//! The contract is shaped for hosted agent platforms such as OpenAI's Agents API and Claude
//! Managed Agents: durable sessions, a stream of events, a way to send input, steer or interrupt
//! a turn, and a way to start or attach to a session. Their differences belong behind this trait,
//! not in the page or the monitor.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::agents::{AgentPlugin, Located};
use crate::screen::{Dialog, DialogInput};
use crate::store::SessionFollowups;

pub mod aside;
pub mod tmux;

pub use aside::Asides;
pub use tmux::Tmux;

/// A future a connector returns.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A session's key is unique across every connector: `<connector>:<connector-local id>`.
pub type SessionKey = String;

/// What a session can do. A connector has defaults; a session may narrow them (an agent outside
/// tmux is read only). The page uses these rather than knowing which connector it talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Can start a new session from mobimux.
    pub start: bool,
    /// Can send a prompt.
    pub prompt: bool,
    /// Can send a prompt while the agent is working, to steer it; without this mobimux queues.
    pub steer: bool,
    /// Can answer a question or permission prompt.
    pub answer: bool,
    /// Can interrupt the current turn.
    pub interrupt: bool,
    /// Can end the session.
    pub close: bool,
    /// Can rename the session.
    pub rename: bool,
    /// Can be archived.
    pub archive: bool,
    /// Can carry mobimux labels.
    pub labels: bool,
    /// Has a terminal the page can show and type into.
    pub terminal: bool,
    /// Has a screen the page can read.
    pub screen: bool,
    /// Can read files from the session's working folder.
    pub files: bool,
    /// Can start an aside from one of its replies.
    pub asides: bool,
    /// Reports background tasks mobimux can list and stop.
    pub tasks: bool,
    /// Can change the model of a running session.
    pub model: bool,
    /// Can run mobimux's follow-up reviewers and actions.
    pub followups: bool,
    /// Can notify about replies and questions.
    pub notify: bool,
}

impl Capabilities {
    /// Everything a normal tmux agent can do.
    pub const fn tmux() -> Self {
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
            terminal: true,
            screen: true,
            files: true,
            asides: true,
            tasks: true,
            model: true,
            followups: true,
            notify: true,
        }
    }

    /// Read only: no action reaches the session.
    pub const fn read_only() -> Self {
        Capabilities {
            start: false,
            prompt: false,
            steer: false,
            answer: false,
            interrupt: false,
            close: false,
            rename: false,
            archive: false,
            labels: false,
            terminal: false,
            screen: false,
            files: true,
            asides: false,
            tasks: false,
            model: false,
            followups: false,
            notify: false,
        }
    }

    /// An ephemeral local aside subprocess: chat, streaming, steering, interrupt, model change,
    /// local file viewing, and ending—without tmux terminal, labels, or persistence.
    pub const fn aside() -> Self {
        Capabilities {
            start: false,
            prompt: true,
            steer: true,
            answer: false,
            interrupt: true,
            close: true,
            rename: false,
            archive: false,
            labels: false,
            terminal: false,
            screen: false,
            files: true,
            asides: false,
            tasks: false,
            model: true,
            followups: false,
            notify: true,
        }
    }
}

/// Who an agent is, for the life of its session. A local process is identified by pid and start
/// time, so a reused pid is a different agent; a hosted agent is identified by its connector's
/// own session and agent ids.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentIdentity {
    Process {
        pid: u32,
        start: u64,
    },
    Remote {
        connector: String,
        session: String,
        id: String,
    },
}

impl AgentIdentity {
    pub fn process(&self) -> Option<(u32, u64)> {
        match self {
            AgentIdentity::Process { pid, start } => Some((*pid, *start)),
            AgentIdentity::Remote { .. } => None,
        }
    }
}

/// Where a conversation is read from. Local agents write a transcript file; hosted agents are
/// read through their connector's event API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConversationRef {
    /// No conversation yet.
    None,
    File(PathBuf),
    /// Read through the connector. Constructed by hosted connectors.
    #[allow(dead_code)]
    Connector {
        session: String,
        subagent: Option<String>,
    },
}

impl ConversationRef {
    pub fn path(&self) -> Option<&Path> {
        match self {
            ConversationRef::File(path) => Some(path),
            ConversationRef::None | ConversationRef::Connector { .. } => None,
        }
    }

    pub fn id(&self) -> Option<String> {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut h = DefaultHasher::new();
        let prefix = match self {
            ConversationRef::None => return None,
            ConversationRef::File(path) => {
                path.hash(&mut h);
                "f"
            }
            ConversationRef::Connector { session, subagent } => {
                session.hash(&mut h);
                subagent.hash(&mut h);
                "c"
            }
        };
        Some(format!("{prefix}:{:016x}", h.finish()))
    }
}

/// A helper agent an agent started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Subagent {
    pub id: String,
    pub kind: String,
    pub description: String,
    pub done: bool,
    /// The tool call that started it, so chat can show it in place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip)]
    pub conversation: ConversationRef,
}

/// Work an agent left running in the background, a shell command or a watch on one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Task {
    pub id: String,
    /// `shell` or `monitor`.
    pub kind: &'static str,
    pub description: String,
    /// The tool call that started it, so chat can show it in place.
    pub tool_use_id: String,
    /// When it started, in seconds since the epoch.
    pub started: u64,
    /// How it ended; None while it runs.
    pub ended: Option<String>,
    /// What it said last.
    pub latest: Option<String>,
    /// How many events it reported.
    pub events: u32,
    /// What it runs, which finds its process.
    #[serde(skip)]
    pub command: String,
}

/// What the agent itself reports about whether it is busy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reported {
    Working,
    Idle,
    Asking,
}

/// A compact fingerprint of the latest user turn; the prompt text itself is not retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPrompt {
    pub at: Option<i64>,
    pub digest: u64,
}

/// What an agent shows in place of its input box.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Panel {
    /// Its text.
    pub lines: Vec<String>,
    /// The same lines with their colours (SGR sequences), when they are meant for a light
    /// background.
    pub light: Option<Vec<String>>,
}

/// What a session's agent looks like now.
#[derive(Clone)]
pub struct Agent {
    /// The local harness plugin, when the agent runs a harness mobimux knows. Hosted sessions
    /// have none until their event format is mapped.
    pub plugin: Option<Arc<dyn AgentPlugin>>,
    /// The harness's own id, for the icon and labels.
    pub harness: String,
    /// The running process can rename its own session through its plugin.
    pub can_rename: bool,
    /// Who this agent is, for queues and for telling it from a replacement.
    pub identity: AgentIdentity,
    /// Where its conversation is read from.
    pub conversation: ConversationRef,
    pub title: Option<String>,
    pub subagents: Vec<Subagent>,
    pub tasks: Vec<Task>,
    pub state: State,
    pub dialog: Option<Dialog>,
    /// One line on what the agent did last, from its conversation.
    pub preview: Option<String>,
    /// The newest thinking excerpt, for the chat's typing bubble.
    pub thinking: Option<String>,
    /// The agent's latest reply in full.
    pub reply: Option<String>,
    /// Why the agent's last turn failed.
    pub failed: Option<String>,
    /// A temporary usage limit the plugin has verified on its screen or latest structured error.
    pub usage_limit: Option<crate::agents::UsageLimit>,
    /// Tool calls since the latest user prompt, for idle re-prompting's circuit breaker.
    pub turn_tools: usize,
    /// The latest user turn's time/hash, for distinguishing terminal input from automatic turns.
    pub user_prompt: Option<UserPrompt>,
    /// What the agent shows below its input box, from its screen.
    pub footer: Vec<String>,
    /// What the agent shows in place of its input box.
    pub panel: Option<Panel>,
    /// The agent's working folder.
    pub cwd: Option<PathBuf>,
    /// How full the model's context is, in percent.
    pub context: Option<u8>,
    pub model: Option<String>,
    pub provider: Option<String>,
    /// When the agent entered its state, and when what it last did changed.
    pub since: u64,
    pub active_since: u64,
    /// The agent is idle with a reply the user has not seen.
    pub unread: bool,
    /// A fingerprint of the conversation's progress, for stuck detection.
    pub progress: u64,
    /// The repeated tool cycle at the end of the conversation, when there is one.
    pub looped: Option<crate::stuck::LoopInfo>,
    /// Set when the agent looks stuck or looping.
    pub alert: Option<crate::stuck::Alert>,
}

impl Agent {
    /// A local agent from its plugin's locate result, with the fields a scan fills in later.
    #[cfg(test)]
    pub(crate) fn local(
        plugin: Arc<dyn AgentPlugin>,
        process: (u32, u64),
        located: Located,
        state: State,
    ) -> Self {
        let conversation = match &located.transcript {
            Some(path) => ConversationRef::File(path.clone()),
            None => ConversationRef::None,
        };
        Agent {
            harness: plugin.id().to_string(),
            plugin: Some(plugin),
            can_rename: false,
            identity: AgentIdentity::Process {
                pid: process.0,
                start: process.1,
            },
            conversation,
            title: located.title,
            subagents: located.subagents,
            tasks: located.tasks,
            state,
            dialog: None,
            preview: None,
            thinking: None,
            reply: None,
            failed: None,
            usage_limit: None,
            turn_tools: 0,
            user_prompt: None,
            footer: Vec::new(),
            panel: None,
            cwd: None,
            context: None,
            model: None,
            provider: None,
            since: 0,
            active_since: 0,
            unread: false,
            progress: 0,
            looped: None,
            alert: None,
        }
    }

    pub fn process(&self) -> Option<(u32, u64)> {
        self.identity.process()
    }

    pub fn transcript(&self) -> Option<&Path> {
        self.conversation.path()
    }
}

impl From<Located> for ConversationRef {
    fn from(located: Located) -> Self {
        match located.transcript {
            Some(path) => ConversationRef::File(path),
            None => ConversationRef::None,
        }
    }
}

/// The common description of a session, whatever runs it.
#[derive(Clone, Debug)]
pub struct SessionInfo {
    /// The connector's own id for the session.
    pub id: String,
    pub name: String,
    /// Whole seconds since the epoch; 0 when the connector does not know.
    pub created: u64,
    /// mobimux started it.
    pub owned: bool,
    pub archived: bool,
    pub cwd: Option<PathBuf>,
    pub caps: Capabilities,
    /// The key labels, pins and per-session settings are kept under.
    pub labels_key: String,
    pub followups: SessionFollowups,
    pub idle: crate::idle::SessionConfig,
    pub followup: Option<FollowupInfo>,
    pub aside: Option<AsideInfo>,
}

/// What a follow-up agent session's connector records about its run and parent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowupInfo {
    pub run: String,
    pub reviewer: String,
    pub name: String,
    pub parent: String,
    pub parent_pane: String,
    /// The project folder this reviewer or remediation session was started in.
    #[serde(default)]
    pub cwd: String,
}

/// What an aside session's connector records about the conversation it was forked from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsideInfo {
    /// The conversation it was forked from.
    pub of: ConversationRef,
    /// The index, among that conversation's events, of the reply it is about.
    pub at: usize,
    pub question: String,
    /// A hash of the last reply the user saw, empty before they saw any.
    pub seen: String,
}

/// Where the session runs. Connector-specific details live here, out of the common path.
#[derive(Clone, Debug)]
pub enum Location {
    Tmux(Box<TmuxLocation>),
    /// A local agent process outside tmux, which mobimux only reads.
    Process,
    /// A local subprocess managed directly by mobimux (such as an ephemeral aside).
    Managed,
    /// A hosted session; the connector uses `SessionInfo::id` to reach it.
    #[allow(dead_code)]
    Remote,
}

#[derive(Clone, Debug)]
pub struct TmuxLocation {
    pub server: crate::tmux::Server,
    pub pane: crate::tmux::PaneInfo,
}

/// One session as the page and the actions see it.
#[derive(Clone)]
pub struct Session {
    pub key: SessionKey,
    pub connector: Arc<dyn Connector>,
    pub info: SessionInfo,
    pub location: Location,
    pub agent: Option<Agent>,
}

impl Session {
    pub fn tmux(&self) -> Option<&TmuxLocation> {
        match &self.location {
            Location::Tmux(tmux) => Some(tmux.as_ref()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn tmux_mut(&mut self) -> Option<&mut TmuxLocation> {
        match &mut self.location {
            Location::Tmux(tmux) => Some(tmux.as_mut()),
            _ => None,
        }
    }

    /// The tmux details of a session known to be in tmux.
    pub fn tmux_pane(&self) -> &TmuxLocation {
        self.tmux().expect("a tmux session")
    }

    /// The tmux details of a session known to be in tmux, to change.
    #[cfg(test)]
    pub fn tmux_pane_mut(&mut self) -> &mut TmuxLocation {
        self.tmux_mut().expect("a tmux session")
    }

    pub fn caps(&self) -> Capabilities {
        self.info.caps
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Working,
    Idle,
    /// Waiting on a question or permission prompt.
    Asking,
}

/// What a connector has to do to start a session.
#[derive(Clone, Copy, Debug)]
pub struct StartRequest<'a> {
    /// The harness or agent id the connector lists.
    pub agent: &'a str,
    pub cwd: &'a Path,
    pub name: &'a str,
    pub labels: &'a [String],
    pub prompt: &'a str,
    pub model: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AsideMode {
    /// A fresh read-only session seeded with only the selected turn.
    Turn,
    /// A fresh read-only session seeded with a small-model summary and the selected turn.
    Summary,
    /// A read-only fork of the complete conversation.
    Fork,
}

/// What a connector needs to start an aside. The server derives context from the conversation,
/// rather than trusting a browser-supplied copy of it.
pub struct AsideRequest<'a> {
    pub at: usize,
    pub mode: AsideMode,
    pub turn: &'a str,
    pub summary: Option<&'a str>,
    pub question: &'a str,
    /// Parent conversation events to seed before the aside question in Fork mode.
    pub fork_events: &'a [crate::agents::Ev],
}

/// One page of a connector-backed conversation, in the page's own event shape.
pub struct ConversationPage {
    pub events: Vec<crate::agents::Ev>,
    /// Bumps whenever earlier events change in place (e.g., streaming deltas).
    pub epoch: u64,
    /// Latest usage snapshot when the connector tracks it in memory.
    pub usage: Option<crate::agents::Usage>,
    /// The cursor for the next page, when the connector has one.
    pub next: Option<String>,
}

/// What one scan found: sessions, and the connector-specific process rows a page may show.
#[derive(Default)]
pub struct Scan {
    pub sessions: Vec<Session>,
    /// tmux subprocess rows by session key, and whether the walk was truncated.
    pub subprocesses: std::collections::HashMap<String, (Vec<TreeProcess>, bool)>,
}

/// One OS process below a session, with a label when mobimux recognizes what runs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TreeProcess {
    pub pid: u32,
    pub ppid: u32,
    pub depth: u8,
    pub name: String,
    pub kind: &'static str,
    pub label: Option<String>,
}

/// A connector's operations. Every method that changes something names the session it acts on,
/// so a connector can hold no global "current session".
pub trait Connector: Send + Sync {
    fn id(&self) -> &'static str;
    fn title(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;

    /// Finds the sessions that exist now.
    fn scan<'a>(&'a self, app: &'a Arc<crate::app::App>) -> BoxFuture<'a, Result<Scan>>;

    /// Reads a hosted conversation after `after`. Connectors whose sessions keep a local
    /// transcript return it through `ConversationRef::File` instead.
    fn read_conversation<'a>(
        &'a self,
        _session: &'a Session,
        _subagent: Option<&'a str>,
        _after: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ConversationPage>> {
        Box::pin(async { anyhow::bail!("this connector reads conversations another way") })
    }

    /// Starts a session, returning its key.
    fn start<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        request: StartRequest<'a>,
    ) -> BoxFuture<'a, Result<SessionKey>>;

    /// Delivers a prompt now. Queueing and exactly-once delivery are the caller's concern.
    fn prompt<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
        text: &'a str,
    ) -> BoxFuture<'a, Result<()>>;

    /// Answers the question the session is waiting on.
    fn answer<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
        input: DialogInput<'a>,
        signature: &'a str,
    ) -> BoxFuture<'a, Result<()>>;

    /// Interrupts the current turn.
    fn interrupt<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
    ) -> BoxFuture<'a, Result<()>>;

    /// Ends the session.
    fn close<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
    ) -> BoxFuture<'a, Result<()>>;

    fn rename<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
        name: &'a str,
    ) -> BoxFuture<'a, Result<()>>;

    fn set_archived<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
        archived: bool,
    ) -> BoxFuture<'a, Result<()>>;

    /// Gives the session exactly these labels.
    fn set_labels<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
        labels: &'a [String],
    ) -> BoxFuture<'a, Result<()>>;

    /// Starts an aside from this prepared request, returning the new session's key.
    fn aside<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
        request: AsideRequest<'a>,
    ) -> BoxFuture<'a, Result<SessionKey>>;

    /// Stops one of the agent's background tasks.
    fn stop_task<'a>(
        &'a self,
        app: &'a Arc<crate::app::App>,
        session: &'a Session,
        task: &'a str,
    ) -> BoxFuture<'a, Result<()>>;

    /// Records the latest reply mark the user has seen for a connector-owned session.
    fn mark_seen<'a>(
        &'a self,
        _app: &'a Arc<crate::app::App>,
        _session: &'a Session,
        _mark: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Terminates any mobimux-owned subprocesses and cleans temporary directories before exit.
    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Every connector compiled into mobimux.
pub fn registry(asides: Arc<Asides>) -> Vec<Arc<dyn Connector>> {
    vec![Arc::new(Tmux::new()), asides]
}

/// Starts a preview line that is the user's prompt.
pub const PROMPT_MARK: &str = "› ";

/// Now, in whole seconds since the Unix epoch.
pub fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A stable hash of a string, for previews and change detection.
pub fn hash_str(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// An outside agent's name: its title, else the folder, else the harness.
pub fn outside_name(a: &Agent) -> String {
    a.title
        .clone()
        .or_else(|| {
            a.cwd
                .as_ref()
                .and_then(|c| c.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| a.harness.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_ids_distinguish_conversations() {
        assert_eq!(ConversationRef::None.id(), None);

        let first = ConversationRef::File("/tmp/first.jsonl".into());
        let same = ConversationRef::File("/tmp/first.jsonl".into());
        let second = ConversationRef::File("/tmp/second.jsonl".into());
        assert_eq!(first.id(), same.id());
        assert_ne!(first.id(), second.id());
        assert!(first.id().is_some_and(|id| id.starts_with("f:")));

        let connector = |session: &str, subagent: Option<&str>| ConversationRef::Connector {
            session: session.into(),
            subagent: subagent.map(str::to_string),
        };
        let main = connector("session", None);
        let other_session = connector("other", None);
        let subagent = connector("session", Some("subagent"));
        assert_ne!(main.id(), other_session.id());
        assert_ne!(main.id(), subagent.id());
        assert!(main.id().is_some_and(|id| id.starts_with("c:")));
        assert!(subagent.id().is_some_and(|id| id.starts_with("c:")));
    }

    #[test]
    fn the_registry_has_the_tmux_and_aside_connectors() {
        let asides = Arc::new(Asides::new(std::env::temp_dir().join("mobimux-reg-test")));
        let connectors = registry(asides);
        let tmux = connectors
            .iter()
            .find(|c| c.id() == "tmux")
            .expect("tmux connector");
        assert_eq!(tmux.title(), "tmux");
        assert!(tmux.capabilities().terminal);
        assert!(tmux.capabilities().prompt);
        let aside = connectors
            .iter()
            .find(|c| c.id() == "aside")
            .expect("aside connector");
        assert!(aside.capabilities().prompt);
        assert!(!aside.capabilities().terminal);
        assert!(!Capabilities::read_only().prompt);
        assert!(!Capabilities::read_only().terminal);
    }
}
