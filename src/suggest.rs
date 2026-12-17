//! Suggested next prompts and headless summaries. Every agent plugin provides its own structured
//! JSONL command (`AgentPlugin::headless_command`) and wire adapter (`AgentPlugin::aside_session`).
//! Plugins that support in-place session reset (`reusable: true`) share a bounded pool of warm
//! background workers across turns and models; plugins without in-place reset run one-shot
//! structured JSONL so unrelated chats never share context.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore};

use crate::agents::{AgentPlugin, AsideSession, Ev, HeadlessCommand, Usage};
use crate::app::App;
use crate::connector::State;

/// Default number of suggested prompts per turn.
pub const DEFAULT_COUNT: u8 = 3;
/// Minimum and maximum configurable suggestion count.
pub const MIN_COUNT: u8 = 1;
pub const MAX_COUNT: u8 = 10;
/// How long a headless completion may take.
const TIMEOUT: Duration = Duration::from_secs(60);
/// How much of the user's prompt, and of the end of the reply, is sent.
const PROMPT_CHARS: usize = 2000;
const REPLY_CHARS: usize = 6000;
/// The longest suggestion kept.
const ITEM_MAX: usize = 200;
/// Conversations whose latest suggestions are remembered.
const KEEP: usize = 64;
/// Headless completions running at once.
const AT_ONCE: usize = 2;
/// Maximum warm headless RPC workers kept alive at once.
const MAX_WORKERS: usize = 4;
/// Idle timeout after which an unused warm RPC worker is stopped to reclaim memory.
const WORKER_IDLE: Duration = Duration::from_secs(600);
/// Maximum failed small-model names cached in memory for fallback skipping.
const BAD_SMALL_MAX: usize = 64;
/// Maximum stderr bytes retained per worker for diagnostics.
const STDERR_CAP: usize = 8192;

/// The latest suggestions of each conversation, plus warm headless workers and small-model cache.
pub struct Cache {
    turns: HashMap<PathBuf, Turn>,
    permits: Arc<Semaphore>,
    workers: Arc<WorkerPool>,
    bad_small_models: HashSet<String>,
}

impl Default for Cache {
    fn default() -> Self {
        Cache {
            turns: HashMap::new(),
            permits: Arc::new(Semaphore::new(AT_ONCE)),
            workers: Arc::new(WorkerPool::default()),
            bad_small_models: HashSet::new(),
        }
    }
}

struct Turn {
    /// Which turn and requested count: a hash of prompt, reply, and count.
    key: u64,
    /// None while the completion runs.
    items: Option<Vec<String>>,
}

/// What one suggestion or summary run needs.
pub struct Job {
    pub plugin: Arc<dyn AgentPlugin>,
    /// The agent's process, as `(pid, start time)`, for its environment and its models.
    pub process: (u32, u64),
    pub usage: Usage,
    pub prompt: String,
    pub reply: String,
    /// The user's saved prompts, not to be suggested again.
    pub saved: Vec<String>,
    /// How many suggested prompts to ask for and keep.
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct WorkerKey {
    args: Vec<String>,
    env: Vec<(String, String)>,
    dir: PathBuf,
}

struct Slot {
    worker: Arc<AsyncMutex<Option<WarmWorker>>>,
    last_touched: Instant,
}

#[derive(Default)]
struct WorkerPool {
    slots: Mutex<HashMap<WorkerKey, Slot>>,
    reaper_started: AtomicBool,
    reaper_notify: Notify,
}

struct WarmWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_buf: Arc<Mutex<String>>,
    session: Box<dyn AsideSession>,
    needs_reset: bool,
    seq: u64,
}

