//! Claude Code's dialogs as it draws them: permission prompts, and the question forms of its
//! AskUserQuestion tool. A form has a tab per question (`←  ☐ Color  ☒ Size  ✔ Submit  →`), the
//! question (long ones quoted with `│`), numbered options each with a description below it,
//! checkboxes (`[ ]`, `[✔]`, with `Next` or `Submit` under them) when several may be picked, a
//! last option that takes typed text (`Type something.`, then what was typed) set off by a rule
//! from `Chat about this`, and a review of the answers before they are sent. A digit picks an
//! option (and moves to the next question), or turns a checkbox on or off; the arrow keys move
//! between questions. The text option takes typing while the cursor is on it.

use crate::screen::{Dialog, DialogInput, DialogOption, DialogStep, Key};

/// Dialogs are looked for only in this many lines at the bottom of the screen: a form with a long
/// question and an option description each takes many.
const WINDOW: usize = 80;

/// The selection glyph: a numbered list without it on one option is not a dialog.
const MARKER: char = '❯';

/// The option that takes typed text, as Claude Code labels it while it holds none.
const FREE: &str = "Type something";

/// The line under a form's checkboxes that moves on: to the next question, or to sending the
/// answers when the question is the only one.
const MOVE_ON: [&str; 2] = ["Next", "Submit"];

/// The dialog at the bottom of the screen, if there is one.
pub fn read(screen: &str) -> Option<Dialog> {
    read_at(screen).map(|(d, _)| d)
}

/// The dialog at the bottom of the screen, and the number of the option the cursor is on.
fn read_at(screen: &str) -> Option<(Dialog, u32)> {
    let lines: Vec<&str> = screen.trim_end().lines().collect();
    let from = lines.len().saturating_sub(WINDOW);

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

    let cursor = found.iter().find(|(_, o)| o.marked).map_or(1, |(_, o)| o.n);
    let mut options = Vec::new();
    for (i, (idx, o)) in found.iter().enumerate() {
        let end = found.get(i + 1).map_or(lines.len(), |(next, _)| *next);
        let below = &lines[idx + 1..end];
        let description = below
            .iter()
            .take_while(|l| !is_rule(l))
            .filter(|l| indent(l) > o.col && !MOVE_ON.contains(&l.trim()))
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let (label, check, picked) = read_label(&o.label);
        // A rule between it and the next option marks the form's text option.
        let ruled = i + 1 < found.len() && below.iter().any(|l| is_rule(l));
        options.push(DialogOption {
            n: o.n,
            free: ruled || is_placeholder(&label),
            label,
            description,
            picked,
            check,
        });
    }

    // The question: the text between the dialog's top (its tab bar or a rule) and option 1.
    let first = found[0].0;
    let top = (from..first)
        .rev()
        .find(|&i| is_rule(lines[i]) || steps_of(lines[i]).is_some());
    let (steps, nav) = top
        .and_then(|i| steps_of(lines[i]))
        .unwrap_or((Vec::new(), false));
    let body = match top {
        Some(top) => &lines[top + 1..first],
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
    let question = unwrap(body);

    let sig = std::iter::once(question.as_str())
        .chain(steps.iter().map(|s| if s.done { "☒" } else { "☐" }))
        .chain(
            options
                .iter()
                .flat_map(|o| [o.label.as_str(), if o.picked { "✔" } else { "" }]),
        )
        .collect::<Vec<_>>()
        .join("\u{1f}");
    Some((
        Dialog {
            question,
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
            // Among checkboxes a digit only ticks the option: the arrows take the cursor there.
            // Elsewhere its digit does.
            let to_it = match (checks, n.cmp(&cursor)) {
                (_, std::cmp::Ordering::Equal) => None,
                (false, _) => Some(Key::Text(n.to_string())),
                (true, std::cmp::Ordering::Greater) => Some(Key::Named("Down", n - cursor)),
                (true, std::cmp::Ordering::Less) => Some(Key::Named("Up", cursor - n)),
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
    label.trim_end_matches('.') == FREE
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

/// A horizontal rule across the screen: `─────`.
/// A dialog's top: a rule, or the line of `▔` a panel's dialog (such as `/model`) is drawn under.
fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t.chars().count() >= 10 && (t.chars().all(|c| c == '─') || t.chars().all(|c| c == '▔'))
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
/// paragraph breaks. A line starting with a bullet or an arrow starts a line of its own.
fn unwrap(lines: &[&str]) -> String {
    let mut paras: Vec<String> = Vec::new();
    let mut cur = String::new();
    for l in lines {
        let t = l.trim();
        let t = t.strip_prefix('│').map_or(t, str::trim);
        if t.is_empty() {
            if !cur.is_empty() {
                paras.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            let own_line = t.starts_with(['●', '→', '•', '⎿', '-', '*', '·']);
            cur.push(if own_line { '\n' } else { ' ' });
        }
        cur.push_str(t);
    }
    if !cur.is_empty() {
        paras.push(cur);
    }
    paras.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "──────────────────────────────────────────";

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
                Key::Text("3".into()),
                Key::Text("a parrot please".into()),
                Key::Named("Enter", 1)
            ]
        );
        let typed = form.replace("3. Type something.", "3. a cat");
        assert!(read(&typed).unwrap().options[2].free);
        assert_eq!(
            keys(&typed, &DialogInput::Text(3, "a dog")),
            [
                Key::Text("3".into()),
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
}
