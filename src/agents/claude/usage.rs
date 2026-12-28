//! Claude Code's usage-limit wording, reset clocks, and built-in auto-continue timer.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use chrono_tz::Tz;

use super::super::{AgentTimer, UsageLimit};
use crate::screen::Key;

pub fn read(screen: &str, last_error: Option<&str>, now: SystemTime) -> Option<UsageLimit> {
    // Reject ordinary panes before parsing dialogs, panels, and ruled input boxes.
    let screen_has_cue = has_screen_candidate(screen);
    let error_candidate = last_error.filter(|e| !is_permanent(e));
    if !screen_has_cue && error_candidate.is_none() {
        return None;
    }

    let (active_lines, is_footer) = if screen_has_cue {
        active_screen_lines(screen)
    } else {
        (Vec::new(), false)
    };
    let joined_footer = is_footer.then(|| active_lines.join(" "));

    if let Some(error) = error_candidate {
        let lower = error.to_lowercase();
        if is_structured_limit(&lower) || limit_wording(&lower) {
            let preferred_zone =
                parse_zone(error).or_else(|| joined_footer.as_deref().and_then(parse_zone));
            let reset_at = structured_epoch(error)
                .or_else(|| retry_after(error, now))
                .or_else(|| raw_epoch(&lower))
                .or_else(|| wall_clock_reset(error, &lower, now, preferred_zone))
                .or_else(|| {
                    screen_reset(&active_lines, joined_footer.as_deref(), now, preferred_zone)
                });
            let agent_timer =
                read_agent_timer(&active_lines, joined_footer.as_deref(), now, preferred_zone);
            return Some(UsageLimit {
                reset_at,
                matched: error.to_string(),
                dismiss_keys: Vec::new(),
                agent_timer,
            });
        }
    }

    for line in active_lines.iter().rev() {
        let lower = line.to_lowercase();
        if !limit_wording(&lower) {
            continue;
        }
        let preferred_zone =
            parse_zone(line).or_else(|| joined_footer.as_deref().and_then(parse_zone));
        if let Some(epoch) = raw_epoch(&lower) {
            let agent_timer =
                read_agent_timer(&active_lines, joined_footer.as_deref(), now, preferred_zone);
            return Some(UsageLimit {
                reset_at: Some(epoch),
                matched: line.clone(),
                dismiss_keys: dismiss_keys(&lower),
                agent_timer,
            });
        }
        if !has_reset_cue(&lower) {
            continue;
        }
        let reset_at = wall_clock_reset(line, &lower, now, preferred_zone).or_else(|| {
            joined_footer.as_deref().and_then(|joined| {
                let joined_lower = joined.to_lowercase();
                wall_clock_reset(joined, &joined_lower, now, preferred_zone)
            })
        });
        let agent_timer =
            read_agent_timer(&active_lines, joined_footer.as_deref(), now, preferred_zone);
        return Some(UsageLimit {
            reset_at,
            matched: line.clone(),
            dismiss_keys: dismiss_keys(&lower),
            agent_timer,
        });
    }

    if let Some(joined) = joined_footer.as_deref() {
        let joined_lower = joined.to_lowercase();
        if limit_wording(&joined_lower) {
            let preferred_zone = parse_zone(joined);
            let agent_timer = read_agent_timer(&active_lines, Some(joined), now, preferred_zone);
            if let Some(epoch) = raw_epoch(&joined_lower) {
                return Some(UsageLimit {
                    reset_at: Some(epoch),
                    matched: joined.to_string(),
                    dismiss_keys: dismiss_keys(&joined_lower),
                    agent_timer,
                });
            }
            if has_reset_cue(&joined_lower) {
                return Some(UsageLimit {
                    reset_at: wall_clock_reset(joined, &joined_lower, now, None),
                    matched: joined.to_string(),
                    dismiss_keys: dismiss_keys(&joined_lower),
                    agent_timer,
                });
            }
        }
    }

    None
}

// When Claude draws its live input box, limit notices belong in the footer below it; scanning
// above would re-arm from scrolled-up transcript history after the limit has already reset.
fn contains_ascii_icase(haystack: &str, needle: &[u8]) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn has_screen_candidate(screen: &str) -> bool {
    contains_ascii_icase(screen, b"limit")
        || contains_ascii_icase(screen, b"automatically")
        || contains_ascii_icase(screen, b"429")
}

