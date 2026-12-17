//! Discovering and resuming Claude Code's own project transcripts.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use super::super::SessionSummary;
use super::super::discovery::Discovery;
use super::super::kit::{content_text, one_line, str_field};

#[derive(Default)]
pub struct Sessions {
    index: Discovery,
}

impl Sessions {
    pub fn list(&mut self, since: Option<SystemTime>) -> Vec<SessionSummary> {
        self.index.scan(&session_roots(), "claude", since, feed);
        self.index.list(since)
    }

    pub fn delete(
        &mut self,
        transcript: &Path,
        still_allowed: &(dyn Fn() -> bool + Sync),
    ) -> anyhow::Result<()> {
        self.index
            .delete(&session_roots(), transcript, still_allowed)
    }
}

fn session_roots() -> Vec<PathBuf> {
    if let Some(root) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return vec![PathBuf::from(root).join("projects")];
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".claude/projects"))
        .into_iter()
        .collect()
}

fn feed(value: &Value, summary: &mut SessionSummary) {
    match str_field(value, "type") {
        Some("custom-title") => {
            if let Some(title) = str_field(value, "customTitle") {
                summary.title = Some(title.to_string());
            }
        }
        Some("ai-title") if summary.title.is_none() => {
            if let Some(title) = str_field(value, "aiTitle") {
                summary.title = Some(title.to_string());
            }
        }
        Some("user") | Some("assistant")
            if value.get("isMeta").and_then(Value::as_bool) != Some(true)
                && value.get("isSidechain").and_then(Value::as_bool) != Some(true)
                && value.get("isCompactSummary").and_then(Value::as_bool) != Some(true) =>
        {
            if summary.cwd.as_os_str().is_empty()
                && let Some(cwd) = str_field(value, "cwd")
            {
                summary.cwd = PathBuf::from(cwd);
            }
            if summary.session_id.is_empty()
                && let Some(id) = str_field(value, "sessionId")
            {
                summary.session_id = id.to_string();
            }
            if str_field(value, "type") != Some("user")
                || value.get("toolUseResult").is_some()
                || value.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
            {
                return;
            }
            let Some(message) = value.get("message") else {
                return;
            };
            let text = message.get("content").map(content_text).unwrap_or_default();
            let text = text.trim();
            if text.is_empty() {
                return;
            }
            let line = one_line(text);
            summary.last_prompt = Some(line);
        }
        _ => {}
    }
}

pub fn resume_args(transcript: &Path) -> Option<Vec<String>> {
    Some(vec![
        "--resume".to_string(),
        transcript.file_stem()?.to_str()?.to_string(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_titles_and_prompts_ignoring_tool_results() {
        let mut summary = SessionSummary {
            transcript: "/tmp/s.jsonl".into(),
            session_id: String::new(),
            agent: "claude".into(),
            cwd: PathBuf::new(),
            title: None,
            last_prompt: None,
            modified: 0,
        };
        for value in [
            serde_json::json!({"type":"custom-title","customTitle":"Named"}),
            serde_json::json!({"type":"user","cwd":"/work","sessionId":"s","timestamp":"2026-01-01T00:00:00Z","message":{"content":"please inspect"}}),
            serde_json::json!({"type":"assistant","timestamp":"2026-01-01T00:00:01Z","message":{"content":[{"type":"text","text":"I will inspect"}]}}),
            serde_json::json!({"type":"user","toolUseResult":{"output":"private result"},"message":{"content":"private result"}}),
            serde_json::json!({"type":"user","isApiErrorMessage":true,"message":{"content":"429 rate limit"}}),
        ] {
            feed(&value, &mut summary);
        }
        assert_eq!(summary.title.as_deref(), Some("Named"));
        assert_eq!(summary.cwd, Path::new("/work"));
        assert_eq!(summary.session_id, "s");
        assert_eq!(summary.last_prompt.as_deref(), Some("please inspect"));
    }

    #[test]
    fn resumes_by_session_id() {
        assert_eq!(
            resume_args(Path::new("/tmp/abc-123.jsonl")).unwrap(),
            ["--resume", "abc-123"]
        );
    }
}
