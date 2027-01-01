//! Claude Code.
//!
//! Claude Code writes a receipt per process, `<config>/sessions/<pid>.json`, naming the session,
//! its folder, and its status. The transcript is `<config>/projects/<folder key>/<session>.jsonl`,
//! and subagents sit next to it in `<session>/subagents/agent-<id>.jsonl` with a `.meta.json`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::Value;

mod aside;
mod dialog;
mod mcp;
mod sessions;
mod tasks;
mod transcript;
mod usage;

use super::kit::str_field;
use super::{
    AgentPlugin, AsideCommand, AsideSession, AsideStart, LocateCtx, Located, Reported,
    SessionSummary, Subagent, Task, Transcript, Usage, UsageLimit,
};
use crate::procs::{self, Proc};
use crate::screen::{self, Dialog, DialogInput, Key};
use transcript::ClaudeTranscript;

/// Subagents listed per agent, newest first.
const SUBAGENT_LIMIT: usize = 30;

#[derive(Default)]
pub struct Claude {
    /// Parsed subagent metadata by file, re-read only when the file changes.
    meta_cache: Mutex<HashMap<PathBuf, (SystemTime, Subagent)>>,
    /// What each conversation has told of its background tasks, read on as it grows.
    task_logs: Mutex<HashMap<PathBuf, tasks::TaskLog>>,
    /// User and assistant text indexed for restoring and searching conversations.
    sessions: Mutex<sessions::Sessions>,
}

impl AgentPlugin for Claude {
    fn mcp_add(&self, name: &str, command: &[String]) -> Option<Vec<String>> {
        Some(mcp::add(name, command))
    }

