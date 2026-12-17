//! Claude Code's usage-limit wording and reset clocks.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use chrono_tz::Tz;

use super::super::UsageLimit;
use crate::screen::Key;

pub fn read(screen: &str, last_error: Option<&str>, now: SystemTime) -> Option<UsageLimit> {
    if let Some(error) = last_error
        && is_temporary(error)
    {
        let reset_at = structured_epoch(error).or_else(|| retry_after(error, now));
        return Some(UsageLimit {
            reset_at,
            matched: error.to_string(),
            dismiss_keys: Vec::new(),
        });
    }
    for line in screen.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let lower = line.to_lowercase();
        if !limit_wording(&lower) {
            continue;
        }
        if let Some(epoch) = raw_epoch(&lower) {
            return Some(UsageLimit {
                reset_at: Some(epoch),
                matched: line.to_string(),
                dismiss_keys: dismiss_keys(&lower),
            });
        }
        if !lower.contains("reset") && !lower.contains("try again") {
            continue;
        }
        return Some(UsageLimit {
            reset_at: wall_clock_reset(line, &lower, now),
            matched: line.to_string(),
            dismiss_keys: dismiss_keys(&lower),
        });
    }
    None
}

fn limit_wording(lower: &str) -> bool {
    lower.contains("usage limit reached")
        || lower.contains("5-hour usage limit")
        || lower.contains("five-hour usage limit")
        || lower.contains("weekly usage limit")
        || lower.contains("opus weekly limit")
        || (lower.contains("reached") && lower.contains("usage limit"))
        || (lower.contains("extra usage") && lower.contains("limit"))
}

fn raw_epoch(lower: &str) -> Option<SystemTime> {
    let at = lower.find("usage limit reached|")? + "usage limit reached|".len();
    let seconds: String = lower[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some(UNIX_EPOCH + Duration::from_secs(seconds.parse().ok()?))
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
                return Some(UNIX_EPOCH + Duration::from_secs(seconds));
            }
            if let Some(text) = reset.as_str()
                && let Ok(at) = DateTime::parse_from_rfc3339(text)
            {
                return Some(UNIX_EPOCH + Duration::from_millis(at.timestamp_millis() as u64));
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
        if let Ok(seconds) = seconds.parse::<u64>() {
            return Some(now + Duration::from_secs(seconds));
        }
    }
    None
}

fn is_temporary(error: &str) -> bool {
    let lower = error.to_lowercase();
    let limited = lower.contains("429") || lower.contains("rate_limit_error");
    if !limited {
        return false;
    }
    let permanent =
        (lower.contains("401") || lower.contains("403") || lower.contains("invalid_api_key"))
            && !lower.contains("reset");
    let quota = lower.contains("insufficient_quota") && !lower.contains("reset");
    !permanent && !quota
}

fn dismiss_keys(lower: &str) -> Vec<Key> {
    if lower.contains("esc") || lower.contains("continue after") {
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

fn wall_clock_reset(line: &str, lower: &str, now: SystemTime) -> Option<SystemTime> {
    let clock = parse_clock(line, lower)?;
    let epoch = if let Some(zone) = clock.zone {
        wall_in_zone(zone, now, &clock)?
    } else {
        let chrono_now: DateTime<Local> = now.into();
        let today = chrono_now.date_naive();
        let date = explicit_date(today, &clock)
            .unwrap_or(today + chrono::Duration::days(clock.day_offset));
        let naive = NaiveDateTime::new(date, NaiveTime::from_hms_opt(clock.hour, clock.minute, 0)?);
        let mut local = Local.from_local_datetime(&naive).single()?;
        if clock.month.is_none() && local <= chrono_now {
            let next = NaiveDateTime::new(date + chrono::Duration::days(1), naive.time());
            local = Local.from_local_datetime(&next).single()?;
        }
        local.with_timezone(&chrono::Utc).timestamp()
    };
    (epoch >= 0).then_some(UNIX_EPOCH + Duration::from_secs(epoch as u64))
}

fn wall_in_zone(zone: Tz, now: SystemTime, clock: &Clock) -> Option<i64> {
    let now = DateTime::<chrono::Utc>::from(now).with_timezone(&zone);
    let today = now.date_naive();
    let date =
        explicit_date(today, clock).unwrap_or(today + chrono::Duration::days(clock.day_offset));
    let mut naive = NaiveDateTime::new(date, NaiveTime::from_hms_opt(clock.hour, clock.minute, 0)?);
    let mut local = zone.from_local_datetime(&naive).single()?;
    if clock.month.is_none() && local <= now {
        naive += chrono::Duration::days(1);
        local = zone.from_local_datetime(&naive).single()?;
    }
    Some(local.with_timezone(&chrono::Utc).timestamp())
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

fn parse_clock(line: &str, lower: &str) -> Option<Clock> {
    let marker = ["resets at", "reset at", "resets on", "try again at"]
        .into_iter()
        .find_map(|m| lower.find(m).map(|at| (at, m.len())))?;
    let tail = line[marker.0 + marker.1..].trim_start();
    let (hour, minute, consumed) = clock_number(tail)?;
    let rest = &tail[consumed..];
    let rest_lower = rest.to_lowercase();
    let day_offset = if lower.contains("tomorrow") || rest_lower.starts_with(" tomorrow") {
        1
    } else {
        0
    };
    let (month, day) = month_day(&rest_lower).unwrap_or((None, None));
    let zone = line.split(['(', ')']).nth(1).and_then(|text| {
        text.split_whitespace()
            .find(|part| part.contains('/'))
            .and_then(|part| part.parse::<Tz>().ok())
    });
    Some(Clock {
        hour,
        minute,
        day_offset,
        month,
        day,
        zone,
    })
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
    let suffix = text[at..].trim_start().to_lowercase();
    if suffix.starts_with("am") {
        if hour == 12 {
            hour = 0;
        }
        at += text[at..].len() - text[at..].trim_start().len() + 2;
    } else if suffix.starts_with("pm") {
        if hour < 12 {
            hour += 12;
        }
        at += text[at..].len() - text[at..].trim_start().len() + 2;
    } else if !text[..at].contains(':') {
        return None;
    }
    (hour < 24 && minute < 60).then_some((hour, minute, at))
}

fn month_day(text: &str) -> Option<(Option<u32>, Option<u32>)> {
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
    for (name, number) in MONTHS {
        for short in [name, &name[..3]] {
            let Some(at) = text.find(short) else { continue };
            let tail = text[at + short.len()..].trim_start_matches([' ', ',']);
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(day) = digits.parse::<u32>()
                && (1..=31).contains(&day)
            {
                return Some((Some(number), Some(day)));
            }
        }
    }
    Some((None, None))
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
    fn ordinary_text_and_permanent_errors_do_not_match() {
        assert!(
            read(
                "Write documentation about usage limits and resets.",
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
}
