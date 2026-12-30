//! Claude Code's dialogs as it draws them: permission prompts, and the question forms of its
//! AskUserQuestion tool. A form has a heading with a tab per question, the question (long ones
//! quoted with `│`), numbered options each with a description below it, checkboxes (`[ ]`, `[✔]`,
//! with `Next` or `Submit` under them) when several may be picked, an option that takes typed
//! text, and a review of the answers before they are sent. A digit picks an option (and moves to
//! the next question), or turns a checkbox on or off; the arrow keys move between questions. The
//! text option takes typing while the cursor is on it.
//!
//! Sessions of different Claude Code versions run side by side, and forms come in two drawings:
//! - `Ask  Color ✔   Size   Submit` (one question: `Ask · Color`) under a rule, wrapped when
//!   narrow; the text option is last (`Type something else`, then what was typed).
//! - `←  ☒ Color  ☐ Size  ✔ Submit  →`; the text option (`Type something.`) is set off by a rule
//!   from `Chat about this`.
//!
//! A dialog takes the input box's place. The user's own numbered list, being typed or sent, is
//! drawn just like options (`❯ 1. …`), so with an input box on screen there is no dialog.

use crate::screen::{Dialog, DialogInput, DialogOption, DialogStep, Key};

/// Dialogs are looked for only in this many lines at the bottom of the screen: a form with a long
/// question and an option description each takes many.
const WINDOW: usize = 80;

/// The selection glyph: a numbered list without it on one option is not a dialog.
const MARKER: char = '❯';

/// The option that takes typed text, as Claude Code labels it while it holds none.
const FREE: [&str; 2] = ["Type something", "Type something else"];

/// The first option of a form's review, which has no text option.
const SUBMIT: &str = "Submit answers";

/// What starts the line under the detailed transcript, which shows the conversation alone.
const DETAILED: &str = "Showing detailed transcript";

/// The line under a form's checkboxes that moves on: to the next question, or to sending the
/// answers when the question is the only one.
const MOVE_ON: [&str; 2] = ["Next", "Submit"];

/// The dialog at the bottom of the screen, if there is one.
pub fn read(screen: &str) -> Option<Dialog> {
    read_at(screen).map(|(d, _)| d)
}

/// The dialog at the bottom of the screen, and the number of the option the cursor is on.
fn read_at(screen: &str) -> Option<(Dialog, u32)> {
    let screen = super::plain(screen);
    let lines: Vec<&str> = screen.trim_end().lines().collect();
    // A panel is drawn over the conversation: nothing above its line is part of it.
    let panel = lines.iter().rposition(|l| is_panel_top(l)).unwrap_or(0);
    let from = lines.len().saturating_sub(WINDOW).max(panel);

    // The last run of options numbered 1..n, read upward; lines between options (descriptions,
    // rules, Next) are skipped.
    let mut found: Vec<(usize, Opt)> = Vec::new();
    for idx in (from..lines.len()).rev() {
        let Some(o) = option_line(lines[idx]) else {
            continue;
        };
        if found.first().is_some_and(|(_, first)| o.n + 1 != first.n) {
            found.clear();
        }
        let first = o.n == 1;
        found.insert(0, (idx, o));
        if first {
            break;
        }
    }
    if found.len() < 2 || found[0].1.n != 1 || !found.iter().any(|(_, o)| o.marked) {
        return None;
    }
    if is_conversation(&lines, found[found.len() - 1].0) {
        return None;
    }

    let first = found[0].0;
    // The dialog's top: its heading or tab bar, else a rule.
    let top = (from..first)
        .rev()
        .find(|&i| is_rule(lines[i]) || steps_of(lines[i]).is_some());
    let heading = top.and_then(|i| heading_of(&lines[i..first]));

    let cursor = found.iter().find(|(_, o)| o.marked).map_or(1, |(_, o)| o.n);
    let mut options = Vec::new();
    for (i, (idx, o)) in found.iter().enumerate() {
        let end = found.get(i + 1).map_or(lines.len(), |(next, _)| *next);
        let below = &lines[idx + 1..end];
        let mut description = below
            .iter()
            .take_while(|l| !is_rule(l))
            .filter(|l| indent(l) > o.col && !MOVE_ON.contains(&l.trim()))
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join(" ");
        // The form's text option: a rule between it and the next, or the last under a heading.
        let last = i + 1 == found.len();
        let typed = if last {
            heading.is_some() && found[0].1.label != SUBMIT
        } else {
            below.iter().any(|l| is_rule(l))
        };
        // It has no description: what is under it is the rest of a long text.
        let mut raw = o.label.clone();
        if typed && !description.is_empty() {
            raw = format!("{raw} {}", std::mem::take(&mut description));
        }
        let (label, check, picked) = read_label(&raw);
        options.push(DialogOption {
            n: o.n,
            free: typed || is_placeholder(&label),
            label,
            description,
            picked,
            check,
        });
    }

    // The question: the text between the dialog's top and option 1.
    let review = heading.is_some() && options[0].label == SUBMIT;
    let (steps, nav, under) = match (heading, top) {
        (Some((steps, len)), Some(top)) => {
            let nav = steps.len() > 1;
            (steps, nav, top + 1 + len)
        }
        (_, Some(top)) => {
            let (steps, nav) = steps_of(lines[top]).unwrap_or_default();
            (steps, nav, top + 1)
        }
        (_, None) => (Vec::new(), false, 0),
    };
    let body = match top {
        Some(_) => &lines[under..first],
        // No top in sight: only the paragraph just above the options, as other text may be above.
        None => {
            let end = (from..first)
                .rev()
                .find(|&i| !lines[i].trim().is_empty())
                .map_or(first, |i| i + 1);
            let start = (from..end)
                .rev()
                .find(|&i| lines[i].trim().is_empty())
                .map_or(from, |i| i + 1);
            &lines[start..end]
        }
    };
    let (question, stable_question) = if review {
        let question = review_of(body);
        let stable_question = question.clone();
        (question, stable_question)
    } else {
        unwrap_body(body)
    };

    let sig = std::iter::once(stable_question.as_str())
        .chain(steps.iter().map(|s| if s.done { "☒" } else { "☐" }))
        .chain(
            options
                .iter()
                .flat_map(|o| [o.label.as_str(), if o.picked { "✔" } else { "" }]),
        )
        .collect::<Vec<_>>()
        .join("\u{1f}");
    let stable_question = (stable_question != question).then_some(stable_question);
    Some((
        Dialog {
            question,
            stable_question,
            options,
            sig,
            steps,
            nav,
        },
        cursor,
    ))
}

