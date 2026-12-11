//! Suggested next prompts. After a turn, while a chat of it is open, the agent's own program runs
//! once more, headless (no tools, no saved session, in a folder of its own), with the turn on
//! stdin, and answers with a few likely next prompts; the page shows them before the saved
//! prompts. Each turn is asked about once. What comes back is model output: shown as text, and
//! never sent unless the user sends it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

use crate::agents::{AgentPlugin, Ev, Usage};
use crate::app::App;

/// How many suggestions a turn gets.
pub const COUNT: usize = 3;
/// How long a suggestion command may take.
const TIMEOUT: Duration = Duration::from_secs(60);
/// How much of the user's prompt, and of the end of the reply, the command is given.
const PROMPT_CHARS: usize = 2000;
const REPLY_CHARS: usize = 6000;
/// The longest suggestion kept.
const ITEM_MAX: usize = 200;
/// Conversations whose latest suggestions are remembered.
const KEEP: usize = 64;
/// Suggestion commands running at once.
const AT_ONCE: usize = 2;

const ASK: &str = "You suggest what a user is likely to type next to their coding agent, to \
spare them typing on a phone. Below are the user's last message and the agent's reply. Write \
exactly 3 short messages the user might send next, in the user's voice, each one line of at most \
12 words. Write only those 3 lines: no numbering, quotes or other text.";

/// The latest suggestions of each conversation, by transcript.
pub struct Cache {
    turns: HashMap<PathBuf, Turn>,
    permits: Arc<Semaphore>,
}

impl Default for Cache {
    fn default() -> Self {
        Cache {
            turns: HashMap::new(),
            permits: Arc::new(Semaphore::new(AT_ONCE)),
        }
    }
}

struct Turn {
    /// Which turn: a hash of its prompt and reply.
    key: u64,
    /// None while the command runs.
    items: Option<Vec<String>>,
}

/// What one suggestion command needs.
pub struct Job {
    pub plugin: Arc<dyn AgentPlugin>,
    /// The agent's process, as `(pid, start time)`, for its environment and its models.
    pub process: (u32, u64),
    pub usage: Usage,
    pub prompt: String,
    pub reply: String,
    /// The user's saved prompts, not to be suggested again.
    pub saved: Vec<String>,
    /// The command line, as the user set it or the agent's default.
    pub command: String,
}

/// The suggestions for a conversation's latest turn (`key`, from `turn_key`): empty while they
/// are being made, which the first call for a turn starts, and when none could be.
pub fn for_turn(app: &Arc<App>, path: &Path, key: u64, job: impl FnOnce() -> Job) -> Vec<String> {
    let mut cache = app.suggestions();
    if let Some(t) = cache.turns.get(path)
        && t.key == key
    {
        return t.items.clone().unwrap_or_default();
    }
    if cache.turns.len() >= KEEP {
        cache.turns.retain(|_, t| t.items.is_none());
    }
    cache
        .turns
        .insert(path.to_path_buf(), Turn { key, items: None });
    let permits = cache.permits.clone();
    drop(cache);
    let job = job();
    let dir = folder(app);
    let app = app.clone();
    let path = path.to_path_buf();
    tokio::spawn(async move {
        let _permit = permits.acquire_owned().await;
        let items = run(&job, &dir).await.unwrap_or_else(|e| {
            tracing::warn!("suggesting next prompts: {e:#}");
            Vec::new()
        });
        if let Some(t) = app.suggestions().turns.get_mut(&path)
            && t.key == key
        {
            t.items = Some(items);
        }
    });
    Vec::new()
}

/// Where suggestion commands run: an empty folder of mobimux's, so no project's files or
/// settings come into them.
fn folder(app: &App) -> PathBuf {
    app.store
        .path()
        .parent()
        .unwrap_or(Path::new("/"))
        .join("suggest")
}

