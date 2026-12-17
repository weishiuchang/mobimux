//! Ephemeral read-only asides driven through Claude Code's `stream-json` stdio protocol.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::agents::kit::{api_error, one_line, str_field, truncate};
use crate::agents::{AsideCommand, AsideSession, AsideStart, Ev, Tokens, Usage, stamp};
use crate::connector::{AsideMode, State};
use crate::procs;

use super::transcript;

/// Builds `claude -p --input-format stream-json --output-format stream-json` arguments for a
/// read-only ephemeral aside.
pub(super) fn command(start: &AsideStart<'_>) -> Option<AsideCommand> {
    let mut args = vec![
        "-p".to_string(),
        "--input-format".to_string(),
        "stream-json".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--include-partial-messages".to_string(),
        "--no-session-persistence".to_string(),
        "--permission-mode".to_string(),
        "plan".to_string(),
        "--permission-prompts".to_string(),
        "none".to_string(),
    ];
    match start.mode {
        AsideMode::Turn | AsideMode::Summary => {
            if let Some(model) = start.model {
                args.extend(["--model".to_string(), model.to_string()]);
            }
        }
        AsideMode::Fork => {
            let session = start.transcript.file_stem()?.to_str()?.to_string();
            args.extend([
                "--resume".to_string(),
                session,
                "--fork-session".to_string(),
            ]);
        }
    }
    let env = start
        .parent_pid
        .and_then(|pid| procs::env_var(pid, "CLAUDE_CONFIG_DIR"))
        .map(|d| vec![("CLAUDE_CONFIG_DIR".to_string(), d)])
        .unwrap_or_default();
    Some(AsideCommand { args, env })
}

pub(super) struct ClaudeAsideSession {
    events: Vec<Ev>,
    epoch: u64,
    state: State,
    usage: Usage,
    thinking_buf: String,
    thinking: Option<String>,
    failed: Option<String>,
    pending_user: Option<String>,
    replies: HashMap<String, Tokens>,
    /// Requested model name keyed by control request id, applied when `control_response` succeeds.
    pending_model: HashMap<String, String>,
}

impl Default for ClaudeAsideSession {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            epoch: 0,
            state: State::Idle,
            usage: Usage::default(),
            thinking_buf: String::new(),
            thinking: None,
            failed: None,
            pending_user: None,
            replies: HashMap::new(),
            pending_model: HashMap::new(),
        }
    }
}

impl ClaudeAsideSession {
    fn count_assistant_usage(&mut self, v: &Value) {
        let Some(m) = v.get("message") else {
            return;
        };
        let (Some(u), Some(model)) = (m.get("usage"), str_field(m, "model")) else {
            return;
        };
        if model == "<synthetic>" {
            return;
        }
        let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
        let t = Tokens {
            input: n("input_tokens"),
            cache_read: n("cache_read_input_tokens"),
            cache_write: n("cache_creation_input_tokens"),
            output: n("output_tokens"),
        };
        let id = str_field(m, "id")
            .or(str_field(v, "uuid"))
            .unwrap_or_default()
            .to_string();
        match self.replies.insert(id, t) {
            Some(old) => self.usage.total = self.usage.total.minus(old).plus(t),
            None => {
                self.usage.total = self.usage.total.plus(t);
                self.usage.requests += 1;
            }
        }
        self.usage.context = Some(t.context());
        self.usage.model = Some(model.to_string());
        self.usage.window = transcript::window(model, str_field(v, "requestedModel"));
    }

