//! Agent plugins: everything mobimux knows about one agent program lives in its plugin. Nothing
//! outside this module tree names an agent.

mod claude;
mod discovery;
mod events;
pub mod kit;
mod pi;

pub use events::{Answered, Diff, Ev, INTERRUPTED, Tokens, Turns, Usage, stamp, utc_millis};

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::procs::Proc;
use crate::screen::{Dialog, DialogInput, Key};

pub use crate::connector::{Reported, Subagent, Task};

/// One of an agent's own MCP servers: its name, and what it runs or reaches (a command line or a
/// web address), as the agent describes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    pub target: String,
}

/// An agent's own MCP servers, when it lists them.
pub type McpServers<'a> =
    Pin<Box<dyn Future<Output = Option<anyhow::Result<Vec<McpServer>>>> + Send + 'a>>;

/// A conversation stored on disk, found through one plugin's own files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionSummary {
    pub transcript: PathBuf,
    pub session_id: String,
    pub agent: String,
    pub cwd: PathBuf,
    pub title: Option<String>,
    pub last_prompt: Option<String>,
    /// When the transcript changed, in seconds since the Unix epoch.
    pub modified: u64,
}

/// A built-in auto-continue timer the agent itself is running, with how to cancel it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTimer {
    pub at: Option<SystemTime>,
    pub cancel_keys: Vec<Key>,
}

/// A usage limit an agent is currently showing, with how to clear its dialog before continuing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageLimit {
    pub reset_at: Option<SystemTime>,
    pub matched: String,
    pub dismiss_keys: Vec<Key>,
    pub agent_timer: Option<AgentTimer>,
}

/// Where an agent's conversation is, when the plugin can tell for certain.
#[derive(Clone, Debug, Default)]
pub struct Located {
    /// Its file, which a new conversation may not have written yet (until its first prompt).
    pub transcript: Option<PathBuf>,
    pub title: Option<String>,
    pub reported: Option<Reported>,
    pub subagents: Vec<Subagent>,
    /// Its background tasks, oldest first.
    pub tasks: Vec<Task>,
    /// Its plugin can rename its own session, and the running process said it supports it.
    pub can_rename: bool,
}

/// What a plugin sees of an agent process.
pub struct LocateCtx<'a> {
    pub proc: &'a Proc,
    pub cwd: Option<PathBuf>,
    /// How many other processes of the same agent run in the same folder.
    pub peers_in_cwd: usize,
    /// Only the agent's own records may say where its conversation is: no guessing from its
    /// folder. For agents outside tmux, which another application probably runs.
    pub records_only: bool,
}

/// Follows one transcript file line by line.
pub trait Transcript: Send {
    /// Takes one complete line of the file.
    fn feed(&mut self, line: &str);
    /// The conversation so far.
    fn events(&self) -> &[Ev];
    /// Changes whenever the conversation is rewritten rather than appended to (a branch switch).
    fn epoch(&self) -> u64;
    /// Tokens used so far.
    fn usage(&self) -> &Usage;
    /// The conversation's title, where its file names one.
    fn title(&self) -> Option<&str> {
        None
    }
}

/// Context mobimux supplies when starting an ephemeral JSONL aside subprocess.
pub struct AsideStart<'a> {
    pub mode: crate::connector::AsideMode,
    pub transcript: &'a Path,
    pub model: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub parent_pid: Option<u32>,
    /// Private temporary folder owned by mobimux for this aside's lifetime (used by plugins whose
    /// fork mode needs a session directory; deleted when the aside closes).
    pub scratch_dir: &'a Path,
}

