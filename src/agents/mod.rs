//! Agent plugins: everything mobimux knows about one agent program lives in its plugin. Nothing
//! outside this module tree names an agent.

mod claude;
mod events;
pub mod kit;
mod pi;

pub use events::{Answered, Diff, Ev, INTERRUPTED, Tokens, Turns, Usage, stamp, utc_millis};

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use crate::procs::Proc;
use crate::screen::{Dialog, DialogInput, Key};

pub use crate::connector::{Reported, Subagent, Task};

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
    /// The arguments that start this agent with `model` (None for the harness's own), with
    /// `instructions` (a file holding them) added to its own, when given. The first prompt is
    /// never an argument: mobimux pastes it into the new session, so a long one cannot make the
    /// agent's command line too long for the host to start.
    fn start_args(&self, model: Option<&str>, instructions: Option<&Path>) -> Vec<String>;
    /// Finds the conversation of an agent process. Never guesses: no transcript unless certain.
    fn locate(&self, ctx: &LocateCtx) -> Located;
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
    /// The arguments that start this agent as a copy of the conversation in `transcript`, kept
    /// from changing files, so the copy cannot steer the original. The question is pasted into
    /// the new session afterwards. None when the agent cannot copy that conversation.
    fn aside_args(&self, transcript: &Path) -> Option<Vec<String>>;
    /// The default command line that suggests next prompts: given the conversation on stdin, it
    /// writes the suggestions. `{model}` and `{small_model}` stand for `suggest_models`,
    /// `{provider_args}` for `suggest_provider_args`.
    fn suggest_command(&self) -> &'static str;
    /// The conversation's model and the agent's cheapest one, as its command line names them.
    /// `process` is the agent's, as `(pid, start time)`.
    fn suggest_models(
        &self,
        usage: &Usage,
        process: (u32, u64),
    ) -> (Option<String>, Option<String>);
    /// The arguments a suggestion run needs to reach `models` beyond what its command line loads
    /// (such as the extension that adds their provider), found from `dir`, where it runs.
    fn suggest_provider_args<'a>(
        &'a self,
        _models: &'a [&'a str],
        _dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(async { Vec::new() })
    }
    /// What the suggestion command needs from the agent's environment (its login's folder).
    fn suggest_env(&self, _pid: u32) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The command, typed as a prompt, that starts the conversation over.
    fn clear_command(&self) -> Option<&'static str>;
    /// The command, typed as a prompt, that reloads the agent program itself (its settings,
    /// extensions and skills), keeping the conversation.
    fn reload_command(&self) -> Option<&'static str>;
}

/// Every supported agent.
pub fn registry() -> Vec<Arc<dyn AgentPlugin>> {
    vec![
        Arc::new(claude::Claude::default()),
        Arc::new(pi::Pi::default()),
    ]
}
