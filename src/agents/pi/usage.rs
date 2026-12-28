//! Temporary rate limits in pi's structured API errors.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::DateTime;
use serde_json::Value;

use super::super::UsageLimit;

pub fn read(last_error: Option<&str>, now: SystemTime) -> Option<UsageLimit> {
    let error = last_error?;
    let lower = error.to_lowercase();
    if !(lower.contains("429") || lower.contains("rate_limit_error")) {
        return None;
    }
    let permanent =
        (lower.contains("401") || lower.contains("403") || lower.contains("invalid_api_key"))
            && !lower.contains("reset");
    let unpaid = lower.contains("insufficient_quota") && !lower.contains("reset");
    if permanent || unpaid {
        return None;
    }
    Some(UsageLimit {
        reset_at: structured_reset(error).or_else(|| retry_after(&lower, now)),
        matched: error.to_string(),
        dismiss_keys: Vec::new(),
        agent_timer: None,
    })
}

const MAX_EPOCH_SECS: u64 = 32_503_680_000; // 3000-01-01 UTC
const MAX_RETRY_AFTER_SECS: u64 = 365 * 86_400;

fn structured_reset(error: &str) -> Option<SystemTime> {
    let start = error.find('{')?;
    let value: Value = serde_json::from_str(&error[start..]).ok()?;
    let mut objects = vec![&value];
    while let Some(object) = objects.pop() {
        for key in ["reset_at", "resetAt", "rate_limit_reset", "rateLimitReset"] {
            let Some(reset) = object.get(key) else {
                continue;
            };
            if let Some(seconds) = reset.as_u64() {
                let seconds = if seconds > 10_000_000_000 {
                    seconds / 1000
                } else {
                    seconds
                };
                return (seconds <= MAX_EPOCH_SECS)
                    .then(|| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
                    .flatten();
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
    for marker in ["retry-after", "retry_after", "retryafter"] {
        let Some(found) = error.find(marker) else {
            continue;
        };
        let tail = error[found + marker.len()..].trim_start_matches([' ', ':', '=', '"']);
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(seconds) = digits.parse::<u64>()
            && seconds <= MAX_RETRY_AFTER_SECS
        {
            return now.checked_add(Duration::from_secs(seconds));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_reset_and_retry_after() {
        let epoch = read(
            Some(r#"429 {"error":{"type":"rate_limit_error","reset_at":1767225600}}"#),
            UNIX_EPOCH,
        )
        .unwrap();
        assert_eq!(
            epoch.reset_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_767_225_600))
        );
        let backoff = read(Some("429 rate_limit_error retry-after: 120"), UNIX_EPOCH).unwrap();
        assert_eq!(
            backoff.reset_at,
            Some(UNIX_EPOCH + Duration::from_secs(120))
        );
    }

    #[test]
    fn generic_rate_limit_uses_backoff_but_permanent_errors_do_not_match() {
        assert_eq!(
            read(Some("429 rate_limit_error"), UNIX_EPOCH)
                .unwrap()
                .reset_at,
            None
        );
        assert!(read(Some("401 invalid_api_key"), UNIX_EPOCH).is_none());
        assert!(read(Some("403 rate_limit_error"), UNIX_EPOCH).is_none());
        assert!(read(Some("429 insufficient_quota"), UNIX_EPOCH).is_none());
        assert!(read(Some("500 overloaded"), UNIX_EPOCH).is_none());
    }

    #[test]
    fn oversized_reset_timestamps_fall_back_without_panicking() {
        let huge_epoch = read(
            Some(r#"429 {"error":{"type":"rate_limit_error","reset_at":18446744073709551615}}"#),
            UNIX_EPOCH,
        )
        .unwrap();
        assert_eq!(huge_epoch.reset_at, None);
        let huge_retry = read(
            Some("429 rate_limit_error retry-after: 18446744073709551615"),
            UNIX_EPOCH,
        )
        .unwrap();
        assert_eq!(huge_retry.reset_at, None);
    }
}
