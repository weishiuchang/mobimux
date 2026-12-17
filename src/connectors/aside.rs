//! Ephemeral aside connector: runs read-only asides as local JSONL subprocesses managed by
//! mobimux, without tmux panes or terminal paste timing.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::agents::kit::one_line;
use crate::agents::{AgentPlugin, AsideSession, AsideStart, Ev};
use crate::app::App;
use crate::connector::{
    Agent, AgentIdentity, AsideInfo, AsideRequest, BoxFuture, Capabilities, Connector,
    ConversationPage, ConversationRef, Location, PROMPT_MARK, Scan, Session, SessionInfo,
    SessionKey, StartRequest, State, unix_secs,
};
use crate::procs::{self, ProcTable};
use crate::screen::DialogInput;

/// Maximum stderr bytes retained per aside for crash diagnostics; remaining bytes are drained so
/// the subprocess never stalls on a full pipe.
const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Maximum reply characters copied into `Agent::reply` for previews/notifications.
const REPLY_MAX: usize = 2000;

/// Manages all live ephemeral aside subprocesses in memory.
pub struct Asides {
    scratch_root: PathBuf,
    entries: Mutex<HashMap<String, Arc<AsideEntry>>>,
    next_id: AtomicU64,
    next_req: AtomicU64,
}

struct AsideEntry {
    id: String,
    key: SessionKey,
    name: String,
    created: u64,
    cwd: PathBuf,
    harness: String,
    plugin: Arc<dyn AgentPlugin>,
    scratch_dir: PathBuf,
    stdin_tx: mpsc::UnboundedSender<String>,
    rt: Mutex<AsideRuntime>,
}

struct AsideRuntime {
    info: AsideInfo,
    protocol: Box<dyn AsideSession>,
    pid: Option<u32>,
    proc_start: u64,
    since: u64,
    active_since: u64,
    last_state: State,
    last_preview: Option<String>,
    exited: bool,
    closed: bool,
}

impl Asides {
    /// Creates the aside manager and cleans up any leftover scratch folders from an earlier crash.
    pub fn new(scratch_root: PathBuf) -> Self {
        let _ = std::fs::remove_dir_all(&scratch_root);
        Asides {
            scratch_root,
            entries: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            next_req: AtomicU64::new(1),
        }
    }

    fn req_id(&self) -> String {
        format!("aside-{}", self.next_req.fetch_add(1, Ordering::Relaxed))
    }