impl WarmWorker {
    async fn spawn(
        args: &[String],
        env: &[(String, String)],
        dir: &Path,
        session: Box<dyn AsideSession>,
    ) -> Result<Self> {
        let (program, rest) = args.split_first().context("the command is empty")?;
        let mut child = tokio::process::Command::new(program)
            .args(rest)
            .current_dir(dir)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {program}"))?;
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("no stdout")?);
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let sink = stderr_buf.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut chunk = Vec::with_capacity(512);
                loop {
                    chunk.clear();
                    match reader.read_until(b'\n', &mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let mut guard = sink.lock().unwrap_or_else(|e| e.into_inner());
                            if guard.len() < STDERR_CAP {
                                let text = String::from_utf8_lossy(&chunk);
                                let room = STDERR_CAP - guard.len();
                                guard.push_str(
                                    &text[..text.floor_char_boundary(room.min(text.len()))],
                                );
                            }
                        }
                    }
                }
            });
        }
        Ok(WarmWorker {
            child,
            stdin,
            stdout,
            stderr_buf,
            session,
            needs_reset: false,
            seq: 0,
        })
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }

    async fn write_lines(&mut self, lines: &[String]) -> Result<()> {
        for line in lines {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.write_all(b"\n").await?;
        }
        self.stdin.flush().await?;
        Ok(())
    }

    async fn read_line(&mut self, buf: &mut Vec<u8>) -> Result<Option<String>> {
        buf.clear();
        let n = self.stdout.read_until(b'\n', buf).await?;
        if n == 0 {
            return Ok(None);
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        Ok(Some(String::from_utf8_lossy(buf).into_owned()))
    }

    async fn wait_response(&mut self, expected_id: &str, buf: &mut Vec<u8>) -> Result<()> {
        loop {
            let Some(line) = self.read_line(buf).await? else {
                bail!(
                    "worker exited before answering {expected_id}: {}",
                    self.stderr_summary()
                );
            };
            if line.is_empty() {
                continue;
            }
            let replies = self.session.feed(&line);
            if !replies.is_empty() {
                self.write_lines(&replies).await?;
            }
            if let Some((id, ok, err)) = self.session.last_response()
                && id == expected_id
            {
                if ok {
                    return Ok(());
                }
                bail!("{}", err.unwrap_or("command failed"));
            }
        }
    }

    fn stderr_summary(&self) -> String {
        self.stderr_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(300)
            .collect()
    }

    /// Runs one headless prompt on this worker, returning `Ok(Ok(reply))` for a successful reply,
    /// `Ok(Err(model_error))` when the worker itself stayed healthy but the model/API returned an
    /// error, or `Err(transport_error)` when the worker process died/timed out and must be replaced.
    async fn run_prompt(
        &mut self,
        input: &str,
        model: Option<&str>,
        thinking: Option<&str>,
    ) -> Result<Result<String>> {
        self.seq += 1;
        let seq = self.seq;
        let mut buf = Vec::with_capacity(4096);

        if self.needs_reset
            && let Some((lines, wait_id)) = self.session.encode_reset(&format!("r{seq}"))
        {
            self.write_lines(&lines).await?;
            self.wait_response(&wait_id, &mut buf).await?;
        }
        self.session.reset_turn();

        // Send each setup step only after the previous step's response arrives: RPC servers can
        // handle pipelined stdin lines concurrently, reordering responses and letting an async
        // model switch overwrite a synchronous thinking-level change.
        let setup_steps = self
            .session
            .encode_headless_setup(&format!("s{seq}"), model, thinking);
        for (line, wait_id) in setup_steps {
            self.write_lines(&[line]).await?;
            if let Err(err) = self.wait_response(&wait_id, &mut buf).await {
                self.needs_reset = true;
                return Ok(Err(err));
            }
        }

        self.session.reset_turn();
        self.session.record_user_prompt(input);
        let prompt_lines = self.session.encode_prompt(&format!("p{seq}"), input, false);
        self.write_lines(&prompt_lines).await?;

        while self.session.state() != State::Idle {
            let Some(line) = self.read_line(&mut buf).await? else {
                bail!("worker exited before replying: {}", self.stderr_summary());
            };
            if line.is_empty() {
                continue;
            }
            let replies = self.session.feed(&line);
            if !replies.is_empty() {
                self.write_lines(&replies).await?;
            }
        }
        self.needs_reset = true;

        if let Some(err) = self.session.failed() {
            return Ok(Err(anyhow::anyhow!("{err}")));
        }
        Ok(Ok(assistant_text(self.session.events())))
    }
}