/// CLI arguments and extra environment variables for spawning an ephemeral aside subprocess.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsideCommand {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// How an agent runs headless structured JSONL prompts (suggested prompts and aside summaries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadlessCommand {
    /// Program name followed by CLI arguments (never containing prompt text).
    pub args: Vec<String>,
    /// Extra environment variables needed from the parent process (such as login config folders).
    pub env: Vec<(String, String)>,
    /// Model to select via `encode_headless_setup` before each prompt when reusing a worker.
    pub model: Option<String>,
    /// Thinking level to apply via `encode_headless_setup` before each prompt when reusing a worker.
    pub thinking: Option<String>,
    /// Whether one spawned worker can serve unrelated prompts via `encode_reset`.
    pub reusable: bool,
}

/// Stateful JSONL wire adapter for one ephemeral aside subprocess.
pub trait AsideSession: Send {
    /// Seeds initial conversation history (used by Fork mode so earlier turns show faded before
    /// the aside question).
    fn seed(&mut self, events: Vec<Ev>);
    /// Optional JSONL commands to send on stdin immediately after spawn.
    fn init_lines(&self) -> Vec<String> {
        Vec::new()
    }
    /// Records a user prompt immediately on send, before the subprocess echoes it back.
    fn record_user_prompt(&mut self, text: &str);
    /// Encodes a prompt (or steering message when `working` is true) as stdin JSONL line(s).
    fn encode_prompt(&self, id: &str, text: &str, working: bool) -> Vec<String>;
    /// Encodes an interrupt request as stdin JSONL line(s).
    fn encode_interrupt(&self, id: &str) -> Vec<String>;
    /// Encodes a model change (`/model <model>`) as stdin JSONL line(s), if supported.
    fn encode_set_model(&mut self, id: &str, model: &str) -> Option<Vec<String>>;
    /// Encodes command(s) that clear conversation state so one warm worker process can serve
    /// unrelated headless requests cleanly. Returns `(lines, final_response_id)` or `None` when
    /// in-place session reset is not supported.
    fn encode_reset(&mut self, _id: &str) -> Option<(Vec<String>, String)> {
        None
    }
    /// Encodes ordered per-turn setup steps `(line, response_id)` (such as switching model and then
    /// thinking level) before a headless prompt on a structured worker. Each step is sent only
    /// after the previous step's response arrives, because RPC servers can run pipelined commands
    /// concurrently and answer them out of order.
    fn encode_headless_setup(
        &mut self,
        _id_prefix: &str,
        _model: Option<&str>,
        _thinking: Option<&str>,
    ) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Clears accumulated events and errors before running the next request on a reused worker.
    fn reset_turn(&mut self) {}
    /// Latest command response `(id, success, error)` observed by `feed`, when supported.
    fn last_response(&self) -> Option<(&str, bool, Option<&str>)> {
        None
    }
    /// Feeds one stdout JSONL line from the subprocess; returns any automatic stdin JSONL reply
    /// lines required so the subprocess never blocks on an unanswerable interactive prompt.
    fn feed(&mut self, line: &str) -> Vec<String>;
    /// Marks that the subprocess exited; updates state to Idle and appends an error if failed.
    fn exited(&mut self, status: Option<i32>, stderr: &str);
    fn events(&self) -> &[Ev];
    /// Bumps whenever an earlier event is updated in place (such as streaming deltas).
    fn epoch(&self) -> u64;
    fn state(&self) -> crate::connector::State;
    fn usage(&self) -> &Usage;
    fn thinking(&self) -> Option<&str>;
    fn failed(&self) -> Option<&str>;
}