    fn get(&self, id: &str) -> Option<Arc<AsideEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    /// Starts a new ephemeral read-only aside subprocess for `parent`, returning its session key
    /// immediately once stdin has received the first prompt.
    pub async fn start_aside(
        self: &Arc<Self>,
        app: &Arc<App>,
        parent: &Session,
        request: AsideRequest<'_>,
    ) -> Result<SessionKey> {
        let question = request.question.trim();
        if question.is_empty() {
            bail!("Ask a question first");
        }
        let agent = parent.agent.as_ref().context("No agent in that session")?;
        let transcript = agent
            .transcript()
            .context("This agent's conversation file is unknown, so it cannot supply context")?;
        let plugin = agent.plugin.clone().context("No agent in that session")?;
        let program = procs::find_program(plugin.command())
            .with_context(|| format!("`{}` is not installed", plugin.command()))?;
        let dir = agent
            .cwd
            .clone()
            .or_else(|| parent.info.cwd.clone())
            .or_else(|| parent.tmux().map(|t| PathBuf::from(&t.pane.path)))
            .unwrap_or_else(|| PathBuf::from("/"));

        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let key = format!("aside:{id}");
        let scratch_dir = self.scratch_root.join(&id);
        crate::store::private_dir(&self.scratch_root)?;
        crate::store::private_dir(&scratch_dir)?;

        let start = AsideStart {
            mode: request.mode,
            transcript,
            model: agent.model.as_deref(),
            provider: agent.provider.as_deref(),
            parent_pid: agent.process().map(|(pid, _)| pid),
            scratch_dir: &scratch_dir,
        };
        let Some(cmd) = plugin.aside_command(&start) else {
            let _ = std::fs::remove_dir_all(&scratch_dir);
            bail!("This agent cannot start that aside mode");
        };
        let Some(mut protocol) = plugin.aside_session() else {
            let _ = std::fs::remove_dir_all(&scratch_dir);
            bail!("This agent does not support ephemeral asides");
        };

        let first = crate::actions::aside_prompt(&request);
        if !request.fork_events.is_empty() {
            protocol.seed(request.fork_events.to_vec());
        }
        protocol.record_user_prompt(&first);

        let mut command = Command::new(&program);
        command
            .args(&cmd.args)
            .envs(cmd.env)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&scratch_dir);
                return Err(e).with_context(|| format!("starting `{}` aside", plugin.command()));
            }
        };

        let pid = child.id();
        let proc_start = pid
            .and_then(|p| {
                ProcTable::scan()
                    .all()
                    .find(|proc| proc.pid == p)
                    .map(|proc| proc.start)
            })
            .unwrap_or(0);
        let child_stdin = child.stdin.take().context("aside stdin missing")?;
        let child_stdout = child.stdout.take().context("aside stdout missing")?;
        let child_stderr = child.stderr.take().context("aside stderr missing")?;

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        for line in protocol.init_lines() {
            let _ = stdin_tx.send(line);
        }
        let req_id = self.req_id();
        for line in protocol.encode_prompt(&req_id, &first, false) {
            let _ = stdin_tx.send(line);
        }

        let now = unix_secs();
        let info = AsideInfo {
            of: ConversationRef::File(transcript.to_path_buf()),
            at: request.at,
            question: one_line(question).chars().take(200).collect(),
            seen: String::new(),
        };
        let initial_preview = preview_of(protocol.events());
        let name = format!(
            "Aside: {}",
            one_line(question).chars().take(48).collect::<String>()
        );
        let entry = Arc::new(AsideEntry {
            id: id.clone(),
            key: key.clone(),
            name,
            created: now,
            cwd: dir,
            harness: plugin.id().to_string(),
            plugin,
            scratch_dir,
            stdin_tx: stdin_tx.clone(),
            rt: Mutex::new(AsideRuntime {
                info,
                protocol,
                pid,
                proc_start,
                since: now,
                active_since: now,
                last_state: State::Working,
                last_preview: initial_preview,
                exited: false,
                closed: false,
            }),
        });

        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, entry.clone());

        // Publish the session immediately so the browser can open its chat before the next scan.
        let connector: Arc<dyn Connector> = self.clone();
        app.upsert_session(entry.to_session(connector));
        app.refresh.notify_one();

        // Stdin writer: flushes JSONL lines in strict order.
        tokio::spawn(async move {
            let mut stdin = child_stdin;
            while let Some(line) = stdin_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        // Bounded stderr drain so the child never stalls on a full pipe.
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_collect = stderr_buf.clone();
        let stderr_task = tokio::spawn(async move {
            let mut reader = child_stderr;
            let mut chunk = [0u8; 2048];
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut buf = stderr_collect.lock().unwrap_or_else(|e| e.into_inner());
                        if buf.len() < MAX_STDERR_BYTES {
                            let take = n.min(MAX_STDERR_BYTES - buf.len());
                            buf.push_str(&String::from_utf8_lossy(&chunk[..take]));
                        }
                    }
                }
            }
        });

        // Strict-LF JSONL stdout reader and child reaper.
        let reader_entry = entry.clone();
        let reader_app = app.clone();
        let reader_connector: Arc<dyn Connector> = self.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(child_stdout);
            let mut buf = Vec::with_capacity(4096);
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        while matches!(buf.last(), Some(b'\n' | b'\r')) {
                            buf.pop();
                        }
                        if buf.is_empty() {
                            continue;
                        }
                        let line = String::from_utf8_lossy(&buf);
                        let (replies, tree_changed, notify_chat) = {
                            let mut rt = reader_entry.rt.lock().unwrap_or_else(|e| e.into_inner());
                            let prev_len = rt.protocol.events().len();
                            let prev_epoch = rt.protocol.epoch();
                            let prev_thinking = rt.protocol.thinking().map(str::to_string);
                            let replies = rt.protocol.feed(&line);
                            let now = unix_secs();
                            let state = rt.protocol.state();
                            let preview = preview_of(rt.protocol.events());
                            let mut changed = false;
                            if state != rt.last_state {
                                rt.last_state = state;
                                rt.since = now;
                                rt.active_since = now;
                                changed = true;
                            }
                            if preview != rt.last_preview {
                                rt.last_preview = preview;
                                rt.active_since = now;
                                changed = true;
                            }
                            let thinking_changed =
                                rt.protocol.thinking() != prev_thinking.as_deref();
                            let events_changed = rt.protocol.events().len() != prev_len
                                || rt.protocol.epoch() != prev_epoch;
                            (replies, changed || thinking_changed, events_changed)
                        };
                        for reply in replies {
                            let _ = reader_entry.stdin_tx.send(reply);
                        }
                        if tree_changed {
                            reader_app
                                .upsert_session(reader_entry.to_session(reader_connector.clone()));
                            reader_app.refresh.notify_one();
                        }
                        if notify_chat || tree_changed {
                            let _ = reader_app.chat_notify.send(reader_entry.key.clone());
                        }
                    }
                }
            }
            let status = child.wait().await.ok().and_then(|s| s.code());
            let _ = stderr_task.await;
            let stderr = stderr_buf.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let closed = {
                let mut rt = reader_entry.rt.lock().unwrap_or_else(|e| e.into_inner());
                rt.exited = true;
                rt.pid = None;
                if !rt.closed {
                    rt.protocol.exited(status, &stderr);
                    rt.last_state = rt.protocol.state();
                    rt.last_preview = preview_of(rt.protocol.events());
                    rt.since = unix_secs();
                }
                rt.closed
            };
            if !closed {
                reader_app.upsert_session(reader_entry.to_session(reader_connector));
                let _ = reader_app.chat_notify.send(reader_entry.key.clone());
                reader_app.refresh.notify_one();
            }
        });

        Ok(key)
    }

    fn terminate_entry(entry: &AsideEntry) {
        let pid = {
            let mut rt = entry.rt.lock().unwrap_or_else(|e| e.into_inner());
            rt.closed = true;
            rt.pid.take()
        };
        if let Some(pid) = pid {
            let table = ProcTable::scan();
            let _ = procs::terminate(&table, pid);
        }
        let _ = std::fs::remove_dir_all(&entry.scratch_dir);
    }
}