fn assistant_text(events: &[Ev]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            Ev::Assistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl WorkerPool {
    fn ensure_reaper(self: &Arc<Self>) {
        if self
            .reaper_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let pool = Arc::clone(self);
            tokio::spawn(async move {
                pool.reap_loop().await;
            });
        }
    }

    async fn reap_loop(self: Arc<Self>) {
        loop {
            let next_deadline = {
                let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                slots.values().map(|s| s.last_touched + WORKER_IDLE).min()
            };
            match next_deadline {
                None => {
                    self.reaper_notify.notified().await;
                }
                Some(deadline) => {
                    let now = Instant::now();
                    if deadline > now {
                        tokio::select! {
                            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
                            _ = self.reaper_notify.notified() => continue,
                        }
                    }
                    self.reap_expired().await;
                }
            }
        }
    }

    async fn reap_expired(&self) {
        let now = Instant::now();
        let expired: Vec<(WorkerKey, Arc<AsyncMutex<Option<WarmWorker>>>)> = {
            let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            slots
                .iter()
                .filter(|(_, s)| now.duration_since(s.last_touched) >= WORKER_IDLE)
                .map(|(k, s)| (k.clone(), Arc::clone(&s.worker)))
                .collect()
        };
        for (key, handle) in expired {
            if let Ok(mut guard) = handle.try_lock() {
                if let Some(mut worker) = guard.take() {
                    worker.kill().await;
                }
                let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                if slots
                    .get(&key)
                    .is_some_and(|s| now.duration_since(s.last_touched) >= WORKER_IDLE)
                {
                    slots.remove(&key);
                }
            }
        }
    }

    async fn slot(self: &Arc<Self>, key: WorkerKey) -> Arc<AsyncMutex<Option<WarmWorker>>> {
        self.ensure_reaper();
        let (handle, evicted) = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if let Some(slot) = slots.get_mut(&key) {
                slot.last_touched = now;
                (Arc::clone(&slot.worker), None)
            } else {
                let evicted = if slots.len() >= MAX_WORKERS {
                    slots
                        .iter()
                        .min_by_key(|(_, s)| s.last_touched)
                        .map(|(k, _)| k.clone())
                        .and_then(|oldest| slots.remove(&oldest))
                        .map(|s| s.worker)
                } else {
                    None
                };
                let handle = Arc::new(AsyncMutex::new(None));
                slots.insert(
                    key,
                    Slot {
                        worker: Arc::clone(&handle),
                        last_touched: now,
                    },
                );
                (handle, evicted)
            }
        };
        if let Some(old) = evicted {
            let mut guard = old.lock().await;
            if let Some(mut worker) = guard.take() {
                worker.kill().await;
            }
        }
        self.reaper_notify.notify_one();
        handle
    }

    fn touch(&self, key: &WorkerKey) {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = slots.get_mut(key) {
            slot.last_touched = Instant::now();
        }
        self.reaper_notify.notify_one();
    }

    async fn shutdown(&self) {
        let handles: Vec<Arc<AsyncMutex<Option<WarmWorker>>>> = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.drain().map(|(_, s)| s.worker).collect()
        };
        for handle in handles {
            let mut guard = handle.lock().await;
            if let Some(mut worker) = guard.take() {
                worker.kill().await;
            }
        }
    }
}

/// Stops all warm headless suggestion workers. Called on server shutdown.
pub async fn shutdown(app: &App) {
    let pool = app.suggestions().workers.clone();
    pool.shutdown().await;
}