/// The latest turn's prompt and reply, when the turn ended with a reply.
pub fn last_turn(events: &[Ev]) -> Option<(&str, String)> {
    let at = events.iter().rposition(|e| matches!(e, Ev::User { .. }))?;
    let Ev::User { text: prompt, .. } = &events[at] else {
        return None;
    };
    let after = &events[at + 1..];
    let last = after
        .iter()
        .rev()
        .find(|e| !matches!(e, Ev::Thinking { .. } | Ev::Status { .. } | Ev::Note { .. }))?;
    if !matches!(last, Ev::Assistant { .. }) {
        return None;
    }
    let reply = after
        .iter()
        .filter_map(|e| match e {
            Ev::Assistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Some((prompt, reply))
}

/// Which turn: changes with its prompt or reply.
pub fn turn_key(prompt: &str, reply: &str) -> u64 {
    crate::monitor::hash_str(&format!("{prompt}\u{0}{reply}"))
}

async fn run(job: &Job, dir: &Path) -> Result<Vec<String>> {
    crate::store::private_dir(dir)?;
    let args = command_args(job, dir).await?;
    let (program, rest) = args.split_first().context("the command is empty")?;
    let mut child = tokio::process::Command::new(program)
        .args(rest)
        .current_dir(dir)
        .envs(job.plugin.suggest_env(job.process.0))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    // The conversation goes on stdin: not in the command line, which every user can read.
    let mut stdin = child.stdin.take().context("no stdin")?;
    let input = ask(job);
    let write = async move {
        let r = stdin.write_all(input.as_bytes()).await;
        drop(stdin);
        r
    };
    let (written, out) = tokio::time::timeout(TIMEOUT, async {
        tokio::join!(write, child.wait_with_output())
    })
    .await
    .with_context(|| format!("{program} gave no answer within {} s", TIMEOUT.as_secs()))?;
    let out = out.with_context(|| format!("running {program}"))?;
    written.with_context(|| format!("writing to {program}"))?;
    if !out.status.success() {
        let why: String = String::from_utf8_lossy(&out.stderr)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(300)
            .collect();
        bail!("{program} failed ({}): {why}", out.status);
    }
    Ok(parse(&String::from_utf8_lossy(&out.stdout), &job.saved))
}

/// The command line, split, with `{model}` and `{small_model}` filled in, and `{provider_args}`,
/// an argument of its own, replaced by none or several.
async fn command_args(job: &Job, dir: &Path) -> Result<Vec<String>> {
    let words = split_command(&job.command)?;
    let models = job.plugin.suggest_models(&job.usage, job.process);
    let named = [("{model}", &models.0), ("{small_model}", &models.1)];
    let provider_args = if words.iter().any(|w| w.contains(PROVIDER_ARGS)) {
        let used: Vec<&str> = named
            .iter()
            .filter(|(name, _)| words.iter().any(|w| w.contains(name)))
            .filter_map(|(_, value)| value.as_deref())
            .collect();
        job.plugin.suggest_provider_args(&used, dir).await
    } else {
        Vec::new()
    };
    fill(&words, &named, &provider_args)
}

/// Stands for the arguments a run needs to reach its models' provider.
const PROVIDER_ARGS: &str = "{provider_args}";

fn fill(
    words: &[String],
    named: &[(&str, &Option<String>)],
    provider_args: &[String],
) -> Result<Vec<String>> {
    let mut args = Vec::new();
    for word in words {
        if word == PROVIDER_ARGS {
            args.extend_from_slice(provider_args);
            continue;
        }
        if word.contains(PROVIDER_ARGS) {
            bail!("{PROVIDER_ARGS} must be an argument of its own");
        }
        let mut arg = word.clone();
        for (name, value) in named {
            if arg.contains(name) {
                let v = value
                    .as_deref()
                    .with_context(|| format!("{name} is not known for this conversation yet"))?;
                arg = arg.replace(name, v);
            }
        }
        args.push(arg);
    }
    Ok(args)
}

/// What the command is asked: the instructions, the saved prompts, and the turn.
fn ask(job: &Job) -> String {
    let prompt: String = job.prompt.chars().take(PROMPT_CHARS).collect();
    let skip = job.reply.chars().count().saturating_sub(REPLY_CHARS);
    let reply: String = job.reply.chars().skip(skip).collect();
    let saved = if job.saved.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nThe user has these saved already, so do not suggest them:\n{}",
            job.saved.join("\n")
        )
    };
    format!(
        "{ASK}{saved}\n\n<user_message>\n{prompt}\n</user_message>\n\n<agent_reply>\n{}{reply}\n</agent_reply>\n",
        if skip > 0 { "…" } else { "" }
    )
}

/// The suggestions in a command's answer: one per line, without list marks or quotes, at most
/// `COUNT`, none repeating another or a saved prompt.
fn parse(out: &str, saved: &[String]) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for line in out.lines() {
        let mut l = line.trim();
        l = l.trim_start_matches(['-', '*', '•']).trim_start();
        let digits = l.len() - l.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 && l[digits..].starts_with(['.', ')']) {
            l = l[digits + 1..].trim_start();
        }
        let l = l.trim_matches(['"', '“', '”', '`']).trim();
        let same = |s: &String| s.eq_ignore_ascii_case(l);
        if l.is_empty()
            || l.chars().count() > ITEM_MAX
            || items.iter().any(same)
            || saved.iter().any(same)
        {
            continue;
        }
        items.push(l.to_string());
        if items.len() == COUNT {
            break;
        }
    }
    items
}