    fn mcp_always_loaded(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({"anthropic/alwaysLoad": true}))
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
        screen: &str,
        last_error: Option<&str>,
        now: SystemTime,
    ) -> Option<UsageLimit> {
        usage::read(screen, last_error, now)
    }

    fn id(&self) -> &'static str {
        "claude"
    }

    fn icon(&self) -> &'static str {
        include_str!("icon.svg")
    }

    fn headless_command<'a>(
        &'a self,
        model: Option<&'a str>,
        pid: u32,
        _dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Option<crate::agents::HeadlessCommand>> + Send + 'a>> {
        Box::pin(async move {
            let mut args = vec![
                "claude".to_string(),
                "-p".to_string(),
                "--input-format".to_string(),
                "stream-json".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--verbose".to_string(),
                "--no-session-persistence".to_string(),
                "--tools".to_string(),
                String::new(),
                "--strict-mcp-config".to_string(),
                "--setting-sources".to_string(),
                "project".to_string(),
                "--permission-prompts".to_string(),
                "none".to_string(),
            ];
            if let Some(m) = model {
                args.extend(["--model".to_string(), m.to_string()]);
            }
            let env = procs::env_var(pid, "CLAUDE_CONFIG_DIR")
                .map(|d| vec![("CLAUDE_CONFIG_DIR".to_string(), d)])
                .unwrap_or_default();
            Some(crate::agents::HeadlessCommand {
                args,
                env,
                model: None,
                thinking: None,
                reusable: false,
            })
        })
    }

    fn suggest_models(
        &self,
        usage: &Usage,
        _process: (u32, u64),
    ) -> (Option<String>, Option<String>) {
        (usage.model.clone(), Some("haiku".to_string()))
    }

    fn clear_command(&self) -> Option<&'static str> {
        Some("/clear")
    }

    fn reload_command(&self) -> Option<&'static str> {
        Some("/restart")
    }

    fn aside_command(&self, start: &AsideStart<'_>) -> Option<AsideCommand> {
        aside::command(start)
    }

    fn aside_session(&self) -> Option<Box<dyn AsideSession>> {
        Some(Box::<aside::ClaudeAsideSession>::default())
    }

    fn matches(&self, p: &Proc) -> bool {
        p.comm == "claude"
    }

    fn command(&self) -> &'static str {
        "claude"
    }

    /// Claude Code names no model list: its aliases for the latest models (`claude --help`).
    fn start_models<'a>(
        &'a self,
        _dir: &'a Path,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(async { START_ALIASES.iter().map(|s| (*s).to_string()).collect() })
    }

    fn accepts_start_model(&self, model: &str, offered: &[String]) -> bool {
        offered.iter().any(|known| known == model) || is_valid_start_model(model)
    }

    fn start_args(&self, model: Option<&str>, instructions: Option<&Path>) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(m) = model {
            args.extend(["--model".to_string(), m.to_string()]);
        }
        if let Some(path) = instructions {
            // Claude reads a file named here, so the instructions never ride in argv.
            args.extend([
                "--append-system-prompt-file".to_string(),
                path.to_string_lossy().into_owned(),
            ]);
        }
        args
    }

    fn locate(&self, ctx: &LocateCtx) -> Located {
        let config = config_dir(ctx.proc.pid);
        let receipt = config
            .join("sessions")
            .join(format!("{}.json", ctx.proc.pid));
        let Some(r) = fs::read_to_string(&receipt)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        else {
            return Located::default();
        };
        // A receipt left behind by an earlier process with the same pid names another conversation.
        if str_field(&r, "procStart") != Some(&procs::start_label(ctx.proc.start)) {
            return Located::default();
        }
        let reported = str_field(&r, "status").map(reported);
        // A name Claude Code derived for itself (for messaging between sessions) is no title.
        let title = str_field(&r, "name")
            .filter(|_| str_field(&r, "nameSource") != Some("derived"))
            .map(str::to_string);
        let (Some(session), Some(cwd)) = (str_field(&r, "sessionId"), str_field(&r, "cwd")) else {
            return Located {
                title,
                reported,
                ..Located::default()
            };
        };
        let transcript = transcript_path(&config, cwd, session);
        let subagents = self.subagents(&transcript);
        let tasks = self.tasks(&transcript, procs::start_unix_secs(ctx.proc.start));
        Located {
            transcript: Some(transcript),
            title,
            reported,
            subagents,
            tasks,
            ..Located::default()
        }
    }

    fn status_file(&self, pid: u32) -> Option<PathBuf> {
        Some(config_dir(pid).join("sessions").join(format!("{pid}.json")))
    }

    fn transcript(&self) -> Box<dyn Transcript> {
        Box::<ClaudeTranscript>::default()
    }

    fn dialog(&self, screen: &str) -> Option<Dialog> {
        dialog::read(screen)
    }

    fn dialog_keys(&self, screen: &str, input: &DialogInput) -> Vec<Key> {
        dialog::keys(screen, input)
    }

    // A dialog or a panel takes the input box's place, between rules of its own: what is between
    // and below them is not a prompt or a footer.
    fn input_text(&self, screen: &str) -> Option<String> {
        if dialog::read(screen).is_some() || panel(screen).is_some() {
            return None;
        }
        screen::ruled_input(&plain(screen))
    }

    fn footer(&self, screen: &str) -> Vec<String> {
        if dialog::read(screen).is_some() || panel(screen).is_some() {
            return Vec::new();
        }
        screen::below_ruled_input(&plain(screen))
    }

    fn panel(&self, screen: &str) -> Option<Vec<String>> {
        match dialog::read(screen) {
            Some(_) => None,
            None => panel(screen),
        }
    }

    fn runs_task(&self, task: &Task, args: &[String]) -> bool {
        tasks::runs(&task.command, args)
    }

    // Vim mode (`/vim`) names its insert mode first in the footer.
    fn insert_mode(&self, screen: &str) -> bool {
        self.footer(screen)
            .iter()
            .any(|l| l.starts_with("-- INSERT --"))
    }

    fn light_screen(&self, pid: u32) -> bool {
        light_theme(&config_dir(pid))
    }

    fn usage_note(&self) -> &'static str {
        "Counted from what Claude Code recorded for each reply. Claude Code records no cost, and on a subscription tokens are not billed one by one."
    }
}

/// Claude Code aliases (`claude --help`) offered by the start sheet.
const START_ALIASES: &[&str] = &["opus", "sonnet", "haiku", "fable"];