    fn handle_stream_event(&mut self, v: &Value) {
        let Some(ev) = v.get("event") else {
            return;
        };
        match str_field(ev, "type") {
            Some("message_start") => {
                self.state = State::Working;
                self.thinking_buf.clear();
                if let Some(model) = ev.get("message").and_then(|m| str_field(m, "model"))
                    && model != "<synthetic>"
                {
                    self.usage.model = Some(model.to_string());
                    self.usage.window = transcript::window(model, None);
                }
            }
            Some("content_block_start") => {
                if ev.get("content_block").and_then(|b| str_field(b, "type")) == Some("thinking") {
                    self.thinking_buf.clear();
                } else {
                    self.thinking = None;
                }
            }
            Some("content_block_delta") => {
                let Some(delta) = ev.get("delta") else {
                    return;
                };
                match str_field(delta, "type") {
                    Some("thinking_delta") => {
                        let chunk = str_field(delta, "thinking").unwrap_or("");
                        if !chunk.is_empty() && self.thinking_buf.len() < 1024 {
                            self.thinking_buf.push_str(chunk);
                            let excerpt = self.thinking_buf.trim();
                            if !excerpt.is_empty() {
                                self.thinking = Some(truncate(excerpt, 240));
                            }
                        }
                    }
                    Some("text_delta") => {
                        self.thinking = None;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl AsideSession for ClaudeAsideSession {
    fn seed(&mut self, events: Vec<Ev>) {
        self.events = events;
        self.epoch += 1;
    }

    fn record_user_prompt(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.events.push(Ev::User {
            text: trimmed.to_string(),
            at: Some(now_millis()),
        });
        self.pending_user = Some(trimmed.to_string());
        self.state = State::Working;
        self.failed = None;
        self.thinking = None;
        self.thinking_buf.clear();
    }

    fn encode_prompt(&self, _id: &str, text: &str, _working: bool) -> Vec<String> {
        vec![
            json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": text,
                },
            })
            .to_string(),
        ]
    }

    fn encode_interrupt(&self, id: &str) -> Vec<String> {
        vec![
            json!({
                "type": "control_request",
                "request_id": id,
                "request": { "subtype": "interrupt" },
            })
            .to_string(),
        ]
    }

    fn encode_set_model(&mut self, id: &str, model: &str) -> Option<Vec<String>> {
        let model = model.trim();
        if model.is_empty() {
            return None;
        }
        self.pending_model.insert(id.to_string(), model.to_string());
        Some(vec![
            json!({
                "type": "control_request",
                "request_id": id,
                "request": { "subtype": "set_model", "model": model },
            })
            .to_string(),
        ])
    }

    fn feed(&mut self, line: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match str_field(&v, "type") {
            Some("stream_event") => self.handle_stream_event(&v),
            Some("assistant") => {
                self.count_assistant_usage(&v);
                let mut parsed = transcript::record_events(&v);
                stamp(&mut parsed, Some(now_millis()));
                if let Some(err) = parsed.iter().rev().find_map(|ev| match ev {
                    Ev::Error { text, .. } => Some(text.clone()),
                    _ => None,
                }) {
                    self.failed = Some(err);
                }
                self.events.extend(parsed);
                self.thinking = None;
                self.thinking_buf.clear();
            }
            Some("user") => {
                let mut parsed = transcript::record_events(&v);
                stamp(&mut parsed, Some(now_millis()));
                for ev in parsed {
                    if let Ev::User { ref text, .. } = ev
                        && self
                            .pending_user
                            .as_deref()
                            .is_some_and(|pending| pending.trim() == text.trim())
                    {
                        self.pending_user = None;
                        continue;
                    }
                    self.events.push(ev);
                }
            }
            Some("result") => {
                self.state = State::Idle;
                self.thinking = None;
                self.thinking_buf.clear();
                if let Some(cost) = v.get("total_cost_usd").and_then(Value::as_f64)
                    && cost > 0.0
                {
                    self.usage.cost = Some(cost);
                }
                if v.get("is_error").and_then(Value::as_bool) == Some(true) {
                    let raw = v
                        .get("errors")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(Value::as_str)
                        .or_else(|| str_field(&v, "result"))
                        .unwrap_or("The request failed");
                    let readable = api_error(raw);
                    if self.failed.as_deref() != Some(readable.as_str()) {
                        self.failed = Some(readable.clone());
                        self.events.push(Ev::Error {
                            text: readable,
                            raw: Some(raw.to_string()),
                        });
                    }
                }
            }
            Some("control_request") => {
                // Deny any unexpected permission prompt immediately so read-only asides never hang.
                if let Some(id) = str_field(&v, "request_id") {
                    return vec![
                        json!({
                            "type": "control_response",
                            "response": {
                                "subtype": "success",
                                "request_id": id,
                                "response": {
                                    "behavior": "deny",
                                    "message": "Asides are read-only",
                                },
                            },
                        })
                        .to_string(),
                    ];
                }
            }
            Some("control_response") => {
                if let Some(resp) = v.get("response")
                    && str_field(resp, "subtype") == Some("success")
                    && let Some(id) = str_field(resp, "request_id")
                    && let Some(model) = self.pending_model.remove(id)
                {
                    self.usage.model = Some(model.clone());
                    self.events.push(Ev::Status {
                        text: format!("Model: {model}"),
                    });
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn exited(&mut self, status: Option<i32>, stderr: &str) {
        self.state = State::Idle;
        self.thinking = None;
        self.thinking_buf.clear();
        if status.is_some_and(|code| code != 0) && self.failed.is_none() {
            let detail = one_line(stderr.trim());
            let text = if detail.is_empty() {
                format!("Aside process exited (status {})", status.unwrap_or(-1))
            } else {
                api_error(&detail)
            };
            self.failed = Some(text.clone());
            self.events.push(Ev::Error {
                text,
                raw: (!detail.is_empty()).then_some(detail),
            });
        }
    }

    fn events(&self) -> &[Ev] {
        &self.events
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn state(&self) -> State {
        self.state
    }

    fn usage(&self) -> &Usage {
        &self.usage
    }

    fn thinking(&self) -> Option<&str> {
        self.thinking.as_deref()
    }

    fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn builds_stream_json_commands_for_turn_and_fork() {
        let start = AsideStart {
            mode: AsideMode::Turn,
            transcript: Path::new("/cfg/projects/p/abc-123.jsonl"),
            model: Some("sonnet"),
            provider: None,
            parent_pid: None,
            scratch_dir: Path::new("/tmp/aside-1"),
        };
        let cmd = command(&start).unwrap();
        assert!(cmd.args.contains(&"--input-format".to_string()));
        assert!(cmd.args.contains(&"stream-json".to_string()));
        assert!(cmd.args.contains(&"--no-session-persistence".to_string()));
        assert!(cmd.args.contains(&"--permission-mode".to_string()));
        assert!(cmd.args.contains(&"plan".to_string()));
        assert!(cmd.args.contains(&"--model".to_string()));
        assert!(cmd.args.contains(&"sonnet".to_string()));

        let fork = AsideStart {
            mode: AsideMode::Fork,
            ..start
        };
        let cmd = command(&fork).unwrap();
        assert!(cmd.args.contains(&"--resume".to_string()));
        assert!(cmd.args.contains(&"abc-123".to_string()));
        assert!(cmd.args.contains(&"--fork-session".to_string()));
    }

    #[test]
    fn streams_thinking_appends_assistant_and_denies_permission_requests() {
        let mut s = ClaudeAsideSession::default();
        s.record_user_prompt("Aside: explain");
        assert_eq!(s.state(), State::Working);
        let initial_epoch = s.epoch();

        s.feed(
            r#"{"type":"stream_event","event":{"type":"message_start","message":{"model":"claude-sonnet-4-6"}}}"#,
        );
        s.feed(
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"thinking"}}}"#,
        );
        s.feed(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"checking file"}}}"#,
        );
        assert_eq!(s.thinking(), Some("checking file"));
        assert_eq!(s.epoch(), initial_epoch);

        s.feed(
            r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"Short answer."}],"usage":{"input_tokens":50,"output_tokens":10}}}"#,
        );
        assert_eq!(s.events().len(), 2);
        assert_eq!(s.epoch(), initial_epoch);
        assert_eq!(s.usage().total.output, 10);
        assert_eq!(s.usage().window, Some(1_000_000));

        let replies = s.feed(
            r#"{"type":"control_request","request_id":"perm-1","request":{"subtype":"can_use_tool"}}"#,
        );
        assert_eq!(replies.len(), 1);
        assert!(replies[0].contains(r#""behavior":"deny""#));

        s.feed(r#"{"type":"result","is_error":false,"total_cost_usd":0.02}"#);
        assert_eq!(s.state(), State::Idle);
        assert_eq!(s.usage().cost, Some(0.02));
    }

    #[test]
    fn encodes_prompt_interrupt_and_set_model() {
        let mut s = ClaudeAsideSession::default();
        assert!(s.encode_prompt("p1", "hello", false)[0].contains(r#""type":"user""#));
        assert!(s.encode_interrupt("i1")[0].contains(r#""subtype":"interrupt""#));
        let model = s.encode_set_model("m1", "haiku").unwrap();
        assert!(model[0].contains(r#""subtype":"set_model""#));
        assert!(model[0].contains(r#""model":"haiku""#));
        s.feed(r#"{"type":"control_response","response":{"subtype":"success","request_id":"m1"}}"#);
        assert_eq!(s.usage().model.as_deref(), Some("haiku"));
    }
}
