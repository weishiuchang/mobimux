//! mobimux's MCP server for the agents on this machine. Two halves:
//!
//! - **`mobimux mcp --agent <id>`**, the program each agent starts (stdio, newline-delimited
//!   JSON-RPC). It carries the agent's messages to the running mobimux over `gateway.sock` and
//!   back. While mobimux is not running it answers by itself (no tools, and why); when mobimux
//!   comes back it opens the session again on the agent's behalf and tells it to list its tools
//!   again, so an agent never has to restart for mobimux's sake.
//! - **The socket**, served by the running mobimux: one MCP session per connection, with the
//!   tools of the connections offered to that agent, and calls run through the gateway.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::{Caller, SERVER_NAME};
use crate::app::App;

/// The longest message taken either way: tool results can carry files.
const LINE_MAX: usize = 32 * 1024 * 1024;
/// The protocol revisions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// How soon `mobimux mcp` tries the socket again once mobimux is gone, doubling up to
/// `RETRY_MAX` while it stays away. Whatever the agent sends meanwhile tries at once too.
const RETRY: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// The most of one session's calls run at once; more wait for one to end.
const CALLS_AT_ONCE: usize = 8;
/// The id `mobimux mcp` gives the `initialize` it sends again after mobimux restarts.
const REPLAY_ID: &str = "mobimux-replay";

/// The socket, beside the state file.
pub fn socket(dir: &Path) -> PathBuf {
    dir.join("gateway.sock")
}

/// Reads newline-delimited messages, at most `LINE_MAX` long. Safe to drop mid-read in a
/// `select!`: a partial line stays in the buffer.
struct Lines<R> {
    r: R,
    buf: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    fn new(r: R) -> Self {
        Lines { r, buf: Vec::new() }
    }

    async fn next(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let avail = self.r.fill_buf().await?;
            if avail.is_empty() {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                let line = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
                return Ok(Some(line));
            }
            if let Some(i) = avail.iter().position(|b| *b == b'\n') {
                self.buf.extend_from_slice(&avail[..i]);
                self.r.consume(i + 1);
                let line = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned();
                return Ok(Some(line));
            }
            let n = avail.len();
            self.buf.extend_from_slice(avail);
            self.r.consume(n);
            if self.buf.len() > LINE_MAX {
                self.buf.clear();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "a message is too long",
                ));
            }
        }
    }
}

fn response(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn error(id: &Value, code: i64, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

/// The revision to answer `initialize` with: the client's, when this server speaks it, else
/// the newest it speaks (as MCP's lifecycle asks).
fn version(params: &Value) -> &'static str {
    let asked = params.get("protocolVersion").and_then(|v| v.as_str());
    VERSIONS
        .iter()
        .find(|v| Some(**v) == asked)
        .copied()
        .unwrap_or(VERSIONS[0])
}

fn initialize_result(params: &Value, instructions: &str) -> Value {
    json!({
        "protocolVersion": version(params),
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": SERVER_NAME, "title": "mobimux connections", "version": env!("CARGO_PKG_VERSION")},
        "instructions": instructions,
    })
}

// ---- The socket, in the running mobimux ----

/// Serves the socket for as long as mobimux runs.
pub async fn serve(app: Arc<App>, dir: PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let path = socket(&dir);
    let _ = std::fs::remove_file(&path);
    let listener = match tokio::net::UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(
                "no gateway socket at {} ({e}); agents get no connections",
                path.display()
            );
            return;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let uid = rustix::process::getuid().as_raw();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        // Only this user's programs, and only when the kernel says who it is.
        let cred = stream.peer_cred().ok();
        if !cred.as_ref().is_some_and(|c| c.uid() == uid) {
            continue;
        }
        let pid = cred
            .and_then(|c| c.pid())
            .and_then(|p| u32::try_from(p).ok());
        tokio::spawn(session(app.clone(), stream, pid));
    }
}

/// The session an MCP server process runs under: its nearest agent's, with its tmux pane when
/// it has one.
fn session_of(
    app: &App,
    pid: u32,
) -> Option<(String, crate::connector::AgentIdentity, Option<String>)> {
    let ancestors = crate::procs::ancestors(pid);
    let in_tmux = app.panes().values().find_map(|s| {
        let agent = s.agent.as_ref()?;
        let (p, _) = agent.identity.process()?;
        ancestors.contains(&p).then(|| {
            (
                s.info.name.clone(),
                agent.identity.clone(),
                Some(s.key.clone()),
            )
        })
    });
    in_tmux.or_else(|| {
        app.outside_all().values().find_map(|a| {
            let (p, _) = a.identity.process()?;
            ancestors
                .contains(&p)
                .then(|| (crate::connector::outside_name(a), a.identity.clone(), None))
        })
    })
}