/// The suggestions for a conversation's latest turn (`key`, from `turn_key`): empty while they
/// are being made, which the first call for a turn starts, and when none could be.
pub fn for_turn(
    app: &Arc<App>,
    pane: &str,
    path: &Path,
    key: u64,
    job: impl FnOnce() -> Job,
) -> Vec<String> {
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
    let pane = pane.to_string();
    let path = path.to_path_buf();
    tokio::spawn(async move {
        let _permit = permits.acquire_owned().await;
        let items = run(&app, &job, &dir).await.unwrap_or_else(|e| {
            tracing::warn!("suggesting next prompts: {e:#}");
            Vec::new()
        });
        if let Some(t) = app.suggestions().turns.get_mut(&path)
            && t.key == key
        {
            t.items = Some(items);
        }
        let _ = app.chat_notify.send(pane);
    });
    Vec::new()
}

/// Where headless commands run: an empty folder of mobimux's, so no project's files or settings
/// come into them.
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

/// Which turn and requested suggestion count: changes with prompt, reply, or count.
pub fn turn_key(prompt: &str, reply: &str, count: usize) -> u64 {
    crate::monitor::hash_str(&format!("{count}\u{0}{prompt}\u{0}{reply}"))
}

async fn run(app: &Arc<App>, job: &Job, dir: &Path) -> Result<Vec<String>> {
    let out = completion(app, job, dir, &ask(job)).await?;
    Ok(parse(&out, &job.saved, job.count))
}

/// Runs a plugin's structured JSONL headless command with `input` on stdin and returns its
/// complete answer. Reuses a warm RPC worker when `HeadlessCommand::reusable` is true, and
/// automatically falls back from an unavailable small model to the conversation's model.
pub async fn completion(app: &Arc<App>, job: &Job, dir: &Path, input: &str) -> Result<String> {
    crate::store::private_dir(dir)?;
    let (model, small) = job.plugin.suggest_models(&job.usage, job.process);
    let can_fallback = model.is_some() && small.is_some() && model.as_deref() != small.as_deref();
    let skip_small = can_fallback
        && small
            .as_deref()
            .is_some_and(|s| app.suggestions().bad_small_models.contains(s));

    let chosen = if skip_small {
        model.as_deref()
    } else {
        small.as_deref().or(model.as_deref())
    };
    let first = run_for_model(app, job, dir, input, chosen).await;
    if first.is_ok() || !can_fallback || skip_small {
        return first;
    }
    let err = first.unwrap_err();
    if is_model_unavailable(&format!("{err:#}"))
        && let Some(bad) = small.as_deref()
    {
        let mut cache = app.suggestions();
        if cache.bad_small_models.len() >= BAD_SMALL_MAX {
            cache.bad_small_models.clear();
        }
        cache.bad_small_models.insert(bad.to_string());
        tracing::info!(
            "suggest: small model {bad} unavailable; falling back to conversation model"
        );
    }
    run_for_model(app, job, dir, input, model.as_deref()).await
}

fn is_model_unavailable(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("404")
        || lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("no such model")
        || lower.contains("invalid model")
        || lower.contains("not available")
}

async fn run_for_model(
    app: &Arc<App>,
    job: &Job,
    dir: &Path,
    input: &str,
    model: Option<&str>,
) -> Result<String> {
    let cmd = job
        .plugin
        .headless_command(model, job.process.0, dir)
        .await
        .context("This agent does not support headless completions")?;
    if cmd.reusable {
        let pool = app.suggestions().workers.clone();
        return run_warm_worker(&pool, &job.plugin, cmd, dir, input).await;
    }
    let session = job
        .plugin
        .aside_session()
        .context("This agent has no structured JSONL session adapter")?;
    run_oneshot_structured(&cmd, dir, input, session).await
}