fn active_screen_lines(screen: &str) -> (Vec<String>, bool) {
    let plain = super::plain(screen);
    if super::dialog::read(screen).is_none()
        && super::panel(screen).is_none()
        && crate::screen::ruled_input(&plain).is_some()
    {
        return (crate::screen::below_ruled_input(&plain), true);
    }
    let lines = screen
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    (lines, false)
}

fn screen_reset(
    lines: &[String],
    joined_footer: Option<&str>,
    now: SystemTime,
    fallback_zone: Option<Tz>,
) -> Option<SystemTime> {
    for line in lines.iter().rev() {
        let lower = line.to_lowercase();
        if !limit_wording(&lower) {
            continue;
        }
        if let Some(at) =
            raw_epoch(&lower).or_else(|| wall_clock_reset(line, &lower, now, fallback_zone))
        {
            return Some(at);
        }
    }
    if let Some(joined) = joined_footer {
        let lower = joined.to_lowercase();
        if limit_wording(&lower) {
            return raw_epoch(&lower)
                .or_else(|| wall_clock_reset(joined, &lower, now, fallback_zone));
        }
    }
    None
}

fn read_agent_timer(
    lines: &[String],
    joined_footer: Option<&str>,
    now: SystemTime,
    fallback_zone: Option<Tz>,
) -> Option<AgentTimer> {
    let check = |text: &str| {
        let lower = text.to_lowercase();
        let auto =
            lower.contains("continuing automatically") || lower.contains("continue automatically");
        if !(auto && lower.contains("esc to cancel")) {
            return None;
        }
        let at = wall_clock_reset(text, &lower, now, fallback_zone);
        Some(AgentTimer {
            at,
            cancel_keys: vec![Key::Named("Escape", 1)],
        })
    };
    for line in lines.iter().rev() {
        if let Some(timer) = check(line) {
            return Some(timer);
        }
    }
    joined_footer.and_then(check)
}

fn has_reset_cue(lower: &str) -> bool {
    lower.contains("reset")
        || lower.contains("try again")
        || lower.contains("continue automatically")
        || lower.contains("continuing automatically")
}

fn limit_wording(lower: &str) -> bool {
    lower.contains("usage limit reached")
        || lower.contains("5-hour usage limit")
        || lower.contains("five-hour usage limit")
        || lower.contains("hit your 5-hour limit")
        || lower.contains("hit your five-hour limit")
        || lower.contains("weekly usage limit")
        || lower.contains("hit your weekly limit")
        || lower.contains("hit your usage limit")
        || lower.contains("hit your session limit")
        || lower.contains("opus weekly limit")
        || (lower.contains("reached") && lower.contains("usage limit"))
        || (lower.contains("extra usage") && lower.contains("limit"))
}

const MAX_EPOCH_SECS: u64 = 32_503_680_000; // 3000-01-01 UTC
const MAX_RETRY_AFTER_SECS: u64 = 365 * 86_400;

