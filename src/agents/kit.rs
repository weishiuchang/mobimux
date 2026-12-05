//! Helpers for reading transcripts, shared by the plugins that want them. A change here reaches
//! every plugin that uses the helper: one that needs it to behave differently gets its own copy.

use serde_json::Value;

use super::{Diff, Ev};

const RESULT_LIMIT: usize = 3000;
const INPUT_LIMIT: usize = 2000;
const DIFF_LIMIT: usize = 8000;
const SUMMARY_LIMIT: usize = 160;

/// An API error made readable: `429 {"type":"error","error":{"type":"rate_limit_error",
/// "message":"Try later."}}` becomes `429 rate limit error: Try later.`; anything else is kept as
/// it is (trimmed, at most 1500 characters).
pub fn api_error(raw: &str) -> String {
    let raw = raw.trim();
    let readable = raw.find('{').and_then(|at| {
        let v: Value = serde_json::from_str(&raw[at..]).ok()?;
        let e = v.get("error").unwrap_or(&v);
        let message = str_field(e, "message")?;
        let kind = str_field(e, "type").map(|t| t.replace('_', " "));
        let code = raw[..at].trim();
        let head = [code, kind.as_deref().unwrap_or("")]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        Some(if head.is_empty() {
            message.to_string()
        } else {
            format!("{head}: {message}")
        })
    });
    truncate(&readable.unwrap_or_else(|| raw.to_string()), 1500)
}

/// Cuts text to at most `max` characters, marking the cut.
pub fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!(
            "{}\n… ({} more characters)",
            &s[..i],
            s[i..].chars().count()
        ),
        None => s.to_string(),
    }
}

/// The first line of `s`, cut to summary length.
pub fn one_line(s: &str) -> String {
    let line = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    match line.char_indices().nth(SUMMARY_LIMIT) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}

pub fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// The first string value of a tool's input, the usual best one-line summary.
pub fn first_string(input: &Value) -> String {
    input
        .as_object()
        .and_then(|o| o.values().find_map(Value::as_str))
        .map(one_line)
        .unwrap_or_default()
}

/// A tool's input as `key: value` lines, easier to read than JSON: strings unquoted, multi-line
/// strings written out below their key, nulls left out.
///
/// ```text
/// command: |
///   cd web
///   npm run build
/// timeout: 300000
/// ```
pub fn pretty_input(input: &Value) -> Option<String> {
    let text = match input {
        Value::Null => return None,
        Value::Object(o) => {
            let mut out = String::new();
            for (k, v) in o {
                match v {
                    Value::Null => continue,
                    Value::String(s) if s.contains('\n') => {
                        out.push_str(k);
                        out.push_str(": |\n");
                        for line in s.trim_end().lines() {
                            out.push_str("  ");
                            out.push_str(line);
                            out.push('\n');
                        }
                    }
                    Value::String(s) => out.push_str(&format!("{k}: {s}\n")),
                    other => out.push_str(&format!("{k}: {other}\n")),
                }
            }
            out
        }
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    let text = text.trim_end();
    (!text.is_empty()).then(|| truncate(text, INPUT_LIMIT))
}

/// Text from a tool result or message content that is either a string or a list of blocks.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match str_field(b, "type") {
                Some("text") => str_field(b, "text").map(str::to_string),
                Some("image") => Some("[image]".to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub fn diff(path: &str, old: &str, new: &str) -> Diff {
    Diff {
        path: path.to_string(),
        old: truncate(old, DIFF_LIMIT),
        new: truncate(new, DIFF_LIMIT),
    }
}

pub fn result(id: &str, content: &Value, error: bool) -> Ev {
    Ev::Result {
        id: id.to_string(),
        text: truncate(content_text(content).trim_end(), RESULT_LIMIT),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_errors_are_made_readable() {
        assert_eq!(
            api_error(
                r#"529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
            ),
            "529 overloaded error: Overloaded"
        );
        assert_eq!(api_error(" Connection refused "), "Connection refused");
        assert_eq!(api_error("bad {json"), "bad {json");
    }

    #[test]
    fn tool_input_reads_as_key_value_lines() {
        let input = serde_json::json!({"command": "cd web\nnpm run build", "timeout": 300000, "description": "Build", "skip": null});
        assert_eq!(
            pretty_input(&input).unwrap(),
            "command: |\n  cd web\n  npm run build\ndescription: Build\ntimeout: 300000"
        );
        assert_eq!(pretty_input(&serde_json::json!({})), None);
    }

    #[test]
    fn truncate_marks_the_cut() {
        assert_eq!(truncate("héllo", 10), "héllo");
        assert_eq!(truncate("héllo", 2), "hé\n… (3 more characters)");
    }

    #[test]
    fn one_line_takes_the_first_non_blank_line() {
        assert_eq!(one_line("\n  cargo test\nmore"), "cargo test");
    }
}
