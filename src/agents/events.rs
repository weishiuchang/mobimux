//! A conversation as every plugin reports it and the page shows it, the same for every agent.

use serde::Serialize;

/// One thing that happened in a conversation, the same for every agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Ev {
    /// A prompt from the user.
    User {
        text: String,
    },
    /// Agent text, Markdown.
    Assistant {
        text: String,
    },
    Thinking {
        text: String,
    },
    /// A tool call. `summary` is one line saying what it does.
    Tool {
        id: String,
        name: String,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        diff: Option<Diff>,
    },
    /// The result of the tool call `id`.
    Result {
        id: String,
        text: String,
        error: bool,
    },
    /// Something that is neither side speaking: a slash command's output, a compaction, a model
    /// change.
    Status {
        text: String,
    },
    /// The agent's request failed (a rate limit, an overloaded or unreachable API): the turn
    /// stopped there.
    Error {
        text: String,
    },
}

/// A file change, shown as a diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diff {
    pub path: String,
    pub old: String,
    pub new: String,
}

/// The `Status` text of a turn the user interrupted, the same for every agent.
pub const INTERRUPTED: &str = "Interrupted";

/// The tokens of one request to the model, as the agent recorded them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Tokens {
    /// Read fresh, not from the prompt cache.
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Tokens {
    /// Everything the request read and wrote: about what the next request starts with.
    pub fn context(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.output
    }

    pub fn plus(self, o: Tokens) -> Tokens {
        Tokens {
            input: self.input + o.input,
            cache_read: self.cache_read + o.cache_read,
            cache_write: self.cache_write + o.cache_write,
            output: self.output + o.output,
        }
    }

    pub fn minus(self, o: Tokens) -> Tokens {
        Tokens {
            input: self.input.saturating_sub(o.input),
            cache_read: self.cache_read.saturating_sub(o.cache_read),
            cache_write: self.cache_write.saturating_sub(o.cache_write),
            output: self.output.saturating_sub(o.output),
        }
    }
}

/// What a conversation has used of its model, from what the agent recorded for each request: an
/// estimate, since the agent's own background requests (titles, summaries) may not be recorded.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Usage {
    /// The model of the latest reply.
    pub model: Option<String>,
    /// How full the model's context is: the latest reply's tokens, None just after a compaction
    /// until the next reply says.
    pub context: Option<u64>,
    /// The model's context window, when known.
    pub window: Option<u64>,
    /// Requests to the model so far, and their tokens summed.
    pub requests: u64,
    pub total: Tokens,
    /// What the agent recorded the requests cost, in US dollars, where it records one.
    pub cost: Option<f64>,
    /// The provider of `model`, where the agent names one.
    pub provider: Option<String>,
    /// How long the agent has spent on its turns, in seconds: from each prompt to the last thing
    /// the agent recorded before the next one. See `TurnClock`.
    pub working_secs: u64,
    /// The latest turn, the one under way included, and the turn before it. See `TurnTokens`.
    pub turn: Option<TurnUsage>,
    pub previous_turn: Option<TurnUsage>,
}

/// One turn's part of the conversation's requests, from its prompt to the next prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct TurnUsage {
    /// Requests to the model: one per step, each sending the whole conversation again.
    pub requests: u64,
    /// Their tokens summed.
    pub tokens: Tokens,
    /// How full the context was as the turn began, and at its latest reply; None when not known
    /// (before the first reply, and just after a compaction).
    pub context_from: Option<u64>,
    pub context_to: Option<u64>,
}

/// Where the conversation stood as a turn began.
#[derive(Clone, Copy)]
struct TurnStart {
    total: Tokens,
    requests: u64,
    context: Option<u64>,
}

/// Splits a conversation's requests by turn: a turn's are those from its prompt to the next.
#[derive(Default)]
pub struct TurnTokens {
    /// Where the latest turn started.
    start: Option<TurnStart>,
    /// The finished turn before it.
    previous: Option<TurnUsage>,
}

impl TurnTokens {
    /// Takes what one transcript record added to the conversation, with the usage so far.
    pub fn saw(&mut self, new: &[Ev], u: &Usage) {
        if new.iter().any(|e| matches!(e, Ev::User { .. })) {
            if self.start.is_some() {
                self.previous = self.latest(u);
            }
            self.start = Some(TurnStart {
                total: u.total,
                requests: u.requests,
                context: u.context,
            });
        }
    }

    /// The latest turn, as of `u`.
    fn latest(&self, u: &Usage) -> Option<TurnUsage> {
        let s = self.start?;
        Some(TurnUsage {
            requests: u.requests.saturating_sub(s.requests),
            tokens: u.total.minus(s.total),
            context_from: s.context,
            context_to: u.context,
        })
    }