fn bounded_epoch(seconds: u64) -> Option<SystemTime> {
    (seconds <= MAX_EPOCH_SECS)
        .then(|| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
        .flatten()
}

fn raw_epoch(lower: &str) -> Option<SystemTime> {
    let at = lower.find("usage limit reached|")? + "usage limit reached|".len();
    let seconds: String = lower[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    bounded_epoch(seconds.parse().ok()?)
}

fn structured_epoch(error: &str) -> Option<SystemTime> {
    let start = error.find('{')?;
    let value: serde_json::Value = serde_json::from_str(&error[start..]).ok()?;
    let mut objects = vec![&value];
    while let Some(object) = objects.pop() {
        for key in ["reset_at", "resetAt", "rate_limit_reset"] {
            let Some(reset) = object.get(key) else {
                continue;
            };
            if let Some(seconds) = reset.as_u64() {
                let seconds = if seconds > 10_000_000_000 {
                    seconds / 1000
                } else {
                    seconds
                };
                return bounded_epoch(seconds);
            }
            if let Some(text) = reset.as_str()
                && let Ok(at) = DateTime::parse_from_rfc3339(text)
                && let Ok(ms) = u64::try_from(at.timestamp_millis())
                && ms / 1000 <= MAX_EPOCH_SECS
            {
                return UNIX_EPOCH.checked_add(Duration::from_millis(ms));
            }
        }
        if let Some(children) = object.as_object() {
            objects.extend(children.values());
        }
    }
    None
}

fn retry_after(error: &str, now: SystemTime) -> Option<SystemTime> {
    let lower = error.to_lowercase();
    for marker in ["retry-after", "retry_after", "retryafter"] {
        let Some(found) = lower.find(marker) else {
            continue;
        };
        let at = found + marker.len();
        let tail = lower[at..].trim_start_matches([' ', ':', '=', '"']);
        let seconds: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(seconds) = seconds.parse::<u64>()
            && seconds <= MAX_RETRY_AFTER_SECS
        {
            return now.checked_add(Duration::from_secs(seconds));
        }
    }
    None
}

fn is_structured_limit(lower: &str) -> bool {
    lower.contains("429") || lower.contains("rate_limit_error")
}

fn is_permanent(error: &str) -> bool {
    let lower = error.to_lowercase();
    let permanent =
        (lower.contains("401") || lower.contains("403") || lower.contains("invalid_api_key"))
            && !lower.contains("reset");
    let quota = lower.contains("insufficient_quota") && !lower.contains("reset");
    permanent || quota
}

// "esc to cancel" cancels Claude's built-in auto-continue timer (handled via AgentTimer::cancel_keys),
// rather than dismissing a blocking dialog before sending continue.
fn dismiss_keys(lower: &str) -> Vec<Key> {
    if (lower.contains("esc") && !lower.contains("esc to cancel"))
        || lower.contains("continue after")
    {
        vec![Key::Named("Escape", 1)]
    } else {
        Vec::new()
    }
}

struct Clock {
    hour: u32,
    minute: u32,
    day_offset: i64,
    month: Option<u32>,
    day: Option<u32>,
    zone: Option<Tz>,
}

fn wall_clock_reset(
    line: &str,
    lower: &str,
    now: SystemTime,
    fallback_zone: Option<Tz>,
) -> Option<SystemTime> {
    let clock = parse_clock(line, lower, fallback_zone)?;
    let epoch = if let Some(zone) = clock.zone {
        wall_in_zone(zone, now, &clock)?
    } else {
        let chrono_now: DateTime<Local> = now.into();
        let today = chrono_now.date_naive();
        let date = explicit_date(today, &clock)
            .unwrap_or(today + chrono::Duration::days(clock.day_offset));
        let mut naive =
            NaiveDateTime::new(date, NaiveTime::from_hms_opt(clock.hour, clock.minute, 0)?);
        let mut local = resolve_local(&Local, naive)?;
        if clock.month.is_none() && local <= chrono_now {
            naive += chrono::Duration::days(1);
            local = resolve_local(&Local, naive)?;
        }
        local.with_timezone(&chrono::Utc).timestamp()
    };
    u64::try_from(epoch)
        .ok()
        .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)))
}

fn wall_in_zone(zone: Tz, now: SystemTime, clock: &Clock) -> Option<i64> {
    let now = DateTime::<chrono::Utc>::from(now).with_timezone(&zone);
    let today = now.date_naive();
    let date =
        explicit_date(today, clock).unwrap_or(today + chrono::Duration::days(clock.day_offset));
    let mut naive = NaiveDateTime::new(date, NaiveTime::from_hms_opt(clock.hour, clock.minute, 0)?);
    let mut local = resolve_local(&zone, naive)?;
    if clock.month.is_none() && local <= now {
        naive += chrono::Duration::days(1);
        local = resolve_local(&zone, naive)?;
    }
    Some(local.with_timezone(&chrono::Utc).timestamp())
}

fn resolve_local<Z: TimeZone>(zone: &Z, naive: NaiveDateTime) -> Option<DateTime<Z>> {
    zone.from_local_datetime(&naive)
        .latest()
        .or_else(|| zone.from_local_datetime(&naive).earliest())
}

fn explicit_date(today: NaiveDate, clock: &Clock) -> Option<NaiveDate> {
    let (month, day) = (clock.month?, clock.day?);
    let mut year = today.year();
    let mut date = NaiveDate::from_ymd_opt(year, month, day)?;
    if date < today {
        year += 1;
        date = NaiveDate::from_ymd_opt(year, month, day)?;
    }
    Some(date)
}