/// Whether `model` is a safe Claude Code `--model` value: a known alias or a full `claude-…`
/// model name (as transcripts record and `claude --help` accepts), optionally with `[1m]`.
fn is_valid_start_model(model: &str) -> bool {
    let base = model.strip_suffix("[1m]").unwrap_or(model);
    if START_ALIASES.contains(&base) {
        return true;
    }
    let Some(rest) = base.strip_prefix("claude-") else {
        return false;
    };
    base.len() <= 128
        && rest
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

/// What a session file's `status` says. `shell` is idle with a background shell or task still
/// running (Claude Code 2.1: `idle && backgroundTask ? "shell" : status`); there is no turn to
/// interrupt.
fn reported(status: &str) -> Reported {
    match status {
        "idle" | "shell" => Reported::Idle,
        "waiting" | "needs_user" | "needs_trust" | "blocked" => Reported::Asking,
        _ => Reported::Working,
    }
}

/// `CLAUDE_CONFIG_DIR` from the process's environment, or `~/.claude`.
fn config_dir(pid: u32) -> PathBuf {
    procs::env_var(pid, "CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".claude"))
}

/// Whether the theme chosen in Claude Code is one of its light ones (`light`, `light-daltonized`,
/// `light-ansi`).
fn light_theme(config: &Path) -> bool {
    std::fs::read(config.join("settings.json"))
        .ok()
        .and_then(|s| serde_json::from_slice::<serde_json::Value>(&s).ok())
        .is_some_and(|s| {
            s["theme"]
                .as_str()
                .is_some_and(|t| t == "light" || t.starts_with("light-"))
        })
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Claude Code's folder key: every character other than an ASCII letter or digit becomes `-`.
fn project_key(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Where a conversation's file is, or, for a new one that Claude Code writes only at its first
/// prompt, will be: in its folder's project.
fn transcript_path(config: &Path, cwd: &str, session: &str) -> PathBuf {
    let projects = config.join("projects");
    let file = format!("{session}.jsonl");
    let direct = projects.join(project_key(cwd)).join(&file);
    if direct.is_file() {
        return direct;
    }
    // The folder key can differ from the one computed here (a long or unusual path); the session
    // id is unique, so look for it in every project.
    fs::read_dir(&projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(&file))
        .find(|p| p.is_file())
        .unwrap_or(direct)
}

impl Claude {
    /// The conversation's background tasks. Those its records leave running but that started
    /// before the agent's process did (a conversation resumed) are gone: they ended with the
    /// process that ran them.
    fn tasks(&self, transcript: &Path, process_started: f64) -> Vec<Task> {
        let mut logs = self.task_logs.lock().unwrap_or_else(|e| e.into_inner());
        let log = logs.entry(transcript.to_path_buf()).or_default();
        log.update(transcript);
        log.tasks()
            .iter()
            .cloned()
            .map(|mut t| {
                if t.ended.is_none() && (t.started as f64) < process_started.floor() {
                    t.ended = Some("gone".to_string());
                }
                t
            })
            .collect()
    }

    fn subagents(&self, transcript: &Path) -> Vec<Subagent> {
        let dir = transcript.with_extension("").join("subagents");
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut cache = self.meta_cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut found: Vec<(SystemTime, Subagent)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("agent-"))
                .and_then(|n| n.strip_suffix(".meta.json"))
                .map(str::to_string)
            else {
                continue;
            };
            let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            if let Some((cached, sub)) = cache.get(&path)
                && *cached == mtime
            {
                found.push((mtime, sub.clone()));
                continue;
            }
            let Some(meta) = fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            else {
                continue;
            };
            let sub = Subagent {
                conversation: crate::connector::ConversationRef::File(
                    dir.join(format!("agent-{id}.jsonl")),
                ),
                id,
                kind: str_field(&meta, "agentType").unwrap_or("agent").to_string(),
                description: str_field(&meta, "description").unwrap_or("").to_string(),
                done: meta
                    .get("finished")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                tool_use_id: str_field(&meta, "toolUseId").map(str::to_string),
            };
            cache.insert(path, (mtime, sub.clone()));
            found.push((mtime, sub));
        }
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        found.truncate(SUBAGENT_LIMIT);
        found.into_iter().map(|(_, s)| s).collect()
    }
}

/// Whether `line` is the first of the input box: a prompt's `❯`, or the `!` of a shell command.
fn is_input_line(line: &str) -> bool {
    line.trim_start().starts_with(['❯', '!'])
}

/// The screen with the input box's top edge as a plain rule: in a named session it carries the
/// name (`────── my-name ─`).
fn plain(screen: &str) -> Cow<'_, str> {
    let lines: Vec<&str> = screen.lines().collect();
    let titled = lines.windows(2).rposition(|w| {
        w[0].starts_with("───")
            && w[0].trim_end().ends_with(" ─")
            && w[0].chars().any(|c| c != '─' && c != ' ')
            && is_input_line(w[1])
    });
    let Some(at) = titled else {
        return Cow::Borrowed(screen);
    };
    let rule = "─".repeat(lines[at].chars().count().max(20));
    let mut lines = lines;
    lines[at] = &rule;
    Cow::Owned(lines.join("\n"))
}

/// What Claude Code shows in place of its input box (`/usage`, `/status`, `/model`, the detailed
/// transcript): with no input box drawn between rules, the screen. It draws a panel under a line
/// of `▔`, over the conversation, so only what is under the last such line counts.
fn panel(screen: &str) -> Option<Vec<String>> {
    let screen = plain(screen);
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().starts_with("▔▔▔"))
        .map_or(0, |i| i + 1);
    let shown = &lines[start..];
    match screen::rules(shown)[..] {
        [.., _, _] => None,
        _ => screen::panel_lines(shown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "────────────────────────────────────────────────────────────";
    const OVER: &str = "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔";

    #[test]
    fn panels_in_place_of_the_input_box() {
        let c = Claude::default();
        let idle = format!(
            " ▐▛███▜▌   Claude Code\n\n{RULE}\n❯ \n{RULE}\n  -- INSERT -- ⏵⏵ accept edits on\n"
        );
        assert_eq!(c.panel(&idle), None);
        assert_eq!(c.input_text(&idle).as_deref(), Some(""));
        // A named session's box carries the name.
        let named = format!(
            "● Done.\n\n──────────────────────────── my-name ─\n❯ run it\n{RULE}\n  ⏵⏵ accept edits on\n"
        );
        assert_eq!(c.panel(&named), None);
        assert_eq!(c.input_text(&named).as_deref(), Some("run it"));
        assert_eq!(c.footer(&named), ["⏵⏵ accept edits on"]);
        // /usage: a panel under a line of ▔, with no input box (rules above it do not count).
        let usage = format!(
            " earlier\n{RULE}\n output\n{RULE}\n{OVER}\n  Settings  Status   Config   Usage\n\n  Current session\n  ████████                 40% used\n\n  Esc to close\n\n"
        );
        assert_eq!(
            c.panel(&usage).unwrap(),
            vec![
                "Settings  Status   Config   Usage",
                "",
                "Current session",
                "████████                 40% used",
                "",
                "Esc to close"
            ]
        );
        assert_eq!(c.input_text(&usage), None);
        assert!(c.footer(&usage).is_empty());
        // The detailed transcript (ctrl+o): one rule, no box.
        let detailed = format!(
            " ⏺ Read(src/main.rs)\n   fn main() {{}}\n{RULE}\n  Showing detailed transcript · ctrl+o to toggle\n"
        );
        assert_eq!(
            c.panel(&detailed).unwrap().last().unwrap(),
            "  Showing detailed transcript · ctrl+o to toggle"
        );
        // Nothing drawn yet.
        assert_eq!(c.panel("\n\n"), None);
    }

    #[test]
    fn a_new_conversation_is_where_its_file_will_be() {
        let config = std::env::temp_dir().join(format!("mobimux-claude-{}", std::process::id()));
        let _ = fs::remove_dir_all(&config);
        // Before its first prompt there is no file: the path in its folder's project.
        let expected = config.join("projects/-home-me-my-app/s1.jsonl");
        assert_eq!(transcript_path(&config, "/home/me/my.app", "s1"), expected);
        // Written under another key: found there.
        let elsewhere = config.join("projects/other-key/s1.jsonl");
        fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        fs::write(&elsewhere, "").unwrap();
        assert_eq!(transcript_path(&config, "/home/me/my.app", "s1"), elsewhere);
        fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn a_light_theme_is_read_from_the_settings() {
        let config =
            std::env::temp_dir().join(format!("mobimux-claude-theme-{}", std::process::id()));
        let _ = fs::remove_dir_all(&config);
        fs::create_dir_all(&config).unwrap();
        assert!(!light_theme(&config));
        for (settings, light) in [
            (r#"{"theme":"light"}"#, true),
            (r#"{"theme":"light-daltonized"}"#, true),
            (r#"{"theme":"dark"}"#, false),
            (r#"{"theme":"auto"}"#, false),
            ("{}", false),
            ("not json", false),
        ] {
            fs::write(config.join("settings.json"), settings).unwrap();
            assert_eq!(light_theme(&config), light, "{settings}");
        }
        fs::remove_dir_all(&config).unwrap();
    }

    #[test]
    fn a_background_shell_is_idle() {
        assert_eq!(reported("shell"), Reported::Idle);
        assert_eq!(reported("idle"), Reported::Idle);
        assert_eq!(reported("busy"), Reported::Working);
        assert_eq!(reported("needs_user"), Reported::Asking);
    }

    #[test]
    fn insert_mode_is_read_from_the_footer() {
        let screen = |footer: &str| {
            let rule = "─".repeat(40);
            format!("● Done.\n{rule}\n❯ \n{rule}\n  {footer}\n")
        };
        let c = Claude::default();
        assert!(c.insert_mode(&screen("-- INSERT -- ⏵⏵ bypass permissions on · ← 1 agent")));
        assert!(!c.insert_mode(&screen("⏵⏵ bypass permissions on · esc to interrupt")));
        assert!(!c.insert_mode(&screen("? for shortcuts")));
        assert!(!c.insert_mode("no input box here\n-- INSERT --\n"));
    }

    #[tokio::test]
    async fn starts_with_instructions_and_a_first_prompt() {
        let c = Claude::default();
        assert_eq!(
            c.start_models(Path::new("/"))
                .await
                .into_iter()
                .take(3)
                .collect::<Vec<_>>(),
            ["opus", "sonnet", "haiku"]
        );
        assert!(c.start_args(None, None).is_empty());
        assert_eq!(
            c.start_args(Some("opus"), Some(Path::new("/tmp/instructions.txt"))),
            [
                "--model",
                "opus",
                "--append-system-prompt-file",
                "/tmp/instructions.txt"
            ]
        );
    }

    #[tokio::test]
    async fn accepts_aliases_and_full_claude_model_names() {
        let c = Claude::default();
        let offered = c.start_models(Path::new("/")).await;
        for ok in [
            "opus",
            "sonnet",
            "haiku",
            "fable",
            "opus[1m]",
            "claude-opus-5-5",
            "claude-opus-4-6",
            "claude-opus-4-6[1m]",
            "claude-sonnet-4-5-20250929",
            "claude-3-7-sonnet-20250219",
            "claude-3.7-sonnet",
        ] {
            assert!(c.accepts_start_model(ok, &offered), "should accept {ok}");
        }
        let long = format!("claude-{}", "a".repeat(130));
        for bad in [
            "",
            "claude-",
            "claude--bad",
            "claude-.bad",
            "--dangerously-skip-permissions",
            "-p",
            "gpt-4",
            "<synthetic>",
            "claude-opus;id",
            "claude-opus 4",
            "claude-opus\n4",
            "claude-opus-4-6[2m]",
            long.as_str(),
        ] {
            assert!(!c.accepts_start_model(bad, &offered), "should reject {bad}");
        }
    }

    #[test]
    fn fresh_asides_are_read_only_stream_json_and_inherit_the_model() {
        let cmd = Claude::default()
            .aside_command(&AsideStart {
                mode: crate::connector::AsideMode::Turn,
                transcript: Path::new("/tmp/session.jsonl"),
                model: Some("opus"),
                provider: None,
                parent_pid: None,
                scratch_dir: Path::new("/tmp/scratch"),
            })
            .unwrap();
        assert!(cmd.args.contains(&"--input-format".to_string()));
        assert!(cmd.args.contains(&"stream-json".to_string()));
        assert!(cmd.args.contains(&"--no-session-persistence".to_string()));
        assert!(cmd.args.contains(&"--permission-mode".to_string()));
        assert!(cmd.args.contains(&"plan".to_string()));
        assert!(cmd.args.contains(&"--model".to_string()));
        assert!(cmd.args.contains(&"opus".to_string()));
        assert!(
            !cmd.args
                .iter()
                .any(|a| a == "--resume" || a == "--fork-session")
        );
    }

    #[tokio::test]
    async fn suggestions_run_with_no_tools() {
        let cmd = Claude::default()
            .headless_command(Some("haiku"), 0, Path::new("/tmp"))
            .await
            .unwrap();
        let at = cmd.args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(cmd.args[at + 1], "");
        assert!(!cmd.reusable);
        assert!(cmd.args.contains(&"stream-json".to_string()));
    }

    #[test]
    fn reads_its_screen() {
        let claude = Claude::default();
        let rule = "─".repeat(40);
        // A status line above the input box, the mode below it.
        let screen = format!(
            "✻ Shimmying… (5s · ↓ 427 tokens)\n\n{rule}\n❯ run the tests\n{rule}\n  -- INSERT -- ⏵⏵ bypass permissions on (shift+tab to cycle) · ← 1 agent   \n\n"
        );
        assert_eq!(
            claude.footer(&screen),
            ["-- INSERT -- ⏵⏵ bypass permissions on (shift+tab to cycle) · ← 1 agent"]
        );
        assert_eq!(claude.input_text(&screen).as_deref(), Some("run the tests"));
        let permission = "\
 Bash command
   rm -rf build
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again
   3. No, and tell Claude what to do differently (esc)
";
        let d = claude.dialog(permission).unwrap();
        assert!(d.question.ends_with("Do you want to proceed?"));
        assert_eq!(d.options.len(), 3);
        assert_eq!(d.options[1].label, "Yes, and don't ask again");
    }

    #[test]
    fn project_key_matches_claude_codes() {
        assert_eq!(project_key("/home/u/my.proj_1"), "-home-u-my-proj-1");
    }
}
