//! Claude Code's transcript.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use serde_json::Value;

use crate::agents::kit::{
    api_error, content_text, diff, first_string, one_line, pretty_input, result, str_field,
    truncate,
};
use crate::agents::{Ev, INTERRUPTED, Tokens, Transcript, Turns, Usage, utc_millis};

/// How the summary that replaces a compacted conversation begins.
const COMPACT_SUMMARY_START: &str = "This session is being continued from a previous conversation";

/// Reads Claude Code's JSONL transcript. It only ever grows, so events are appended.
///
/// Messages come as `user` and `assistant` records, and also as `api-request-blob` records: the
/// messages of each request to the model, stored once per distinct content. Some stretches of a
/// transcript (after some compactions) hold only the blobs. A block already shown from either
/// kind of record is not shown again.
#[derive(Default)]
pub struct ClaudeTranscript {
    events: Vec<Ev>,
    seen: HashSet<u64>,
    /// Each reply's tokens by its message id: a reply's blocks come as several records, each
    /// repeating the usage so far.
    replies: HashMap<String, Tokens>,
    usage: Usage,
    turns: Turns,
    /// Whether this file's own conversation is a sidechain (a subagent's file), from its first
    /// reply: only its own replies say how full its context is.
    sidechain: Option<bool>,
    /// The title the user gave the conversation (`/rename`), and the one Claude Code made.
    custom_title: Option<String>,
    ai_title: Option<String>,
}

/// Where a message came from: a blob may repeat what a record showed, so a blob shows only what
/// is new, and its user messages carry no flags to tell prompts from Claude Code's own text.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Record,
    Blob,
}

impl Transcript for ClaudeTranscript {
    fn feed(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let before = self.events.len();
        self.take(&v);
        let at = str_field(&v, "timestamp").and_then(utc_millis);
        self.turns.saw(at, &self.events[before..], &self.usage);
        self.turns.fill(&mut self.usage);
    }

    fn events(&self) -> &[Ev] {
        &self.events
    }

    fn epoch(&self) -> u64 {
        0
    }

    fn usage(&self) -> &Usage {
        &self.usage
    }

    fn title(&self) -> Option<&str> {
        self.custom_title
            .as_deref()
            .or(self.ai_title.as_deref())
            .filter(|t| !t.trim().is_empty())
    }
}

