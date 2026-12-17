//! Ephemeral read-only asides driven through `pi --mode rpc`.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::agents::kit::{api_error, one_line, str_field, truncate};
use crate::agents::{AsideCommand, AsideSession, AsideStart, Ev, Usage, stamp};
use crate::connector::{AsideMode, State};

use super::transcript;

/// Dialog methods in pi's RPC extension UI subprotocol that block until a client responds.
const DIALOG_UI_METHODS: &[&str] = &["select", "confirm", "input", "editor"];

/// Builds `pi --mode rpc` arguments for a read-only ephemeral aside.
pub(super) fn command(start: &AsideStart<'_>) -> Option<AsideCommand> {
    let mut args = vec!["--mode".to_string(), "rpc".to_string()];
    match start.mode {
        AsideMode::Turn | AsideMode::Summary => {
            args.push("--no-session".to_string());
            if let Some(model) = start.model {
                let full = start
                    .provider
                    .map_or_else(|| model.to_string(), |p| format!("{p}/{model}"));
                args.extend(["--model".to_string(), full]);
            }
        }
        AsideMode::Fork => {
            let source = start.transcript.to_str()?.to_string();
            let dir = start.scratch_dir.to_str()?.to_string();
            // pi rejects `--fork` combined with `--no-session`, so keep the ephemeral fork file
            // inside mobimux's private scratch folder and delete it when the aside closes.
            args.extend([
                "--fork".to_string(),
                source,
                "--session-dir".to_string(),
                dir,
            ]);
        }
    }
    args.extend(["--tools".to_string(), "read,grep,find,ls".to_string()]);
    Some(AsideCommand {
        args,
        env: Vec::new(),
    })
}

pub(super) struct PiAsideSession {
    events: Vec<Ev>,
    epoch: u64,
    state: State,
    usage: Usage,
    thinking_buf: String,
    thinking: Option<String>,
    failed: Option<String>,
    /// User prompt already appended locally when sent, so pi's `message_end` echo does not dupe it.
    pending_user: Option<String>,
    /// Context window reported by `get_state` or `set_model`.
    reported_window: Option<u64>,
    /// Latest RPC command response `(id, success, error)` for synchronous setup/reset waits.
    last_response: Option<(String, bool, Option<String>)>,
}

impl Default for PiAsideSession {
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
            reported_window: None,
            last_response: None,
        }
    }
}

impl PiAsideSession {
    fn apply_model_object(&mut self, model: &Value) {
        if let Some(id) = str_field(model, "id") {
            self.usage.model = Some(id.to_string());
        }
        if let Some(provider) = str_field(model, "provider") {
            self.usage.provider = Some(provider.to_string());
        }
        if let Some(win) = model.get("contextWindow").and_then(Value::as_u64)
            && win > 0
        {
            self.reported_window = Some(win);
            self.usage.window = Some(win);
        }
    }

    fn handle_message_update(&mut self, v: &Value) {
        let Some(ev) = v.get("assistantMessageEvent") else {
            return;
        };
        match str_field(ev, "type") {
            Some("thinking_start") => {
                self.thinking_buf.clear();
            }
            Some("thinking_delta") => {
                let delta = str_field(ev, "delta").unwrap_or("");
                if !delta.is_empty() && self.thinking_buf.len() < 1024 {
                    self.thinking_buf.push_str(delta);
                    let excerpt = self.thinking_buf.trim();
                    if !excerpt.is_empty() {
                        self.thinking = Some(truncate(excerpt, 240));
                    }
                }
            }
            Some("text_start") | Some("text_delta") | Some("toolcall_start") => {
                self.thinking = None;
            }
            _ => {}
        }
    }

    fn handle_message_end(&mut self, v: &Value) {
        let Some(msg) = v.get("message") else {
            return;
        };
        let role = str_field(msg, "role").unwrap_or("");
        let at = msg.get("timestamp").and_then(Value::as_i64);
        match role {
            "user" => {
                let mut parsed = transcript::message_events(msg);
                stamp(&mut parsed, at.or_else(|| Some(now_millis())));
                if let [Ev::User { text, .. }] = parsed.as_slice()
                    && self
                        .pending_user
                        .as_deref()
                        .is_some_and(|pending| pending.trim() == text.trim())
                {
                    self.pending_user = None;
                    return;
                }
                self.events.extend(parsed);
            }
            "assistant" => {
                let mut parsed = transcript::message_events(msg);
                stamp(&mut parsed, at.or_else(|| Some(now_millis())));
                if let Some(err) = parsed.iter().rev().find_map(|ev| match ev {
                    Ev::Error { text, .. } => Some(text.clone()),
                    _ => None,
                }) {
                    self.failed = Some(err);
                }
                self.events.extend(parsed);
                self.thinking = None;
                self.thinking_buf.clear();
                if let Some((tokens, cost, provider, model)) = transcript::reply_usage(v) {
                    self.usage.total = self.usage.total.plus(tokens);
                    self.usage.requests += 1;
                    self.usage.context = Some(tokens.context());
                    if let Some(c) = cost {
                        *self.usage.cost.get_or_insert(0.0) += c;
                    }
                    self.usage.provider = Some(provider);
                    self.usage.model = Some(model);
                    if let Some(win) = self.reported_window {
                        self.usage.window = Some(win);
                    }
                }
            }
            "toolResult" | "bashExecution" => {
                let mut parsed = transcript::message_events(msg);
                stamp(&mut parsed, at.or_else(|| Some(now_millis())));
                self.events.extend(parsed);
            }
            _ => {}
        }
    }
}

