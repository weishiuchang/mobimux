//! Claude Code's transcript.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::agents::kit::{
    api_error, content_text, diff, first_string, one_line, pretty_input, result, str_field,
    truncate,
};
use crate::agents::{
    Answered, Ev, INTERRUPTED, Tokens, Transcript, Turns, Usage, stamp, utc_millis,
};

/// Reads Claude Code's JSONL transcript: a tree of records, each naming its parent
/// (`parentUuid`; a compaction's boundary, `logicalParentUuid`). The conversation is the branch
/// that ends at the newest record: going back and editing a prompt starts another branch, and the
/// abandoned one stays in the file. A reply that calls several tools at once is itself a small
/// tree: its blocks and their results hang off one another as siblings, so they belong to the
/// conversation beside the branch.
///
/// Each record is decided as it comes: one that extends the conversation (its parent is shown and
/// has no shown child yet) or joins it (more of a shown reply, or results of shown calls) is
/// appended; any other starts the conversation over from it (`rebuild`).
#[derive(Default)]
pub struct ClaudeTranscript {
    events: Vec<Ev>,
    records: HashMap<String, Record>,
    /// Record ids in file order.
    order: Vec<String>,
    /// The records shown, the parents of shown records, and the shown replies (by message id)
    /// and tool calls: what a new record is checked against.
    shown: HashSet<String>,
    shown_parents: HashSet<String>,
    shown_replies: HashSet<String>,
    shown_calls: HashSet<String>,
    epoch: u64,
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

/// One record of the tree.
struct Record {
    parent: Option<String>,
    events: Vec<Ev>,
    /// The reply it is part of (an assistant record's message id), and the calls it makes.
    reply: Option<String>,
    calls: Vec<String>,
    /// The calls whose results it holds, when it holds nothing else.
    results: Vec<String>,
}

impl Transcript for ClaudeTranscript {
    fn feed(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match str_field(&v, "type") {
            Some("custom-title") => {
                self.custom_title = str_field(&v, "customTitle").map(str::to_string);
                return;
            }
            Some("ai-title") => {
                self.ai_title = str_field(&v, "aiTitle").map(str::to_string);
                return;
            }
            Some("assistant") => {
                let side = v.get("isSidechain").and_then(Value::as_bool) == Some(true);
                self.count(&v, side);
            }
            Some("system") if str_field(&v, "subtype") == Some("compact_boundary") => {
                self.usage.compactions += 1;
                self.usage.context = v
                    .get("compactMetadata")
                    .and_then(|m| m.get("postTokens"))
                    .and_then(Value::as_u64);
            }
            _ => {}
        }
        // `/model <alias>` names the model before the next reply records its full name.
        if str_field(&v, "type") == Some("user")
            && let Some(model) = model_command(&v)
        {
            self.usage.model = Some(model);
            self.usage.provider = None;
            // An alias does not name its context window; the next reply does.
            self.usage.window = None;
        }
        let at = str_field(&v, "timestamp").and_then(utc_millis);
        let mut events = record_events(&v);
        stamp(&mut events, at);
        // Every branch was paid for and worked on: its turns count.
        self.turns.saw(at, &events, &self.usage);
        self.turns.fill(&mut self.usage);
        // A record without an id has no place in the tree: it goes on the end.
        let Some(id) = str_field(&v, "uuid").map(str::to_string) else {
            self.events.extend(events);
            return;
        };
        if self.records.contains_key(&id) {
            return;
        }
        let message = v.get("message");
        let content = message.and_then(|m| m.get("content"));
        let assistant = str_field(&v, "type") == Some("assistant");
        let record = Record {
            parent: str_field(&v, "parentUuid")
                .or(str_field(&v, "logicalParentUuid"))
                .map(str::to_string),
            events,
            reply: assistant
                .then(|| message.and_then(|m| str_field(m, "id")).map(str::to_string))
                .flatten(),
            calls: if assistant {
                block_ids(content, "tool_use", "id")
            } else {
                Vec::new()
            },
            results: if str_field(&v, "type") == Some("user") {
                only_results(content)
            } else {
                Vec::new()
            },
        };
        let extends = match record.parent.as_deref() {
            Some(p) if self.records.contains_key(p) => {
                self.shown.contains(p) && (!self.shown_parents.contains(p) || self.joins(&record))
            }
            // A parent the file does not hold: the record goes on from there.
            Some(_) => true,
            // A root starts the conversation, or, after one, starts it over (back to the start).
            None => self.shown.is_empty(),
        };
        self.records.insert(id.clone(), record);
        self.order.push(id.clone());
        if extends {
            self.show(&id);
        } else {
            self.rebuild(&id);
        }
    }

