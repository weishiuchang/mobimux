//! A conversation as every plugin reports it and the page shows it, the same for every agent.

use serde::Serialize;

use crate::agents::kit::one_line;

/// One thing that happened in a conversation, the same for every agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Ev {
    /// A prompt from the user.
    User {
        text: String,
        /// When the transcript recorded it, in milliseconds since the Unix epoch.
        #[serde(skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
    },
    /// The user's answers to the agent's questions, within the turn: said by the user, but not a
    /// prompt of its own.
    Answer {
        answers: Vec<Answered>,
        /// When the transcript recorded it, in milliseconds since the Unix epoch.
        #[serde(skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
    },
    /// Agent text, Markdown.
    Assistant {
        text: String,
        /// When the transcript recorded it, in milliseconds since the Unix epoch.
        #[serde(skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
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
    /// What one of the agent's extensions showed in the conversation, under its name `from`.
    Note {
        from: String,
        text: String,
    },
    /// The agent's request failed (a rate limit, an overloaded or unreachable API): the turn
    /// stopped there.
    Error {
        text: String,
        /// The agent's unformatted error, for structured status and reset fields.
        #[serde(skip)]
        raw: Option<String>,
    },
}

/// One question the agent asked, what the user answered, and any note they added to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Answered {
    pub question: String,
    pub answer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Answered {
    /// The answers as Markdown: each question quoted, then its answer and note.
    pub fn markdown(answers: &[Answered]) -> String {
        answers
            .iter()
            .map(|a| {
                let quote: Vec<String> = a
                    .question
                    .trim()
                    .lines()
                    .map(|l| format!("> {l}"))
                    .collect();
                match &a.note {
                    Some(n) => format!(
                        "{}\n\n{}\n\n_{}_",
                        quote.join("\n"),
                        a.answer.trim(),
                        n.trim()
                    ),
                    None => format!("{}\n\n{}", quote.join("\n"), a.answer.trim()),
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The answers on one line.
    pub fn line(answers: &[Answered]) -> String {
        let each: Vec<String> = answers
            .iter()
            .map(|a| a.answer.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        one_line(&each.join(" · "))
    }
}

/// A file change, shown as a diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Diff {
    pub path: String,
    pub old: String,
    pub new: String,
}

/// Sets the time on the events of one transcript record that render as bubbles. Records without
/// a timestamp leave it unknown.
pub fn stamp(events: &mut [Ev], at: Option<i64>) {
    for ev in events {
        match ev {
            Ev::User { at: t, .. } | Ev::Answer { at: t, .. } | Ev::Assistant { at: t, .. } => {
                *t = at;
            }
            _ => {}
        }
    }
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
    /// The model in use on the shown branch: its latest model change or reply.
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
    /// Compactions so far, which replaced the conversation with a summary.
    pub compactions: u64,
    /// Prompts so far: the turns, the one under way included. See `Turns`.
    pub turns: u64,
    /// How long the agent has spent on its turns, in seconds: from each prompt to the last thing
    /// the agent recorded before the next one.
    pub working_secs: u64,
    /// The latest turn, the one under way included, and the turn before it.
    pub turn: Option<TurnUsage>,
    pub previous_turn: Option<TurnUsage>,
}

/// One turn: from its prompt to the next prompt.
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
    /// How long the agent spent on it, in seconds: from its prompt to the last thing it recorded.
    pub secs: u64,
    /// What its requests cost, in US dollars, where the agent records one.
    pub cost: Option<f64>,
}

/// Where the conversation stood as a turn began.
#[derive(Clone, Copy)]
struct TurnStart {
    /// When its prompt was recorded (or, if not, the first thing after it that was), and the
    /// latest thing in it, in milliseconds.
    time: Option<(i64, i64)>,
    total: Tokens,
    requests: u64,
    context: Option<u64>,
    cost: Option<f64>,
}

impl TurnStart {
    /// The turn's time so far, in milliseconds.
    fn ms(&self) -> u64 {
        self.time.map_or(0, |(s, l)| (l - s).max(0) as u64)
    }
}

/// Splits a conversation into turns, each from a prompt to the next: how many there have been,
/// the time the agent spent on them, and each one's part of the requests. A turn's time runs from
/// its prompt to the last thing the agent recorded in it, so time waiting on the user's answer to
/// a question within a turn counts, and time between turns does not.
#[derive(Default)]
pub struct Turns {
    /// Prompts so far.
    count: u64,
    /// Where the latest turn started.
    start: Option<TurnStart>,
    /// Finished turns' time, in milliseconds.
    done_ms: u64,
    /// The finished turn before the latest.
    previous: Option<TurnUsage>,
}

impl Turns {
    /// Takes what one transcript record, recorded at `at_ms` when it says, added to the
    /// conversation, with the usage after it.
    pub fn saw(&mut self, at_ms: Option<i64>, new: &[Ev], u: &Usage) {
        if new.iter().any(|e| matches!(e, Ev::User { .. })) {
            if let Some(s) = &self.start {
                self.done_ms += s.ms();
                self.previous = self.latest(u);
            }
            self.count += 1;
            self.start = Some(TurnStart {
                time: at_ms.map(|at| (at, at)),
                total: u.total,
                requests: u.requests,
                context: u.context,
                cost: u.cost,
            });
        } else if !new.is_empty()
            && let (Some(s), Some(at)) = (&mut self.start, at_ms)
        {
            // A record that shows nothing does not stretch the turn.
            let (start, last) = s.time.get_or_insert((at, at));
            *last = (*last).max(at).max(*start);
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
            secs: s.ms() / 1000,
            cost: u.cost.map(|c| (c - s.cost.unwrap_or(0.0)).max(0.0)),
        })
    }

    /// Writes the turns into `u`.
    pub fn fill(&self, u: &mut Usage) {
        u.turns = self.count;
        u.working_secs = (self.done_ms + self.start.map_or(0, |s| s.ms())) / 1000;
        u.turn = self.latest(u);
        u.previous_turn = self.previous;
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
    fn stamps_only_the_events_that_are_bubbles() {
        let mut events = [
            Ev::User {
                text: "question".into(),
                at: None,
            },
            Ev::Thinking {
                text: "thinking".into(),
            },
            Ev::Answer {
                answers: vec![],
                at: None,
            },
            Ev::Assistant {
                text: "answer".into(),
                at: None,
            },
            Ev::Status {
                text: "status".into(),
            },
        ];
        stamp(&mut events, Some(1_700_000_000_123));
        assert!(matches!(
            events[0],
            Ev::User {
                at: Some(1_700_000_000_123),
                ..
            }
        ));
        assert!(matches!(events[1], Ev::Thinking { .. }));
        assert!(matches!(
            events[2],
            Ev::Answer {
                at: Some(1_700_000_000_123),
                ..
            }
        ));
        assert!(matches!(
            events[3],
            Ev::Assistant {
                at: Some(1_700_000_000_123),
                ..
            }
        ));
        assert!(matches!(events[4], Ev::Status { .. }));
    }

    #[test]
    fn counts_turns_not_the_time_between_them() {
        let prompt = [Ev::User {
            text: "go".into(),
            at: None,
        }];
        let reply = [Ev::Assistant {
            text: "ok".into(),
            at: None,
        }];
        let u = Usage::default();
        let mut turns = Turns::default();
        let secs = |turns: &Turns| {
            let mut u = Usage::default();
            turns.fill(&mut u);
            (u.turns, u.working_secs, u.turn.map(|t| t.secs))
        };
        turns.saw(Some(0), &reply, &u); // before any prompt: no turn
        assert_eq!(secs(&turns), (0, 0, None));
        turns.saw(Some(1_000), &prompt, &u);
        turns.saw(Some(31_000), &reply, &u);
        turns.saw(Some(61_000), &[], &u); // a record that shows nothing does not stretch the turn
        assert_eq!(secs(&turns), (1, 30, Some(30)));
        turns.saw(Some(600_000), &prompt, &u); // ten minutes idle between turns
        turns.saw(Some(610_500), &reply, &u);
        assert_eq!(secs(&turns), (2, 40, Some(10)));
        // A prompt recorded with no time: its turn is timed from the first thing after it that was.
        turns.saw(None, &prompt, &u);
        turns.saw(Some(700_000), &reply, &u);
        turns.saw(Some(705_000), &reply, &u);
        assert_eq!(secs(&turns), (3, 45, Some(5)));
    }

    #[test]
    fn splits_requests_by_turn() {
        let prompt = [Ev::User {
            text: "go".into(),
            at: None,
        }];
        let t = |input| Tokens {
            input,
            ..Tokens::default()
        };
        let mut u = Usage::default();
        let mut turns = Turns::default();
        // A reply's request: one more, its tokens and cost added, the context it leaves.
        let reply = |u: &mut Usage, turns: &mut Turns, input: u64, context: u64| {
            u.requests += 1;
            u.total = u.total.plus(t(input));
            u.context = Some(context);
            u.cost = Some(u.cost.unwrap_or(0.0) + input as f64 / 100.0);
            turns.saw(None, &[], u);
            turns.fill(u);
        };
        // Before any prompt: no turn.
        reply(&mut u, &mut turns, 5, 5);
        assert_eq!((u.turns, u.turn, u.previous_turn), (0, None, None));
        // The first turn: two requests, growing the context from the reply before it.
        turns.saw(None, &prompt, &u);
        reply(&mut u, &mut turns, 40, 40);
        reply(&mut u, &mut turns, 60, 60);
        let first = TurnUsage {
            requests: 2,
            tokens: t(100),
            context_from: Some(5),
            context_to: Some(60),
            secs: 0,
            cost: Some(1.0),
        };
        assert_eq!((u.turns, u.turn, u.previous_turn), (1, Some(first), None));
        // The next: one request so far, and the first is the finished one.
        turns.saw(None, &prompt, &u);
        reply(&mut u, &mut turns, 30, 70);
        let second = TurnUsage {
            requests: 1,
            tokens: t(30),
            context_from: Some(60),
            context_to: Some(70),
            secs: 0,
            cost: Some(0.3),
        };
        let turn = u.turn.unwrap();
        assert!((turn.cost.unwrap() - 0.3).abs() < 1e-9);
        assert_eq!(
            (
                u.turns,
                TurnUsage {
                    cost: second.cost,
                    ..turn
                },
                u.previous_turn
            ),
            (2, second, Some(first))
        );
    }
}
