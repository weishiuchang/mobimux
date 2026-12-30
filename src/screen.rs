//! Tools for reading what an agent drew on its screen, and the dialogs plugins read from it. Each
//! plugin picks the tools that fit its agent (see `AgentPlugin::dialog`, `input_text` and
//! `footer`); the table reader serves chat from the screen for every agent.

use serde::Serialize;

/// A piece of a screen: plain text, or a table drawn with box-drawing characters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Block {
    Text { text: String },
    Table { rows: Vec<Vec<String>> },
}

/// A question or permission prompt on screen, answered by picking an option.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Dialog {
    /// Everything the dialog says above its options, wrapped lines joined; paragraphs apart.
    pub question: String,
    /// Stable question text used for dialog identity when `question` carries volatile live text
    /// (such as a ticking countdown); `None` when `question` itself is already stable.
    #[serde(skip)]
    pub stable_question: Option<String>,
    pub options: Vec<DialogOption>,
    /// Identifies this dialog, so an answer is sent only while the same dialog is on screen.
    pub sig: String,
    /// The questions of a form, when the dialog is one of several.
    pub steps: Vec<DialogStep>,
    /// Whether the user can move between the steps (`DialogInput::Next`, `Back`).
    pub nav: bool,
}

impl Dialog {
    /// The question text that identifies this dialog, ignoring live status text.
    pub fn identity_question(&self) -> &str {
        self.stable_question.as_deref().unwrap_or(&self.question)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DialogOption {
    pub n: u32,
    pub label: String,
    /// What the option means, as the agent explains it under its label; empty when it does not.
    pub description: String,
    /// Picked already: a ticked checkbox, or the answer given earlier to this question.
    pub picked: bool,
    /// A checkbox: picking it turns it on or off, and several may be on.
    pub check: bool,
    /// The option takes text the user types (`DialogInput::Text`).
    pub free: bool,
}

/// One question of a form.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DialogStep {
    pub title: String,
    pub done: bool,
}

/// What the user does in a dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogInput<'a> {
    Pick(u32),
    /// Picks an option that takes text, with this text.
    Text(u32, &'a str),
    Next,
    Back,
    /// Closes the dialog without an answer, as Esc does.
    Cancel,
}

/// Key presses for an agent: text typed as it is, or a named key (tmux's name, such as `Enter`)
/// pressed this many times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Text(String),
    Named(&'static str, u32),
}

/// Splits a screen into text and tables. Trailing blank lines are dropped.
pub fn blocks(screen: &str) -> Vec<Block> {
    let lines: Vec<&str> = screen.trim_end().lines().collect();
    let mut out = Vec::new();
    let mut text: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some((rows, end)) = table_at(&lines, i) {
            if !text.is_empty() {
                out.push(Block::Text {
                    text: text.join("\n"),
                });
                text.clear();
            }
            out.push(Block::Table { rows });
            i = end;
        } else {
            text.push(lines[i]);
            i += 1;
        }
    }
    if !text.is_empty() {
        out.push(Block::Text {
            text: text.join("\n"),
        });
    }
    out
}

fn is_horizontal(c: char) -> bool {
    matches!(c, '─' | '━' | '═' | '-' | '=')
}

/// A table border: corners, junctions, and horizontal lines only, starting with a left corner or
/// junction, e.g. `┌──┬──┐`, `├──┼──┤`, `+---+---+`.
fn is_border(line: &str) -> bool {
    let t = line.trim();
    let mut chars = t.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    t.chars().count() >= 3
        && matches!(first, '┌' | '├' | '└' | '╭' | '╰' | '╞' | '+')
        && t.chars().any(is_horizontal)
        && t.chars().all(|c| {
            is_horizontal(c)
                || matches!(
                    c,
                    '┌' | '┐'
                        | '└'
                        | '┘'
                        | '├'
                        | '┤'
                        | '┬'
                        | '┴'
                        | '┼'
                        | '╭'
                        | '╮'
                        | '╰'
                        | '╯'
                        | '╞'
                        | '╡'
                        | '╪'
                        | '+'
                )
        })
}