impl ClaudeTranscript {
    /// Takes one record of the file.
    fn take(&mut self, v: &Value) {
        let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
        if str_field(v, "type") == Some("assistant") {
            self.count(v, flag("isSidechain"));
        }
        let content = v.get("message").and_then(|m| m.get("content"));
        match str_field(v, "type") {
            Some("user") if flag("isMeta") || flag("isCompactSummary") => {
                // Claude Code's own text: never shown, nor its copy in a blob. A compaction shows
                // as its boundary record.
                if let Some(c) = content {
                    self.mark_seen(c);
                }
            }
            Some("user") => self.user(content, Source::Record),
            Some("assistant") if flag("isApiErrorMessage") => {
                let text = content_text(content.unwrap_or(&Value::Null));
                if !text.trim().is_empty() {
                    self.events.push(Ev::Error {
                        text: api_error(&text),
                    });
                }
            }
            Some("assistant") => self.assistant(content),
            Some("custom-title") => {
                self.custom_title = str_field(v, "customTitle").map(str::to_string);
            }
            Some("ai-title") => self.ai_title = str_field(v, "aiTitle").map(str::to_string),
            Some("api-request-blob") => {
                let message = v.get("message");
                match message.and_then(|m| str_field(m, "role")) {
                    Some("user") => self.user(content, Source::Blob),
                    Some("assistant") => self.assistant(content),
                    _ => {}
                }
            }
            Some("system") => match str_field(v, "subtype") {
                Some("compact_boundary") => {
                    self.usage.compactions += 1;
                    self.usage.context = v
                        .get("compactMetadata")
                        .and_then(|m| m.get("postTokens"))
                        .and_then(Value::as_u64);
                    self.status("Conversation compacted")
                }
                Some("local_command") | Some("informational") => {
                    if let Some(text) = str_field(v, "content") {
                        self.user_text(text);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Counts a reply's tokens once, however many records repeat them.
    fn count(&mut self, v: &Value, sidechain: bool) {
        let Some(m) = v.get("message") else {
            return;
        };
        let (Some(u), Some(model)) = (m.get("usage"), str_field(m, "model")) else {
            return;
        };
        // Claude Code's own stand-in messages (errors, interruptions) were never requests.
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
        let u = &mut self.usage;
        match self.replies.insert(id, t) {
            Some(old) => u.total = u.total.minus(old).plus(t),
            None => {
                u.total = u.total.plus(t);
                u.requests += 1;
            }
        }
        if *self.sidechain.get_or_insert(sidechain) == sidechain {
            u.context = Some(t.context());
            if u.model.as_deref() != Some(model) {
                u.model = Some(model.to_string());
            }
            u.window = window(model, str_field(v, "requestedModel"));
        }
    }
}

/// A Claude model's context window, from Anthropic's model table
/// (<https://platform.claude.com/docs/en/about-claude/models/overview>): 1M tokens from the 4.6
/// models on, 200K before. Claude Code's `[1m]` suffix on the model asked for means 1M.
fn window(model: &str, requested: Option<&str>) -> Option<u64> {
    if requested.is_some_and(|r| r.ends_with("[1m]")) {
        return Some(1_000_000);
    }
    let rest = model.strip_prefix("claude-")?;
    // `claude-3-7-sonnet-…` and `claude-opus-4-5-2025…`: the first numbers are the version; a
    // date is not part of it.
    let mut nums = rest
        .split('-')
        .filter_map(|p| p.parse::<u32>().ok())
        .filter(|n| *n < 100);
    let major = nums.next()?;
    let minor = nums.next().unwrap_or(0);
    Some(if (major, minor) >= (4, 6) {
        1_000_000
    } else {
        200_000
    })
}

/// Identifies a content block, to show it only once.
fn block_key(b: &Value) -> Option<u64> {
    let mut h = DefaultHasher::new();
    match str_field(b, "type")? {
        "tool_use" => ("u", str_field(b, "id")?).hash(&mut h),
        "tool_result" => ("r", str_field(b, "tool_use_id")?).hash(&mut h),
        "text" => ("x", str_field(b, "text")?.trim()).hash(&mut h),
        "thinking" => ("t", str_field(b, "signature").or(str_field(b, "thinking"))?).hash(&mut h),
        _ => return None,
    }
    Some(h.finish())
}

fn blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) => vec![serde_json::json!({"type": "text", "text": s})],
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    }
}

impl ClaudeTranscript {
    /// Records the blocks as shown, and says whether this one is new.
    fn first_time(&mut self, b: &Value) -> bool {
        block_key(b).is_none_or(|k| self.seen.insert(k))
    }

    fn mark_seen(&mut self, content: &Value) {
        for b in blocks(content) {
            self.first_time(&b);
        }
    }

    fn user(&mut self, content: Option<&Value>, source: Source) {
        let Some(content) = content else {
            return;
        };
        for b in blocks(content) {
            if !self.first_time(&b) {
                continue;
            }
            match str_field(&b, "type") {
                Some("text") => {
                    let text = str_field(&b, "text").unwrap_or("");
                    // A compaction shows as its boundary record, not as its summary.
                    if source == Source::Record || !text.starts_with(COMPACT_SUMMARY_START) {
                        self.user_text(text);
                    }
                }
                Some("tool_result") => self.events.push(result(
                    str_field(&b, "tool_use_id").unwrap_or(""),
                    b.get("content").unwrap_or(&Value::Null),
                    b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                )),
                Some("image") => self.status("[image]"),
                _ => {}
            }
        }
    }

    fn assistant(&mut self, content: Option<&Value>) {
        let Some(Value::Array(blocks)) = content else {
            return;
        };
        for b in blocks {
            if !self.first_time(b) {
                continue;
            }
            match str_field(b, "type") {
                Some("text") => {
                    let text = str_field(b, "text").unwrap_or("").trim();
                    if !text.is_empty() {
                        self.events.push(Ev::Assistant {
                            text: text.to_string(),
                        });
                    }
                }
                Some("thinking") => {
                    let text = str_field(b, "thinking").unwrap_or("").trim();
                    if !text.is_empty() {
                        self.events.push(Ev::Thinking {
                            text: truncate(text, 6000),
                        });
                    }
                }
                Some("tool_use") => self.events.push(tool_event(b)),
                _ => {}
            }
        }
    }

    fn status(&mut self, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.events.push(Ev::Status {
                text: truncate(text, 1500),
            });
        }
    }

    /// User text carries Claude Code's markup for slash commands and their output.
    fn user_text(&mut self, raw: &str) {
        let text = strip_tag_blocks(raw, "system-reminder");
        let text = text.trim();
        if text.is_empty() || text.starts_with("<local-command-caveat>") {
            return;
        }
        if let Some(name) = tag_inner(text, "command-name") {
            let args = tag_inner(text, "command-args").unwrap_or("");
            let shown = format!("{} {}", name.trim(), args.trim());
            self.events.push(Ev::User {
                text: shown.trim().to_string(),
            });
            return;
        }
        if let Some(out) = tag_inner(text, "local-command-stdout") {
            self.status(&strip_ansi(out));
            return;
        }
        if text.starts_with("<task-notification>") {
            let summary = tag_inner(text, "summary").unwrap_or("Background task update");
            self.status(summary);
            return;
        }
        // `[Request interrupted by user]`, or `… for tool use]`.
        if text.starts_with("[Request interrupted") {
            self.status(INTERRUPTED);
            return;
        }
        self.events.push(Ev::User {
            text: text.to_string(),
        });
    }
}

fn tool_event(b: &Value) -> Ev {
    let name = str_field(b, "name").unwrap_or("tool").to_string();
    let input = b.get("input").cloned().unwrap_or(Value::Null);
    let s = |k: &str| str_field(&input, k).unwrap_or("");
    let summary = match name.as_str() {
        "Bash" => one_line(s("command")),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => s("file_path").to_string(),
        "Grep" | "Glob" => one_line(s("pattern")),
        "Task" | "Agent" => one_line(s("description")),
        "WebFetch" => s("url").to_string(),
        "WebSearch" => one_line(s("query")),
        "Skill" => s("skill").to_string(),
        "TodoWrite" => "Update the to-do list".to_string(),
        _ => first_string(&input),
    };
    let diff = match name.as_str() {
        "Edit" => Some(diff(s("file_path"), s("old_string"), s("new_string"))),
        "Write" => Some(diff(s("file_path"), "", s("content"))),
        "MultiEdit" => {
            let edits = input.get("edits").and_then(Value::as_array);
            let join = |k: &str| {
                edits
                    .into_iter()
                    .flatten()
                    .filter_map(|e| str_field(e, k))
                    .collect::<Vec<_>>()
                    .join("\n⋯\n")
            };
            Some(diff(
                s("file_path"),
                &join("old_string"),
                &join("new_string"),
            ))
        }
        _ => None,
    };
    Ev::Tool {
        id: str_field(b, "id").unwrap_or("").to_string(),
        input: if diff.is_some() {
            None
        } else {
            pretty_input(&input)
        },
        name,
        summary,
        diff,
    }
}

/// The text between `<tag>` and `</tag>`.
fn tag_inner<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&close)? + start;
    Some(&s[start..end])
}

