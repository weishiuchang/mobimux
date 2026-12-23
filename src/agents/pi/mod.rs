//! pi.
//!
//! pi keeps each conversation as a tree in `~/.pi/agent/sessions/<folder key>/<time>_<id>.jsonl`:
//! every entry names its parent, and the conversation shown is the branch ending at the newest
//! entry. pi records no link from a process to its file, so the transcript is found by:
//! 1. a receipt written by mobimux's companion pi extension (certain), or
//! 2. the one pi process in a folder, and the newest file there written since it started.
//!
//! Anything else is left to the screen. pi replaces its command line with its title, so its
//! arguments (such as `--session`) cannot be read from outside.

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::Value;

mod aside;
mod editor;
mod mcp;
mod models;
mod panel;
mod providers;
mod sessions;
mod transcript;
mod usage;

use super::kit::str_field;
use super::{
    AgentPlugin, AsideCommand, AsideSession, AsideStart, LocateCtx, Located, Reported,
    SessionSummary, Transcript, Usage, UsageLimit,
};
use crate::procs::{self, Proc};
use crate::screen;
use anyhow::{Context, Result};
use providers::Providers;
use transcript::PiTranscript;

#[derive(Default)]
pub struct Pi {
    providers: Providers,
    catalog: models::Catalog,
    sessions: Mutex<sessions::Sessions>,
}

impl Pi {
    const PROGRAM: &str = "pi";
}

impl AgentPlugin for Pi {
    fn mcp_add(&self, name: &str, command: &[String]) -> Option<Vec<String>> {
        Some(mcp::add(name, command))
    }

    fn mcp_remove(&self, name: &str) -> Option<Vec<String>> {
        Some(mcp::remove(name))
    }