async fn run_warm_worker(
    pool: &Arc<WorkerPool>,
    plugin: &Arc<dyn AgentPlugin>,
    cmd: HeadlessCommand,
    dir: &Path,
    input: &str,
) -> Result<String> {
    let key = WorkerKey {
        args: cmd.args.clone(),
        env: cmd.env.clone(),
        dir: dir.to_path_buf(),
    };
    let handle = pool.slot(key.clone()).await;
    let mut guard = handle.lock().await;

    for attempt in 0..2 {
        let was_reused = guard.is_some();
        if guard.is_none() {
            let session = plugin
                .aside_session()
                .context("This agent has no structured JSONL session adapter")?;
            let worker = WarmWorker::spawn(&cmd.args, &cmd.env, dir, session).await?;
            *guard = Some(worker);
        }
        let worker = guard.as_mut().unwrap();
        let outcome = tokio::time::timeout(
            TIMEOUT,
            worker.run_prompt(input, cmd.model.as_deref(), cmd.thinking.as_deref()),
        )
        .await;
        match outcome {
            Ok(Ok(Ok(reply))) => {
                pool.touch(&key);
                return Ok(reply);
            }
            Ok(Ok(Err(model_err))) => {
                // Model/API failure; keep the healthy worker process warm for the next call.
                pool.touch(&key);
                return Err(model_err);
            }
            Ok(Err(transport_err)) => {
                if let Some(mut dead) = guard.take() {
                    dead.kill().await;
                }
                if was_reused && attempt == 0 {
                    continue;
                }
                return Err(transport_err);
            }
            Err(_) => {
                if let Some(mut stuck) = guard.take() {
                    stuck.kill().await;
                }
                bail!("worker gave no answer within {} s", TIMEOUT.as_secs());
            }
        }
    }
    bail!("warm worker retry exhausted")
}

async fn run_oneshot_structured(
    cmd: &HeadlessCommand,
    dir: &Path,
    input: &str,
    session: Box<dyn AsideSession>,
) -> Result<String> {
    let mut worker = WarmWorker::spawn(&cmd.args, &cmd.env, dir, session).await?;
    let outcome = tokio::time::timeout(
        TIMEOUT,
        worker.run_prompt(input, cmd.model.as_deref(), cmd.thinking.as_deref()),
    )
    .await;
    worker.kill().await;
    match outcome {
        Ok(Ok(Ok(reply))) => Ok(reply),
        Ok(Ok(Err(model_err))) => Err(model_err),
        Ok(Err(transport_err)) => Err(transport_err),
        Err(_) => bail!("command gave no answer within {} s", TIMEOUT.as_secs()),
    }
}

/// What the model is asked: the instructions, the requested count, the saved prompts, and the turn.
fn ask(job: &Job) -> String {
    let count = job.count.clamp(MIN_COUNT as usize, MAX_COUNT as usize);
    let noun = if count == 1 { "message" } else { "messages" };
    let lines_word = if count == 1 {
        "that 1 line"
    } else {
        "those lines"
    };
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
        "You suggest what a user is likely to type next to their coding agent, to spare them \
         typing on a phone. Below are the user's last message and the agent's reply. Write \
         exactly {count} short {noun} the user might send next, in the user's voice, each one \
         line of at most 12 words. Write only {lines_word}: no numbering, quotes or other text.\
         {saved}\n\n<user_message>\n{prompt}\n</user_message>\n\n<agent_reply>\n{}{reply}\n</agent_reply>\n",
        if skip > 0 { "…" } else { "" }
    )
}

