//! pi's session file.

use std::collections::HashMap;

use serde_json::Value;

use super::models::window;
use crate::agents::kit::{
    api_error, content_text, diff, first_string, one_line, pretty_input, result, str_field,
    truncate,
};
use crate::agents::{Ev, INTERRUPTED, Tokens, Transcript, Turns, Usage, stamp, utc_millis};

struct Entry {
    parent: Option<String>,
    events: Vec<Ev>,
    mark: Option<Mark>,
}

/// What an entry says about the model's context.
#[derive(Clone)]
enum Mark {
    /// A reply: its tokens filled the context this far.
    Reply {
        context: u64,
        provider: String,
        model: String,
    },
    /// A model change: the context still comes from the latest reply.
    Model {
        provider: String,
        model: String,
    },
    Compacted,
}

/// Reads pi's JSONL session tree, showing the branch that ends at the newest entry.
#[derive(Default)]
pub struct PiTranscript {
    entries: HashMap<String, Entry>,
    leaf: Option<String>,
    events: Vec<Ev>,
    epoch: u64,
    usage: Usage,
    turns: Turns,
    title: Option<String>,
}

impl Transcript for PiTranscript {
    fn feed(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if str_field(&v, "type") == Some("session_info") {
            self.title = str_field(&v, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        let Some(id) = str_field(&v, "id").map(str::to_string) else {
            return;
        };
        if str_field(&v, "type") == Some("session") {
            return;
        }
        let parent = str_field(&v, "parentId").map(str::to_string);
        let at = str_field(&v, "timestamp").and_then(utc_millis);
        let mut events = entry_events(&v);
        stamp(&mut events, at);
        let reply = reply_usage(&v);
        let new = !self.entries.contains_key(&id);
        // Every branch was paid for, and worked on; a file read again from the start is not.
        if let Some((t, cost, ..)) = &reply
            && new
        {
            let u = &mut self.usage;
            u.requests += 1;
            u.total = u.total.plus(*t);
            if let Some(c) = cost {
                u.cost = Some(u.cost.unwrap_or(0.0) + c);
            }
        }
        // Turns are counted once the record's reply has set the context, below.
        let turn_events = new.then(|| events.clone());
        let mark = match reply {
            Some((t, _, provider, model)) => Some(Mark::Reply {
                context: t.context(),
                provider,
                model,
            }),
            None => match str_field(&v, "type") {
                Some("compaction") => Some(Mark::Compacted),
                Some("model_change") => model_change(&v),
                _ => None,
            },
        };
        if new && matches!(mark, Some(Mark::Compacted)) {
            self.usage.compactions += 1;
        }
        let extends_branch = parent == self.leaf;
        if extends_branch {
            self.events.extend(events.iter().cloned());
            if let Some(m) = &mark {
                self.mark(m);
            }
        }
        self.entries.insert(
            id.clone(),
            Entry {
                parent,
                events,
                mark,
            },
        );
        self.leaf = Some(id);
        if !extends_branch {
            self.rebuild();
        }
        if let Some(events) = turn_events {
            self.turns.saw(at, &events, &self.usage);
            self.turns.fill(&mut self.usage);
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
        self.title.as_deref()
    }
}

impl PiTranscript {
    /// Recomputes the shown branch from the leaf back to the root.
    fn rebuild(&mut self) {
        let mut chain = Vec::new();
        let mut at = self.leaf.clone();
        while let Some(id) = at {
            let Some(entry) = self.entries.get(&id) else {
                break;
            };
            if chain.len() > self.entries.len() {
                break; // a cycle; never loop forever on a damaged file
            }
            chain.push(id);
            at = entry.parent.clone();
        }
        self.events = chain
            .iter()
            .rev()
            .flat_map(|id| self.entries[id].events.iter().cloned())
            .collect();
        self.epoch += 1;
        // The context is the shown branch's newest reply or compaction's; the model is its
        // newest reply's or model change's. They can be different records.
        let mut context: Option<Option<u64>> = None;
        let mut model: Option<(String, String)> = None;
        for id in &chain {
            let Some(mark) = &self.entries[id].mark else {
                continue;
            };
            match mark {
                Mark::Reply {
                    context: c,
                    provider,
                    model: m,
                } => {
                    if context.is_none() {
                        context = Some(Some(*c));
                    }
                    if model.is_none() {
                        model = Some((provider.clone(), m.clone()));
                    }
                }
                Mark::Model { provider, model: m } => {
                    if model.is_none() {
                        model = Some((provider.clone(), m.clone()));
                    }
                }
                Mark::Compacted => {
                    if context.is_none() {
                        context = Some(None);
                    }
                }
            }
            if context.is_some() && model.is_some() {
                break;
            }
        }
        self.usage.context = context.flatten();
        if let Some((provider, model)) = model {
            self.set_model(&provider, &model);
        }
    }

    fn set_model(&mut self, provider: &str, model: &str) {
        if self.usage.model.as_deref() != Some(model)
            || self.usage.provider.as_deref() != Some(provider)
        {
            self.usage.window = window(provider, model);
            self.usage.model = Some(model.to_string());
            self.usage.provider = Some(provider.to_string());
        }
    }

    fn mark(&mut self, m: &Mark) {
        match m {
            Mark::Reply {
                context,
                provider,
                model,
            } => {
                self.usage.context = Some(*context);
                self.set_model(provider, model);
            }
            Mark::Model { provider, model } => self.set_model(provider, model),
            Mark::Compacted => self.usage.context = None,
        }
    }
}

/// A `model_change` record: the model pi switched to, before it has replied.
fn model_change(v: &Value) -> Option<Mark> {
    Some(Mark::Model {
        provider: str_field(v, "provider")?.to_string(),
        model: str_field(v, "modelId")?.to_string(),
    })
}

/// A reply's tokens, cost, provider and model, as pi recorded them.
pub(super) fn reply_usage(v: &Value) -> Option<(Tokens, Option<f64>, String, String)> {
    let m = v.get("message")?;
    let u = m.get("usage")?;
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let t = Tokens {
        input: n("input"),
        cache_read: n("cacheRead"),
        cache_write: n("cacheWrite"),
        output: n("output"),
    };
    let cost = u
        .get("cost")
        .and_then(|c| c.get("total"))
        .and_then(Value::as_f64);
    Some((
        t,
        cost,
        str_field(m, "provider")?.to_string(),
        str_field(m, "model")?.to_string(),
    ))
}

fn entry_events(v: &Value) -> Vec<Ev> {
    let status = |text: String| vec![Ev::Status { text }];
    match str_field(v, "type") {
        Some("message") => message_events(v.get("message").unwrap_or(&Value::Null)),
        Some("model_change") => status(format!(
            "Model: {}",
            str_field(v, "modelId").unwrap_or("unknown")
        )),
        Some("compaction") => status("Conversation compacted".into()),
        Some("branch_summary") => status(truncate(
            &format!("Branch summary: {}", str_field(v, "summary").unwrap_or("")),
            1500,
        )),
        Some("custom_message") if v.get("display").and_then(Value::as_bool) == Some(true) => {
            vec![Ev::Note {
                from: str_field(v, "customType")
                    .unwrap_or("extension")
                    .to_string(),
                text: truncate(
                    content_text(v.get("content").unwrap_or(&Value::Null)).trim(),
                    1500,
                ),
            }]
        }
        _ => Vec::new(),
    }
}

pub(super) fn message_events(m: &Value) -> Vec<Ev> {
    let content = m.get("content").unwrap_or(&Value::Null);
    match str_field(m, "role") {
        Some("user") => {
            let text = content_text(content).trim().to_string();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Ev::User { text, at: None }]
            }
        }
        Some("assistant") => {
            let mut events: Vec<Ev> = content
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| match str_field(b, "type") {
                    Some("text") => {
                        let text = str_field(b, "text").unwrap_or("").trim();
                        (!text.is_empty()).then(|| Ev::Assistant {
                            text: text.to_string(),
                            at: None,
                        })
                    }
                    Some("thinking") => {
                        let text = str_field(b, "thinking").unwrap_or("").trim();
                        (!text.is_empty()).then(|| Ev::Thinking {
                            text: truncate(text, 6000),
                        })
                    }
                    Some("toolCall") => Some(tool_event(b)),
                    _ => None,
                })
                .collect();
            // A failed request is recorded as an assistant message, usually empty, with why.
            match str_field(m, "stopReason") {
                Some("error") => {
                    let raw = str_field(m, "errorMessage").unwrap_or("The request failed");
                    events.push(Ev::Error {
                        text: api_error(raw),
                        raw: Some(raw.to_string()),
                    });
                }
                Some("aborted") => events.push(Ev::Status {
                    text: INTERRUPTED.into(),
                }),
                _ => {}
            }
            events
        }
        Some("toolResult") => vec![result(
            str_field(m, "toolCallId").unwrap_or(""),
            content,
            m.get("isError").and_then(Value::as_bool).unwrap_or(false),
        )],
        Some("bashExecution") => {
            let id = format!("bash-{}", m.get("timestamp").unwrap_or(&Value::Null));
            let failed = m
                .get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|c| c != 0);
            vec![
                Ev::Tool {
                    id: id.clone(),
                    name: "user bash".into(),
                    summary: one_line(str_field(m, "command").unwrap_or("")),
                    input: None,
                    diff: None,
                },
                result(&id, m.get("output").unwrap_or(&Value::Null), failed),
            ]
        }
        _ => Vec::new(),
    }
}