/// Splits a command line into its program and arguments as a shell would quote them: spaces
/// separate, `'…'` and `"…"` quote, `\` escapes. Nothing else is interpreted: no shell runs it.
pub fn split_command(s: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(x) => word.push(x),
                        None => bail!("A quote (') is not closed"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(x @ ('"' | '\\')) => word.push(x),
                            Some(x) => {
                                word.push('\\');
                                word.push(x);
                            }
                            None => bail!("A quote (\") is not closed"),
                        },
                        Some(x) => word.push(x),
                        None => bail!("A quote (\") is not closed"),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(x) => {
                    in_word = true;
                    word.push(x);
                }
                None => bail!("The command ends in a backslash"),
            },
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        out.push(word);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_a_shell_without_one() {
        assert_eq!(
            split_command(r#"claude -p --tools "" --x 'a b' c\ d "e \"f\"" $HOME;rm"#).unwrap(),
            [
                "claude", "-p", "--tools", "", "--x", "a b", "c d", "e \"f\"", "$HOME;rm"
            ]
        );
        assert!(split_command("a 'b").is_err());
        assert!(split_command("a \"b").is_err());
        assert!(split_command("a \\").is_err());
        assert!(split_command("   ").unwrap().is_empty());
    }

    #[test]
    fn the_defaults_split_into_their_flags() {
        for plugin in crate::agents::registry() {
            let args = split_command(plugin.suggest_command()).unwrap();
            assert_eq!(args[0], plugin.command());
            assert!(args.iter().any(|a| a == "{small_model}"), "{args:?}");
            assert!(
                args.iter()
                    .all(|a| !a.contains(PROVIDER_ARGS) || a == PROVIDER_ARGS),
                "{args:?}"
            );
        }
    }

    #[test]
    fn fills_in_the_models_and_provider_args() {
        let words = |s: &str| split_command(s).unwrap();
        let model = Some("gw/big".to_string());
        let small = Some("gw/small".to_string());
        let named = [("{model}", &model), ("{small_model}", &small)];
        let extension = ["-e".to_string(), "/ext/gw".to_string()];
        assert_eq!(
            fill(
                &words("pi -ne {provider_args} --model {small_model} --x={model}"),
                &named,
                &extension
            )
            .unwrap(),
            [
                "pi",
                "-ne",
                "-e",
                "/ext/gw",
                "--model",
                "gw/small",
                "--x=gw/big"
            ]
        );
        assert_eq!(
            fill(
                &words("pi {provider_args} --model {small_model}"),
                &named,
                &[]
            )
            .unwrap(),
            ["pi", "--model", "gw/small"]
        );
        assert!(fill(&words("pi --e={provider_args}"), &named, &extension).is_err());
        let none = None;
        assert!(fill(&words("pi --model {model}"), &[("{model}", &none)], &[]).is_err());
    }

    #[test]
    fn reads_suggestions_from_an_answer() {
        let saved = ["run the tests".to_string()];
        let out = "1. Add a test for the parser\n- \"Run the tests\"\n\n* Commit this\n2) add a test for the parser\nShow me the diff\nOne more\n";
        assert_eq!(
            parse(out, &saved),
            [
                "Add a test for the parser",
                "Commit this",
                "Show me the diff"
            ]
        );
        assert!(parse("", &saved).is_empty());
    }

    #[test]
    fn the_last_turn_counts_only_when_it_ended_in_a_reply() {
        let user = |t: &str| Ev::User {
            text: t.into(),
            at: None,
        };
        let reply = |t: &str| Ev::Assistant {
            text: t.into(),
            at: None,
        };
        let tool = Ev::Tool {
            id: "1".into(),
            name: "read".into(),
            summary: "x".into(),
            input: None,
            diff: None,
        };
        let events = [
            user("old"),
            reply("a"),
            user("fix it"),
            reply("looking"),
            tool.clone(),
            reply("done"),
        ];
        assert_eq!(
            last_turn(&events),
            Some(("fix it", "looking\n\ndone".to_string()))
        );
        assert_eq!(last_turn(&[user("fix it"), reply("looking"), tool]), None);
        assert_eq!(last_turn(&[reply("hello")]), None);
    }
}