    fn events(&self) -> &[Ev] {
        &self.events
    }

    fn epoch(&self) -> u64 {
        self.epoch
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
    /// Whether a record belongs beside a shown one: more blocks of a shown reply, or the results
    /// of shown calls.
    fn joins(&self, r: &Record) -> bool {
        r.reply
            .as_ref()
            .is_some_and(|m| self.shown_replies.contains(m))
            || (!r.results.is_empty() && r.results.iter().all(|c| self.shown_calls.contains(c)))
    }

    /// Adds a record to the conversation.
    fn show(&mut self, id: &str) {
        let r = &self.records[id];
        self.events.extend(r.events.iter().cloned());
        if let Some(p) = &r.parent {
            self.shown_parents.insert(p.clone());
        }
        if let Some(m) = &r.reply {
            self.shown_replies.insert(m.clone());
        }
        self.shown_calls.extend(r.calls.iter().cloned());
        self.shown.insert(id.to_string());
    }

    /// Shows the conversation that ends at `leaf`: its branch back to the root, and in file
    /// order what joins it. Only a conversation that is no longer what was shown, followed by
    /// more, is a new one (`epoch`).
    fn rebuild(&mut self, leaf: &str) {
        let mut branch = HashSet::new();
        let mut at = Some(leaf.to_string());
        while let Some(id) = at {
            let Some(r) = self.records.get(&id) else {
                break;
            };
            if !branch.insert(id) {
                break; // a cycle; never loop forever on a damaged file
            }
            at = r.parent.clone();
        }
        let before = std::mem::take(&mut self.events);
        self.shown.clear();
        self.shown_parents.clear();
        self.shown_replies.clear();
        self.shown_calls.clear();
        for id in std::mem::take(&mut self.order) {
            let r = &self.records[&id];
            let joins = r.parent.as_ref().is_some_and(|p| self.shown.contains(p)) && self.joins(r);
            if branch.contains(&id) || joins {
                self.show(&id);
            }
            self.order.push(id);
        }
        if !self.events.starts_with(&before) {
            self.epoch += 1;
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
pub(super) fn window(model: &str, requested: Option<&str>) -> Option<u64> {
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

/// The ids in a message's blocks of one kind: `tool_use` ids, or `tool_result` call ids.
fn block_ids(content: Option<&Value>, kind: &str, key: &str) -> Vec<String> {
    blocks(content)
        .iter()
        .filter(|b| str_field(b, "type") == Some(kind))
        .filter_map(|b| str_field(b, key).map(str::to_string))
        .collect()
}

/// The calls whose results a user message holds, when it holds only results.
fn only_results(content: Option<&Value>) -> Vec<String> {
    let all = blocks(content);
    if all.is_empty()
        || all
            .iter()
            .any(|b| str_field(b, "type") != Some("tool_result"))
    {
        return Vec::new();
    }
    block_ids(content, "tool_result", "tool_use_id")
}

fn blocks(content: Option<&Value>) -> Vec<Value> {
    match content {
        Some(Value::String(s)) => vec![serde_json::json!({"type": "text", "text": s})],
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    }
}

/// What one record shows.
pub(super) fn record_events(v: &Value) -> Vec<Ev> {
    let mut out = Vec::new();
    let flag = |k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
    let content = v.get("message").and_then(|m| m.get("content"));
    match str_field(v, "type") {
        // Claude Code's own text; a compaction shows as its boundary record.
        Some("user") if flag("isMeta") || flag("isCompactSummary") => {}
        Some("user") => {
            user(&mut out, content);
            if let Some(answers) = answers(v) {
                out.push(answers);
            }
        }
        Some("assistant") if flag("isApiErrorMessage") => {
            let text = content_text(content.unwrap_or(&Value::Null));
            if !text.trim().is_empty() {
                out.push(Ev::Error {
                    text: api_error(&text),
                    raw: Some(text),
                });
            }
        }
        Some("assistant") => assistant(&mut out, content),
        // A prompt sent while the agent worked, or a background task's notice, as it was given
        // to the model.
        Some("attachment") => {
            let a = v.get("attachment");
            if a.and_then(|a| str_field(a, "type")) == Some("queued_command") {
                user(&mut out, a.and_then(|a| a.get("prompt")));
            }
        }
        Some("system") => match str_field(v, "subtype") {
            Some("compact_boundary") => status(&mut out, "Conversation compacted"),
            Some("local_command") => {
                if let Some(text) = str_field(v, "content") {
                    user_text(&mut out, text);
                }
            }
            // Claude Code writes system notices (usage limits, idle compaction, unknown commands)
            // as informational records; keep them as status notes rather than user prompts.
            Some("informational") => {
                if let Some(text) = str_field(v, "content") {
                    status(&mut out, &strip_ansi(text));
                }
            }
            _ => {}
        },
        _ => {}
    }
    out
}

/// The model a `/model <alias>` command selects, before the next reply names it in full.
fn model_command(v: &Value) -> Option<String> {
    let text = v.get("message")?.get("content")?.as_str()?;
    if tag_inner(text, "command-name")?.trim() != "/model" {
        return None;
    }
    let model = tag_inner(text, "command-args")?.trim().to_string();
    (!model.is_empty()).then_some(model)
}

fn user(out: &mut Vec<Ev>, content: Option<&Value>) {
    for b in blocks(content) {
        match str_field(&b, "type") {
            Some("text") => user_text(out, str_field(&b, "text").unwrap_or("")),
            Some("tool_result") => out.push(result(
                str_field(&b, "tool_use_id").unwrap_or(""),
                b.get("content").unwrap_or(&Value::Null),
                b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            )),
            Some("image") => status(out, "[image]"),
            _ => {}
        }
    }
}

/// The user's answers to AskUserQuestion, from its result's record (`toolUseResult`): each
/// question in the order asked, with its answer and any note the user added to it.
fn answers(v: &Value) -> Option<Ev> {
    let r = v.get("toolUseResult")?;
    let given = r.get("answers")?.as_object()?;
    let notes = r.get("annotations").and_then(Value::as_object);
    let answers: Vec<Answered> = r
        .get("questions")?
        .as_array()?
        .iter()
        .filter_map(|q| {
            let question = str_field(q, "question")?;
            let answer = given.get(question)?.as_str()?.trim();
            let note = notes
                .and_then(|n| n.get(question))
                .and_then(|n| str_field(n, "notes"))
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            Some(Answered {
                question: question.to_string(),
                answer: answer.to_string(),
                note,
            })
        })
        .collect();
    (!answers.is_empty()).then_some(Ev::Answer { answers, at: None })
}

fn assistant(out: &mut Vec<Ev>, content: Option<&Value>) {
    for b in blocks(content) {
        match str_field(&b, "type") {
            Some("text") => {
                let text = str_field(&b, "text").unwrap_or("").trim();
                if !text.is_empty() {
                    out.push(Ev::Assistant {
                        text: text.to_string(),
                        at: None,
                    });
                }
            }
            Some("thinking") => {
                let text = str_field(&b, "thinking").unwrap_or("").trim();
                if !text.is_empty() {
                    out.push(Ev::Thinking {
                        text: truncate(text, 6000),
                    });
                }
            }
            Some("tool_use") => out.push(tool_event(&b)),
            _ => {}
        }
    }
}

fn status(out: &mut Vec<Ev>, text: &str) {
    let text = text.trim();
    if !text.is_empty() {
        out.push(Ev::Status {
            text: truncate(text, 1500),
        });
    }
}

/// User text carries Claude Code's markup for slash commands and their output.
fn user_text(out: &mut Vec<Ev>, raw: &str) {
    let text = strip_tag_blocks(raw, "system-reminder");
    let text = text.trim();
    if text.is_empty() || text.starts_with("<local-command-caveat>") {
        return;
    }
    if let Some(name) = tag_inner(text, "command-name") {
        let args = tag_inner(text, "command-args").unwrap_or("");
        let shown = format!("{} {}", name.trim(), args.trim());
        out.push(Ev::User {
            text: shown.trim().to_string(),
            at: None,
        });
        return;
    }
    if let Some(stdout) = tag_inner(text, "local-command-stdout") {
        status(out, &strip_ansi(stdout));
        return;
    }
    if text.starts_with("<task-notification>") {
        status(
            out,
            tag_inner(text, "summary").unwrap_or("Background task update"),
        );
        return;
    }
    // `[Request interrupted by user]`, or `… for tool use]`.
    if text.starts_with("[Request interrupted") {
        status(out, INTERRUPTED);
        return;
    }
    out.push(Ev::User {
        text: text.to_string(),
        at: None,
    });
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
    use std::time::{Duration, UNIX_EPOCH};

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
                    text: "hello".into(),
                    at: None,
                },
                Ev::Thinking { text: "hmm".into() },
                Ev::Assistant {
                    text: "Running it.".into(),
                    at: None,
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
    fn answers_to_its_questions_are_the_users() {
        let ev = feed(&[
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"q","name":"AskUserQuestion","input":{"questions":[{"question":"Which colour?","header":"Colour","options":[],"multiSelect":false},{"question":"Which size?\nBe honest.","header":"Size","options":[],"multiSelect":true},{"question":"Unanswered?","header":"None","options":[],"multiSelect":false}]}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"q","content":"The user answered: ..."}]},"toolUseResult":{"questions":[{"question":"Which colour?"},{"question":"Which size?\nBe honest."},{"question":"Unanswered?"}],"answers":{"Which size?\nBe honest.":"Small, Large","Which colour?":"Blue"},"annotations":{"Which colour?":{"preview":"swatch","notes":" a dark one "}}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"n","name":"AskUserQuestion","input":{"questions":[]}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"n","content":"The user doesn't want to proceed","is_error":true}]},"toolUseResult":"Error: declined"}"#,
        ]);
        let answers: Vec<&Ev> = ev
            .iter()
            .filter(|e| matches!(e, Ev::Answer { .. }))
            .collect();
        assert_eq!(
            answers,
            vec![&Ev::Answer {
                answers: vec![
                    Answered {
                        question: "Which colour?".into(),
                        answer: "Blue".into(),
                        note: Some("a dark one".into()),
                    },
                    Answered {
                        question: "Which size?\nBe honest.".into(),
                        answer: "Small, Large".into(),
                        note: None,
                    },
                ],
                at: None,
            }]
        );
        // After the call's result, so the call still shows as answered.
        assert!(matches!(ev[1], Ev::Result { .. }) && matches!(ev[2], Ev::Answer { .. }));
        let Ev::Answer { answers, .. } = &ev[2] else {
            unreachable!()
        };
        assert_eq!(
            Answered::markdown(answers),
            "> Which colour?\n\nBlue\n\n_a dark one_\n\n> Which size?\n> Be honest.\n\nSmall, Large"
        );
        assert_eq!(Answered::line(answers), "Blue · Small, Large");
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
                    text: "/model opus".into(),
                    at: None,
                },
                Ev::Status {
                    text: "Set model to opus".into()
                },
            ]
        );
    }

    #[test]
    fn a_model_command_names_the_model_before_the_next_reply() {
        let mut t = ClaudeTranscript::default();
        t.feed(
            r#"{"type":"user","message":{"content":"<command-name>/model</command-name>\n<command-args>sonnet</command-args>"}}"#,
        );
        assert_eq!(t.usage().model.as_deref(), Some("sonnet"));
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

    /// A record of the tree: `uuid`, its parent, and the rest of the record.
    fn rec(id: &str, parent: Option<&str>, rest: serde_json::Value) -> String {
        let mut v = rest;
        v["uuid"] = id.into();
        v["parentUuid"] = parent.into();
        v.to_string()
    }

    fn prompt(text: &str) -> serde_json::Value {
        serde_json::json!({"type": "user", "message": {"role": "user", "content": text}})
    }

    fn says(msg: &str, text: &str) -> serde_json::Value {
        serde_json::json!({"type": "assistant", "message": {"id": msg, "role": "assistant",
            "content": [{"type": "text", "text": text}]}})
    }

    fn calls(msg: &str, call: &str) -> serde_json::Value {
        serde_json::json!({"type": "assistant", "message": {"id": msg, "role": "assistant",
            "content": [{"type": "tool_use", "id": call, "name": "Bash", "input": {"command": call}}]}})
    }

    fn answers(call: &str) -> serde_json::Value {
        serde_json::json!({"type": "user", "message": {"role": "user",
            "content": [{"type": "tool_result", "tool_use_id": call, "content": "ok"}]}})
    }

    /// The conversation in short: prompts and replies by their text, tools and results by call.
    fn shown(t: &ClaudeTranscript) -> Vec<String> {
        t.events()
            .iter()
            .map(|e| match e {
                Ev::User { text, .. } => format!("you: {text}"),
                Ev::Assistant { text, .. } => format!("agent: {text}"),
                Ev::Tool { id, .. } => format!("call {id}"),
                Ev::Result { id, .. } => format!("result {id}"),
                Ev::Status { text } => format!("note: {text}"),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn the_same_prompt_sent_again_shows_again() {
        let mut t = ClaudeTranscript::default();
        t.feed(&rec("a", None, prompt("Commit")));
        t.feed(&rec("b", Some("a"), says("m1", "Done.")));
        t.feed(&rec("c", Some("b"), prompt("Commit")));
        t.feed(&rec("d", Some("c"), says("m2", "Done.")));
        assert_eq!(
            shown(&t),
            ["you: Commit", "agent: Done.", "you: Commit", "agent: Done."]
        );
        assert_eq!(t.epoch(), 0);
    }

    #[test]
    fn an_edited_prompt_replaces_the_branch_it_left() {
        let mut t = ClaudeTranscript::default();
        t.feed(&rec("a", None, prompt("hi")));
        t.feed(&rec("b", Some("a"), says("m1", "Hello.")));
        t.feed(&rec("c", Some("b"), prompt("implement 2, 3 and 5")));
        t.feed(&rec("d", Some("c"), says("m2", "On it.")));
        // Back to before that prompt, and asked differently.
        t.feed(&rec("e", Some("b"), prompt("implement 2, 3 and 4")));
        assert_eq!(
            shown(&t),
            ["you: hi", "agent: Hello.", "you: implement 2, 3 and 4"]
        );
        assert_eq!(t.epoch(), 1);
        t.feed(&rec("f", Some("e"), says("m3", "Done.")));
        assert_eq!(shown(&t).last().map(String::as_str), Some("agent: Done."));
        assert_eq!(t.epoch(), 1);
        // Back to the very start: a new root.
        t.feed(&rec("g", None, prompt("start over")));
        assert_eq!(shown(&t), ["you: start over"]);
        assert_eq!(t.epoch(), 2);
    }

    #[test]
    fn calls_made_together_show_with_all_their_results() {
        let mut t = ClaudeTranscript::default();
        t.feed(&rec("a", None, prompt("look")));
        // One reply, two calls: the second call and the first's result both hang off the first.
        t.feed(&rec("b", Some("a"), calls("m1", "c1")));
        t.feed(&rec("c", Some("b"), calls("m1", "c2")));
        t.feed(&rec("d", Some("b"), answers("c1")));
        t.feed(&rec("e", Some("c"), answers("c2")));
        t.feed(&rec("f", Some("e"), says("m2", "Both fine.")));
        assert_eq!(
            shown(&t),
            [
                "you: look",
                "call c1",
                "call c2",
                "result c1",
                "result c2",
                "agent: Both fine."
            ]
        );
        assert_eq!(t.epoch(), 0);
    }

    #[test]
    fn prompts_sent_while_working_show_as_given() {
        let queued = |prompt: &str, mode: &str| {
            serde_json::json!({"type": "attachment", "attachment": {"type": "queued_command",
                "prompt": prompt, "commandMode": mode}})
        };
        let mut t = ClaudeTranscript::default();
        t.feed(&rec("a", None, prompt("build it")));
        t.feed(&rec("b", Some("a"), queued("and test it", "prompt")));
        t.feed(&rec(
            "c",
            Some("b"),
            queued(
                "<task-notification><status>completed</status><summary>Build finished</summary></task-notification>",
                "task-notification",
            ),
        ));
        assert_eq!(
            shown(&t),
            ["you: build it", "you: and test it", "note: Build finished"]
        );
    }

    #[test]
    fn compaction_keeps_what_came_before() {
        let mut t = ClaudeTranscript::default();
        t.feed(&rec("a", None, prompt("hi")));
        t.feed(&rec("b", Some("a"), says("m1", "Hello.")));
        t.feed(
            &serde_json::json!({"type": "system", "subtype": "compact_boundary", "uuid": "c",
                "parentUuid": null, "logicalParentUuid": "b"})
            .to_string(),
        );
        t.feed(&rec("d", Some("c"), {
            let mut v = prompt("This session is being continued from a previous conversation");
            v["isCompactSummary"] = true.into();
            v
        }));
        t.feed(&rec("e", Some("d"), prompt("more")));
        assert_eq!(
            shown(&t),
            [
                "you: hi",
                "agent: Hello.",
                "note: Conversation compacted",
                "you: more"
            ]
        );
        assert_eq!(t.epoch(), 0);
    }

    #[test]
    fn meta_text_stays_hidden() {
        let ev = feed(&[r#"{"type":"user","isMeta":true,"message":{"content":"skill text"}}"#]);
        assert!(ev.is_empty());
    }

    #[test]
    fn informational_system_records_become_status_notes_not_user_prompts() {
        let ev = feed(&[
            r#"{"type":"user","uuid":"u1","parentUuid":null,"message":{"content":"continue"}}"#,
            r#"{"type":"system","subtype":"informational","uuid":"s1","parentUuid":"u1","content":"Usage limit reached again · set to continue automatically at 6pm"}"#,
            r#"{"type":"system","subtype":"local_command","uuid":"s2","parentUuid":"s1","content":"<command-name>/restart</command-name>\n<command-args></command-args>"}"#,
        ]);
        assert_eq!(
            ev,
            vec![
                Ev::User {
                    text: "continue".into(),
                    at: None,
                },
                Ev::Status {
                    text: "Usage limit reached again · set to continue automatically at 6pm".into(),
                },
                Ev::User {
                    text: "/restart".into(),
                    at: None,
                },
            ]
        );
    }

    #[test]
    fn an_api_error_keeps_nested_usage_reset_data() {
        let ev = feed(&[
            r#"{"type":"assistant","isApiErrorMessage":true,"message":{"content":"429 {\"message\":\"Slow down.\",\"error\":{\"type\":\"rate_limit_error\",\"reset_at\":1767225600}}"}}"#,
        ]);
        let Ev::Error { text, raw } = &ev[0] else {
            panic!()
        };
        assert!(!text.is_empty());
        assert!(raw.as_deref().is_some_and(|raw| raw.contains("reset_at")));
        let found = super::super::usage::read("", raw.as_deref(), UNIX_EPOCH).unwrap();
        assert_eq!(
            found.reset_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_767_225_600))
        );
    }
}