impl AsideEntry {
    fn to_session(&self, connector: Arc<dyn Connector>) -> Session {
        let rt = self.rt.lock().unwrap_or_else(|e| e.into_inner());
        let events = rt.protocol.events();
        let state = rt.protocol.state();
        let usage = rt.protocol.usage();
        let preview = preview_of(events);
        let reply = reply_of(events);
        let context = match (usage.context, usage.window) {
            (Some(c), Some(w)) if w > 0 => Some((c.saturating_mul(100) / w).min(100) as u8),
            _ => None,
        };
        let progress = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            events.len().hash(&mut h);
            rt.protocol.epoch().hash(&mut h);
            preview.hash(&mut h);
            reply.hash(&mut h);
            h.finish()
        };
        let identity = match rt.pid {
            Some(pid) => AgentIdentity::Process {
                pid,
                start: rt.proc_start,
            },
            None => AgentIdentity::Remote {
                connector: "aside".into(),
                session: self.id.clone(),
                id: self.id.clone(),
            },
        };
        let mut agent = Agent {
            plugin: Some(self.plugin.clone()),
            harness: self.harness.clone(),
            can_rename: false,
            identity,
            conversation: ConversationRef::Connector {
                session: self.id.clone(),
                subagent: None,
            },
            title: Some(self.name.clone()),
            subagents: Vec::new(),
            tasks: Vec::new(),
            state,
            dialog: None,
            preview,
            thinking: rt.protocol.thinking().map(str::to_string),
            reply,
            failed: rt.protocol.failed().map(str::to_string),
            usage_limit: None,
            turn_tools: 0,
            user_prompt: None,
            footer: Vec::new(),
            panel: None,
            cwd: Some(self.cwd.clone()),
            context,
            model: usage.model.clone(),
            provider: usage.provider.clone(),
            since: rt.since,
            active_since: rt.active_since,
            unread: false,
            progress,
            looped: None,
            alert: None,
        };
        agent.unread = state != State::Working
            && crate::monitor::reply_mark(&agent).is_some_and(|m| m != rt.info.seen);
        Session {
            key: self.key.clone(),
            connector,
            info: SessionInfo {
                id: self.id.clone(),
                name: self.name.clone(),
                created: self.created,
                owned: true,
                archived: false,
                cwd: Some(self.cwd.clone()),
                caps: Capabilities::aside(),
                labels_key: self.key.clone(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: Some(rt.info.clone()),
            },
            location: Location::Managed,
            agent: Some(agent),
        }
    }
}