    fn mcp_servers(&self) -> super::McpServers<'_> {
        Box::pin(async { Some(mcp::servers().await) })
    }

    fn list_sessions(&self, since: Option<SystemTime>) -> Vec<SessionSummary> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list(since)
    }

    fn resume_args(&self, transcript: &Path) -> Option<Vec<String>> {
        sessions::resume_args(transcript)
    }

    fn delete_session(
        &self,
        transcript: &Path,
        still_allowed: &(dyn Fn() -> bool + Sync),
    ) -> anyhow::Result<()> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delete(transcript, still_allowed)
    }

    fn usage_limit(
        &self,
        _screen: &str,
        last_error: Option<&str>,
        now: SystemTime,
    ) -> Option<UsageLimit> {
        usage::read(last_error, now)
    }

    fn id(&self) -> &'static str {
        "pi"
    }

    fn icon(&self) -> &'static str {
        include_str!("icon.svg")
    }

    fn headless_command<'a>(
        &'a self,
        model: Option<&'a str>,
        _pid: u32,
        dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Option<crate::agents::HeadlessCommand>> + Send + 'a>> {
        Box::pin(async move {
            let mut args = vec![
                "pi".to_string(),
                "--mode".to_string(),
                "rpc".to_string(),
                "--no-session".to_string(),
                "--no-tools".to_string(),
                "--no-extensions".to_string(),
            ];
            if let Some(m) = model
                && let Some((provider, _)) = m.split_once('/')
                && let Some(ext) = self.providers.extension(provider, dir).await
            {
                args.extend(["-e".to_string(), ext]);
            }
            args.extend([
                "--no-mcp".to_string(),
                "--no-skills".to_string(),
                "--no-prompt-templates".to_string(),
                "--no-context-files".to_string(),
                "--no-themes".to_string(),
            ]);
            Some(crate::agents::HeadlessCommand {
                args,
                env: Vec::new(),
                model: model.map(str::to_string),
                thinking: Some("off".to_string()),
                reusable: true,
            })
        })
    }

    /// The cheapest model is the one the receipt names, from pi's own list; without a receipt,
    /// the conversation's.
    fn suggest_models(
        &self,
        usage: &Usage,
        process: (u32, u64),
    ) -> (Option<String>, Option<String>) {
        let model = usage
            .provider
            .as_ref()
            .zip(usage.model.as_ref())
            .map(|(provider, model)| format!("{provider}/{model}"));
        let small = from_receipt(process.0, process.1)
            .and_then(|r| r.small_model)
            .or_else(|| model.clone());
        (model, small)
    }

    /// pi starts a new session file rather than emptying this one.
    fn clear_command(&self) -> Option<&'static str> {
        Some("/new")
    }

    fn reload_command(&self) -> Option<&'static str> {
        Some("/reload")
    }

    fn rename_session(&self, agent: &crate::connector::Agent, name: &str) -> Result<()> {
        if !agent.can_rename {
            return Ok(());
        }
        let Some((pid, _)) = agent.process() else {
            return Ok(());
        };
        let Some(transcript) = agent.transcript() else {
            return Ok(());
        };
        let path = write_rename_request(&receipt_dir(), pid, transcript, name)?;
        let raw = i32::try_from(pid).context("pid out of range")?;
        let pid = rustix::process::Pid::from_raw(raw).context("pid out of range")?;
        if rustix::process::kill_process(pid, rustix::process::Signal::USR2).is_err() {
            let _ = fs::remove_file(&path);
        }
        Ok(())
    }

    fn aside_command(&self, start: &AsideStart<'_>) -> Option<AsideCommand> {
        aside::command(start)
    }

    fn aside_session(&self) -> Option<Box<dyn AsideSession>> {
        Some(Box::<aside::PiAsideSession>::default())
    }

    fn matches(&self, p: &Proc) -> bool {
        p.comm == "pi"
    }

    fn command(&self) -> &'static str {
        Self::PROGRAM
    }

    fn start_models<'a>(
        &'a self,
        dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(self.catalog.list(dir))
    }

    fn start_args(&self, model: Option<&str>, instructions: Option<&Path>) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(m) = model {
            args.extend(["--model".to_string(), m.to_string()]);
        }
        if let Some(path) = instructions {
            // pi reads a file named here, so the instructions never ride in argv.
            args.extend([
                "--append-system-prompt".to_string(),
                path.to_string_lossy().into_owned(),
            ]);
        }
        args
    }

    // pi checks tmux `client_termfeatures` once on start; detached panes created before a client
    // attaches would otherwise disable OSC 8 hyperlinks for the session's lifetime.
    fn pane_env(&self) -> &'static [(&'static str, &'static str)] {
        &[("PI_HYPERLINKS", "1")]
    }

    fn locate(&self, ctx: &LocateCtx) -> Located {
        let receipt = from_receipt(ctx.proc.pid, ctx.proc.start);
        let can_rename = receipt.as_ref().is_some_and(|r| r.rename);
        Located {
            reported: receipt.as_ref().and_then(|r| r.status),
            transcript: receipt.map(|r| r.session_file).or_else(|| from_folder(ctx)),
            can_rename,
            ..Located::default()
        }
    }

    fn status_file(&self, pid: u32) -> Option<PathBuf> {
        Some(receipt_dir().join(format!("{pid}.json")))
    }

    fn transcript(&self) -> Box<dyn Transcript> {
        Box::<PiTranscript>::default()
    }

    // A picker takes the input box's place between the same rules: its text is no prompt.
    fn input_text(&self, screen: &str) -> Option<String> {
        let screen = editor::plain(screen);
        if panel::read(&screen).is_some() {
            return None;
        }
        screen::ruled_input(&screen)
    }

    fn panel(&self, screen: &str) -> Option<Vec<String>> {
        panel::read(&editor::plain(screen))
    }

    fn footer(&self, screen: &str) -> Vec<String> {
        screen::below_ruled_input(&editor::plain(screen))
    }

    // Before the first prompt there is no transcript: pi names the model in its footer.
    fn screen_model(&self, screen: &str) -> Option<(String, Option<String>)> {
        for line in self.footer(screen) {
            let Some(open) = line.rfind('(') else {
                continue;
            };
            let Some(close) = line[open..].find(')') else {
                continue;
            };
            let provider = line[open + 1..open + close].trim();
            let model = line[open + close + 1..]
                .split(" • ")
                .next()
                .unwrap_or_default()
                .trim();
            if !provider.is_empty() && !provider.contains(' ') && !model.is_empty() {
                return Some((model.to_string(), Some(provider.to_string())));
            }
        }
        None
    }

    // pi-vim-editor names its mode in the input box's border.
    fn insert_mode(&self, screen: &str) -> bool {
        editor::insert_mode(screen)
    }

    fn usage_note(&self) -> &'static str {
        "Counted from what pi recorded for each reply, every branch included. The cost is pi's, from the provider's prices."
    }
}