/// Removes every `<tag>…</tag>` block.
fn strip_tag_blocks(s: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(&open) {
        out.push_str(&rest[..i]);
        match rest[i..].find(&close) {
            Some(j) => rest = &rest[i + j + close.len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Removes terminal colour sequences from command output.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_is_the_users_else_claude_codes() {
        let mut t = ClaudeTranscript::default();
        assert_eq!(t.title(), None);
        t.feed(r#"{"type":"ai-title","aiTitle":"Parser tests","sessionId":"s"}"#);
        assert_eq!(t.title(), Some("Parser tests"));
        t.feed(r#"{"type":"custom-title","customTitle":"my parser work","sessionId":"s"}"#);
        t.feed(r#"{"type":"ai-title","aiTitle":"Parser tests, again","sessionId":"s"}"#);
        assert_eq!(t.title(), Some("my parser work"));
    }

    fn feed(lines: &[&str]) -> Vec<Ev> {
        let mut t = ClaudeTranscript::default();
        for l in lines {
            t.feed(l);
        }
        t.events
    }

    fn reply(id: &str, model: &str, side: bool, (i, r, w, o): (u64, u64, u64, u64)) -> String {
        serde_json::json!({
            "type": "assistant", "isSidechain": side,
            "message": {"id": id, "model": model, "role": "assistant", "content": [],
                "usage": {"input_tokens": i, "cache_read_input_tokens": r,
                    "cache_creation_input_tokens": w, "output_tokens": o}}
        })
        .to_string()
    }

    #[test]
    fn counts_each_reply_once_and_sizes_the_context() {
        let mut t = ClaudeTranscript::default();
        t.feed(&reply("m1", "claude-opus-5-5", false, (10, 0, 1000, 5)));
        // The same reply's next block repeats its usage, with more output.
        t.feed(&reply("m1", "claude-opus-5-5", false, (10, 0, 1000, 50)));
        t.feed(&reply("m2", "claude-opus-5-5", false, (2, 1060, 30, 20)));
        // A subagent's reply in the same file counts but is not this context.
        t.feed(&reply("s1", "claude-haiku-5-5", true, (500, 0, 0, 9)));
        t.feed(&reply("e", "<synthetic>", false, (0, 0, 0, 0)));
        let u = t.usage();
        assert_eq!(u.requests, 3);
        assert_eq!(
            u.total,
            Tokens {
                input: 512,
                cache_read: 1060,
                cache_write: 1030,
                output: 79
            }
        );
        assert_eq!(u.context, Some(1112));
        assert_eq!(u.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(u.window, Some(1_000_000));
        assert_eq!(u.cost, None);
        t.feed(r#"{"type":"system","subtype":"compact_boundary","content":"x","compactMetadata":{"preTokens":1112,"postTokens":300}}"#);
        assert_eq!((t.usage().context, t.usage().compactions), (Some(300), 1));
    }

    #[test]
    fn counts_the_latest_turns() {
        let prompt = |text: &str| {
            serde_json::json!({"type": "user", "message": {"content": text}}).to_string()
        };
        let mut t = ClaudeTranscript::default();
        t.feed(&prompt("go"));
        t.feed(&reply("m1", "claude-opus-5-5", false, (10, 0, 1000, 5)));
        t.feed(&reply("m1", "claude-opus-5-5", false, (10, 0, 1000, 50)));
        // One reply in several records is one request.
        let turn = t.usage().turn.unwrap();
        assert_eq!((turn.tokens.context(), turn.requests), (1060, 1));
        assert_eq!(t.usage().previous_turn, None);
        t.feed(&prompt("more"));
        t.feed(&reply("m2", "claude-opus-5-5", false, (2, 1060, 30, 20)));
        let turn = t.usage().turn.unwrap();
        assert_eq!((turn.tokens.context(), turn.requests), (1112, 1));
        // From the context the turn began with to its latest reply's.
        assert_eq!(
            (turn.context_from, turn.context_to),
            (Some(1060), Some(1112))
        );
        assert_eq!(
            t.usage().previous_turn.map(|t| t.tokens.context()),
            Some(1060)
        );
        // Two prompts; Claude Code records no cost.
        assert_eq!((t.usage().turns, turn.cost), (2, None));
    }

    #[test]
    fn context_windows() {
        assert_eq!(window("claude-opus-5-5", None), Some(1_000_000));
        assert_eq!(window("claude-sonnet-4-6", None), Some(1_000_000));
        assert_eq!(window("claude-fable-5", None), Some(1_000_000));
        assert_eq!(window("claude-opus-4-5-20251101", None), Some(200_000));
        assert_eq!(window("claude-haiku-4-5", None), Some(200_000));
        assert_eq!(window("claude-3-7-sonnet-20250219", None), Some(200_000));
        assert_eq!(
            window("claude-sonnet-4-5", Some("claude-sonnet-4-5[1m]")),
            Some(1_000_000)
        );
        assert_eq!(window("gpt-5", None), None);
    }

    #[test]
    fn reads_prompts_answers_tools_and_results() {
        let ev = feed(&[
            r#"{"type":"user","message":{"role":"user","content":"hello <system-reminder>secret</system-reminder>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Running it."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test\n--all"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"ok"}],"is_error":false}]}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"hidden"}}"#,
            r#"{"type":"attachment","foo":1}"#,
            "not json",
        ]);
        assert_eq!(
            ev,
            vec![
                Ev::User {
                    text: "hello".into()
                },
                Ev::Thinking { text: "hmm".into() },
                Ev::Assistant {
                    text: "Running it.".into()
                },
                Ev::Tool {
                    id: "t1".into(),
                    name: "Bash".into(),
                    summary: "cargo test".into(),
                    input: Some("command: |\n  cargo test\n  --all".into()),
                    diff: None,
                },
                Ev::Result {
                    id: "t1".into(),
                    text: "ok".into(),
                    error: false
                },
            ]
        );
    }

    #[test]
    fn shows_slash_commands_and_their_output() {
        let ev = feed(&[
            r#"{"type":"user","message":{"content":"<command-name>/model</command-name>\n<command-args>opus</command-args>"}}"#,
            r#"{"type":"user","message":{"content":"<local-command-stdout>Set model to \u001b[1mopus\u001b[22m</local-command-stdout>"}}"#,
        ]);
        assert_eq!(
            ev,
            vec![
                Ev::User {
                    text: "/model opus".into()
                },
                Ev::Status {
                    text: "Set model to opus".into()
                },
            ]
        );
    }

    #[test]
    fn edits_become_diffs() {
        let ev = feed(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"e","name":"Edit","input":{"file_path":"/a.rs","old_string":"x","new_string":"y"}}]}}"#,
        ]);
        let Ev::Tool {
            diff: Some(d),
            input: None,
            summary,
            ..
        } = &ev[0]
        else {
            panic!("{ev:?}")
        };
        assert_eq!(summary, "/a.rs");
        assert_eq!((d.old.as_str(), d.new.as_str()), ("x", "y"));
    }

    #[test]
    fn reads_message_blobs_without_repeating_records() {
        let ev = feed(&[
            r#"{"type":"user","message":{"content":"first"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"api-request-blob","hash":"a","message":{"role":"user","content":"first"}}"#,
            r#"{"type":"api-request-blob","hash":"b","message":{"role":"assistant","content":[{"type":"text","text":"Done."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"api-request-blob","hash":"c","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"x"},{"type":"text","text":"<system-reminder>r</system-reminder>"}]}}"#,
            r#"{"type":"api-request-blob","hash":"d","message":{"role":"system","content":"You are"}}"#,
            r#"{"type":"api-request-blob","hash":"e","message":{"role":"user","content":"This session is being continued from a previous conversation that ran out of context."}}"#,
            r#"{"type":"api-request-blob","hash":"f","message":{"role":"assistant","content":[{"type":"text","text":"Next."}]}}"#,
        ]);
        let kinds: Vec<String> = ev
            .iter()
            .map(|e| {
                serde_json::to_value(e).unwrap()["k"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(kinds, ["user", "assistant", "tool", "result", "assistant"]);
    }

    #[test]
    fn meta_text_stays_hidden_in_blobs() {
        let ev = feed(&[
            r#"{"type":"user","isMeta":true,"message":{"content":"skill text"}}"#,
            r#"{"type":"api-request-blob","hash":"a","message":{"role":"user","content":[{"type":"text","text":"skill text"}]}}"#,
        ]);
        assert!(ev.is_empty());
    }
}