fn parse_zone(line: &str) -> Option<Tz> {
    let mut rest = line;
    while let Some(open) = rest.find('(') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(')') else {
            break;
        };
        let inside = &after[..close];
        for part in inside.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')) {
            if (part.contains('/') || matches!(part, "UTC" | "GMT"))
                && let Ok(tz) = part.parse::<Tz>()
            {
                return Some(tz);
            }
        }
        rest = &after[close + 1..];
    }
    None
}

fn parse_clock(line: &str, lower: &str, fallback_zone: Option<Tz>) -> Option<Clock> {
    const MARKERS: &[&str] = &[
        "continuing automatically at",
        "continue automatically at",
        "resets at",
        "resets on",
        "reset at",
        "try again at",
        "resets",
        "reset",
    ];
    let zone = parse_zone(line).or(fallback_zone);
    for marker in MARKERS {
        let mut search = 0;
        while let Some(rel) = lower[search..].find(marker) {
            let start = search + rel;
            let end = start + marker.len();
            search = end;
            let next_ok = lower[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_whitespace() || c == ':');
            if !next_ok {
                continue;
            }
            if let Some(clock) = parse_clock_tail(&lower[end..], lower, zone) {
                return Some(clock);
            }
        }
    }
    None
}

fn parse_clock_tail(raw_tail: &str, full_lower: &str, zone: Option<Tz>) -> Option<Clock> {
    let mut tail = raw_tail.trim_start_matches([' ', '\t', ':']);
    let mut day_offset = 0;
    if let Some(after) = strip_word(tail, "tomorrow") {
        day_offset = 1;
        tail = strip_connector(after);
    }
    let (mut month, mut day) = (None, None);
    if let Some((m, d, after)) = leading_month_day(tail) {
        month = Some(m);
        day = Some(d);
        tail = strip_connector(after);
    }
    let (hour, minute, consumed) = clock_number(tail)?;
    let rest = &tail[consumed..];
    if day_offset == 0 && (full_lower.contains("tomorrow") || rest.starts_with(" tomorrow")) {
        day_offset = 1;
    }
    if month.is_none()
        && let Some((m, d)) = month_day(rest)
    {
        month = Some(m);
        day = Some(d);
    }
    Some(Clock {
        hour,
        minute,
        day_offset,
        month,
        day,
        zone,
    })
}

fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(word)?;
    if rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(rest)
}

fn strip_connector(text: &str) -> &str {
    let mut s = text.trim_start_matches([' ', '\t', ',']);
    for word in ["at", "on"] {
        if let Some(after) = strip_word(s, word) {
            s = after.trim_start_matches([' ', '\t', ',']);
        }
    }
    s
}

fn clock_number(text: &str) -> Option<(u32, u32, usize)> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let mut hour: u32 = digits.parse().ok()?;
    let mut at = digits.len();
    let mut minute = 0;
    if text[at..].starts_with(':') {
        at += 1;
        let start = at;
        while text.as_bytes().get(at).is_some_and(u8::is_ascii_digit) && at < start + 2 {
            at += 1;
        }
        minute = text[start..at].parse().ok()?;
    }
    let trimmed = text[at..].trim_start();
    let lead = text[at..].len() - trimmed.len();
    if strip_word(trimmed, "am").is_some() {
        if hour == 0 || hour > 12 {
            return None;
        }
        if hour == 12 {
            hour = 0;
        }
        at += lead + 2;
    } else if strip_word(trimmed, "pm").is_some() {
        if hour == 0 || hour > 12 {
            return None;
        }
        if hour < 12 {
            hour += 12;
        }
        at += lead + 2;
    } else if !text[..at].contains(':') {
        return None;
    }
    (hour < 24 && minute < 60).then_some((hour, minute, at))
}

const MONTHS: [(&str, u32); 12] = [
    ("january", 1),
    ("february", 2),
    ("march", 3),
    ("april", 4),
    ("may", 5),
    ("june", 6),
    ("july", 7),
    ("august", 8),
    ("september", 9),
    ("october", 10),
    ("november", 11),
    ("december", 12),
];

fn leading_month_day(text: &str) -> Option<(u32, u32, &str)> {
    for (name, number) in MONTHS {
        for form in [name, &name[..3]] {
            let Some(after) = strip_word(text, form) else {
                continue;
            };
            let after = after.trim_start_matches([' ', '.', ',']);
            let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(day) = digits.parse::<u32>()
                && (1..=31).contains(&day)
            {
                let rest = &after[digits.len()..];
                let rest = rest
                    .strip_prefix("st")
                    .or_else(|| rest.strip_prefix("nd"))
                    .or_else(|| rest.strip_prefix("rd"))
                    .or_else(|| rest.strip_prefix("th"))
                    .unwrap_or(rest);
                return Some((number, day, rest));
            }
        }
    }
    None
}