/// The suggestions in an answer: one per line, without list marks or quotes, at most `count`,
/// none repeating another or a saved prompt.
fn parse(out: &str, saved: &[String], count: usize) -> Vec<String> {
    let limit = count.clamp(MIN_COUNT as usize, MAX_COUNT as usize);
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
        if items.len() == limit {
            break;
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::future::Future;
    use std::os::unix::fs::PermissionsExt;
    use std::pin::Pin;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::agents::{Located, SessionSummary, Transcript};

    #[tokio::test]
    async fn every_registered_plugin_provides_structured_headless_command() {
        for plugin in crate::agents::registry() {
            let cmd = plugin
                .headless_command(Some("prov/model"), 0, Path::new("/tmp"))
                .await
                .unwrap_or_else(|| panic!("{} missing headless_command", plugin.id()));
            assert_eq!(cmd.args[0], plugin.command());
            assert!(
                plugin.aside_session().is_some(),
                "{} missing aside_session",
                plugin.id()
            );
        }
    }

    #[test]
    fn reads_suggestions_from_an_answer_up_to_requested_count() {
        let saved = ["run the tests".to_string()];
        let out = "1. Add a test for the parser\n- \"Run the tests\"\n\n* Commit this\n2) add a test for the parser\nShow me the diff\nOne more\nFifth option\n";
        assert_eq!(
            parse(out, &saved, 3),
            [
                "Add a test for the parser",
                "Commit this",
                "Show me the diff"
            ]
        );
        assert_eq!(
            parse(out, &saved, 5),
            [
                "Add a test for the parser",
                "Commit this",
                "Show me the diff",
                "One more",
                "Fifth option",
            ]
        );
        assert_eq!(parse(out, &saved, 1), ["Add a test for the parser"]);
        assert!(parse("", &saved, 3).is_empty());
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

    struct DummyTranscript;
    impl Transcript for DummyTranscript {
        fn feed(&mut self, _line: &str) {}
        fn events(&self) -> &[Ev] {
            &[]
        }
        fn epoch(&self) -> u64 {
            0
        }
        fn usage(&self) -> &Usage {
            static U: std::sync::LazyLock<Usage> = std::sync::LazyLock::new(Usage::default);
            &U
        }
    }

    struct FakeRpcSession {
        events: Vec<Ev>,
        state: State,
        failed: Option<String>,
        last_response: Option<(String, bool, Option<String>)>,
    }

    impl Default for FakeRpcSession {
        fn default() -> Self {
            Self {
                events: Vec::new(),
                state: State::Idle,
                failed: None,
                last_response: None,
            }
        }
    }

    impl AsideSession for FakeRpcSession {
        fn seed(&mut self, events: Vec<Ev>) {
            self.events = events;
        }
        fn record_user_prompt(&mut self, _text: &str) {
            self.state = State::Working;
        }
        fn encode_prompt(&self, id: &str, text: &str, _working: bool) -> Vec<String> {
            vec![serde_json::json!({"id": id, "type": "prompt", "message": text}).to_string()]
        }
        fn encode_interrupt(&self, id: &str) -> Vec<String> {
            vec![serde_json::json!({"id": id, "type": "abort"}).to_string()]
        }
        fn encode_set_model(&mut self, id: &str, model: &str) -> Option<Vec<String>> {
            Some(vec![
                serde_json::json!({"id": id, "type": "set_model", "model": model}).to_string(),
            ])
        }
        fn encode_reset(&mut self, id: &str) -> Option<(Vec<String>, String)> {
            Some((
                vec![serde_json::json!({"id": id, "type": "new_session"}).to_string()],
                id.to_string(),
            ))
        }
        fn encode_headless_setup(
            &mut self,
            id_prefix: &str,
            model: Option<&str>,
            thinking: Option<&str>,
        ) -> Vec<(String, String)> {
            let mut steps = Vec::new();
            if let Some(m) = model {
                let id = format!("{id_prefix}-model");
                for line in self.encode_set_model(&id, m).unwrap_or_default() {
                    steps.push((line, id.clone()));
                }
            }
            if let Some(t) = thinking {
                let id = format!("{id_prefix}-thinking");
                steps.push((
                    serde_json::json!({"id": id, "type": "set_thinking_level", "level": t})
                        .to_string(),
                    id,
                ));
            }
            steps
        }
        fn reset_turn(&mut self) {
            self.events.clear();
            self.state = State::Idle;
            self.failed = None;
            self.last_response = None;
        }
        fn last_response(&self) -> Option<(&str, bool, Option<&str>)> {
            self.last_response
                .as_ref()
                .map(|(id, ok, err)| (id.as_str(), *ok, err.as_deref()))
        }
        fn feed(&mut self, line: &str) -> Vec<String> {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                return Vec::new();
            };
            match v.get("type").and_then(|t| t.as_str()) {
                Some("response") => {
                    let id = v
                        .get("id")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string();
                    let ok = v.get("success").and_then(|b| b.as_bool()).unwrap_or(false);
                    let err = v.get("error").and_then(|s| s.as_str()).map(str::to_string);
                    self.last_response = Some((id, ok, err));
                }
                Some("ask_ui") => {
                    let id = v.get("id").and_then(|s| s.as_str()).unwrap_or("");
                    return vec![
                        serde_json::json!({"type": "ui_reply", "id": id, "cancelled": true})
                            .to_string(),
                    ];
                }
                Some("reply") => {
                    if let Some(err) = v.get("error").and_then(|s| s.as_str()) {
                        self.failed = Some(err.to_string());
                    } else if let Some(text) = v.get("text").and_then(|s| s.as_str()) {
                        self.events.push(Ev::Assistant {
                            text: text.to_string(),
                            at: None,
                        });
                    }
                    self.state = State::Idle;
                }
                _ => {}
            }
            Vec::new()
        }
        fn exited(&mut self, _status: Option<i32>, _stderr: &str) {
            self.state = State::Idle;
        }
        fn events(&self) -> &[Ev] {
            &self.events
        }
        fn epoch(&self) -> u64 {
            0
        }
        fn state(&self) -> State {
            self.state
        }
        fn usage(&self) -> &Usage {
            static U: std::sync::LazyLock<Usage> = std::sync::LazyLock::new(Usage::default);
            &U
        }
        fn thinking(&self) -> Option<&str> {
            None
        }
        fn failed(&self) -> Option<&str> {
            self.failed.as_deref()
        }
    }

    struct FakeSuggestPlugin {
        script: PathBuf,
        model: Option<String>,
        small: Option<String>,
    }

    impl AgentPlugin for FakeSuggestPlugin {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn matches(&self, _p: &crate::procs::Proc) -> bool {
            false
        }
        fn command(&self) -> &'static str {
            "sh"
        }
        fn start_args(&self, _m: Option<&str>, _i: Option<&Path>) -> Vec<String> {
            Vec::new()
        }
        fn locate(&self, _ctx: &crate::agents::LocateCtx) -> Located {
            Located::default()
        }
        fn transcript(&self) -> Box<dyn Transcript> {
            Box::new(DummyTranscript)
        }
        fn icon(&self) -> &'static str {
            ""
        }
        fn list_sessions(&self, _since: Option<SystemTime>) -> Vec<SessionSummary> {
            Vec::new()
        }
        fn resume_args(&self, _transcript: &Path) -> Option<Vec<String>> {
            None
        }
        fn aside_session(&self) -> Option<Box<dyn AsideSession>> {
            Some(Box::<FakeRpcSession>::default())
        }
        fn headless_command<'a>(
            &'a self,
            model: Option<&'a str>,
            _pid: u32,
            _dir: &'a Path,
        ) -> Pin<Box<dyn Future<Output = Option<HeadlessCommand>> + Send + 'a>> {
            let script = self.script.to_string_lossy().into_owned();
            let target = model.map(str::to_string);
            Box::pin(async move {
                Some(HeadlessCommand {
                    args: vec!["sh".to_string(), script],
                    env: Vec::new(),
                    model: target,
                    thinking: Some("off".to_string()),
                    reusable: true,
                })
            })
        }
        fn suggest_models(
            &self,
            _usage: &Usage,
            _process: (u32, u64),
        ) -> (Option<String>, Option<String>) {
            (self.model.clone(), self.small.clone())
        }
        fn clear_command(&self) -> Option<&'static str> {
            None
        }
        fn reload_command(&self) -> Option<&'static str> {
            None
        }
    }

    #[tokio::test]
    async fn warm_rpc_worker_reuses_one_process_and_falls_back_on_missing_small_model() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "mobimux-suggest-rpc-test-{}-{stamp}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake_rpc.sh");
        fs::write(
            &script,
            r#"#!/bin/sh
model=""
thinking=""
resets=0
printf 'Extension warning: ignore non-JSON stdout noise\n'
while IFS= read -r line; do
  case "$line" in
    *'"type":"new_session"'*)
      resets=$((resets + 1))
      id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
      printf '{"type":"response","id":"%s","command":"new_session","success":true}\n' "$id"
      ;;
    *'"type":"set_model"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
      model=$(printf '%s' "$line" | sed -n 's/.*"model":"\([^"]*\)".*/\1/p')
      thinking="high"
      printf '{"type":"response","id":"%s","command":"set_model","success":true}\n' "$id"
      ;;
    *'"type":"set_thinking_level"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
      thinking=$(printf '%s' "$line" | sed -n 's/.*"level":"\([^"]*\)".*/\1/p')
      printf '{"type":"response","id":"%s","command":"set_thinking_level","success":true}\n' "$id"
      ;;
    *'"type":"prompt"'*)
      printf '{"type":"ask_ui","id":"u1"}\n'
      IFS= read -r ack || break
      case "$ack" in
        *'"cancelled":true'*)
          if [ "$model" = "prov/bad-small" ]; then
            printf '{"type":"reply","error":"API error (404): model bad-small not found"}\n'
          else
            printf '{"type":"reply","text":"pid=%s model=%s thinking=%s resets=%s"}\n' "$$" "$model" "$thinking" "$resets"
          fi
          ;;
      esac
      ;;
  esac