impl Connector for Asides {
    fn id(&self) -> &'static str {
        "aside"
    }

    fn title(&self) -> &'static str {
        "Aside"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::aside()
    }

    fn scan<'a>(&'a self, app: &'a Arc<App>) -> BoxFuture<'a, Result<Scan>> {
        Box::pin(async move {
            let connector = app
                .connector("aside")
                .expect("the aside connector is registered");
            let entries: Vec<Arc<AsideEntry>> = self
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .cloned()
                .collect();
            let sessions = entries
                .into_iter()
                .map(|entry| entry.to_session(connector.clone()))
                .collect();
            Ok(Scan {
                sessions,
                subprocesses: HashMap::new(),
            })
        })
    }

    fn read_conversation<'a>(
        &'a self,
        session: &'a Session,
        _subagent: Option<&'a str>,
        after: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ConversationPage>> {
        Box::pin(async move {
            let entry = self.get(&session.info.id).context("That aside has ended")?;
            let rt = entry.rt.lock().unwrap_or_else(|e| e.into_inner());
            let all = rt.protocol.events();
            let start = after
                .and_then(|s| s.parse::<usize>().ok())
                .map_or(0, |n| n.min(all.len()));
            Ok(ConversationPage {
                events: all[start..].to_vec(),
                epoch: rt.protocol.epoch(),
                usage: Some(rt.protocol.usage().clone()),
                next: None,
            })
        })
    }

    fn start<'a>(
        &'a self,
        _app: &'a Arc<App>,
        _request: StartRequest<'a>,
    ) -> BoxFuture<'a, Result<SessionKey>> {
        Box::pin(async { bail!("Asides are started from a conversation reply") })
    }

    fn prompt<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        text: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let entry = self.get(&session.info.id).context("That aside has ended")?;
            let req_id = self.req_id();
            let lines = {
                let mut rt = entry.rt.lock().unwrap_or_else(|e| e.into_inner());
                if rt.exited || rt.closed {
                    bail!("This aside process has ended");
                }
                let trimmed = text.trim();
                if let Some(model) = trimmed.strip_prefix("/model ")
                    && !model.trim().is_empty()
                {
                    let Some(lines) = rt.protocol.encode_set_model(&req_id, model.trim()) else {
                        bail!("This agent cannot switch to that model inside an aside");
                    };
                    lines
                } else {
                    let working = rt.protocol.state() == State::Working;
                    rt.protocol.record_user_prompt(text);
                    let now = unix_secs();
                    rt.last_state = State::Working;
                    rt.since = now;
                    rt.active_since = now;
                    rt.last_preview = preview_of(rt.protocol.events());
                    rt.protocol.encode_prompt(&req_id, text, working)
                }
            };
            for line in lines {
                entry
                    .stdin_tx
                    .send(line)
                    .map_err(|_| anyhow::anyhow!("This aside process has ended"))?;
            }
            let _ = app.chat_notify.send(entry.key.clone());
            app.refresh.notify_one();
            Ok(())
        })
    }

    fn answer<'a>(
        &'a self,
        _app: &'a Arc<App>,
        _session: &'a Session,
        _input: DialogInput<'a>,
        _signature: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { bail!("Asides have no interactive terminal dialogs") })
    }

    fn interrupt<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let entry = self.get(&session.info.id).context("That aside has ended")?;
            let req_id = self.req_id();
            let lines = {
                let rt = entry.rt.lock().unwrap_or_else(|e| e.into_inner());
                if rt.exited || rt.closed {
                    return Ok(());
                }
                rt.protocol.encode_interrupt(&req_id)
            };
            for line in lines {
                let _ = entry.stdin_tx.send(line);
            }
            app.refresh.notify_one();
            Ok(())
        })
    }

    fn close<'a>(&'a self, app: &'a Arc<App>, session: &'a Session) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let removed = self
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&session.info.id);
            if let Some(entry) = removed {
                Self::terminate_entry(&entry);
            }
            app.remove_session(&session.key);
            app.refresh.notify_one();
            Ok(())
        })
    }

    fn rename<'a>(
        &'a self,
        _app: &'a Arc<App>,
        _session: &'a Session,
        _name: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { bail!("Asides cannot be renamed") })
    }

    fn set_archived<'a>(
        &'a self,
        _app: &'a Arc<App>,
        _session: &'a Session,
        _archived: bool,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { bail!("Asides cannot be archived") })
    }

    fn set_labels<'a>(
        &'a self,
        _app: &'a Arc<App>,
        _session: &'a Session,
        _labels: &'a [String],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { bail!("Asides have no labels") })
    }

    fn aside<'a>(
        &'a self,
        _app: &'a Arc<App>,
        _session: &'a Session,
        _request: AsideRequest<'a>,
    ) -> BoxFuture<'a, Result<SessionKey>> {
        Box::pin(async { bail!("An aside cannot start another aside") })
    }

    fn stop_task<'a>(
        &'a self,
        _app: &'a Arc<App>,
        _session: &'a Session,
        _task: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { bail!("Asides have no background tasks") })
    }

    fn mark_seen<'a>(
        &'a self,
        app: &'a Arc<App>,
        session: &'a Session,
        mark: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Some(entry) = self.get(&session.info.id) {
                let mut rt = entry.rt.lock().unwrap_or_else(|e| e.into_inner());
                if rt.info.seen != mark {
                    rt.info.seen = mark.to_string();
                    drop(rt);
                    app.refresh.notify_one();
                }
            }
            Ok(())
        })
    }

    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let drained: Vec<Arc<AsideEntry>> = self
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .map(|(_, entry)| entry)
                .collect();
            for entry in drained {
                Self::terminate_entry(&entry);
            }
            let _ = std::fs::remove_dir_all(&self.scratch_root);
        })
    }
}