fn is_row(line: &str) -> bool {
    let t = line.trim();
    t.chars().count() >= 2
        && (t.starts_with('│') || t.starts_with('|'))
        && (t.ends_with('│') || t.ends_with('|'))
}

fn cells(line: &str) -> Vec<String> {
    let t = line.trim();
    let inner = &t[t.chars().next().map_or(0, char::len_utf8)..];
    let inner = &inner[..inner.len() - inner.chars().last().map_or(0, char::len_utf8)];
    inner
        .split(['│', '|'])
        .map(|c| c.trim().to_string())
        .collect()
}

/// A table starting at line `start`: a border, rows (several lines between two borders form one
/// row with multi-line cells), and a closing border. Returns the rows and the line after it.
fn table_at(lines: &[&str], start: usize) -> Option<(Vec<Vec<String>>, usize)> {
    if !is_border(lines[start]) {
        return None;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<Vec<String>> = Vec::new();
    let mut end = None;
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        if is_row(line) {
            current.push(cells(line));
            continue;
        }
        if !is_border(line) {
            break;
        }
        if !current.is_empty() {
            rows.push(merge_row_lines(&current));
            current.clear();
        }
        end = Some(i + 1);
        let t = line.trim();
        if t.starts_with('└') || t.starts_with('╰') {
            break;
        }
    }
    let end = end?;
    (!rows.is_empty()).then_some((rows, end))
}

