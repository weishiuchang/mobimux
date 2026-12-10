//! What an agent prints on its screen for a command sent from a chat and keeps in no conversation
//! file, such as pi's `/session` or an agent's "Unknown command", for the chat to show as a card.
//! Kept in memory only, as the agent kept it nowhere: the last few per pane, gone on restart. Each
//! belongs to the conversation it was printed in, and shows only with it.

use std::path::{Path, PathBuf};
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
    /// The conversation file it was printed in.
    #[serde(skip)]
    pub conversation: PathBuf,
    pub command: String,
    /// What it printed, or with `screen`, what its screen showed above its input box after.
    pub lines: Vec<String>,
    /// What it printed could not be told apart from the rest of its screen: an agent may redraw
    /// its screen and drop what scrolled off (pi does), or print what it printed last time again
    /// in its place.
    pub screen: bool,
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
    let path = rec.agent.as_ref()?.transcript()?.to_path_buf();
    let text = rec
        .tmux_pane()
        .server
        .recent_text(&rec.tmux_pane().pane.pane_id, HISTORY_LINES)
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
    let Some(path) = agent.transcript().map(|p| p.to_path_buf()) else {
        return;
    };
    let pane = &rec.tmux_pane().pane.pane_id;
    let started = Instant::now();
    let mut last = String::new();
    let mut still_since = Instant::now();
    while started.elapsed() < WAIT_AT_MOST {
        tokio::time::sleep(CHECK_EVERY).await;
        let Ok(text) = rec
            .tmux_pane()
            .server
            .recent_text(pane, HISTORY_LINES)
            .await
        else {
            return;
        };
        if text != last {
            last = text;
            still_since = Instant::now();
        } else if still_since.elapsed() >= STILL_FOR {
            break;
        }
    }
    // A command that opened another conversation (pi's `/new`) left the old one as it was: what
    // the screen shows now is the new one, not a printout.
    let open = app
        .pane(&key)
        .and_then(|r| r.agent?.transcript().map(|p| p.to_path_buf()));
    if open.as_ref() != Some(&path) {
        tracing::info!(key, command, "printout: another conversation is open");
        return;
    }
    // A panel or a question in place of the input box shows in the chat already.
    let Ok(screen) = rec.tmux_pane().server.screen_text(pane).await else {
        return;
    };
    let Some(plugin) = agent.plugin.as_ref() else {
        return;
    };
    if plugin.dialog(&screen).is_some() || plugin.panel(&screen).is_some() {
        tracing::info!(key, command, "printout: a panel or question shows instead");
        return;
    }
    // Not taken in yet (the agent is busy, say): no reply to it either.
    if plugin
        .input_text(&screen)
        .is_some_and(|input| screen::holds_prompt(&input, &command))
    {
        tracing::info!(key, command, "printout: still in the input box");
        return;
    }
    let plugin = plugin.clone();
    let offset = before.offset;
    let file = path.clone();
    let unrecorded =
        tokio::task::spawn_blocking(move || unrecorded(plugin.transcript(), &file, offset)).await;
    let Ok(Some(after)) = unrecorded else {
        tracing::info!(
            key,
            command,
            "printout: the agent kept a reply in its conversation"
        );
        return;
    };
    let (was, is): (Vec<&str>, Vec<&str>) = (before.text.lines().collect(), last.lines().collect());
    let printed = screen::printed_since(
        screen::above_ruled_input(&was),
        screen::above_ruled_input(&is),
    )
    .and_then(|lines| screen::panel_lines(&lines.iter().map(String::as_str).collect::<Vec<_>>()));
    let (lines, whole) = match printed {
        Some(lines) => (lines, false),
        // Not told apart: the screen as it is, above the input box.
        None => {
            let shown: Vec<&str> = screen.lines().collect();
            let Some(lines) = screen::panel_lines(screen::above_ruled_input(&shown)) else {
                tracing::info!(key, command, "printout: nothing on the screen");
                return;
            };
            (lines, true)
        }
    };
    tracing::info!(
        key,
        command,
        lines = lines.len(),
        screen = whole,
        "printout: kept for the chat"
    );
    app.add_printed(&key, path, command, lines, whole, after);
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