pub trait AgentPlugin: Send + Sync {
    /// Short name shown in the UI, such as `claude`.
    fn id(&self) -> &'static str;
    /// Whether this process is this agent.
    fn matches(&self, p: &Proc) -> bool;
    /// The program to run when the user starts this agent.
    fn command(&self) -> &'static str;
    /// The models this harness offers, as its command line names them, for the start sheet.
    /// Empty when it has no list; `dir` is where its own listing runs.
    fn start_models<'a>(
        &'a self,
        _dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(async { Vec::new() })
    }
    /// Whether this harness accepts `model` when starting a new session, given the `offered`
    /// list from `start_models`. By default only models in `offered` are accepted; a harness
    /// whose CLI also accepts model names it cannot enumerate (such as a running session's full
    /// model id) overrides this.
    fn accepts_start_model(&self, model: &str, offered: &[String]) -> bool {
        offered.iter().any(|known| known == model)
    }
    /// The arguments that start this agent with `model` (None for the harness's own), with
    /// `instructions` (a file holding them) added to its own, when given. The first prompt is
    /// never an argument: mobimux pastes it into the new session, so a long one cannot make the
    /// agent's command line too long for the host to start.
    fn start_args(&self, model: Option<&str>, instructions: Option<&Path>) -> Vec<String>;
    /// Environment variables a tmux pane created by mobimux needs for this agent (for example,
    /// terminal capability overrides that the agent otherwise probes once on a detached start
    /// before any client attaches). Applied to every pane mobimux creates, including plain shells
    /// where the user may start this agent later.
    fn pane_env(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /// Finds the conversation of an agent process. Never guesses: no transcript unless certain.
    fn locate(&self, ctx: &LocateCtx) -> Located;
    /// Optional status-receipt file written by this agent process, so open views can watch it
    /// for immediate idle/working transitions instead of waiting for the next monitor poll.
    fn status_file(&self, _pid: u32) -> Option<PathBuf> {
        None
    }
    /// A fresh reader for this agent's transcript format.
    fn transcript(&self) -> Box<dyn Transcript>;
    /// The question or permission prompt on this screen; None when there is none, or the agent
    /// draws none. `screen` has tools for common layouts.
    fn dialog(&self, _screen: &str) -> Option<Dialog> {
        None
    }
    /// The keys that give `input` to the dialog `dialog` reads on `screen`, in order. By default
    /// an option's number, Esc for `Cancel`, and nothing for the inputs a plain dialog does not
    /// offer.
    fn dialog_keys(&self, _screen: &str, input: &DialogInput) -> Vec<Key> {
        match input {
            DialogInput::Pick(n) => vec![Key::Text(n.to_string())],
            DialogInput::Cancel => vec![Key::Named("Escape", 1)],
            _ => Vec::new(),
        }
    }
    /// The text in the agent's input box on this screen; None when the screen shows no input box.
    /// After typing a prompt, mobimux presses Enter again while the prompt is still there.
    fn input_text(&self, _screen: &str) -> Option<String> {
        None
    }
    /// What the agent shows below its input box: its mode, notices, model, tokens.
    fn footer(&self, _screen: &str) -> Vec<String> {
        Vec::new()
    }
    /// The model the agent's own screen says is in use, as `(model, provider)`, for a session
    /// whose transcript does not name one yet (a new session before its first reply).
    fn screen_model(&self, _screen: &str) -> Option<(String, Option<String>)> {
        None
    }
    /// What the agent shows on this screen in place of its input box, other than a question its
    /// `dialog` reads: a panel, a picker or a view of its own (the lines to show). None while its
    /// input box is there, and for agents that cannot tell.
    fn panel(&self, _screen: &str) -> Option<Vec<String>> {
        None
    }
    /// Whether the process with these arguments, a child of the agent's, runs `task`: the one
    /// stopping the task ends. By default none, so tasks cannot be stopped.
    fn runs_task(&self, _task: &Task, _args: &[String]) -> bool {
        false
    }
    /// Whether the agent's input box is in a vim-style insert mode on this screen. There Esc only
    /// leaves the mode, so interrupting takes a second Esc, and mobimux enters the mode again
    /// (with `i`) after.
    fn insert_mode(&self, _screen: &str) -> bool {
        false
    }
    /// Whether the agent with this process draws its screen for a light background, so the terminal
    /// view gives it one. False for dark ones and when the plugin cannot tell.
    fn light_screen(&self, _pid: u32) -> bool {
        false
    }
    /// Where the figures of the context and tokens sheet come from, for its note.
    fn usage_note(&self) -> &'static str {
        "Counted from what the agent recorded for each reply."
    }
    /// The agent's icon, an SVG document.
    fn icon(&self) -> &'static str;
    /// Renames the agent's own session to `name` after mobimux renames the tmux session. Only
    /// plugins whose harness keeps a name of its own do anything.
    fn rename_session(&self, _agent: &crate::connector::Agent, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// Lists this agent's stored conversations modified since `since`, newest first.
    fn list_sessions(&self, since: Option<SystemTime>) -> Vec<SessionSummary>;
    /// The arguments that resume the conversation in `transcript`, or None when unsupported.
    fn resume_args(&self, transcript: &Path) -> Option<Vec<String>>;
    /// Deletes a stored transcript owned by this plugin after verifying it lies inside the
    /// plugin's session directory, re-checking `still_allowed` immediately before unlinking.
    fn delete_session(
        &self,
        _transcript: &Path,
        _still_allowed: &(dyn Fn() -> bool + Sync),
    ) -> anyhow::Result<()> {
        anyhow::bail!("This agent does not support deleting transcripts")
    }
    /// Reads a usage-limit screen or structured error. Ordinary conversation text must not match.
    fn usage_limit(
        &self,
        _screen: &str,
        _last_error: Option<&str>,
        _now: SystemTime,
    ) -> Option<UsageLimit> {
        None
    }
    /// CLI arguments and environment to start an ephemeral read-only JSONL aside subprocess.
    /// None when this agent cannot run that aside mode.
    fn aside_command(&self, _start: &AsideStart<'_>) -> Option<AsideCommand> {
        None
    }
    /// A fresh stateful JSONL adapter for one ephemeral aside subprocess.
    fn aside_session(&self) -> Option<Box<dyn AsideSession>> {
        None
    }
    /// Builds the structured JSONL command for a headless prompt (suggested prompts or aside
    /// summary) targeting `model` (if known), using `aside_session()` as its wire adapter.
    fn headless_command<'a>(
        &'a self,
        _model: Option<&'a str>,
        _pid: u32,
        _dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Option<HeadlessCommand>> + Send + 'a>> {
        Box::pin(async { None })
    }
    /// The conversation's model and the agent's cheapest one, as its command line names them.
    /// `process` is the agent's, as `(pid, start time)`.
    fn suggest_models(
        &self,
        usage: &Usage,
        process: (u32, u64),
    ) -> (Option<String>, Option<String>);
    /// The command, typed as a prompt, that starts the conversation over.
    fn clear_command(&self) -> Option<&'static str>;
    /// The command, typed as a prompt, that reloads the agent program itself (its settings,
    /// extensions and skills), keeping the conversation.
    fn reload_command(&self) -> Option<&'static str>;
    /// The command that adds an MCP server named `name`, started with `command`, to the agent's
    /// own settings for every folder. None when the agent takes no MCP servers.
    fn mcp_add(&self, _name: &str, _command: &[String]) -> Option<Vec<String>> {
        None
    }
    /// The command that removes the MCP server named `name` that `mcp_add` added.
    fn mcp_remove(&self, _name: &str) -> Option<Vec<String>> {
        None
    }
    /// The `_meta` that has this agent give its model an MCP tool from the start, rather than only
    /// once it searches for one. None when it has no such mark.
    fn mcp_always_loaded(&self) -> Option<serde_json::Value> {
        None
    }
    /// The agent's own MCP servers, from its settings and its account. None when it takes none.
    fn mcp_servers(&self) -> McpServers<'_> {
        Box::pin(async { None })
    }
}

/// Every supported agent.
pub fn registry() -> Vec<Arc<dyn AgentPlugin>> {
    vec![
        Arc::new(claude::Claude::default()),
        Arc::new(pi::Pi::default()),
    ]
}