/// The agent a program's first line names, or none. Jarvis calls in process, held to its own
/// tools, so no program may use its name.
fn agent_named(hello: &str) -> String {
    serde_json::from_str::<Value>(hello)
        .ok()
        .and_then(|v| v.get("agent").and_then(|a| a.as_str()).map(str::to_string))
        .filter(|agent| !agent.eq_ignore_ascii_case(super::JARVIS))
        .unwrap_or_default()
}

/// Runs a board tool for the caller's own session.
async fn board_call(app: &App, caller: &Caller, name: &str, args: Value) -> Value {
    let (Some(pane), Some(identity)) = (&caller.pane, &caller.identity) else {
        return super::error_result(
            "A board shows in the chat of an agent running in tmux, and mobimux does not see this one there.",
        );
    };
    let there = app.session(pane).and_then(|s| s.agent);
    if there.is_none_or(|a| a.identity != *identity) {
        return super::error_result("Another agent runs in this tmux pane now.");
    }
    match app.boards.answer(pane, identity, name, args).await {
        Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
        Err(e) => super::error_result(format!("{e:#}")),
    }
}

async fn session(app: Arc<App>, stream: UnixStream, pid: Option<u32>) {
    let (read, mut write) = stream.into_split();
    let mut lines = Lines::new(BufReader::new(read));
    // The first line names the agent the program was started for.
    let Ok(Some(hello)) = lines.next().await else {
        return;
    };
    let agent = agent_named(&hello);
    let (session, identity, pane) = match pid {
        Some(pid) => {
            let app = app.clone();
            tokio::task::spawn_blocking(move || session_of(&app, pid))
                .await
                .ok()
                .flatten()
        }
        None => None,
    }
    .map_or((None, None, None), |(session, identity, pane)| {
        (Some(session), Some(identity), pane)
    });
    let caller = Caller {
        agent,
        session,
        identity,
        pane,
        voice_doubt: None,
    };
    let (out, mut rx) = mpsc::channel::<String>(64);
    let writer = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if write.write_all(line.as_bytes()).await.is_err()
                || write.write_all(b"\n").await.is_err()
            {
                break;
            }
        }
    });
    let gw = app.gateway.clone();
    let mut changed = gw.tools_changed.subscribe();
    let mut initialized = false;
    let mut calls: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
    let slots = Arc::new(tokio::sync::Semaphore::new(CALLS_AT_ONCE));
    loop {
        let line = tokio::select! {
            l = lines.next() => l,
            r = changed.recv() => {
                if initialized && !matches!(r, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    let note = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
                    let _ = out.send(note.to_string()).await;
                }
                continue;
            }
        };
        let Ok(Some(line)) = line else { break };
        calls.retain(|_, h| !h.is_finished());
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            let _ = out.send(error(&Value::Null, -32700, "not JSON")).await;
            continue;
        };
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let Some(id) = id else {
            match method {
                "notifications/initialized" => initialized = true,
                "notifications/cancelled" => {
                    let key = params
                        .get("requestId")
                        .map(|r| r.to_string())
                        .unwrap_or_default();
                    if let Some(h) = calls.remove(&key) {
                        h.abort();
                    }
                }
                _ => {}
            }
            continue;
        };
        if method.is_empty() {
            // A response: this server asks the agent nothing.
            continue;
        }
        let reply = match method {
            "initialize" => response(
                &id,
                initialize_result(
                    &params,
                    &format!(
                        "{}\n\n{}",
                        crate::boards::INSTRUCTIONS,
                        gw.instructions_for(&caller.agent)
                    ),
                ),
            ),
            "ping" => response(&id, json!({})),
            "tools/list" => {
                let mut tools = crate::boards::tools(gw.tool_meta(&caller.agent));
                tools.extend(gw.tools_for(&caller.agent));
                response(&id, json!({"tools": tools}))
            }
            "tools/call" => {
                let gw = gw.clone();
                let app = app.clone();
                let out = out.clone();
                let caller = caller.clone();
                let key = id.to_string();
                let slots = slots.clone();
                let handle = tokio::spawn(async move {
                    let Ok(_slot) = slots.acquire_owned().await else {
                        return;
                    };
                    let mut caller = caller;
                    let name = params
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string();
                    let for_board = name
                        .split_once('_')
                        .is_some_and(|(to, _)| to == crate::boards::PREFIX);
                    if caller.identity.is_none()
                        && (for_board || gw.has_active_voice_gates())
                        && let Some(pid) = pid
                    {
                        let app = app.clone();
                        let found = tokio::task::spawn_blocking(move || session_of(&app, pid))
                            .await
                            .ok()
                            .flatten();
                        if let Some((session, identity, pane)) = found {
                            caller.session = Some(session);
                            caller.identity = Some(identity);
                            caller.pane = pane;
                        }
                    }
                    let args = params.get("arguments").cloned().unwrap_or(json!({}));
                    if for_board {
                        let result = board_call(&app, &caller, &name, args).await;
                        let _ = out.send(response(&id, result)).await;
                        return;
                    }
                    let token = params.pointer("/_meta/progressToken").cloned();
                    let count = AtomicU64::new(0);
                    let progress_out = out.clone();
                    let progress = move |what: &str| {
                        let Some(token) = &token else { return };
                        let n = count.fetch_add(1, Ordering::Relaxed) + 1;
                        let note = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/progress",
                            "params": {"progressToken": token, "progress": n, "message": what},
                        });
                        let _ = progress_out.try_send(note.to_string());
                    };
                    let result = gw.call(&caller, &name, args, &progress).await;
                    let mut line = response(&id, result);
                    // An answer `mobimux mcp` would refuse to read would end the whole session.
                    if line.len() > LINE_MAX {
                        line = response(
                            &id,
                            super::error_result(
                                "The result is larger than 32 MB: ask for less of it.",
                            ),
                        );
                    }
                    let _ = out.send(line).await;
                });
                calls.insert(key, handle.abort_handle());
                continue;
            }
            _ => error(&id, -32601, "this server offers tools only"),
        };
        if out.send(reply).await.is_err() {
            break;
        }
    }
    for (_, h) in calls {
        h.abort();
    }
    drop(out);
    let _ = writer.await;
}