/// Where the companion extension writes `<pid>.json` receipts. Kept in step with
/// `extension/index.ts`.
fn receipt_dir() -> PathBuf {
    let uid = rustix::process::getuid().as_raw();
    let run = PathBuf::from(format!("/run/user/{uid}"));
    if run.is_dir() {
        run.join("mobimux-pi")
    } else {
        PathBuf::from(format!("/tmp/mobimux-{uid}-pi"))
    }
}

/// What a pi process's receipt says.
struct Receipt {
    session_file: PathBuf,
    /// Whether pi is working, from its own lifecycle events; receipts from extensions older than
    /// this have none, and the screen tells instead.
    status: Option<Reported>,
    /// The cheapest model of the selected model's provider that pi can use, as `provider/id`.
    small_model: Option<String>,
    /// The extension supports renaming its session through a request file and SIGUSR2.
    rename: bool,
}

/// Removes rename requests no process picked up (one that exited before its signal).
fn prune_rename_requests(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "rename")
            && entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(3600))
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// Writes the request the extension reads when its process gets SIGUSR2.
fn write_rename_request(dir: &Path, pid: u32, transcript: &Path, name: &str) -> Result<PathBuf> {
    crate::store::private_dir(dir)?;
    prune_rename_requests(dir);
    let path = dir.join(format!("{pid}.rename"));
    let request = serde_json::json!({ "sessionFile": transcript, "name": name });
    crate::store::write_private(&path, serde_json::to_string(&request)?.as_bytes())?;
    Ok(path)
}