/// The keys Claude Code takes for an answer to the dialog on `screen`. While the cursor is on the
/// text option, keys type into it: the cursor leaves it first.
pub fn keys(screen: &str, input: &DialogInput) -> Vec<Key> {
    let Some((d, cursor)) = read_at(screen) else {
        return Vec::new();
    };
    let in_text = d.options.iter().any(|o| o.n == cursor && o.free);
    let off_text = || in_text.then_some(Key::Named("Up", 1));
    match input {
        DialogInput::Pick(n) => off_text()
            .into_iter()
            .chain([Key::Text(n.to_string())])
            .collect(),
        DialogInput::Next => off_text()
            .into_iter()
            .chain([Key::Named("Right", 1)])
            .collect(),
        DialogInput::Back => off_text()
            .into_iter()
            .chain([Key::Named("Left", 1)])
            .collect(),
        // Esc cancels the dialog. From the text option, leave it first so the key reaches the
        // dialog rather than the text box.
        DialogInput::Cancel => off_text()
            .into_iter()
            .chain([Key::Named("Escape", 1)])
            .collect(),
        DialogInput::Text(n, text) => {
            let Some(o) = d.options.iter().find(|o| o.n == *n && o.free) else {
                return Vec::new();
            };
            let checks = d.options.iter().any(|o| o.check);
            let mut keys = Vec::new();
            // The arrows take the cursor there: its digit would tick a checkbox, or send the text
            // it holds already.
            let to_it = match n.cmp(&cursor) {
                std::cmp::Ordering::Equal => None,
                std::cmp::Ordering::Greater => Some(Key::Named("Down", n - cursor)),
                std::cmp::Ordering::Less => Some(Key::Named("Up", cursor - n)),
            };
            keys.extend(to_it);
            // What it holds already goes first (typing starts at its beginning).
            if !is_placeholder(&o.label) {
                keys.push(Key::Named("End", 1));
                keys.push(Key::Named("BSpace", o.label.chars().count() as u32));
            }
            keys.push(Key::Text(text.replace(['\r', '\n'], " ")));
            // Typing ticks a checkbox; moving off the box lets the arrows move between questions
            // again. A single answer is sent with Enter.
            keys.push(if checks {
                Key::Named("Up", 1)
            } else {
                Key::Named("Enter", 1)
            });
            keys
        }
    }
}

/// Whether a text option holds nothing yet.
fn is_placeholder(label: &str) -> bool {
    FREE.contains(&label.trim_end_matches('.'))
}

/// Whether options ending at line `last` are only a numbered list of the user's or the agent's:
/// in or above the input box, or in the detailed transcript.
fn is_conversation(lines: &[&str], last: usize) -> bool {
    let rules = crate::screen::rules(lines);
    let Some(&bottom) = rules.last().filter(|&&bottom| last < bottom) else {
        return false;
    };
    let detailed = lines[bottom + 1..]
        .iter()
        .any(|l| l.trim_start().starts_with(DETAILED));
    let boxed = matches!(rules[..], [.., top, _] if super::is_input_line(lines[top + 1]));
    detailed || boxed
}

/// An option line as drawn.
struct Opt {
    n: u32,
    label: String,
    marked: bool,
    /// The column its number starts at: its description is indented further.
    col: usize,
}

/// `❯ 1. Yes` or `  2. No` (maybe inside a box's `│`).
fn option_line(line: &str) -> Option<Opt> {
    let t = line
        .trim_start()
        .trim_start_matches(['│', '|'])
        .trim_start();
    let (marked, t) = match t.strip_prefix(MARKER) {
        Some(rest) => (true, rest.trim_start()),
        None => (false, t),
    };
    let col = line.chars().count() - t.chars().count();
    let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let rest = t[digits.len()..].strip_prefix(". ")?;
    let label = rest.trim().trim_end_matches(['│', '|']).trim().to_string();
    if label.is_empty() {
        return None;
    }
    Some(Opt {
        n: digits.parse().ok()?,
        label,
        marked,
        col,
    })
}

/// A label without its checkbox or tick: (label, has a checkbox, picked).
fn read_label(raw: &str) -> (String, bool, bool) {
    if let Some(rest) = raw.strip_prefix("[ ]") {
        return (rest.trim().to_string(), true, false);
    }
    if let Some(rest) = raw.strip_prefix("[✔]") {
        return (rest.trim().to_string(), true, true);
    }
    match raw.strip_suffix('✔') {
        Some(rest) => (rest.trim().to_string(), false, true),
        None => (raw.to_string(), false, false),
    }
}