    /// Writes the turns into `u`.
    pub fn fill(&self, u: &mut Usage) {
        u.turn = self.latest(u);
        u.previous_turn = self.previous;
    }
}

/// Adds up the time an agent spends on its turns, from the times its transcript records: a turn
/// runs from its prompt to the last event before the next prompt. Time waiting on the user's
/// answer to a question within a turn counts; time between turns does not.
#[derive(Default)]
pub struct TurnClock {
    /// When the turn under way started, and the latest event in it, in milliseconds.
    turn: Option<(i64, i64)>,
    /// Finished turns, in milliseconds.
    done: u64,
}

impl TurnClock {
    /// Takes what one transcript record at `at_ms` added to the conversation.
    pub fn saw(&mut self, at_ms: i64, new: &[Ev]) {
        if new.iter().any(|e| matches!(e, Ev::User { .. })) {
            self.close();
            self.turn = Some((at_ms, at_ms));
        } else if !new.is_empty()
            && let Some((_, last)) = &mut self.turn
        {
            *last = (*last).max(at_ms);
        }
    }

    fn close(&mut self) {
        if let Some((start, last)) = self.turn.take() {
            self.done += (last - start).max(0) as u64;
        }
    }

    /// The turns' time so far, the one under way included, in seconds.
    pub fn secs(&self) -> u64 {
        let open = self.turn.map_or(0, |(s, l)| (l - s).max(0) as u64);
        (self.done + open) / 1000
    }
}

/// An RFC 3339 time in UTC (`2026-12-05T03:25:55.972Z`, as transcripts record them) in
/// milliseconds since the epoch. None for anything else, offsets other than `Z` and `+00:00`
/// included.
pub fn utc_millis(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let time = time
        .strip_suffix('Z')
        .or_else(|| time.strip_suffix("+00:00"))?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let ms = match frac.get(..3.min(frac.len())) {
        Some(f) if !f.is_empty() => f.parse::<i64>().ok()? * 10_i64.pow(3 - f.len() as u32),
        _ => 0,
    };
    // Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hh) * 60 + mm) * 60_000 + ss * 1000 + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_transcript_times() {
        assert_eq!(utc_millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            utc_millis("2026-12-05T03:25:55.972Z"),
            Some(1_796_441_155_972)
        );
        assert_eq!(
            utc_millis("2000-03-01T00:00:00.5+00:00"),
            Some(951_868_800_500)
        );
        assert_eq!(utc_millis("2026-12-05T03:25:55+01:00"), None);
        assert_eq!(utc_millis("yesterday"), None);
    }

    #[test]
    fn counts_turns_not_the_time_between_them() {
        let prompt = [Ev::User { text: "go".into() }];
        let reply = [Ev::Assistant { text: "ok".into() }];
        let mut c = TurnClock::default();
        c.saw(0, &reply); // before any prompt: no turn
        c.saw(1_000, &prompt);
        c.saw(31_000, &reply);
        c.saw(61_000, &[]); // a record that shows nothing does not stretch the turn
        assert_eq!(c.secs(), 30);
        c.saw(600_000, &prompt); // ten minutes idle between turns
        c.saw(610_500, &reply);
        assert_eq!(c.secs(), 40);
    }

    #[test]
    fn splits_tokens_by_turn() {
        let prompt = [Ev::User { text: "go".into() }];
        let t = |input| Tokens {
            input,
            ..Tokens::default()
        };
        let mut u = Usage::default();
        let mut turns = TurnTokens::default();
        // A reply's request: one more, its tokens added, the context it leaves.
        let reply = |u: &mut Usage, turns: &mut TurnTokens, input: u64, context: u64| {
            u.requests += 1;
            u.total = u.total.plus(t(input));
            u.context = Some(context);
            turns.saw(&[], u);
            turns.fill(u);
        };
        // Before any prompt: no turn.
        reply(&mut u, &mut turns, 5, 5);
        assert_eq!((u.turn, u.previous_turn), (None, None));
        // The first turn: two requests, growing the context from the reply before it.
        turns.saw(&prompt, &u);
        reply(&mut u, &mut turns, 40, 40);
        reply(&mut u, &mut turns, 60, 60);
        let first = TurnUsage {
            requests: 2,
            tokens: t(100),
            context_from: Some(5),
            context_to: Some(60),
        };
        assert_eq!((u.turn, u.previous_turn), (Some(first), None));
        // The next: one request so far, and the first is the finished one.
        turns.saw(&prompt, &u);
        reply(&mut u, &mut turns, 30, 70);
        let second = TurnUsage {
            requests: 1,
            tokens: t(30),
            context_from: Some(60),
            context_to: Some(70),
        };
        assert_eq!((u.turn, u.previous_turn), (Some(second), Some(first)));
    }
}