done
"#,
        )
        .unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o700);
        fs::set_permissions(&script, perms).unwrap();

        let store = crate::store::Store::open(&dir.join("state.json"));
        let auth = Arc::new(crate::auth::Auth::open(&dir.join("auth.json")));
        let devices = crate::devices::Devices::open(&dir.join("devices.json"));
        let app = App::new(
            crate::app::Net {
                allowed_hosts: Vec::new(),
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(&dir).unwrap(),
            },
            store,
            None,
            auth,
            devices,
        );
        let workdir = dir.join("suggest");
        let plugin = Arc::new(FakeSuggestPlugin {
            script: script.clone(),
            model: Some("prov/main".into()),
            small: Some("prov/bad-small".into()),
        });
        let job = Job {
            plugin,
            process: (1, 1),
            usage: Usage::default(),
            prompt: String::new(),
            reply: String::new(),
            saved: Vec::new(),
            count: 3,
        };

        // Call 1: small model fails 404, automatically retries on the SAME warm worker with main.
        let r1 = completion(&app, &job, &workdir, "turn one").await.unwrap();
        assert!(r1.contains("model=prov/main"), "{r1}");
        assert!(r1.contains("thinking=off"), "{r1}");
        assert!(r1.contains("resets=1"), "{r1}");
        let pid1 = r1.split_whitespace().next().unwrap().to_string();

        // Call 2: bad small model is cached, so it skips 404 and reuses the EXACT same warm PID.
        let r2 = completion(&app, &job, &workdir, "turn two").await.unwrap();
        assert!(
            r2.starts_with(&pid1),
            "expected same warm worker PID ({pid1}), got {r2}"
        );
        assert!(r2.contains("resets=2"), "{r2}");

        shutdown(&app).await;
        let _ = fs::remove_dir_all(&dir);
    }
}
