//! Claude Code's background tasks, read from its transcript as it grows: a `Bash` call with
//! `run_in_background` (or sent there with Ctrl+B) is a shell task, a `Monitor` call a watch. Each
//! starts with its tool result (`toolUseResult.backgroundTaskId` or `.taskId`), reports through
//! `<task-notification>` messages (queued as `queue-operation` records: a watch's `<event>`, a
//! task's end as `<status>`, a watch's end as a bracketed event such as `[Monitor expired …]`),
//! and ends when `TaskStop` stops it.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use super::super::kit::str_field;
use super::super::{Task, utc_millis};

/// The most tasks kept per conversation; the oldest ended ones go first.
const KEEP: usize = 50;
/// The longest description or event kept.
const TEXT_MAX: usize = 300;

/// What one transcript has told of its tasks so far.
#[derive(Default)]
pub struct TaskLog {
    /// How far the file has been read: always to the end of a line.
    read: u64,
    tasks: Vec<Task>,
    /// Calls that may start a task, by tool call id, until their result.
    starting: HashMap<String, Start>,
    /// `TaskStop` calls, by tool call id: the task each stops.
    stopping: HashMap<String, String>,
}

struct Start {
    kind: &'static str,
    description: String,
    command: String,
}

impl TaskLog {
    /// Reads what the file gained since last time; starts over when it shrank (replaced).
    pub fn update(&mut self, path: &Path) {
        let Ok(len) = path.metadata().map(|m| m.len()) else {
            return;
        };
        if len < self.read {
            *self = TaskLog::default();
        }
        if len == self.read {
            return;
        }
        let Ok(mut file) = File::open(path) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.read)).is_err() {
            return;
        }
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                // A line still being written waits for the next look.
                Ok(n) if n > 0 && line.ends_with(b"\n") => {
                    self.read += n as u64;
                    self.line(&String::from_utf8_lossy(&line));
                }
                _ => break,
            }
        }
    }

    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    fn line(&mut self, line: &str) {
        // Most lines concern no task: only parse those that may.
        let pending = !(self.starting.is_empty() && self.stopping.is_empty());
        let maybe = line.contains("\"name\":\"Bash\"")
            || line.contains("\"name\":\"Monitor\"")
            || line.contains("\"name\":\"TaskStop\"")
            || line.contains("<task-notification>")
            || (pending && line.contains("\"tool_result\""));
        if !maybe {
            return;
        }
        let Ok(r) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let at = str_field(&r, "timestamp")
            .and_then(utc_millis)
            .map_or(0, |ms| u64::try_from(ms / 1000).unwrap_or(0));
        match str_field(&r, "type") {
            Some("assistant") => self.calls(&r),
            Some("user") => self.results(&r, at),
            Some("queue-operation") if str_field(&r, "operation") == Some("enqueue") => {
                if let Some(c) = str_field(&r, "content") {
                    self.notification(c);
                }
            }
            _ => {}
        }
    }

    fn calls(&mut self, r: &Value) {
        for b in blocks(r).filter(|b| str_field(b, "type") == Some("tool_use")) {
            let (Some(id), Some(input)) = (str_field(b, "id"), b.get("input")) else {
                continue;
            };
            let command = str_field(input, "command").unwrap_or("").to_string();
            let described = str_field(input, "description")
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| command.lines().next().unwrap_or(""));
            let description = clip(described);
            match str_field(b, "name") {
                // Any call may be sent to the background later (Ctrl+B): its result says.
                Some("Bash") => {
                    let start = Start {
                        kind: "shell",
                        description,
                        command,
                    };
                    self.starting.insert(id.to_string(), start);
                }
                Some("Monitor") => {
                    let start = Start {
                        kind: "monitor",
                        description,
                        command,
                    };
                    self.starting.insert(id.to_string(), start);
                }
                Some("TaskStop") => {
                    let task = str_field(input, "task_id").or_else(|| str_field(input, "shell_id"));
                    if let Some(task) = task {
                        self.stopping.insert(id.to_string(), task.to_string());
                    }
                }
                _ => {}
            }
        }
    }

    fn results(&mut self, r: &Value, at: u64) {
        let result = r.get("toolUseResult");
        for b in blocks(r).filter(|b| str_field(b, "type") == Some("tool_result")) {
            let Some(call) = str_field(b, "tool_use_id") else {
                continue;
            };
            let failed = b.get("is_error").and_then(Value::as_bool) == Some(true);
            if let Some(start) = self.starting.remove(call) {
                let id = result.and_then(|t| {
                    str_field(t, "backgroundTaskId").or_else(|| str_field(t, "taskId"))
                });
                if let Some(id) = id.filter(|_| !failed)
                    && !self.tasks.iter().any(|t| t.id == id)
                {
                    self.tasks.push(Task {
                        id: id.to_string(),
                        kind: start.kind,
                        description: start.description,
                        tool_use_id: call.to_string(),
                        started: at,
                        ended: None,
                        latest: None,
                        events: 0,
                        command: start.command,
                    });
                    self.trim();
                }
            }
            if let Some(task) = self.stopping.remove(call)
                && !failed
            {
                self.end(&task, "stopped", None);
            }
        }
    }

    fn notification(&mut self, text: &str) {
        let Some(id) = tag(text, "task-id") else {
            return;
        };
        if let Some(status) = tag(text, "status") {
            self.end(id, status, tag(text, "summary"));
        } else if let Some(event) = tag(text, "event") {
            if let Some(how) = watch_end(event) {
                self.end(id, how, Some(event));
            } else if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                t.events += 1;
                t.latest = Some(clip(event));
            }
        }
    }

    /// Marks a task ended, the first time only.
    fn end(&mut self, id: &str, how: &str, said: Option<&str>) {
        if let Some(t) = self
            .tasks
            .iter_mut()
            .find(|t| t.id == id && t.ended.is_none())
        {
            t.ended = Some(how.to_string());
            if let Some(said) = said {
                t.latest = Some(clip(said));
            }
        }
    }

    fn trim(&mut self) {
        while self.tasks.len() > KEEP {
            let Some(i) = self.tasks.iter().position(|t| t.ended.is_some()) else {
                break;
            };
            self.tasks.remove(i);
        }
    }
}