/// Joins the lines of one row cell by cell, so a cell that wrapped onto several lines reads as
/// one cell.
fn merge_row_lines(lines: &[Vec<String>]) -> Vec<String> {
    let width = lines.iter().map(Vec::len).max().unwrap_or(0);
    (0..width)
        .map(|c| {
            lines
                .iter()
                .filter_map(|l| l.get(c))
                .filter(|s| !s.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect()
}

/// The most footer lines kept, and characters in each.
const FOOTER_LINES: usize = 6;
const FOOTER_WIDTH: usize = 300;

/// The most lines of a panel kept, and characters in each.
const PANEL_LINES: usize = 200;
const PANEL_WIDTH: usize = 300;

/// Where the horizontal rules are, for agents that draw their input box between the last two.
pub fn rules(lines: &[&str]) -> Vec<usize> {
    lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            let t = l.trim();
            t.chars().count() >= 20 && t.chars().all(|c| matches!(c, '─' | '━'))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The text in an input box drawn between the last two horizontal rules on screen, without the
/// prompt glyph. `None` when the screen shows no such box.
pub fn ruled_input(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let [.., top, bottom] = rules(&lines)[..] else {
        return None;
    };
    let text = lines[top + 1..bottom]
        .iter()
        .map(|l| l.trim().trim_start_matches(['❯', '>', '›']).trim())
        .collect::<Vec<_>>()
        .join(" ");
    Some(text.trim().to_string())
}

/// Screen lines as a panel shows them: without the blank lines around them or trailing spaces, cut
/// to size. None when nothing is left.
pub fn panel_lines(lines: &[&str]) -> Option<Vec<String>> {
    let first = lines.iter().position(|l| !l.trim().is_empty())?;
    let last = lines.iter().rposition(|l| !l.trim().is_empty())?;
    Some(
        lines[first..=last]
            .iter()
            .take(PANEL_LINES)
            .map(|l| l.trim_end().chars().take(PANEL_WIDTH).collect())
            .collect(),
    )
}

/// What lies above an input box drawn between horizontal rules (all of `lines` when there is none):
/// where an agent shows its conversation.
pub fn above_ruled_input<'a>(lines: &'a [&'a str]) -> &'a [&'a str] {
    match rules(lines)[..] {
        [.., top, _] => &lines[..top],
        _ => lines,
    }
}

/// How many of the last lines of what was there before may have changed since (a spinner, a
/// notice) and still be told apart from a redraw.
const CHANGED_LINES: usize = 4;

/// The lines `after` has below what `before` had: what was printed since. Lines may have scrolled
/// out of the top of `before` meanwhile, so `before` lines up with the start of `after` once its
/// first lines are dropped: as few as can be, so a printout the same as the one before still
/// counts. None when it does not line up (the agent redrew its screen).
pub fn printed_since(before: &[&str], after: &[&str]) -> Option<Vec<String>> {
    let trim = |ls: &[&str]| -> Vec<String> {
        let end = ls
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map_or(0, |i| i + 1);
        ls[..end].iter().map(|l| l.trim_end().to_string()).collect()
    };
    let (before, after) = (trim(before), trim(after));
    for changed in 0..=CHANGED_LINES.min(before.len()) {
        let kept = &before[..before.len() - changed];
        for dropped in 0..kept.len() {
            let rest = &kept[dropped..];
            if rest.iter().any(|l| !l.trim().is_empty()) && after.starts_with(rest) {
                return Some(after[rest.len()..].to_vec());
            }
        }
    }
    before.is_empty().then_some(after)
}

/// What sits below an input box drawn between horizontal rules: an agent's mode, notices (such as
/// an update waiting for a restart), model and token counts. Lines without text are left out; none
/// when the screen shows no such box.
pub fn below_ruled_input(screen: &str) -> Vec<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let [.., _, bottom] = rules(&lines)[..] else {
        return Vec::new();
    };
    lines[bottom + 1..]
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(FOOTER_LINES)
        .map(|l| l.chars().take(FOOTER_WIDTH).collect())
        .collect()
}

/// Whether `prompt` still sits unsent in an agent's input box holding `input`: matches either the
/// start of its first non-empty line or the end of its last non-empty line (long pasted prompts,
/// such as asides, scroll the input box down so only the tail remains visible).
pub fn holds_prompt(input: &str, prompt: &str) -> bool {
    let clean_line = |line: &str| {
        line.trim()
            .trim_start_matches(['❯', '>', '›'])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let squashed_input = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if squashed_input.is_empty() {
        return false;
    }
    let first = prompt
        .lines()
        .map(clean_line)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let head: String = first.chars().take(24).collect();
    if !head.is_empty() && squashed_input.contains(&head) {
        return true;
    }
    let last = prompt
        .lines()
        .rev()
        .map(clean_line)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let tail_source = if last.chars().count() >= 6 {
        last
    } else {
        prompt
            .lines()
            .map(clean_line)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let tail_chars: Vec<char> = tail_source.chars().rev().take(24).collect();
    let tail: String = tail_chars.into_iter().rev().collect();
    !tail.is_empty() && squashed_input.contains(&tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_prompt_recognizes_long_scrolled_prompts_by_their_tail() {
        let prompt = concat!(
            "Aside: This is a fresh read-only session. Answer without changing files.\n\n",
            "Selected turn:\n",
            "> User prompt:\n",
            "> Tell me about the town\n>\n",
            "> Assistant reply:\n",
            "> It has around 75,000 people and the wider district is 160,000.\n\n",
            "Question: Is there a newer census?",
        );
        // Input box scrolled down ("↑ 18 more"), so the first line is no longer visible.
        let scrolled_input = "Assistant reply: It has around 75,000 people and the wider district is 160,000.Question: Is there a newer census?";
        assert!(holds_prompt(scrolled_input, prompt));
        assert!(!holds_prompt("", prompt));
        assert!(!holds_prompt("something unrelated", prompt));
    }

    #[test]
    fn tells_what_was_printed_since() {
        let own = |ls: &[&str]| ls.iter().map(|l| l.to_string()).collect::<Vec<_>>();
        let before = ["old reply", "  more of it", "", "✻ idle tip"];
        // Printed below, with the tip just above the box replaced.
        let after = [
            "old reply",
            "  more of it",
            "",
            " Session Info",
            " Total: 0",
            "",
        ];
        assert_eq!(
            printed_since(&before, &after),
            Some(own(&[" Session Info", " Total: 0"]))
        );
        // The same printout as the one before it.
        let before = ["reply", "Info", "Total: 1"];
        let after = ["reply", "Info", "Total: 1", "Info", "Total: 1"];
        assert_eq!(
            printed_since(&before, &after),
            Some(own(&["Info", "Total: 1"]))
        );
        // Its first lines scrolled out of reach meanwhile.
        let after = ["Total: 1", "Info", "Total: 1"];
        assert_eq!(
            printed_since(&before, &after),
            Some(own(&["Info", "Total: 1"]))
        );
        // Nothing new.
        assert_eq!(printed_since(&before, &before), Some(Vec::new()));
        // Redrawn: it does not line up.
        assert_eq!(printed_since(&before, &["something else"]), None);
        // Nothing before: all of after.
        assert_eq!(printed_since(&[""], &["a"]), Some(own(&["a"])));
    }

    #[test]
    fn the_conversation_is_above_the_input_box() {
        let rule = "─".repeat(30);
        let lines = ["reply", &rule, "> ", &rule, "footer"];
        assert_eq!(above_ruled_input(&lines), ["reply"]);
        assert_eq!(above_ruled_input(&["reply", "more"]), ["reply", "more"]);
    }

    #[test]
    fn reads_below_a_ruled_input_box() {
        let rule = "─".repeat(40);
        let screen =
            format!("answer\n{rule}\n> \n{rule}\n  mode: plan  \n\nmodel x · 12k tokens\n");
        assert_eq!(
            below_ruled_input(&screen),
            ["mode: plan", "model x · 12k tokens"]
        );
        assert!(below_ruled_input("no box here\n").is_empty());
        assert!(below_ruled_input(&format!("{rule}\n> \n{rule}\n")).is_empty());
    }

    #[test]
    fn finds_a_box_table_with_wrapped_cells() {
        let screen = "\
Results:
┌──────┬─────────┐
│ Name │ Value   │
├──────┼─────────┤
│ a    │ one     │
│      │ two     │
├──────┼─────────┤
│ b    │ three   │
└──────┴─────────┘
done";
        let b = blocks(screen);
        assert_eq!(b.len(), 3);
        assert_eq!(
            b[0],
            Block::Text {
                text: "Results:".into()
            }
        );
        assert_eq!(
            b[1],
            Block::Table {
                rows: vec![
                    vec!["Name".into(), "Value".into()],
                    vec!["a".into(), "one\ntwo".into()],
                    vec!["b".into(), "three".into()],
                ]
            }
        );
        assert_eq!(
            b[2],
            Block::Text {
                text: "done".into()
            }
        );
    }

    #[test]
    fn finds_an_ascii_table() {
        let screen = "+---+---+\n| x | y |\n+---+---+\n| 1 | 2 |\n+---+---+";
        let b = blocks(screen);
        assert_eq!(
            b,
            vec![Block::Table {
                rows: vec![vec!["x".into(), "y".into()], vec!["1".into(), "2".into()]]
            }]
        );
    }

    #[test]
    fn leaves_an_unclosed_box_as_text() {
        let screen = "┌────┐\n│ hi │";
        assert!(matches!(blocks(screen)[..], [Block::Text { .. }]));
    }

    #[test]
    fn reads_the_input_between_rules() {
        let rule = "─".repeat(40);
        let screen = format!("answer text\n{rule}\n> run the tests\n{rule}\n  status line");
        let input = ruled_input(&screen).unwrap();
        assert_eq!(input, "run the tests");
        assert!(holds_prompt(&input, "run   the tests\nplease"));
        assert!(!holds_prompt(&input, "something else"));
        assert!(!holds_prompt("", "run the tests"));
        assert_eq!(ruled_input("no box\n"), None);
    }
}