fn preview_of(events: &[Ev]) -> Option<String> {
    events.iter().rev().find_map(|ev| match ev {
        Ev::Assistant { text, .. } => Some(one_line(text)),
        Ev::Error { text, .. } => Some(format!("Error: {}", one_line(text))),
        Ev::Tool { name, summary, .. } => Some(format!("{name} {summary}")),
        Ev::User { text, .. } => Some(format!("{PROMPT_MARK}{}", one_line(text))),
        _ => None,
    })
}

fn reply_of(events: &[Ev]) -> Option<String> {
    events.iter().rev().find_map(|ev| match ev {
        Ev::Assistant { text, .. } => Some(text.chars().take(REPLY_MAX).collect()),
        Ev::Error { text, .. } => Some(format!("Error: {text}").chars().take(REPLY_MAX).collect()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::agents::{AsideCommand, Located, SessionSummary, Transcript, Usage};
    use crate::connector::AsideMode;

    /// Minimal test plugin running a Python JSONL stand-in that speaks a tiny RPC dialect.
    struct FakeRpcPlugin {
        script: PathBuf,
    }

    struct FakeTranscript;
    impl Transcript for FakeTranscript {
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

    struct FakeSession {
        events: Vec<Ev>,
        epoch: u64,
        state: State,
        usage: Usage,
    }

    impl Default for FakeSession {
        fn default() -> Self {
            Self {
                events: Vec::new(),
                epoch: 0,
                state: State::Idle,
                usage: Usage::default(),
            }
        }
    }

    impl AsideSession for FakeSession {
        fn seed(&mut self, events: Vec<Ev>) {
            self.events = events;
            self.epoch += 1;
        }
        fn record_user_prompt(&mut self, text: &str) {
            self.events.push(Ev::User {
                text: text.trim().into(),
                at: None,
            });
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
        fn feed(&mut self, line: &str) -> Vec<String> {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                return Vec::new();
            };
            match v.get("type").and_then(|t| t.as_str()) {
                Some("ask_ui") => {
                    let id = v.get("id").and_then(|s| s.as_str()).unwrap_or("");
                    return vec![
                        serde_json::json!({"type": "ui_reply", "id": id, "cancelled": true})
                            .to_string(),
                    ];
                }
                Some("reply") => {
                    let text = v.get("text").and_then(|s| s.as_str()).unwrap_or("");
                    self.events.push(Ev::Assistant {
                        text: text.into(),
                        at: None,
                    });
                    self.state = State::Idle;
                }
                Some("model_set") => {
                    let m = v.get("model").and_then(|s| s.as_str()).unwrap_or("");
                    self.usage.model = Some(m.into());
                    self.events.push(Ev::Status {
                        text: format!("Model: {m}"),
                    });
                }
                Some("aborted") => {
                    self.state = State::Idle;
                    self.events.push(Ev::Status {
                        text: "Interrupted".into(),
                    });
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
            self.epoch
        }
        fn state(&self) -> State {
            self.state
        }
        fn usage(&self) -> &Usage {
            &self.usage
        }
        fn thinking(&self) -> Option<&str> {
            None
        }
        fn failed(&self) -> Option<&str> {
            None
        }
    }

    impl AgentPlugin for FakeRpcPlugin {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn matches(&self, _p: &procs::Proc) -> bool {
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
            Box::new(FakeTranscript)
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
        fn aside_command(&self, start: &AsideStart<'_>) -> Option<AsideCommand> {
            Some(AsideCommand {
                args: vec![
                    self.script.to_string_lossy().into_owned(),
                    start.scratch_dir.to_string_lossy().into_owned(),
                ],
                env: Vec::new(),
            })
        }
        fn aside_session(&self) -> Option<Box<dyn AsideSession>> {
            Some(Box::<FakeSession>::default())
        }
        fn suggest_models(
            &self,
            _usage: &Usage,
            _process: (u32, u64),
        ) -> (Option<String>, Option<String>) {
            (None, None)
        }
        fn clear_command(&self) -> Option<&'static str> {
            None
        }
        fn reload_command(&self) -> Option<&'static str> {
            None
        }
    }

    #[tokio::test]
    async fn ephemeral_aside_streams_handles_followup_model_interrupt_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-aside-test-{}-{}",
            std::process::id(),
            unix_secs()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake_aside.sh");
        fs::write(
            &script,
            r#"#!/bin/sh
scratch="$1"
printf '{}\n' > "$scratch/fork.jsonl"
while IFS= read -r line; do
  case "$line" in
    *'"type":"prompt"'*)
      printf '{"type":"ask_ui","id":"u1"}\n'
      IFS= read -r ack || break
      case "$ack" in
        *'"cancelled":true'*)
          if printf '%s' "$line" | grep -q 'Follow-up?'; then
            printf '{"type":"reply","text":"echo: Follow-up?"}\n'
          else
            printf '{"type":"reply","text":"echo: Question: Why 42?"}\n'
          fi
          ;;
      esac
      ;;
    *'"type":"set_model"'*)
      printf '{"type":"model_set","model":"test/fast"}\n'
      ;;
    *'"type":"abort"'*)
      printf '{"type":"aborted"}\n'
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
        let plugin: Arc<dyn AgentPlugin> = Arc::new(FakeRpcPlugin { script });
        let parent_transcript = dir.join("parent.jsonl");
        fs::write(&parent_transcript, "{}\n").unwrap();
        let parent = Session {
            key: "default:1".into(),
            connector: app.connector("tmux").unwrap(),
            info: SessionInfo {
                id: "$1".into(),
                name: "main".into(),
                created: 1,
                owned: true,
                archived: false,
                cwd: Some(dir.clone()),
                caps: Capabilities::tmux(),
                labels_key: "default:main".into(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: Location::Process,
            agent: Some(Agent::local(
                plugin,
                (1, 1),
                Located {
                    transcript: Some(parent_transcript.clone()),
                    ..Located::default()
                },
                State::Idle,
            )),
        };

        let fork_seed = vec![Ev::User {
            text: "Earlier parent prompt".into(),
            at: None,
        }];
        let key = app
            .asides
            .start_aside(
                &app,
                &parent,
                AsideRequest {
                    at: 1,
                    mode: AsideMode::Fork,
                    turn: "Assistant reply:\n42",
                    summary: None,
                    question: "Why 42?",
                    fork_events: &fork_seed,
                },
            )
            .await
            .unwrap();
        assert_eq!(key, "aside:1");

        // Wait for the stand-in to auto-cancel ask_ui and reply.
        let replied = crate::testutil::until(Duration::from_secs(5), async || {
            let Some(rec) = app.session(&key) else {
                return false;
            };
            let Ok(page) = rec.connector.read_conversation(&rec, None, None).await else {
                return false;
            };
            page.events.iter().any(
                |ev| matches!(ev, Ev::Assistant { text, .. } if text == "echo: Question: Why 42?"),
            )
        })
        .await;
        assert!(replied, "ephemeral aside never replied");

        // Verify fork seed stayed at index 0 and unread cleared via mark_seen.
        let rec = app.session(&key).unwrap();
        let page = rec
            .connector
            .read_conversation(&rec, None, None)
            .await
            .unwrap();
        assert!(
            matches!(&page.events[0], Ev::User { text, .. } if text == "Earlier parent prompt")
        );
        let tail = rec
            .connector
            .read_conversation(&rec, None, Some(&(page.events.len() - 1).to_string()))
            .await
            .unwrap();
        assert_eq!(tail.events.len(), 1);
        assert!(matches!(
            &tail.events[0],
            Ev::Assistant { text, .. } if text == "echo: Question: Why 42?"
        ));
        assert!(rec.agent.as_ref().unwrap().unread);
        let mark = crate::monitor::reply_mark(rec.agent.as_ref().unwrap()).unwrap();
        rec.connector.mark_seen(&app, &rec, &mark).await.unwrap();
        let scan = app.asides.scan(&app).await.unwrap();
        assert!(!scan.sessions[0].agent.as_ref().unwrap().unread);

        // /model switches model via RPC rather than sending a literal prompt.
        rec.connector
            .prompt(&app, &rec, "/model test/fast")
            .await
            .unwrap();
        let switched = crate::testutil::until(Duration::from_secs(5), async || {
            let page = rec
                .connector
                .read_conversation(&rec, None, None)
                .await
                .unwrap();
            page.usage.as_ref().and_then(|u| u.model.as_deref()) == Some("test/fast")
        })
        .await;
        assert!(switched, "model switch did not apply");

        // Follow-up prompt works over the same live subprocess.
        rec.connector
            .prompt(&app, &rec, "Follow-up?")
            .await
            .unwrap();
        let followed = crate::testutil::until(Duration::from_secs(5), async || {
            let page = rec
                .connector
                .read_conversation(&rec, None, None)
                .await
                .unwrap();
            page.events
                .iter()
                .any(|ev| matches!(ev, Ev::Assistant { text, .. } if text == "echo: Follow-up?"))
        })
        .await;
        assert!(followed, "follow-up prompt did not arrive");

        // Close kills the subprocess and deletes its scratch folder.
        let scratch = dir.join("aside-scratch").join("1");
        assert!(scratch.exists());
        rec.connector.close(&app, &rec).await.unwrap();
        assert!(!scratch.exists());
        assert!(app.asides.scan(&app).await.unwrap().sessions.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
