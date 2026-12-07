//! pi's pickers (`/model`, `/settings`, `/tree`, `/resume`, `/login`…): pi draws one in its input
//! box's place, between the same two rules, so it is told apart by what it says: every picker
//! names its keys, mostly the cancel key (Escape/Ctrl+C) or a line of nothing but keys and what
//! they do, and lists show a counter ("(1/16)"). A prompt in the input box says none of that.

use crate::screen;

/// The picker on this screen, as the lines to show; None while pi's input box is there.
pub fn read(screen: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = screen.lines().collect();
    let rules = screen::rules(&lines);
    let [.., top, bottom] = rules[..] else {
        return None;
    };
    if !lines[top + 1..bottom].iter().any(|l| picker_line(l)) {
        return None;
    }
    // A picker drawn in parts (the tree's title and keys over its list) goes up while the part
    // above names keys too.
    let mut start = top;
    for pair in rules[..rules.len() - 1].windows(2).rev() {
        if !lines[pair[0] + 1..pair[1]].iter().any(|l| key_line(l)) {
            break;
        }
        start = pair[0];
    }
    screen::panel_lines(&lines[start + 1..bottom])
}

/// A line only a picker shows: its cancel key, a list's counter, or a line of keys.
fn picker_line(line: &str) -> bool {
    let t = line.trim();
    t.to_lowercase().contains("escape/ctrl+c") || counter(t) || key_line(t)
}

/// A list's position, as "(3/16)".
fn counter(t: &str) -> bool {
    t.strip_prefix('(')
        .and_then(|r| r.strip_suffix(')'))
        .and_then(|r| r.split_once('/'))
        .is_some_and(|(a, b)| {
            !a.is_empty()
                && !b.is_empty()
                && a.chars().all(|c| c.is_ascii_digit())
                && b.chars().all(|c| c.is_ascii_digit())
        })
}

/// Keys and what they do, joined by " · ", each part starting with a key ("Enter toggle · Ctrl+A
/// all", "↑/↓ move · ←/→ page").
fn key_line(line: &str) -> bool {
    let parts: Vec<&str> = line.trim().split(" · ").collect();
    parts.len() >= 2 && parts.iter().all(|p| key_led(p))
}

fn key_led(part: &str) -> bool {
    const KEYS: [&str; 12] = [
        "ctrl+", "alt+", "shift+", "enter", "escape", "esc ", "tab", "space", "↑", "↓", "←", "→",
    ];
    let p = part.trim().to_lowercase();
    KEYS.iter().any(|k| p.starts_with(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = "────────────────────────────────────────────────────────────";
    const FOOTER: &str =
        "~/projects/app (main)\n$0.000 (sub) 0.0%/1.0M (auto)            model • medium";

    fn screen(above: &str, slot: &str) -> String {
        format!("{above}\n{RULE}\n{slot}\n{RULE}\n{FOOTER}\n")
    }

    #[test]
    fn the_input_box_is_no_picker() {
        assert_eq!(read(&screen(" Hello there", "")), None);
        assert_eq!(
            read(&screen(
                " Hello",
                "fix the tests, then (1 of 2) commit · push"
            )),
            None
        );
        // A prompt about keys is still a prompt.
        assert_eq!(
            read(&screen(" Hi", "make Enter submit · and tab indent")),
            None
        );
        assert_eq!(read(" no rules at all\n"), None);
    }

    #[test]
    fn reads_pickers() {
        let model = screen(
            " Warning: something",
            "  Only showing models with configured API keys\n> \n→ claude-opus-5-5 [anthropic]\n  (1/16)\n  Enter to select · Ctrl+S to set as default · Escape/Ctrl+C to cancel",
        );
        assert_eq!(
            read(&model).unwrap(),
            vec![
                "  Only showing models with configured API keys",
                ">",
                "→ claude-opus-5-5 [anthropic]",
                "  (1/16)",
                "  Enter to select · Ctrl+S to set as default · Escape/Ctrl+C to cancel",
            ]
        );
        let login = screen(
            "",
            " Select authentication method:\n → Sign in with an account\n ↑↓ navigate  enter select  escape/ctrl+c cancel",
        );
        assert!(read(&login).is_some());
        let scoped = screen(
            "",
            "  ✓ claude-opus-5-5 [anthropic]\n  Enter toggle · Ctrl+A all · Ctrl+X clear · Ctrl+S save",
        );
        assert!(read(&scoped).is_some());
        let resume = screen(
            "",
            "Resume Session (Current Folder)\nctrl+s sort · ctrl+n named · ctrl+d delete\n>\n  No sessions in current folder.",
        );
        assert!(read(&resume).is_some());
    }

    #[test]
    fn a_picker_in_parts_shows_whole() {
        let tree = format!(
            " earlier output\n{RULE}\n   Session Tree\n  ↑/↓ move · ←/→ page · ctrl+x copy\n  Type to search:\n{RULE}\n  No entries found\n  (0/0)\n{RULE}\n{FOOTER}\n"
        );
        assert_eq!(
            read(&tree).unwrap(),
            vec![
                "   Session Tree",
                "  ↑/↓ move · ←/→ page · ctrl+x copy",
                "  Type to search:",
                RULE,
                "  No entries found",
                "  (0/0)",
            ]
        );
    }
}
