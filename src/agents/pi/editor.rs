//! pi's input box borders. pi writes into them itself (its working status at the top left, "↑ 3
//! more" when the prompt scrolls), and so do extensions: pi-vim-editor puts its mode (" INSERT ",
//! " NORMAL ") in a corner. A border is a rule with such labels set into it, each with a space on
//! either side.

use std::borrow::Cow;

/// The vim editor's label for its insert mode, where Esc only leaves the mode.
const INSERT: &str = "INSERT";

/// The labels set into a border, or None when `line` is no border.
fn labels(line: &str) -> Option<Vec<&str>> {
    let t = line.trim();
    if t.chars().count() < 20 || !t.starts_with('─') || !t.ends_with('─') {
        return None;
    }
    t.split('─')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let label = part.strip_prefix(' ')?.strip_suffix(' ')?.trim();
            (!label.is_empty()).then_some(label)
        })
        .collect()
}

/// The screen with every border drawn as a plain rule, so that the shared screen readers find the
/// input box between the last two.
pub fn plain(screen: &str) -> Cow<'_, str> {
    let labelled = |l: &str| labels(l).is_some_and(|labels| !labels.is_empty());
    if !screen.lines().any(labelled) {
        return Cow::Borrowed(screen);
    }
    let mut out = String::with_capacity(screen.len());
    for line in screen.lines() {
        if labelled(line) {
            out.push_str(&"─".repeat(line.trim().chars().count()));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    Cow::Owned(out)
}

/// Whether the input box (the last two borders on screen) says the vim editor is in its insert
/// mode.
pub fn insert_mode(screen: &str) -> bool {
    let borders: Vec<Vec<&str>> = screen.lines().filter_map(labels).collect();
    borders
        .iter()
        .rev()
        .take(2)
        .any(|labels| labels.contains(&INSERT))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(n: usize) -> String {
        "─".repeat(n)
    }

    #[test]
    fn reads_the_labels_in_a_border() {
        assert_eq!(labels(&rule(40)), Some(vec![]));
        assert_eq!(
            labels(&format!("{} INSERT ─", rule(40))),
            Some(vec!["INSERT"])
        );
        assert_eq!(
            labels(&format!("── ⠏ Working... {}", rule(40))),
            Some(vec!["⠏ Working..."])
        );
        assert_eq!(
            labels(&format!(
                "── ⠏ Working... {} ↑ 3 more {}",
                rule(20),
                rule(20)
            )),
            Some(vec!["⠏ Working...", "↑ 3 more"])
        );
        // Text, a rule with text after it, and a short line are no borders.
        assert_eq!(labels(" Hello there, here is the plan"), None);
        assert_eq!(labels(&format!("{} and then", rule(30))), None);
        assert_eq!(labels("── a ──"), None);
        assert_eq!(labels(&format!("{}x{}", rule(20), rule(20))), None);
    }

    #[test]
    fn draws_labelled_borders_plain() {
        let top = format!("── ⠏ Working... {}", rule(30));
        let bottom = format!("{} INSERT ─", rule(30));
        let screen = format!(" answer\n{top}\n\n{bottom}\n~ (main)\n");
        assert_eq!(
            plain(&screen),
            format!(
                " answer\n{}\n\n{}\n~ (main)\n",
                rule(top.chars().count()),
                rule(bottom.chars().count())
            )
        );
        let unlabelled = format!(" answer\n{}\n\n{}\n", rule(30), rule(30));
        assert!(matches!(plain(&unlabelled), Cow::Borrowed(_)));
    }

    #[test]
    fn insert_mode_is_read_from_the_input_box() {
        let screen = |top: &str, bottom: &str| {
            format!(" answer\n{top}\n fix it\n{bottom}\n~ (main)\n$0.120 2.0%/400k (auto)\n")
        };
        let working = format!("── ⠏ Working... {}", rule(30));
        assert!(insert_mode(&screen(
            &working,
            &format!("{} INSERT ─", rule(30))
        )));
        assert!(insert_mode(&screen(
            &rule(40),
            &format!("{} INSERT ─", rule(30))
        )));
        // The mode label at the top left.
        assert!(insert_mode(&screen(
            &format!("── INSERT {}", rule(30)),
            &rule(40)
        )));
        assert!(!insert_mode(&screen(
            &working,
            &format!("{} NORMAL ─", rule(30))
        )));
        // Without the vim editor, and with "INSERT" only in the conversation.
        assert!(!insert_mode(&screen(&rule(40), &rule(40))));
        let earlier = format!("{} INSERT ─\n{}", rule(30), screen(&rule(40), &rule(40)));
        assert!(!insert_mode(&earlier));
    }
}