fn indent(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

/// Whether `line` is only `c`, across the screen.
fn is_line_of(line: &str, c: char) -> bool {
    let t = line.trim();
    t.chars().count() >= 10 && t.chars().all(|x| x == c)
}

/// The line of `▔` a panel (such as `/model`) is drawn under.
fn is_panel_top(line: &str) -> bool {
    is_line_of(line, '▔')
}

/// A dialog's top: a horizontal rule, or a panel's line.
fn is_rule(line: &str) -> bool {
    is_line_of(line, '─') || is_panel_top(line)
}

/// A form's heading under the rule that starts `lines`: each question's title and whether it is
/// answered, and how many lines the heading takes.
fn heading_of(lines: &[&str]) -> Option<(Vec<DialogStep>, usize)> {
    let (rule, rest) = lines.split_first()?;
    let first = rest.first()?.trim().strip_prefix("Ask")?;
    if !is_rule(rule) || !(first.starts_with(" · ") || first.starts_with("  ")) {
        return None;
    }
    let len = rest
        .iter()
        .position(|l| l.trim().is_empty())
        .unwrap_or(rest.len());
    let steps = std::iter::once(first.trim_start_matches(" · "))
        .chain(rest[1..len].iter().copied())
        .flat_map(|l| l.split("  "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| DialogStep {
            title: t.trim_end_matches('✔').trim_end().to_string(),
            done: t.ends_with('✔'),
        })
        .collect();
    Some((steps, len))
}

/// The review under a form's heading: a line per question (`Color:  teal`), with the wrapped rest
/// of an answer, which is indented further, joined to it.
fn review_of(lines: &[&str]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut col = usize::MAX;
    for l in lines.iter().filter(|l| !l.trim().is_empty()) {
        let text = l.split_whitespace().collect::<Vec<_>>().join(" ");
        match out.last_mut() {
            Some(answer) if indent(l) > col => {
                answer.push(' ');
                answer.push_str(&text);
            }
            _ => {
                col = indent(l);
                out.push(text);
            }
        }
    }
    out.join("\n")
}

/// A form's tab bar: each question's title and whether it is answered, and whether the arrows move
/// between them (only when there are several).
fn steps_of(line: &str) -> Option<(Vec<DialogStep>, bool)> {
    let t = line.trim();
    if !t.contains(['☐', '☒']) {
        return None;
    }
    let nav = t.starts_with('←');
    let mut steps = Vec::new();
    let mut rest = t;
    while let Some(at) = rest.find(['☐', '☒', '✔']) {
        let mark = rest[at..].chars().next()?;
        let after = &rest[at + mark.len_utf8()..];
        let end = after.find(['☐', '☒', '✔', '→']).unwrap_or(after.len());
        let title = after[..end].trim();
        if !title.is_empty() {
            steps.push(DialogStep {
                title: title.to_string(),
                done: mark == '☒',
            });
        }
        rest = &after[end..];
    }
    Some((steps, nav))
}

/// The text of the lines above the options, as written rather than as wrapped to the screen: the
/// `│` that marks a quoted question dropped, wrapped lines joined, and blank lines kept as
/// paragraph breaks, as are the dashed lines around a permission prompt's command. A line starting
/// with a bullet or an arrow starts a line of its own.
fn unwrap(lines: &[&str]) -> String {
    let mut paras: Vec<String> = Vec::new();
    let mut cur = String::new();
    for l in lines {
        let t = l.trim();
        let t = t.strip_prefix('│').map_or(t, str::trim);
        if t.is_empty() || is_line_of(t, '╌') {
            if !cur.is_empty() {
                paras.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            let own_line = t.starts_with(['●', '→', '•', '⎿', '-', '*', '·', '⚠']);
            cur.push(if own_line { '\n' } else { ' ' });
        }
        cur.push_str(t);
    }
    if !cur.is_empty() {
        paras.push(cur);
    }
    paras.join("\n\n")
}

/// The question and its stable identity, stripping unquoted countdown notices only below a dashed
/// command block.
fn unwrap_body(lines: &[&str]) -> (String, String) {
    let Some(dash) = lines.iter().rposition(|l| is_line_of(l.trim(), '╌')) else {
        let question = unwrap(lines);
        return (question.clone(), question);
    };
    let prefix = unwrap(&lines[..=dash]);
    let (tail, stable_tail) = unwrap_tail(&lines[dash + 1..]);
    let join = |a: &str, b: &str| {
        [a, b]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let question = join(&prefix, &tail);
    let stable_question = join(&prefix, &stable_tail);
    (question, stable_question)
}

/// Unwraps lines below a dashed command block into both the displayed text and the stable identity
/// text, dropping only unquoted `⚠` countdown notices from the latter.
fn unwrap_tail(lines: &[&str]) -> (String, String) {
    let mut display_paras: Vec<String> = Vec::new();
    let mut stable_paras: Vec<String> = Vec::new();
    let mut cur: Vec<(bool, String)> = Vec::new();
    let flush = |cur: &mut Vec<(bool, String)>,
                 display_paras: &mut Vec<String>,
                 stable_paras: &mut Vec<String>| {
        if cur.is_empty() {
            return;
        }
        let entries = std::mem::take(cur);
        display_paras.push(
            entries
                .iter()
                .map(|(_, line)| line.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let kept: Vec<&str> = entries
            .iter()
            .filter(|(quoted, line)| *quoted || !is_countdown_notice(line))
            .map(|(_, line)| line.as_str())
            .collect();
        if !kept.is_empty() {
            stable_paras.push(kept.join("\n"));
        }
    };
    for l in lines {
        let raw = l.trim();
        let (quoted, t) = match raw.strip_prefix('│') {
            Some(rest) => (true, rest.trim()),
            None => (false, raw),
        };
        if t.is_empty() || is_line_of(t, '╌') {
            flush(&mut cur, &mut display_paras, &mut stable_paras);
            continue;
        }
        let own_line = t.starts_with(['●', '→', '•', '⎿', '-', '*', '·', '⚠']);
        if cur.is_empty() || own_line {
            cur.push((quoted, t.to_string()));
        } else if let Some((last_quoted, last)) = cur.last_mut() {
            *last_quoted |= quoted;
            last.push(' ');
            last.push_str(t);
        }
    }
    flush(&mut cur, &mut display_paras, &mut stable_paras);
    (display_paras.join("\n\n"), stable_paras.join("\n\n"))
}

/// Whether a line is Claude Code's live unattended-session auto-block countdown.
fn is_countdown_notice(line: &str) -> bool {
    let Some(t) = line.trim().strip_prefix('⚠') else {
        return false;
    };
    let t = t.strip_prefix('\u{fe0f}').unwrap_or(t).trim_start();
    let t = t.strip_suffix('.').unwrap_or(t);
    let Some(t) = t.strip_prefix("Claude Code will automatically block this request in ") else {
        return false;
    };
    let Some(duration) = t.strip_suffix(", to avoid holding up an unattended session") else {
        return false;
    };
    is_countdown_duration(duration)
}

/// Whether a countdown is a time, rather than arbitrary live text.
fn is_countdown_duration(duration: &str) -> bool {
    let parts = duration.split(':').collect::<Vec<_>>();
    if (2..=3).contains(&parts.len()) {
        return parts.iter().enumerate().all(|(i, part)| {
            let max = if i == 0 { 3 } else { 2 };
            !part.is_empty() && part.len() <= max && part.bytes().all(|b| b.is_ascii_digit())
        });
    }

    let mut rest = duration.strip_prefix('<').unwrap_or(duration).trim();
    let units = [
        "seconds", "second", "secs", "sec", "minutes", "minute", "mins", "min", "hours", "hour",
        "hrs", "hr", "s", "m", "h",
    ];
    let mut components = 0;
    while !rest.is_empty() {
        if components == 3 {
            return false;
        }
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if !(1..=3).contains(&digits) {
            return false;
        }
        rest = rest[digits..].trim_start();
        let Some(unit) = units.iter().find(|unit| {
            rest.get(..unit.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(unit))
        }) else {
            return false;
        };
        rest = rest[unit.len()..].trim_start();
        components += 1;
    }
    components > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "──────────────────────────────────────────";

    fn permission(command: &str, reason: &str, notice: &str, second: &str) -> String {
        let dashes = "╌".repeat(42);
        format!(
            "{RULE}\n Bash command\n\n{dashes}\n {command}\n{dashes}\n\n │ {reason}\n{notice}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. {second}\n"
        )
    }

    fn countdown(marker: &str, remaining: &str) -> String {
        format!(
            " {marker} Claude Code will automatically block this request in {remaining}, to avoid holding up an unattended session"
        )
    }

    #[test]
    fn a_panels_dialog_starts_under_its_line() {
        let screen = " ▝▝   ▝▝   ~/projects/app\n▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  Select model\n  Your pick is the default for new sessions.\n\n  ❯ 1.  Default (recommended) ✔  Opus · Best for everyday tasks\n    2.  Sonnet                    Most efficient\n\n  ↑/↓ to navigate · Enter to save · Esc to cancel\n";
        let d = read(screen).unwrap();
        assert_eq!(
            d.question,
            "Select model Your pick is the default for new sessions."
        );
        assert_eq!(d.options.len(), 2);
    }

    #[test]
    fn reads_a_permission_prompt() {
        let screen = format!(
            "Some earlier output\n{RULE}\n Bash command\n\n   rm -rf build\n   Remove the build\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again\n   3. No, and tell Claude what to do differently (esc)\n\n Esc to cancel\n"
        );
        let d = read(&screen).unwrap();
        assert_eq!(
            d.question,
            "Bash command\n\nrm -rf build Remove the build\n\nDo you want to proceed?"
        );
        assert_eq!(d.options.len(), 3);
        assert_eq!(d.options[1].label, "Yes, and don't ask again");
        assert!(d.steps.is_empty() && !d.nav);
        assert!(d.options.iter().all(|o| !o.check && !o.free));
    }

    #[test]
    fn a_live_countdown_does_not_change_a_permission_prompts_identity() {
        let command = "printf 'alpha'";
        let reason = "Deletes only generated files from the invented sample project.";
        let notice = countdown("⚠", "1:28");
        let screen = permission(command, reason, &notice, "No");
        let d = read(&screen).unwrap();
        assert!(d.question.contains(
            "invented sample project.\n⚠ Claude Code will automatically block this request in 1:28, to avoid holding up an unattended session"
        ));

        let notices = [
            ("1:28", countdown("⚠", "1:28")),
            ("1:27", countdown("⚠", "1:27")),
            ("0:59", countdown("⚠", "0:59")),
            ("5s", countdown("⚠", "5s")),
            ("1m 28s", countdown("⚠", "1m 28s")),
            ("<1s", countdown("⚠", "<1s")),
            ("10 seconds", countdown("⚠", "10 seconds")),
            ("10 seconds.", format!("{}.", countdown("⚠️", "10 seconds"))),
            (
                "wrapped",
                " ⚠ Claude Code will automatically block this request\n   in 1:28, to avoid\n   holding up an unattended session".to_string(),
            ),
            ("separate", format!("\n{notice}")),
            ("absent", String::new()),
        ];
        for (case, ticking) in notices {
            let next = read(&permission(command, reason, &ticking, "No")).unwrap();
            assert_eq!(next.sig, d.sig, "{case}");
            assert_eq!(next.identity_question(), d.identity_question(), "{case}");
        }

        for changed in [
            permission("printf 'beta'", reason, &notice, "No"),
            permission(command, "Changes an invented setting.", &notice, "No"),
            permission(command, reason, &notice, "Cancel"),
        ] {
            assert_ne!(read(&changed).unwrap().sig, d.sig);
        }
        assert_eq!(
            keys(&screen, &DialogInput::Pick(1)),
            [Key::Text("1".into())]
        );
    }

    #[test]
    fn a_countdown_lookalike_inside_a_command_changes_its_identity() {
        let reason = "Runs the shown command.";
        let one = permission(&countdown("⚠", "1:28"), reason, "", "No");
        let two = permission(&countdown("⚠", "1:27"), reason, "", "No");
        assert_ne!(read(&one).unwrap().sig, read(&two).unwrap().sig);
    }

    #[test]
    fn a_warning_with_non_time_payload_changes_its_identity() {
        let command = "printf 'alpha'";
        let reason = "Runs the shown command.";
        let one = permission(command, reason, &countdown("⚠", "SAFE"), "No");
        let two = permission(command, reason, &countdown("⚠", "UNSAFE"), "No");
        assert_ne!(read(&one).unwrap().sig, read(&two).unwrap().sig);
    }

    #[test]
    fn a_countdown_without_the_warning_marker_changes_its_identity() {
        let command = "printf 'alpha'";
        let reason = "Runs the shown command.";
        let one = permission(command, reason, &countdown("", "1:28"), "No");
        let two = permission(command, reason, &countdown("", "1:27"), "No");
        assert_ne!(read(&one).unwrap().sig, read(&two).unwrap().sig);
    }

    #[test]
    fn unfenced_and_quoted_countdown_lookalikes_change_identity() {
        let unfenced = |remaining: &str| {
            format!(
                "{RULE}\n Confirm action\n\n{}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n",
                countdown("⚠", remaining)
            )
        };
        assert_ne!(
            read(&unfenced("1:28")).unwrap().sig,
            read(&unfenced("1:27")).unwrap().sig
        );

        let command = "printf 'alpha'";
        let reason = "Runs the shown command.";
        let quoted = |remaining: &str| format!(" │ {}", countdown("⚠", remaining).trim());
        assert_ne!(
            read(&permission(command, reason, &quoted("1:28"), "No"))
                .unwrap()
                .sig,
            read(&permission(command, reason, &quoted("1:27"), "No"))
                .unwrap()
                .sig
        );
    }

    #[test]
    fn countdown_durations_have_strict_time_syntax() {
        for duration in [
            "1:28",
            "0:05",
            "12:00",
            "1:02:03",
            "5s",
            "45s",
            "1m",
            "28s",
            "2h",
            "1m 28s",
            "1m28s",
            "<1s",
            "10 seconds",
            "1 minute 28 seconds",
            "1H 2M 3S",
        ] {
            assert!(is_countdown_duration(duration), "{duration}");
        }
        for duration in [
            "",
            " ",
            "<",
            "SAFE",
            "UNSAFE",
            "1:28 foo",
            "1",
            ":28",
            "1:",
            "1:234",
            "1234:00",
            "1:2:3:4",
            "1234s",
            "1m 2m 3m 4m",
            "1m foo",
            "one second",
            "1 fortnight",
        ] {
            assert!(!is_countdown_duration(duration), "{duration}");
        }
    }

    /// A form's first question, as Claude Code 2.1 draws it on a 90-column screen.
    fn form() -> String {
        format!(
            "{RULE}
←  ☐ Color  ☐ Size  ☐ Pet  ✔ Submit  →

│ Choosing a color for a bike shed is a fun decision that affects how the shed looks in
│ the yard for years to come. Which color would you like for the bike shed?

  1. Sage green
     A soft, natural green that blends into garden settings.
❯ 2. Charcoal grey ✔
     A modern, neutral dark tone that looks sleek and pairs well
     with most homes.
  3. Type something.
{RULE}
  4. Chat about this

Enter to select · Tab/Arrow keys to navigate · Esc to cancel
"
        )
    }

    #[test]
    fn reads_a_whole_question_of_a_form_with_descriptions() {
        let d = read(&form()).unwrap();
        assert_eq!(
            d.question,
            "Choosing a color for a bike shed is a fun decision that affects how the shed looks in the yard for years to come. Which color would you like for the bike shed?"
        );
        let titles: Vec<_> = d.steps.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Color", "Size", "Pet", "Submit"]);
        assert!(d.nav && !d.options[0].check);
        assert_eq!(d.options.len(), 4);
        assert_eq!(d.options[1].label, "Charcoal grey");
        assert!(d.options[1].picked && !d.options[0].picked);
        assert_eq!(
            d.options[1].description,
            "A modern, neutral dark tone that looks sleek and pairs well with most homes."
        );
        assert!(d.options[2].free && d.options[2].description.is_empty());
        assert_eq!(d.options[3].label, "Chat about this");
    }

    #[test]
    fn a_long_form_is_found_far_above_the_bottom() {
        let filler = "     more description\n".repeat(40);
        let screen = form().replace(
            "     A soft, natural green that blends into garden settings.\n",
            &filler,
        );
        let d = read(&screen).unwrap();
        assert_eq!(d.options.len(), 4);
        assert!(d.options[0].description.starts_with("more description"));
    }

    #[test]
    fn reads_checkboxes_and_answered_steps() {
        let screen = format!(
            "{RULE}\n←  ☒ Color  ☐ Size  ☐ Pet  ✔ Submit  →\n\nWhich sizes?\n\n❯ 1. [✔] Small\n         A compact size.\n  2. [ ] Medium\n         A mid-sized shed.\n  3. [ ] Type something\n     Next\n{RULE}\n  4. Chat about this\n"
        );
        let d = read(&screen).unwrap();
        assert_eq!(d.question, "Which sizes?");
        assert!(d.options[0].check && !d.options[3].check);
        assert!(d.steps[0].done && !d.steps[1].done);
        assert_eq!(d.options[0].label, "Small");
        assert!(d.options[0].picked && !d.options[1].picked);
        assert_eq!(d.options[0].description, "A compact size.");
        assert!(d.options[2].free && d.options[2].description.is_empty());
        let only = read(&screen.replace("     Next", "     Submit")).unwrap();
        assert!(only.options[2].description.is_empty());
        // A change in what is picked is a new dialog for the page.
        let other = read(&screen.replace("[✔] Small", "[ ] Small")).unwrap();
        assert_ne!(d.sig, other.sig);
    }

    #[test]
    fn reads_the_review_before_sending() {
        let screen = format!(
            "{RULE}\n←  ☒ Color  ☒ Size  ✔ Submit  →\n\nReview your answers\n\n │ ● Choosing a color for a bike shed is a fun decision that affects how\n │   the shed looks. Which color?\n   → Charcoal grey\n ● Which sizes?\n   → Small, Large\n\n❯ 1. Submit answers\n  2. Cancel\n"
        );
        let d = read(&screen).unwrap();
        assert_eq!(
            d.question,
            "Review your answers\n\n● Choosing a color for a bike shed is a fun decision that affects how the shed looks. Which color?\n→ Charcoal grey\n● Which sizes?\n→ Small, Large"
        );
        assert_eq!(d.options[0].label, "Submit answers");
    }

    #[test]
    fn a_single_question_has_one_step_and_no_arrows() {
        let screen = format!(
            "{RULE}\n ☐ Tea\n\nWhich tea?\n\n❯ 1. Green\n     Light.\n  2. Black\n     Strong.\n  3. Type something.\n"
        );
        let d = read(&screen).unwrap();
        assert_eq!(d.steps.len(), 1);
        assert!(!d.nav);
        assert_eq!(d.question, "Which tea?");
    }

    #[test]
    fn a_numbered_list_without_the_marker_is_not_a_dialog() {
        assert!(read("Steps:\n 1. build\n 2. test\n").is_none());
    }

    #[test]
    fn a_typed_answer_replaces_what_the_text_option_holds() {
        let form = form();
        assert_eq!(
            keys(&form, &DialogInput::Text(3, "a parrot\nplease")),
            [
                Key::Named("Down", 1),
                Key::Text("a parrot please".into()),
                Key::Named("Enter", 1)
            ]
        );
        let typed = form.replace("3. Type something.", "3. a cat");
        assert!(read(&typed).unwrap().options[2].free);
        assert_eq!(
            keys(&typed, &DialogInput::Text(3, "a dog")),
            [
                Key::Named("Down", 1),
                Key::Named("End", 1),
                Key::Named("BSpace", 5),
                Key::Text("a dog".into()),
                Key::Named("Enter", 1)
            ]
        );
        assert_eq!(keys(&form, &DialogInput::Next), [Key::Named("Right", 1)]);
        assert_eq!(keys(&form, &DialogInput::Cancel), [Key::Named("Escape", 1)]);
        // With the cursor in the text box, a digit would be typed there.
        let in_box = form
            .replace("❯ 2. Charcoal", "  2. Charcoal")
            .replace("  3. Type something.", "❯ 3. Type something.");
        assert_eq!(
            keys(&in_box, &DialogInput::Pick(1)),
            [Key::Named("Up", 1), Key::Text("1".into())]
        );
        assert_eq!(
            keys(&in_box, &DialogInput::Cancel),
            [Key::Named("Up", 1), Key::Named("Escape", 1)]
        );
        assert_eq!(
            keys(&in_box, &DialogInput::Text(3, "hi")),
            [Key::Text("hi".into()), Key::Named("Enter", 1)]
        );
        // Not a text option: nothing.
        assert!(keys(&form, &DialogInput::Text(1, "x")).is_empty());
    }

    #[test]
    fn among_checkboxes_the_cursor_goes_to_the_text_option_and_leaves_it() {
        let screen = format!(
            "{RULE}\n←  ☐ Fruit  ✔ Submit  →\n\nWhich fruits?\n\n❯ 1. [ ] apple\n  2. [ ] pear\n  3. [✔] Type something\n     Submit\n{RULE}\n  4. Chat about this\n"
        );
        assert_eq!(
            keys(&screen, &DialogInput::Text(3, "fig")),
            [
                Key::Named("Down", 2),
                Key::Text("fig".into()),
                Key::Named("Up", 1)
            ]
        );
    }

    #[test]
    fn a_numbered_list_in_the_conversation_is_not_a_dialog() {
        let list = "❯ 1. use release builds\n  2. remove the old radio";
        let below = "  ⏵⏵ auto mode on (shift+tab to cycle)";
        let titled = "─────────────────────────────── my-name ─";
        for top in [RULE, titled] {
            // Sent, with the agent at work under it and an empty input box.
            let sent = format!(
                "● Shall I do both?\n\n{list}\n\n● Reading the build first\n\n{top}\n❯ \n{RULE}\n{below}\n"
            );
            assert_eq!(read(&sent), None);
            assert!(keys(&sent, &DialogInput::Cancel).is_empty());
            // Being typed.
            assert_eq!(
                read(&format!("● Shall I?\n\n{top}\n{list}\n{RULE}\n{below}\n")),
                None
            );
            // Above a shell command being typed.
            assert_eq!(
                read(&format!(
                    "{list}\n\n{top}\n! ls\n{RULE}\n  ! for shell mode\n"
                )),
                None
            );
        }
        // Quoted by the agent in its reply.
        assert_eq!(
            read(&format!(
                "● Your prompt was:\n\n  ❯ 1. use release builds\n    2. remove the old radio\n\n{RULE}\n❯ \n{RULE}\n{below}\n"
            )),
            None
        );
        // Where the conversation shows with no input box.
        let detailed = format!(
            "{list}\n\n● Done.\n\n{RULE}\n  Showing detailed transcript · ctrl+o to toggle\n"
        );
        assert_eq!(read(&detailed), None);
        let over = "▔".repeat(42);
        assert_eq!(
            read(&format!(
                "{list}\n\n{over}\n  Settings  Status\n\n  esc to close\n"
            )),
            None
        );
        // A question under it is read as ever.
        let d = read(&format!("{list}\n\n{}", ask("  Ask · Colour"))).unwrap();
        assert_eq!(d.question, "Which colour?");
    }

    /// A form's question as Claude Code 2.1.358 draws it, under `heading`.
    fn ask(heading: &str) -> String {
        format!(
            "{RULE}
{heading}

  Which colour?

  ❯ 1. Red
       Warm.
    2. Blue
       Cool.
    3. Type something else

  ↑/↓ to navigate · enter to select · esc to cancel
"
        )
    }

    fn titles(d: &Dialog) -> Vec<(&str, bool)> {
        d.steps.iter().map(|s| (s.title.as_str(), s.done)).collect()
    }

    #[test]
    fn reads_a_form_under_a_heading() {
        let one = read(&ask("  Ask · Colour")).unwrap();
        assert_eq!(one.question, "Which colour?");
        assert_eq!(titles(&one), [("Colour", false)]);
        assert!(!one.nav);
        assert_eq!(one.options[1].description, "Cool.");
        assert!(one.options[2].free && !one.options[1].free);
        assert_eq!(one.options[2].label, "Type something else");
        // Several, wrapped on a narrow screen.
        let several = read(&ask(
            "  Ask  Shed colour ✔   Paint brand\n   Roof kind   Submit",
        ))
        .unwrap();
        assert_eq!(several.question, "Which colour?");
        assert_eq!(
            titles(&several),
            [
                ("Shed colour", true),
                ("Paint brand", false),
                ("Roof kind", false),
                ("Submit", false)
            ]
        );
        assert!(several.nav);
    }

    #[test]
    fn a_heading_forms_text_option_holds_a_long_answer() {
        let held = ask("  Ask  Colour ✔   Size   Submit").replace(
            "3. Type something else",
            "3. a very long answer that\n       wraps around ✔",
        );
        let d = read(&held).unwrap();
        let text = "a very long answer that wraps around";
        assert_eq!(d.options[2].label, text);
        assert!(d.options[2].free && d.options[2].picked);
        assert!(d.options[2].description.is_empty());
        // Its digit would send the text it holds.
        assert_eq!(
            keys(&held, &DialogInput::Text(3, "plum")),
            [
                Key::Named("Down", 2),
                Key::Named("End", 1),
                Key::Named("BSpace", text.len() as u32),
                Key::Text("plum".into()),
                Key::Named("Enter", 1)
            ]
        );
    }

    #[test]
    fn reads_a_heading_forms_checkboxes_and_review() {
        let checks = format!(
            "{RULE}\n  Ask  Colour ✔   Paints ✔   Submit\n\n  Which paints?\n\n  ❯ 1. [✔] Red\n           Warm.\n    2. [ ] Blue\n           Cool.\n    3. [✔] ochre\n       Next\n\n  space to toggle · esc to cancel\n"
        );
        let d = read(&checks).unwrap();
        assert!(d.options.iter().all(|o| o.check));
        assert_eq!(d.options[2].label, "ochre");
        assert!(d.options[2].free && d.options[2].picked);
        let review = format!(
            "{RULE}\n  Ask  Colour ✔   Paints   Submit\n\n  Colour:  a very long answer\n           that wraps\n  Paints:  Not answered\n\n  ❯ 1. Submit answers\n    2. Cancel\n\n  enter to select · esc to cancel\n"
        );
        let d = read(&review).unwrap();
        assert_eq!(
            d.question,
            "Colour: a very long answer that wraps\nPaints: Not answered"
        );
        assert!(d.options.iter().all(|o| !o.free));
    }

    #[test]
    fn a_permission_prompts_dashed_lines_part_its_text() {
        let dashes = "╌".repeat(42);
        let screen = format!(
            "{RULE}\n Bash command\n Make a file\n\n{dashes}\n touch notes\n{dashes}\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n tab to amend · esc to cancel\n"
        );
        assert_eq!(
            read(&screen).unwrap().question,
            "Bash command Make a file\n\ntouch notes\n\nDo you want to proceed?"
        );
    }

    #[tokio::test]
    async fn a_countdown_tick_keeps_the_same_dialog_answerable() {
        use crate::connector::{Agent, State, Tmux};
        use crate::tmux::Server;
        use std::path::PathBuf;
        use std::sync::Arc;
        use std::time::Duration;

        let root = PathBuf::from(format!("/tmp/mobimux-test-answer-{}", std::process::id()));
        let server = Server {
            socket: root.join("s"),
        };
        let _ = server.run(&["kill-server"]).await;
        let _ = std::fs::remove_dir_all(&root);
        let state = root.join("state");
        std::fs::create_dir_all(&state).unwrap();
        struct Cleanup {
            root: PathBuf,
            server: Server,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::process::Command::new("tmux")
                    .env_remove("TMUX")
                    .arg("-u")
                    .arg("-S")
                    .arg(&self.server.socket)
                    .arg("kill-server")
                    .output();
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
        let _cleanup = Cleanup {
            root: root.clone(),
            server: server.clone(),
        };
        let redraw = root.join("redraw");
        let answered = root.join("answered");
        let stand_in = r#"
import os, sys, time, tty
trigger, answered = sys.argv[1:3]
tty.setraw(sys.stdin.fileno())
def draw(command, remaining):
    dashes = "╌" * 42
    text = "\x1b[H\x1b[2J" + f"""──────────────────────────────────────────
 Bash command

{dashes}
 {command}
{dashes}

│ Deletes only generated files from the invented sample project.
⚠ Claude Code will automatically block this request in {remaining}, to avoid holding up an unattended session

 Do you want to proceed?
 ❯ 1. Yes
   2. No
"""
    os.write(1, text.replace("\n", "\r\n").encode())
draw("printf 'alpha'", "1:28")
while not os.path.exists(trigger):
    time.sleep(0.01)
draw("printf 'alpha'", "1:25")
key = os.read(sys.stdin.fileno(), 1)
with open(answered, "wb") as f:
    f.write(key)
draw("printf 'omega'", "1:25")
time.sleep(300)
"#;
        let new = server
            .new_owned_session(
                "answer",
                &root,
                &[
                    "python3".into(),
                    "-c".into(),
                    stand_in.into(),
                    redraw.to_string_lossy().into_owned(),
                    answered.to_string_lossy().into_owned(),
                ],
                &[],
                &[],
            )
            .await
            .unwrap();
        let app = crate::app::App::new(
            crate::app::Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: vec![],
                relay: None,
                identity: crate::secure::Identity::open(&state).unwrap(),
            },
            crate::store::Store::open(&state.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&state)),
            crate::devices::Devices::open(&state),
        );
        let plugin: Arc<dyn crate::agents::AgentPlugin> = Arc::new(super::super::Claude::default());
        let pane = server
            .panes()
            .await
            .unwrap()
            .into_iter()
            .find(|pane| pane.pane_id == new.pane)
            .unwrap();
        let agent = Agent::local(
            plugin.clone(),
            (pane.pane_pid, 0),
            Default::default(),
            State::Asking,
        );
        let connector: Arc<dyn crate::connector::Connector> = Arc::new(Tmux::new());
        let rec = crate::connector::tmux::session(
            connector,
            crate::monitor::pane_key(&server, &pane.pane_id),
            server.clone(),
            pane,
            Some(agent),
        );

        let mut initial_sig = None;
        let appeared = crate::testutil::until(Duration::from_secs(10), async || {
            let Ok(text) = server.screen_text(&new.pane).await else {
                return false;
            };
            let Some(dialog) = plugin.dialog(&text) else {
                return false;
            };
            if !dialog.question.contains("in 1:28") {
                return false;
            }
            initial_sig = Some(dialog.sig);
            true
        })
        .await;
        assert!(appeared, "the countdown prompt did not appear");
        let sig = initial_sig.unwrap();
        std::fs::write(&redraw, "").unwrap();
        let ticked = crate::testutil::until(Duration::from_secs(10), async || {
            server.screen_text(&new.pane).await.is_ok_and(|text| {
                plugin
                    .dialog(&text)
                    .is_some_and(|dialog| dialog.sig == sig && dialog.question.contains("in 1:25"))
            })
        })
        .await;
        assert!(ticked, "the countdown did not redraw");

        let answer_refresh = app.refresh.notified();
        crate::actions::answer_tmux(&app, &rec, DialogInput::Pick(1), &sig)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), answer_refresh)
            .await
            .expect("the answer did not refresh clients");
        let received = crate::testutil::until(Duration::from_secs(10), async || {
            std::fs::read(&answered).is_ok_and(|answer| answer.as_slice() == b"1")
        })
        .await;
        assert!(received, "the pane did not receive option 1");
        let changed = crate::testutil::until(Duration::from_secs(10), async || {
            server
                .screen_text(&new.pane)
                .await
                .is_ok_and(|text| text.contains("printf 'omega'"))
        })
        .await;
        assert!(changed, "the different command did not appear");

        let error_refresh = app.refresh.notified();
        let error = crate::actions::answer_tmux(&app, &rec, DialogInput::Pick(1), &sig)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no longer on screen"));
        tokio::time::timeout(Duration::from_secs(1), error_refresh)
            .await
            .expect("the stale answer did not refresh clients");
        server.run(&["kill-server"]).await.unwrap();
    }
}