// ---- `mobimux mcp`, started by an agent ----

/// What `mobimux mcp` says while mobimux is not running.
const AWAY: &str = "mobimux is not running on this machine right now, so this server has no tools. \
                    Once mobimux runs, the tools of the owner's connections appear by themselves.";

struct Upstream {
    lines: Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
}

async fn connect(path: &Path, agent: &str) -> Option<Upstream> {
    let stream = UnixStream::connect(path).await.ok()?;
    let (read, mut write) = stream.into_split();
    let hello = json!({"mobimux": 1, "agent": agent}).to_string() + "\n";
    write.write_all(hello.as_bytes()).await.ok()?;
    Some(Upstream {
        lines: Lines::new(BufReader::new(read)),
        write,
    })
}

/// Connects to mobimux again, opening the agent's session there as the agent opened it, and tells
/// the agent its tools may have changed.
async fn reconnect(
    path: &Path,
    agent: &str,
    init: Option<&Value>,
    initialized: bool,
    to_agent: &mut Vec<String>,
) -> Option<Upstream> {
    let mut u = connect(path, agent).await?;
    if let Some(first) = init {
        let mut first = first.clone();
        first["id"] = json!(REPLAY_ID);
        if !send(&mut u, &first.to_string()).await {
            return None;
        }
        if initialized {
            let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            if !send(&mut u, &note.to_string()).await {
                return None;
            }
            let note = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
            to_agent.push(note.to_string());
        }
    }
    Some(u)
}

/// mobimux went away: what it had not answered fails, so the agent can try again.
fn lost(inflight: &mut HashMap<String, Value>, to_agent: &mut Vec<String>) {
    for (_, id) in inflight.drain() {
        to_agent.push(error(
            &id,
            -32603,
            "mobimux restarted while this ran: try again",
        ));
    }
}

async fn send(up: &mut Upstream, line: &str) -> bool {
    up.write.write_all(line.as_bytes()).await.is_ok() && up.write.write_all(b"\n").await.is_ok()
}