/// How a watch ended, from the bracketed event Claude Code writes then.
fn watch_end(event: &str) -> Option<&'static str> {
    let rest = event.strip_prefix("[Monitor ")?;
    Some(if rest.starts_with("expired") {
        "expired"
    } else if rest.starts_with("timed out") {
        "timed out"
    } else {
        "stopped"
    })
}

/// The text of `<name>…</name>` in a notification.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = text.find(&open)? + open.len();
    let len = text[start..].find(&format!("</{name}>"))?;
    Some(text[start..start + len].trim())
}

fn blocks(r: &Value) -> impl Iterator<Item = &Value> {
    r.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn clip(s: &str) -> String {
    let s = s.trim();
    match s.char_indices().nth(TEXT_MAX) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Whether a process with these arguments runs `command`: Claude Code runs each through bash, as
/// `eval '<command>'` (single quotes inside written `'"'"'`).
pub fn runs(command: &str, args: &[String]) -> bool {
    if command.is_empty() {
        return false;
    }
    let marker = format!("eval '{}'", command.replace('\'', r#"'"'"'"#));
    args.iter().any(|a| a.contains(&marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A file of its own for each test, in the system's temporary folder.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mobimux-tasks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn log_of(lines: &[Value]) -> TaskLog {
        let path = scratch(&format!("{}.jsonl", lines.len()));
        let mut f = File::create(&path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        let mut log = TaskLog::default();
        log.update(&path);
        log
    }

    fn call(id: &str, name: &str, input: Value) -> Value {
        serde_json::json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": id, "name": name, "input": input}]}})
    }

    fn result(id: &str, at: &str, tur: Value) -> Value {
        serde_json::json!({"type": "user", "timestamp": at, "toolUseResult": tur,
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]}})
    }

    fn note(body: &str) -> Value {
        serde_json::json!({"type": "queue-operation", "operation": "enqueue",
            "content": format!("<task-notification>\n{body}\n</task-notification>")})
    }

    #[test]
    fn a_shell_and_a_watch_start_report_and_end() {
        let log = log_of(&[
            call(
                "t1",
                "Bash",
                serde_json::json!({"command": "make test", "description": "Run the tests", "run_in_background": true}),
            ),
            result(
                "t1",
                "2026-12-05T22:00:00.000Z",
                serde_json::json!({"backgroundTaskId": "b1", "backgroundOutputPath": "/x"}),
            ),
            call(
                "t2",
                "Monitor",
                serde_json::json!({"command": "tail -f log", "description": "errors in log"}),
            ),
            result(
                "t2",
                "2026-12-05T22:01:00.000Z",
                serde_json::json!({"taskId": "b2", "timeoutMs": 1800000}),
            ),
            call("t3", "Bash", serde_json::json!({"command": "ls"})),
            result(
                "t3",
                "2026-12-05T22:02:00.000Z",
                serde_json::json!({"stdout": "a"}),
            ),
            note(
                "<task-id>b2</task-id>\n<summary>Monitor event: \"errors in log\"</summary>\n<event>ERROR one</event>",
            ),
            note(
                "<task-id>b2</task-id>\n<summary>Monitor event: \"errors in log\"</summary>\n<event>ERROR two</event>",
            ),
            note(
                "<task-id>b1</task-id>\n<status>failed</status>\n<summary>Background command \"Run the tests\" failed with exit code 2</summary>",
            ),
        ]);
        let t = log.tasks();
        assert_eq!(t.len(), 2, "a call that ran in the foreground is no task");
        assert_eq!(
            (t[0].kind, t[0].description.as_str(), t[0].started),
            ("shell", "Run the tests", 1796508000)
        );
        assert_eq!(t[0].ended.as_deref(), Some("failed"));
        assert_eq!(
            t[0].latest.as_deref(),
            Some("Background command \"Run the tests\" failed with exit code 2")
        );
        assert_eq!(
            (t[1].kind, t[1].ended.as_deref(), t[1].events),
            ("monitor", None, 2)
        );
        assert_eq!(t[1].latest.as_deref(), Some("ERROR two"));
        assert_eq!(t[1].tool_use_id, "t2");
    }

    #[test]
    fn a_watch_ends_by_expiring_or_being_stopped() {
        let start = |n: &str| {
            [
                call(
                    &format!("c{n}"),
                    "Monitor",
                    serde_json::json!({"command": "x", "description": "d"}),
                ),
                result(
                    &format!("c{n}"),
                    "2026-12-05T22:00:00Z",
                    serde_json::json!({"taskId": format!("m{n}")}),
                ),
            ]
        };
        let mut lines: Vec<Value> = ["1", "2", "3"].iter().flat_map(|n| start(n)).collect();
        lines.push(note("<task-id>m1</task-id>\n<event>[Monitor expired after 30m with no events delivered.]</event>"));
        lines.push(call("s", "TaskStop", serde_json::json!({"task_id": "m2"})));
        lines.push(result(
            "s",
            "2026-12-05T22:05:00Z",
            serde_json::json!({"message": "Successfully stopped task: m2"}),
        ));
        lines.push(note(
            "<task-id>m3</task-id>\n<event>[Monitor timed out — re-arm if needed.]</event>",
        ));
        let log = log_of(&lines);
        let ended: Vec<_> = log.tasks().iter().map(|t| t.ended.as_deref()).collect();
        assert_eq!(ended, [Some("expired"), Some("stopped"), Some("timed out")]);
        assert_eq!(log.tasks()[0].events, 0, "the end is no event");
    }

    #[test]
    fn reading_goes_on_from_where_it_stopped_and_waits_for_whole_lines() {
        let path = scratch("partial.jsonl");
        let mut f = File::create(&path).unwrap();
        writeln!(
            f,
            "{}",
            call(
                "t1",
                "Monitor",
                serde_json::json!({"command": "x", "description": "d"})
            )
        )
        .unwrap();
        let tail = result(
            "t1",
            "2026-12-05T22:00:00Z",
            serde_json::json!({"taskId": "m1"}),
        )
        .to_string();
        write!(f, "{}", &tail[..20]).unwrap();
        f.flush().unwrap();
        let mut log = TaskLog::default();
        log.update(&path);
        assert!(log.tasks().is_empty());
        writeln!(f, "{}", &tail[20..]).unwrap();
        f.flush().unwrap();
        log.update(&path);
        assert_eq!(log.tasks().len(), 1);
    }

    #[test]
    fn its_process_is_found_by_the_command_claude_code_evaluates() {
        let command = "cd /x\necho 'hi' && sleep 9";
        let args = |inner: &str| {
            vec![
                "/bin/bash".to_string(),
                "-c".to_string(),
                format!("source snap.sh && eval '{inner}' && pwd -P >| /tmp/cwd"),
            ]
        };
        assert!(runs(
            command,
            &args(
                r#"cd /x
echo '"'"'hi'"'"' && sleep 9"#
            )
        ));
        assert!(!runs(command, &args("cd /x\necho 'hi' && sleep 9 && more")));
        assert!(!runs("", &args("")));
    }
}
