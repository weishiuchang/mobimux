//! What an agent prints on its screen for a command sent from a chat and keeps in no conversation
//! file, such as pi's `/session` or an agent's "Unknown command", for the chat to show as a card.
//! Kept in memory only, as the agent kept it nowhere: the last few per pane, gone on restart.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::agents::Transcript;
use crate::app::App;
use crate::monitor::PaneRec;
use crate::screen;

/// How much of the pane's history is compared: enough for a long printout.
const HISTORY_LINES: u32 = 2000;
/// How often the screen is read while waiting for it to be still, how long it must stay still,
/// and how long to wait at most.
const CHECK_EVERY: Duration = Duration::from_millis(500);
const STILL_FOR: Duration = Duration::from_millis(1500);
const WAIT_AT_MOST: Duration = Duration::from_secs(10);
/// The most kept per pane.
pub const KEPT: usize = 5;

/// What an agent printed for a command and kept nowhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Printed {
    pub id: u64,
    pub command: String,
    /// What it printed; None when that could not be told apart (it redrew its screen).
    pub lines: Option<Vec<String>>,
    /// How many events its conversation had: the printout comes after them.
    pub after: usize,
}

/// The pane as it was before a command was typed.
pub struct Before {
    text: String,
    /// The conversation file's length.
    offset: u64,
}

/// What to compare with once `text` is typed into the pane: None unless it is a command (it starts
/// with `/`) to an agent whose conversation file mobimux reads.
pub async fn before(rec: &PaneRec, text: &str) -> Option<Before> {
    if !text.trim_start().starts_with('/') {
        return None;
    }
    let path = rec.agent.as_ref()?.located.transcript.clone()?;
    let text = rec
        .server
        .recent_text(&rec.info.pane_id, HISTORY_LINES)
        .await
        .ok()?;
    let offset = std::fs::metadata(&path).map_or(0, |m| m.len());
    Some(Before { text, offset })
}

/// Once the screen is still after `command` was typed: if the agent kept nothing of it in its
/// conversation file but printed something above its input box, keeps that for the pane's chat.
pub async fn watch(app: Arc<App>, key: String, rec: PaneRec, command: String, before: Before) {
    let Some(agent) = rec.agent.clone() else {
        return;
    };
    let Some(path) = agent.located.transcript.clone() else {
        return;
    };
    let pane = &rec.info.pane_id;
    let started = Instant::now();
    let mut last = String::new();
    let mut still_since = Instant::now();
    while started.elapsed() < WAIT_AT_MOST {
        tokio::time::sleep(CHECK_EVERY).await;
        let Ok(text) = rec.server.recent_text(pane, HISTORY_LINES).await else {
            return;
        };
        if text != last {
            last = text;
            still_since = Instant::now();
        } else if still_since.elapsed() >= STILL_FOR {
            break;
        }
    }
    // A panel or a question in place of the input box shows in the chat already.
    let Ok(screen) = rec.server.screen_text(pane).await else {
        return;
    };
    if agent.plugin.dialog(&screen).is_some() || agent.plugin.panel(&screen).is_some() {
        return;
    }
    let plugin = agent.plugin.clone();
    let offset = before.offset;
    let unrecorded =
        tokio::task::spawn_blocking(move || unrecorded(plugin.transcript(), &path, offset)).await;
    let Ok(Some(after)) = unrecorded else {
        return;
    };
    let (was, is): (Vec<&str>, Vec<&str>) = (before.text.lines().collect(), last.lines().collect());
    let lines = match screen::printed_since(
        screen::above_ruled_input(&was),
        screen::above_ruled_input(&is),
    ) {
        Some(lines) => {
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            // Nothing printed and nothing kept: nothing to show.
            let Some(lines) = screen::panel_lines(&lines) else {
                return;
            };
            Some(lines)
        }
        None => None,
    };
    app.add_printed(&key, command, lines, after);
}

/// Reads the conversation file with a fresh `parser`: the number of its events when it has none
/// past `offset` (where it ended before the command), None when it has (or cannot be read).
fn unrecorded(mut parser: Box<dyn Transcript>, path: &Path, offset: u64) -> Option<usize> {
    let data = std::fs::read(path).ok()?;
    // From the start of the line `offset` fell in, should it fall inside one.
    let split = data[..(offset as usize).min(data.len())]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let feed = |parser: &mut Box<dyn Transcript>, bytes: &[u8]| {
        for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            parser.feed(&String::from_utf8_lossy(line));
        }
    };
    feed(&mut parser, &data[..split]);
    let (events, epoch) = (parser.events().len(), parser.epoch());
    // Whole lines only: one being written now is not there yet.
    let end = data
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(split, |i| i + 1);
    feed(&mut parser, &data[split..end.max(split)]);
    (parser.events().len() == events && parser.epoch() == epoch).then_some(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pi() -> Box<dyn Transcript> {
        let pi = crate::agents::registry()
            .into_iter()
            .find(|p| p.id() == "pi")
            .unwrap();
        pi.transcript()
    }

    #[test]
    fn tells_whether_the_conversation_kept_anything_since() {
        let user = |id: &str, parent: &str, text: &str| {
            format!(
                r#"{{"type":"message","id":"{id}","parentId":{parent},"timestamp":"2026-01-01T00:00:00Z","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}],"timestamp":1}}}}"#
            )
        };
        let head = r#"{"type":"session","version":3,"id":"s","timestamp":"2026-01-01T00:00:00Z","cwd":"/p"}"#;
        let first = format!("{head}\n{}\n", user("a", "null", "hello"));
        let dir = std::env::temp_dir().join(format!("mobimux-printed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        std::fs::write(&path, &first).unwrap();
        let offset = first.len() as u64;
        // Nothing since: the printout comes after the one event.
        assert_eq!(unrecorded(pi(), &path, offset), Some(1));
        // Only part of a line since (being written): still nothing.
        std::fs::write(&path, format!("{first}{{\"type\":")).unwrap();
        assert_eq!(unrecorded(pi(), &path, offset), Some(1));
        // A message since: kept.
        std::fs::write(&path, format!("{first}{}\n", user("b", "\"a\"", "/x"))).unwrap();
        assert_eq!(unrecorded(pi(), &path, offset), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