/// Runs `mobimux mcp` until the agent closes its end. Writes nothing but protocol to stdout.
pub async fn stdio(dir: &Path, agent: &str) -> Result<()> {
    shim(&socket(dir), agent, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Carries an agent's messages from `input` to mobimux at `path`, and mobimux's to `output`.
pub(super) async fn shim(
    path: &Path,
    agent: &str,
    input: impl tokio::io::AsyncRead + Unpin,
    mut stdout: impl tokio::io::AsyncWrite + Unpin,
) -> Result<()> {
    let mut input = Lines::new(BufReader::new(input));
    let mut up = connect(path, agent).await;
    // The agent's `initialize`, to open the session again after mobimux restarts.
    let mut init: Option<Value> = None;
    let mut initialized = false;
    // Requests mobimux has not answered yet, by their id's text: answered here if it goes away.
    let mut inflight: HashMap<String, Value> = HashMap::new();
    let mut wait = RETRY;
    let mut next_try = tokio::time::Instant::now() + wait;
    loop {
        enum Got {
            Agent(std::io::Result<Option<String>>),
            Mobimux(std::io::Result<Option<String>>),
            Retry,
        }
        let got = match up.as_mut() {
            Some(u) => tokio::select! {
                l = input.next() => Got::Agent(l),
                l = u.lines.next() => Got::Mobimux(l),
            },
            None => tokio::select! {
                l = input.next() => Got::Agent(l),
                _ = tokio::time::sleep_until(next_try) => Got::Retry,
            },
        };
        let mut to_agent: Vec<String> = Vec::new();
        match got {
            Got::Agent(l) => {
                let Some(line) = l.context("reading from the agent")? else {
                    return Ok(());
                };
                let msg: Option<Value> = serde_json::from_str(&line).ok();
                let method = msg
                    .as_ref()
                    .and_then(|m| m.get("method"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                let id = msg.as_ref().and_then(|m| m.get("id")).cloned();
                // mobimux may be back before the next try: try now rather than say it is away.
                if up.is_none() {
                    up = reconnect(path, agent, init.as_ref(), initialized, &mut to_agent).await;
                }
                if method == "initialize" {
                    init = msg.clone();
                }
                if method == "notifications/initialized" {
                    initialized = true;
                }
                // A cancelled request gets no answer, so none is waited for.
                if method == "notifications/cancelled"
                    && let Some(r) = msg.as_ref().and_then(|m| m.pointer("/params/requestId"))
                {
                    inflight.remove(&r.to_string());
                }
                let sent = match up.as_mut() {
                    Some(u) => send(u, &line).await,
                    None => false,
                };
                if sent {
                    if let Some(id) = id.filter(|_| !method.is_empty()) {
                        inflight.insert(id.to_string(), id);
                    }
                } else {
                    if up.take().is_some() {
                        lost(&mut inflight, &mut to_agent);
                        wait = RETRY;
                        next_try = tokio::time::Instant::now() + wait;
                    }
                    if let (Some(id), false) = (id, method.is_empty()) {
                        let params = msg
                            .as_ref()
                            .and_then(|m| m.get("params"))
                            .cloned()
                            .unwrap_or(json!({}));
                        to_agent.push(match method.as_str() {
                            "initialize" => response(&id, initialize_result(&params, AWAY)),
                            "ping" => response(&id, json!({})),
                            "tools/list" => response(&id, json!({"tools": []})),
                            "tools/call" => response(&id, super::error_result(AWAY)),
                            _ => error(&id, -32601, "this server offers tools only"),
                        });
                    }
                }
            }
            Got::Mobimux(l) => match l {
                Ok(Some(line)) => {
                    let id = serde_json::from_str::<Value>(&line).ok().and_then(|m| {
                        if m.get("method").is_none() {
                            m.get("id").cloned()
                        } else {
                            None
                        }
                    });
                    match id {
                        Some(Value::String(s)) if s == REPLAY_ID => {}
                        Some(id) => {
                            inflight.remove(&id.to_string());
                            to_agent.push(line);
                        }
                        None => to_agent.push(line),
                    }
                }
                _ => {
                    up = None;
                    lost(&mut inflight, &mut to_agent);
                    wait = RETRY;
                    next_try = tokio::time::Instant::now() + wait;
                }
            },
            Got::Retry => {
                up = reconnect(path, agent, init.as_ref(), initialized, &mut to_agent).await;
                if up.is_none() {
                    wait = (wait * 2).min(RETRY_MAX);
                    next_try = tokio::time::Instant::now() + wait;
                }
            }
        }
        for line in to_agent {
            stdout.write_all(line.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
        }
        stdout.flush().await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines_are_bounded_and_kept_across_reads() {
        let data: &[u8] = b"{\"a\":1}\npartial";
        let mut l = Lines::new(BufReader::new(data));
        assert_eq!(l.next().await.unwrap().as_deref(), Some("{\"a\":1}"));
        assert_eq!(l.next().await.unwrap().as_deref(), Some("partial"));
        assert_eq!(l.next().await.unwrap(), None);
    }

    #[test]
    fn no_program_passes_for_jarvis() {
        assert_eq!(agent_named(r#"{"mobimux":1,"agent":"agent-a"}"#), "agent-a");
        for hello in [r#"{"agent":"Jarvis"}"#, r#"{"agent":"jarvis"}"#, "{}", "x"] {
            assert_eq!(agent_named(hello), "", "{hello}");
        }
    }

    #[test]
    fn answers_with_the_clients_revision_when_known() {
        assert_eq!(
            version(&json!({"protocolVersion": "2025-03-26"})),
            "2025-03-26"
        );
        assert_eq!(
            version(&json!({"protocolVersion": "1999-01-01"})),
            VERSIONS[0]
        );
        let r = initialize_result(&json!({}), "x");
        assert_eq!(r["capabilities"]["tools"]["listChanged"], true);
        assert_eq!(r["serverInfo"]["name"], SERVER_NAME);
    }
}