impl AsideSession for PiAsideSession {
    fn seed(&mut self, events: Vec<Ev>) {
        self.events = events;
        self.epoch += 1;
    }

    fn init_lines(&self) -> Vec<String> {
        vec![json!({"id": "init-state", "type": "get_state"}).to_string()]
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

    fn encode_prompt(&self, id: &str, text: &str, working: bool) -> Vec<String> {
        let kind = if working { "steer" } else { "prompt" };
        vec![json!({"id": id, "type": kind, "message": text}).to_string()]
    }

    fn encode_interrupt(&self, id: &str) -> Vec<String> {
        vec![
            json!({"id": format!("{id}-clear"), "type": "clear_queue"}).to_string(),
            json!({"id": id, "type": "abort"}).to_string(),
        ]
    }

    fn encode_set_model(&mut self, id: &str, model: &str) -> Option<Vec<String>> {
        let (provider, model_id) = model.trim().split_once('/')?;
        if provider.is_empty() || model_id.is_empty() {
            return None;
        }
        Some(vec![
            json!({
                "id": id,
                "type": "set_model",
                "provider": provider,
                "modelId": model_id,
            })
            .to_string(),
        ])
    }

    fn encode_reset(&mut self, id: &str) -> Option<(Vec<String>, String)> {
        Some((
            vec![json!({"id": id, "type": "new_session"}).to_string()],
            id.to_string(),
        ))
    }

    fn encode_headless_setup(
        &mut self,
        id_prefix: &str,
        model: Option<&str>,
        thinking: Option<&str>,
    ) -> Vec<(String, String)> {
        let mut steps = Vec::new();
        if let Some(m) = model {
            let id = format!("{id_prefix}-model");
            if let Some(encoded) = self.encode_set_model(&id, m) {
                for line in encoded {
                    steps.push((line, id.clone()));
                }
            }
        }
        if let Some(level) = thinking {
            let id = format!("{id_prefix}-thinking");
            steps.push((
                json!({
                    "id": id,
                    "type": "set_thinking_level",
                    "level": level,
                })
                .to_string(),
                id,
            ));
        }
        steps
    }

    fn reset_turn(&mut self) {
        self.events.clear();
        self.state = State::Idle;
        self.thinking_buf.clear();
        self.thinking = None;
        self.failed = None;
        self.pending_user = None;
        self.last_response = None;
    }

    fn last_response(&self) -> Option<(&str, bool, Option<&str>)> {
        self.last_response
            .as_ref()
            .map(|(id, ok, err)| (id.as_str(), *ok, err.as_deref()))
    }

    fn feed(&mut self, line: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match str_field(&v, "type") {
            Some("agent_start") | Some("turn_start") => {
                self.state = State::Working;
                self.failed = None;
            }
            Some("agent_settled") => {
                self.state = State::Idle;
                self.thinking = None;
                self.thinking_buf.clear();
            }
            Some("message_update") => self.handle_message_update(&v),
            Some("message_end") => self.handle_message_end(&v),
            Some("response") => {
                let cmd = str_field(&v, "command").unwrap_or("");
                let ok = v.get("success").and_then(Value::as_bool).unwrap_or(false);
                if let Some(id) = str_field(&v, "id") {
                    self.last_response = Some((
                        id.to_string(),
                        ok,
                        str_field(&v, "error").map(str::to_string),
                    ));
                }
                if ok {
                    match cmd {
                        "get_state" => {
                            if let Some(model) = v.get("data").and_then(|d| d.get("model")) {
                                self.apply_model_object(model);
                            }
                        }
                        "set_model" => {
                            if let Some(model) = v.get("data") {
                                self.apply_model_object(model);
                                if let Some(id) = self.usage.model.as_deref() {
                                    self.events.push(Ev::Status {
                                        text: format!("Model: {id}"),
                                    });
                                }
                            }
                        }
                        "prompt"
                            if v.get("data").and_then(|d| str_field(d, "disposition"))
                                == Some("handled") =>
                        {
                            self.state = State::Idle;
                        }
                        _ => {}
                    }
                } else if let Some(err) = str_field(&v, "error") {
                    let readable = api_error(err);
                    self.failed = Some(readable.clone());
                    self.events.push(Ev::Error {
                        text: readable,
                        raw: Some(err.to_string()),
                    });
                    if matches!(cmd, "prompt" | "steer") {
                        self.state = State::Idle;
                    }
                }
            }
            Some("extension_ui_request") => {
                let method = str_field(&v, "method").unwrap_or("");
                if DIALOG_UI_METHODS.contains(&method)
                    && let Some(id) = str_field(&v, "id")
                {
                    return vec![
                        json!({
                            "type": "extension_ui_response",
                            "id": id,
                            "cancelled": true,
                        })
                        .to_string(),
                    ];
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
    fn builds_rpc_commands_for_turn_summary_and_fork() {
        let start = AsideStart {
            mode: AsideMode::Turn,
            transcript: Path::new("/sessions/main.jsonl"),
            model: Some("fast-model"),
            provider: Some("example-ai"),
            parent_pid: None,
            scratch_dir: Path::new("/tmp/aside-1"),
        };
        let cmd = command(&start).unwrap();
        assert_eq!(
            cmd.args,
            [
                "--mode",
                "rpc",
                "--no-session",
                "--model",
                "example-ai/fast-model",
                "--tools",
                "read,grep,find,ls",
            ]
        );

        let fork = AsideStart {
            mode: AsideMode::Fork,
            ..start
        };
        let cmd = command(&fork).unwrap();
        assert_eq!(
            cmd.args,
            [
                "--mode",
                "rpc",
                "--fork",
                "/sessions/main.jsonl",
                "--session-dir",
                "/tmp/aside-1",
                "--tools",
                "read,grep,find,ls",
            ]
        );
    }

    #[test]
    fn streams_thinking_appends_replies_dedups_user_prompt_and_cancels_ui_dialogs() {
        let mut s = PiAsideSession::default();
        s.record_user_prompt("Aside: question");
        assert_eq!(s.state(), State::Working);
        assert_eq!(s.events().len(), 1);
        let initial_epoch = s.epoch();

        // State response sets window/model.
        s.feed(
            r#"{"id":"init-state","type":"response","command":"get_state","success":true,"data":{"model":{"id":"fast-model","provider":"example-ai","contextWindow":1000000}}}"#,
        );
        assert_eq!(s.usage().window, Some(1_000_000));

        // Echoed user prompt does not duplicate the locally recorded one.
        s.feed(r#"{"type":"agent_start"}"#);
        s.feed(
            r#"{"type":"message_end","message":{"role":"user","content":"Aside: question","timestamp":1000}}"#,
        );
        assert_eq!(s.events().len(), 1);

        // Streaming thinking updates the typing bubble without rewriting earlier events.
        s.feed(
            r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"checking census"}}"#,
        );
        assert_eq!(s.thinking(), Some("checking census"));
        assert_eq!(s.epoch(), initial_epoch);

        // Authoritative message_end appends cleanly and updates usage.
        s.feed(
            r#"{"type":"message_end","message":{"role":"assistant","provider":"example-ai","model":"fast-model","content":[{"type":"text","text":"The 2021 census counted 75,000."}],"usage":{"input":100,"output":20,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.01}},"timestamp":2000}}"#,
        );
        assert_eq!(s.events().len(), 2);
        assert_eq!(s.epoch(), initial_epoch);
        assert!(matches!(
            &s.events()[1],
            Ev::Assistant { text, .. } if text == "The 2021 census counted 75,000."
        ));
        assert_eq!(s.usage().total.output, 20);
        assert_eq!(s.usage().context, Some(120));

        // Blocking extension dialog gets an immediate cancel reply.
        let replies = s
            .feed(r#"{"type":"extension_ui_request","id":"u1","method":"confirm","title":"Run?"}"#);
        assert_eq!(replies.len(), 1);
        assert!(replies[0].contains(r#""cancelled":true"#));
        assert!(replies[0].contains(r#""id":"u1""#));

        // Settling moves the aside back to Idle.
        s.feed(r#"{"type":"agent_settled","aborted":false}"#);
        assert_eq!(s.state(), State::Idle);
    }

    #[test]
    fn encodes_prompt_steer_interrupt_and_set_model() {
        let mut s = PiAsideSession::default();
        assert!(s.encode_prompt("p1", "hi", false)[0].contains(r#""type":"prompt""#));
        assert!(s.encode_prompt("p2", "wait", true)[0].contains(r#""type":"steer""#));
        let intr = s.encode_interrupt("i1");
        assert_eq!(intr.len(), 2);
        assert!(intr[0].contains(r#""type":"clear_queue""#));
        assert!(intr[1].contains(r#""type":"abort""#));
        let model = s.encode_set_model("m1", "example-ai/sonnet").unwrap();
        assert!(model[0].contains(r#""provider":"example-ai""#));
        assert!(model[0].contains(r#""modelId":"sonnet""#));
        assert!(s.encode_set_model("m2", "bare-model").is_none());

        let (reset_lines, reset_id) = s.encode_reset("r1").unwrap();
        assert_eq!(reset_id, "r1");
        assert!(reset_lines[0].contains(r#""type":"new_session""#));

        let steps = s.encode_headless_setup("s1", Some("example-ai/fast"), Some("off"));
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].1, "s1-model");
        assert!(steps[0].0.contains(r#""type":"set_model""#));
        assert_eq!(steps[1].1, "s1-thinking");
        assert!(steps[1].0.contains(r#""type":"set_thinking_level""#));
        assert!(steps[1].0.contains(r#""level":"off""#));
    }
}
