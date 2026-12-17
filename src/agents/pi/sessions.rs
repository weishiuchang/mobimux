//! Discovering and resuming pi's own session directory.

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
        self.index.scan(&session_roots(), "pi", since, feed);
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
    if let Some(root) = std::env::var_os("PI_CODING_AGENT_SESSION_DIR") {
        return vec![PathBuf::from(root)];
    }
    if let Some(root) = std::env::var_os("PI_CODING_AGENT_DIR") {
        return vec![PathBuf::from(root).join("sessions")];
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".pi/agent/sessions"))
        .into_iter()
        .collect()
}

fn feed(value: &Value, summary: &mut SessionSummary) {
    match str_field(value, "type") {
        Some("session") => {
            if summary.cwd.as_os_str().is_empty()
                && let Some(cwd) = str_field(value, "cwd")
            {
                summary.cwd = PathBuf::from(cwd);
            }
            for key in ["name", "title", "sessionName"] {
                if let Some(title) = str_field(value, key).filter(|s| !s.trim().is_empty()) {
                    summary.title = Some(title.to_string());
                }
            }
            if let Some(id) = str_field(value, "id").filter(|s| !s.is_empty()) {
                summary.session_id = id.to_string();
            }
        }
        Some("session_info") => {
            summary.title = str_field(value, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        Some("message") => {
            let Some(message) = value.get("message") else {
                return;
            };
            if str_field(message, "role") != Some("user") {
                return;
            }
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
        "--session".to_string(),
        transcript.to_str()?.to_string(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_discovery_reads_metadata_and_follows_appends() {
        let root = std::env::temp_dir().join(format!(
            "mobimux-pi-sessions-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let group = root.join("--tmp-example--");
        std::fs::create_dir_all(&group).unwrap();
        let transcript = group.join("session.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"session","version":3,"id":"s","cwd":"/tmp/example","name":"Example"}"#, "\n",
                r#"{"type":"message","id":"1","parentId":null,"timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"first prompt"}}"#, "\n",
                r#"{"type":"message","id":"2","parentId":"1","timestamp":"2026-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"helper answer"}]}}"#, "\n",
            ),
        )
        .unwrap();
        let mut index = Discovery::default();
        index.scan(std::slice::from_ref(&root), "pi", None, feed);
        let sessions = index.list(None);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "s");
        assert_eq!(sessions[0].cwd, Path::new("/tmp/example"));
        assert_eq!(sessions[0].title.as_deref(), Some("Example"));
        assert_eq!(sessions[0].last_prompt.as_deref(), Some("first prompt"));

        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(file, r#"{{"type":"message","id":"4","parentId":"2","timestamp":"2026-01-01T00:00:02Z","message":{{"role":"user","content":"next prompt"}}}}"#).unwrap();
        writeln!(file, r#"{{"type":"session_info","id":"5","parentId":"4","timestamp":"2026-01-01T00:00:03Z","name":"Renamed via pi"}}"#).unwrap();
        index.scan(std::slice::from_ref(&root), "pi", None, feed);
        assert_eq!(
            index.list(None)[0].last_prompt.as_deref(),
            Some("next prompt")
        );
        assert_eq!(index.list(None)[0].title.as_deref(), Some("Renamed via pi"));
        writeln!(file, r#"{{"type":"session_info","id":"6","parentId":"5","timestamp":"2026-01-01T00:00:04Z"}}"#).unwrap();
        index.scan(std::slice::from_ref(&root), "pi", None, feed);
        assert_eq!(index.list(None)[0].title, None);
        assert_eq!(
            resume_args(&transcript).unwrap(),
            [
                "--session".to_string(),
                transcript.to_string_lossy().into_owned()
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