pub(super) fn tool_event(b: &Value) -> Ev {
    let name = str_field(b, "name").unwrap_or("tool").to_string();
    let args = b.get("arguments").cloned().unwrap_or(Value::Null);
    let s = |k: &str| str_field(&args, k).unwrap_or("");
    let summary = match name.as_str() {
        "bash" => one_line(s("command")),
        "read" | "write" | "edit" | "ls" => s("path").to_string(),
        "grep" | "find" => one_line(s("pattern")),
        _ => first_string(&args),
    };
    let diff = match name.as_str() {
        "write" => Some(diff(s("path"), "", s("content"))),
        "edit" => {
            let edits = args.get("edits").and_then(Value::as_array);
            let join = |k: &str| {
                edits
                    .into_iter()
                    .flatten()
                    .filter_map(|e| str_field(e, k))
                    .collect::<Vec<_>>()
                    .join("\n⋯\n")
            };
            Some(diff(s("path"), &join("oldText"), &join("newText")))
        }
        _ => None,
    };
    Ev::Tool {
        id: str_field(b, "id").unwrap_or("").to_string(),
        input: if diff.is_some() {
            None
        } else {
            pretty_input(&args)
        },
        name,
        summary,
        diff,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn msg(id: &str, parent: Option<&str>, role: &str, text: &str) -> String {
        serde_json::json!({
            "type": "message", "id": id, "parentId": parent,
            "message": {"role": role, "content": [{"type": "text", "text": text}]}
        })
        .to_string()
    }

    fn reply(id: &str, parent: &str, input: u64, output: u64, cost: f64) -> String {
        serde_json::json!({
            "type": "message", "id": id, "parentId": parent,
            "message": {"role": "assistant", "provider": "nobody", "model": "m1", "content": [],
                "usage": {"input": input, "output": output, "cacheRead": 0, "cacheWrite": 0,
                    "cost": {"total": cost}}}
        })
        .to_string()
    }

    #[test]
    fn counts_every_branch_and_sizes_the_shown_one() {
        let mut t = PiTranscript::default();
        t.feed(&msg("a", None, "user", "first"));
        t.feed(&reply("b", "a", 100, 10, 0.5));
        t.feed(&msg("c", Some("b"), "user", "more"));
        t.feed(&reply("d", "c", 200, 20, 0.25));
        assert_eq!(t.usage().context, Some(220));
        // The first turn had no context before it; the second began with the first's.
        let u = t.usage();
        assert_eq!(
            u.previous_turn.map(|t| (t.context_from, t.context_to)),
            Some((None, Some(110)))
        );
        assert_eq!(
            u.turn.map(|t| (t.context_from, t.context_to)),
            Some((Some(110), Some(220)))
        );
        // Back to "a" and asked again: that branch's context, every branch's spend.
        t.feed(&reply("e", "a", 90, 5, 0.25));
        let u = t.usage();
        assert_eq!(u.context, Some(95));
        assert_eq!(u.requests, 3);
        assert_eq!(u.total.input, 390);
        assert_eq!(u.total.output, 35);
        assert_eq!(u.cost, Some(1.0));
        // A reply on another branch still belongs to the latest prompt's turn.
        assert_eq!(u.turn.map(|t| (t.tokens.input, t.requests)), Some((290, 2)));
        assert_eq!(
            u.previous_turn
                .map(|t| (t.tokens.input, t.requests, t.cost)),
            Some((100, 1, Some(0.5)))
        );
        assert_eq!(u.turn.and_then(|t| t.cost), Some(0.5));
        assert_eq!((u.turns, u.compactions), (2, 0));
        assert_eq!(u.model.as_deref(), Some("m1"));
        // Not in the catalog.
        assert_eq!(u.window, None);
        t.feed(r#"{"type":"compaction","id":"f","parentId":"e","summary":"s"}"#);
        assert_eq!((t.usage().context, t.usage().compactions), (None, 1));
        // The same file read again from the start adds nothing.
        t.feed(&reply("b", "a", 100, 10, 0.5));
        t.feed(r#"{"type":"compaction","id":"f","parentId":"e","summary":"s"}"#);
        assert_eq!((t.usage().requests, t.usage().compactions), (3, 1));
    }

    #[test]
    fn follows_the_newest_branch() {
        let mut t = PiTranscript::default();
        t.feed(r#"{"type":"session","version":3,"id":"s","cwd":"/x"}"#);
        t.feed(&msg("a", None, "user", "first"));
        t.feed(&msg("b", Some("a"), "assistant", "answer one"));
        assert_eq!(t.epoch(), 0);
        assert_eq!(t.events().len(), 2);
        // The user went back to "a" and asked again: a new branch.
        t.feed(&msg("c", Some("a"), "assistant", "answer two"));
        assert_eq!(t.epoch(), 1);
        assert_eq!(
            t.events(),
            &[
                Ev::User {
                    text: "first".into(),
                    at: None,
                },
                Ev::Assistant {
                    text: "answer two".into(),
                    at: None,
                }
            ]
        );
    }

    #[test]
    fn reads_tool_calls_and_results() {
        let mut t = PiTranscript::default();
        t.feed(r#"{"type":"message","id":"a","parentId":null,"message":{"role":"assistant","content":[{"type":"toolCall","id":"c1","name":"edit","arguments":{"path":"/f","edits":[{"oldText":"x","newText":"y"}]}}]}}"#);
        t.feed(r#"{"type":"message","id":"b","parentId":"a","message":{"role":"toolResult","toolCallId":"c1","toolName":"edit","content":[{"type":"text","text":"done"}],"isError":false}}"#);
        let Ev::Tool { summary, diff, .. } = &t.events()[0] else {
            panic!()
        };
        assert_eq!(summary, "/f");
        assert_eq!(diff.as_ref().unwrap().new, "y");
        assert_eq!(
            t.events()[1],
            Ev::Result {
                id: "c1".into(),
                text: "done".into(),
                error: false
            }
        );
    }

    #[test]
    fn extension_messages_show_as_notes_under_their_name() {
        let mut t = PiTranscript::default();
        t.feed(r#"{"type":"message","id":"a","parentId":null,"message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#);
        t.feed(r#"{"type":"custom_message","id":"b","parentId":"a","customType":"tidy","content":"Two rules kept.","display":true}"#);
        // Meant for the model only: not shown.
        t.feed(r#"{"type":"custom_message","id":"c","parentId":"b","customType":"tidy","content":"context","display":false}"#);
        assert_eq!(
            &t.events()[1..],
            &[Ev::Note {
                from: "tidy".into(),
                text: "Two rules kept.".into()
            }]
        );
    }

    #[test]
    fn a_model_change_shows_at_once_and_follows_the_branch() {
        let mut t = PiTranscript::default();
        t.feed(r#"{"type":"session","version":3,"id":"s","cwd":"/x"}"#);
        t.feed(&msg("a", None, "user", "first"));
        t.feed(&reply("b", "a", 100, 10, 0.5));
        assert_eq!(t.usage().model.as_deref(), Some("m1"));
        // Selected, but the new model has not replied yet: the model changes, the context stays.
        t.feed(r#"{"type":"model_change","id":"c","parentId":"b","provider":"p2","modelId":"m2"}"#);
        assert_eq!(t.usage().model.as_deref(), Some("m2"));
        assert_eq!(t.usage().provider.as_deref(), Some("p2"));
        assert_eq!(t.usage().context, Some(110));
        assert_eq!(t.usage().requests, 1);
        assert_eq!(
            t.events().last(),
            Some(&Ev::Status {
                text: "Model: m2".into()
            })
        );
        // A reply on a branch from before the change has its own model.
        t.feed(&reply("x", "a", 50, 5, 0.25));
        assert_eq!(t.usage().model.as_deref(), Some("m1"));
        assert_eq!(t.usage().context, Some(55));
        // Back to a descendant of the model change: the model and the latest reply's context
        // are read from different records.
        t.feed(&msg("d", Some("c"), "user", "after the switch"));
        assert_eq!(t.usage().model.as_deref(), Some("m2"));
        assert_eq!(t.usage().provider.as_deref(), Some("p2"));
        assert_eq!(t.usage().context, Some(110));
    }

    #[test]
    fn failed_requests_show_why() {
        let mut t = PiTranscript::default();
        t.feed(r#"{"type":"message","id":"a","parentId":null,"message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#);
        t.feed(r#"{"type":"message","id":"b","parentId":"a","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Slow down.\"},\"request_id\":\"req_1\"}"}}"#);
        t.feed(r#"{"type":"message","id":"c","parentId":"b","message":{"role":"assistant","content":[{"type":"text","text":"part"}],"stopReason":"aborted"}}"#);
        t.feed(r#"{"type":"message","id":"d","parentId":"c","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"fetch failed"}}"#);
        assert_eq!(
            &t.events()[1..],
            &[
                Ev::Error {
                    text: "429 rate limit error: Slow down.".into(),
                    raw: Some("429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Slow down.\"},\"request_id\":\"req_1\"}".into()),
                },
                Ev::Assistant {
                    text: "part".into(),
                    at: None,
                },
                Ev::Status {
                    text: INTERRUPTED.into()
                },
                Ev::Error {
                    text: "fetch failed".into(),
                    raw: Some("fetch failed".into()),
                },
            ]
        );
    }

    #[test]
    fn a_tail_error_keeps_reset_data_for_usage_detection() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-pi-error-tail-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.jsonl");
        std::fs::write(&path, concat!(r#"{"type":"message","id":"a","parentId":null,"message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"429 {\"message\":\"Slow down.\",\"error\":{\"type\":\"rate_limit_error\",\"reset_at\":1767225600}}"}}"#, "\n")).unwrap();
        let plugin = crate::agents::pi::Pi::default();
        let (_, tail) = crate::connector::tmux::tail(&plugin, &path, None);
        let found = super::super::usage::read(tail.structured_error(), UNIX_EPOCH).unwrap();
        assert_eq!(
            found.reset_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_767_225_600))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn session_info_sets_and_clears_title() {
        let mut t = PiTranscript::default();
        assert_eq!(t.title(), None);
        t.feed(r#"{"type":"session_info","id":"a","parentId":null,"name":"API cleanup"}"#);
        assert_eq!(t.title(), Some("API cleanup"));
        t.feed(r#"{"type":"session_info","id":"b","parentId":"a","name":"  "}"#);
        assert_eq!(t.title(), None);
    }
}