/// The receipt of the process `pid` that started at `start`.
fn from_receipt(pid: u32, start: u64) -> Option<Receipt> {
    let path = receipt_dir().join(format!("{pid}.json"));
    let r: Value = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    // A receipt from an earlier process with the same pid names another conversation.
    // A number on Linux (clock ticks), text on macOS (`ps -o lstart`): compared as written.
    let written = match r.get("procStart") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => return None,
    };
    if written != procs::start_label(start) {
        return None;
    }
    Some(Receipt {
        session_file: str_field(&r, "sessionFile")?.into(),
        status: match str_field(&r, "status") {
            Some("working") => Some(Reported::Working),
            Some("idle") => Some(Reported::Idle),
            _ => None,
        },
        small_model: str_field(&r, "smallModel").map(String::from),
        rename: r.get("rename").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn from_folder(ctx: &LocateCtx) -> Option<PathBuf> {
    if ctx.peers_in_cwd > 0 || ctx.records_only {
        return None;
    }
    // A session folder moved by the environment is not where this looks.
    if procs::env_var(ctx.proc.pid, "PI_CODING_AGENT_SESSION_DIR").is_some() {
        return None;
    }
    let cwd = ctx.cwd.as_deref()?.to_str()?;
    let dir = home().join(".pi/agent/sessions").join(folder_key(cwd));
    let started = procs::start_unix_secs(ctx.proc.start);
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?;
            let secs = modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs_f64();
            (secs >= started).then(|| (secs, e.path()))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, p)| p)
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// pi's folder key: `/home/u/p` → `--home-u-p--`.
fn folder_key(cwd: &str) -> String {
    format!("-{}--", cwd.replace('/', "-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_with_model_and_instruction_file() {
        let pi = Pi::default();
        assert!(pi.start_args(None, None).is_empty());
        assert_eq!(
            pi.start_args(
                Some("example-ai/model"),
                Some(Path::new("/tmp/instructions.txt"))
            ),
            [
                "--model",
                "example-ai/model",
                "--append-system-prompt",
                "/tmp/instructions.txt"
            ]
        );
        assert_eq!(pi.pane_env(), [("PI_HYPERLINKS", "1")]);
    }

    #[test]
    fn fresh_asides_are_read_only_rpc_and_inherit_provider_and_model() {
        let cmd = Pi::default()
            .aside_command(&AsideStart {
                mode: crate::connector::AsideMode::Turn,
                transcript: Path::new("/tmp/main.jsonl"),
                model: Some("model"),
                provider: Some("example-ai"),
                parent_pid: None,
                scratch_dir: Path::new("/tmp/scratch"),
            })
            .unwrap();
        assert_eq!(
            cmd.args,
            [
                "--mode",
                "rpc",
                "--no-session",
                "--model",
                "example-ai/model",
                "--tools",
                "read,grep,find,ls"
            ]
        );
        assert!(!cmd.args.iter().any(|a| a == "--session" || a == "--fork"));
    }

    #[test]
    fn rename_requests_name_the_session_file() {
        let dir = std::env::temp_dir().join(format!("mobimux-pi-rename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = write_rename_request(
            &dir,
            123,
            Path::new("/tmp/session.jsonl"),
            "api-20261211010203",
        )
        .unwrap();
        let request: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(request["sessionFile"], "/tmp/session.jsonl");
        assert_eq!(request["name"], "api-20261211010203");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_its_screen() {
        let rule = "─".repeat(40);
        // The folder and branch, then tokens, cost and context.
        let screen = format!(
            "answer\n{rule}\n\n{rule}\n~ (main)\n↑68 ↓11k R635k $0.996 (sub) 5.2%/1.0M (auto)\n"
        );
        let pi = Pi::default();
        assert_eq!(
            pi.footer(&screen),
            ["~ (main)", "↑68 ↓11k R635k $0.996 (sub) 5.2%/1.0M (auto)"]
        );
        assert_eq!(pi.input_text(&screen).as_deref(), Some(""));
        assert!(pi.dialog("Pick one\n ❯ 1. a\n   2. b\n").is_none());
        assert!(!pi.insert_mode(&screen));
        assert_eq!(pi.screen_model(&screen), None);
    }

    #[test]
    fn reads_the_model_pi_shows_before_its_first_reply() {
        let rule = "─".repeat(40);
        let screen = format!(
            "answer\n{rule}\n\n{rule}\n~/src (main)\n$0.000 (sub) 0.0%/1.0M (auto)  (example-ai) claude-opus-5-5 • xhigh\n"
        );
        assert_eq!(
            Pi::default().screen_model(&screen),
            Some(("claude-opus-5-5".into(), Some("example-ai".into())))
        );
    }

    #[test]
    fn reads_its_screen_through_labelled_borders() {
        // Working, with pi-vim-editor's mode in the bottom border.
        let screen = format!(
            "answer\n── ⠏ Working... {}\n fix the tests\n{} INSERT ─\n~ (main)\n$0.996 5.2%/1.0M (auto)\n",
            "─".repeat(30),
            "─".repeat(30)
        );
        let pi = Pi::default();
        assert_eq!(pi.footer(&screen), ["~ (main)", "$0.996 5.2%/1.0M (auto)"]);
        assert_eq!(pi.input_text(&screen).as_deref(), Some("fix the tests"));
        assert_eq!(pi.panel(&screen), None);
        assert!(pi.insert_mode(&screen));
        assert!(!pi.insert_mode(&screen.replace("INSERT", "NORMAL")));
    }

    #[test]
    fn recognizes_a_long_scrolled_aside_still_in_its_input_box() {
        let top = format!("{} ↑ 18 more {}", "─".repeat(25), "─".repeat(25));
        let bottom = format!("{} INSERT ─", "─".repeat(52));
        let screen = format!(
            " Startup is still in progress\n\n{top}\n> Assistant reply:\n> Summary text.\nQuestion: What changed in the latest report?\n{bottom}\n~\n0.0%/1.0M (auto)\n"
        );
        let prompt = concat!(
            "Aside: This is a fresh read-only session.\n\n",
            "Selected turn:\n> User prompt:\n> Give the old numbers\n>\n",
            "> Assistant reply:\n> Summary text.\n\n",
            "Question: What changed in the latest report?",
        );
        let input = Pi::default().input_text(&screen).expect("input box");
        assert!(screen::holds_prompt(&input, prompt));
    }

    #[test]
    fn folder_key_matches_pis() {
        assert_eq!(folder_key("/home/user"), "--home-user--");
        assert_eq!(
            folder_key("/home/user/src/notes"),
            "--home-user-src-notes--"
        );
    }
}