fn month_day(text: &str) -> Option<(u32, u32)> {
    for (name, number) in MONTHS {
        for short in [name, &name[..3]] {
            let Some(at) = text.find(short) else {
                continue;
            };
            if at > 0 && text.as_bytes()[at - 1].is_ascii_alphabetic() {
                continue;
            }
            let Some(after) = strip_word(&text[at..], short) else {
                continue;
            };
            let tail = after.trim_start_matches([' ', '.', ',']);
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(day) = digits.parse::<u32>()
                && (1..=31).contains(&day)
            {
                return Some((number, day));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_epoch_limit_is_exact() {
        let found = read("usage limit reached|1767225600", None, UNIX_EPOCH).unwrap();
        assert_eq!(
            found.reset_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_767_225_600))
        );
    }

    #[test]
    fn wall_clock_reset_honours_an_iana_zone() {
        let now = UNIX_EPOCH + Duration::from_secs(1_767_225_600); // 2026-01-01 00:00 UTC
        let found = read(
            "5-hour usage limit reached — resets at 9pm (America/New_York)",
            None,
            now,
        )
        .unwrap();
        let reset = found
            .reset_at
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(reset, 1_767_232_800); // 2026-01-01 02:00 UTC
    }

    #[test]
    fn parses_real_five_hour_and_weekly_transcript_errors_with_agent_timer() {
        // 2026-12-28 17:26 UTC (Europe/London is UTC+0 in winter).
        let now = UNIX_EPOCH + Duration::from_secs(1_798_478_760);
        let screen = concat!(
            "────────────────────────────────────────\n",
            "❯ \n",
            "────────────────────────────────────────\n",
            "  ⚠ Usage limit reached · limit resets 6pm · clau.de/wrap-up\n",
            "    Continuing automatically at 6pm · esc to cancel · /usage-credits to continue now\n",
            "  -- INSERT --\n",
        );
        let found = read(
            screen,
            Some(
                "You've hit your 5-hour limit · resets 6pm (Europe/London) · out of usage credits",
            ),
            now,
        )
        .unwrap();
        let expected_6pm = UNIX_EPOCH + Duration::from_secs(1_798_480_800); // 2026-12-28 18:00 UTC
        assert_eq!(found.reset_at, Some(expected_6pm));
        assert!(found.dismiss_keys.is_empty());
        assert_eq!(
            found.agent_timer,
            Some(AgentTimer {
                at: Some(expected_6pm),
                cancel_keys: vec![Key::Named("Escape", 1)],
            })
        );

        // Weekly limit with date before time ("resets Dec 7, 1pm (Europe/London)").
        // 2026-12-05 10:00 UTC -> 2026-12-07 13:00 UTC.
        let before_weekly = UNIX_EPOCH + Duration::from_secs(1_796_464_800);
        let weekly = read(
            "",
            Some("You've hit your weekly limit · resets Dec 7, 1pm (Europe/London) · out of usage credits"),
            before_weekly,
        )
        .unwrap();
        let expected_weekly = UNIX_EPOCH + Duration::from_secs(1_796_648_400);
        assert_eq!(weekly.reset_at, Some(expected_weekly));
    }

    #[test]
    fn footer_without_transcript_error_detects_reset_and_ignores_scrolled_up_history() {
        let now = UNIX_EPOCH + Duration::from_secs(1_798_478_760); // 2026-12-28 17:26 UTC
        let active_footer = concat!(
            "Some wrap-up text.\n",
            "────────────────────────────────────────\n",
            "❯ \n",
            "────────────────────────────────────────\n",
            "  ⚠ Usage limit reached · limit resets 6pm (UTC) · clau.de/wrap-up\n",
            "    Continuing automatically at 6pm (UTC) · esc to cancel\n",
        );
        let found = read(active_footer, None, now).unwrap();
        let expected_6pm = UNIX_EPOCH + Duration::from_secs(1_798_480_800);
        assert_eq!(found.reset_at, Some(expected_6pm));
        assert!(found.dismiss_keys.is_empty());
        assert_eq!(
            found.agent_timer,
            Some(AgentTimer {
                at: Some(expected_6pm),
                cancel_keys: vec![Key::Named("Escape", 1)],
            })
        );

        // After the limit clears, scrolled-up transcript notices above the ruled input box must
        // not re-arm a wait.
        let cleared = concat!(
            "∷ Usage limit reached again · set to continue automatically at 6pm\n",
            "  ⎿  You've hit your 5-hour limit · resets 6pm (Europe/London) · out of usage credits\n",
            "● Done with the follow-up task.\n",
            "────────────────────────────────────────\n",
            "❯ \n",
            "────────────────────────────────────────\n",
            "  -- INSERT --\n",
        );
        assert!(read(cleared, None, now).is_none());
    }

    #[test]
    fn narrow_wrapped_footer_still_parses_reset_and_timer() {
        let now = UNIX_EPOCH + Duration::from_secs(1_798_478_760); // 2026-12-28 17:26 UTC
        let wrapped = concat!(
            "────────────────────────────────────────\n",
            "❯ \n",
            "────────────────────────────────────────\n",
            "⚠ Usage limit reached · limit resets\n",
            "6pm (UTC) · clau.de/wrap-up\n",
            "Continuing automatically at 6pm (UTC) ·\n",
            "esc to cancel\n",
        );
        let found = read(wrapped, None, now).unwrap();
        let expected_6pm = UNIX_EPOCH + Duration::from_secs(1_798_480_800);
        assert_eq!(found.reset_at, Some(expected_6pm));
        assert_eq!(
            found.agent_timer,
            Some(AgentTimer {
                at: Some(expected_6pm),
                cancel_keys: vec![Key::Named("Escape", 1)],
            })
        );
    }

    #[test]
    fn ordinary_text_and_permanent_errors_do_not_match() {
        assert!(
            read(
                "Write documentation about usage limits and resets.",
                None,
                UNIX_EPOCH
            )
            .is_none()
        );
        assert!(
            read(
                "Check the weekly limit and reset the counter at 6pm.",
                None,
                UNIX_EPOCH
            )
            .is_none()
        );
        assert!(read("", Some("401 invalid_api_key"), UNIX_EPOCH).is_none());
        assert!(read("", Some("429 insufficient_quota"), UNIX_EPOCH).is_none());
    }

    #[test]
    fn structured_error_retry_after_gets_a_reset() {
        let now = UNIX_EPOCH;
        let found = read("", Some("429 rate_limit_error retry-after: 120"), now).unwrap();
        assert_eq!(found.reset_at, Some(now + Duration::from_secs(120)));
    }

    #[test]
    fn sibling_footer_zone_applies_to_reset_and_last_error() {
        let now = UNIX_EPOCH + Duration::from_secs(1_767_225_600); // 2026-01-01 00:00 UTC
        let screen = concat!(
            "────────────────────────────────────────\n",
            "❯ \n",
            "────────────────────────────────────────\n",
            "  ⚠ Usage limit reached · limit resets 9pm\n",
            "    Continuing automatically at 9pm (America/New_York) · esc to cancel\n",
        );
        let expected = UNIX_EPOCH + Duration::from_secs(1_767_232_800); // 2026-01-01 02:00 UTC
        let from_footer = read(screen, None, now).unwrap();
        assert_eq!(from_footer.reset_at, Some(expected));
        let from_error = read(
            screen,
            Some("You've hit your 5-hour limit · resets 9pm"),
            now,
        )
        .unwrap();
        assert_eq!(from_error.reset_at, Some(expected));
    }

    #[test]
    fn untrusted_extreme_timestamps_never_panic() {
        let huge_raw = read(
            "",
            Some("usage limit reached|18446744073709551615"),
            UNIX_EPOCH,
        )
        .unwrap();
        assert_eq!(huge_raw.reset_at, None);

        let huge_retry = read(
            "",
            Some("429 rate_limit_error retry-after: 18446744073709551615"),
            UNIX_EPOCH,
        )
        .unwrap();
        assert_eq!(huge_retry.reset_at, None);

        let huge_json = read(
            "",
            Some(r#"429 {"error":{"type":"rate_limit_error","reset_at":18446744073709551615}}"#),
            UNIX_EPOCH,
        )
        .unwrap();
        assert_eq!(huge_json.reset_at, None);
    }
}
