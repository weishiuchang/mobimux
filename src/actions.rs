//! Things a browser asks mobimux to do to a pane or a session.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::agents::AgentPlugin;
use crate::app::App;
use crate::monitor::{PaneRec, State, pane_key, reply_mark};
use crate::procs::{self, ProcTable};
use crate::screen::{self, DialogInput, Key};
use crate::store::{SessionFollowups, session_key};
use crate::tmux::{self, Server};

/// The most of a prompt or reply quoted to an aside.
const ASIDE_QUOTE: usize = 1500;
/// The ledger client for corrective prompts mobimux sends itself.
pub const AUTO_FIX_CLIENT: &str = "mobimux-auto-fix";

/// When to look again whether a prompt was taken, after it was sent. Some agents ignore Enter
/// for a while after their input box first appears.
const SUBMIT_CHECKS: &[u64] = &[1500, 3000, 6000, 12000, 25000];

fn pane(app: &App, key: &str) -> Result<PaneRec> {
    app.pane(key).ok_or_else(|| anyhow!("That pane is gone"))
}

/// How many prompts per browser the ledger remembers.
const LEDGER_KEEP: usize = 200;

/// What became of a prompt a browser sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Typed into the agent (or being typed).
    Typed,
    /// Taken back by the browser before it was typed.
    Withdrawn,
}

/// The fate of each browser's recent prompts, by their sequence numbers. Each prompt is settled
/// once: sending it again does nothing, and one taken back is never typed when it arrives late.
#[derive(Default)]
pub struct Ledger(HashMap<String, BTreeMap<u64, Fate>>);

impl Ledger {
    /// Settles a prompt as `fate` unless it already was; returns what it was before.
    fn settle(&mut self, client: &str, seq: u64, fate: Fate) -> Option<Fate> {
        let seqs = self.0.entry(client.to_string()).or_default();
        if let Some(&was) = seqs.get(&seq) {
            return Some(was);
        }
        seqs.insert(seq, fate);
        while seqs.len() > LEDGER_KEEP {
            seqs.pop_first();
        }
        None
    }

    /// Forgets a prompt that could not be typed, so sending it again tries again.
    fn forget(&mut self, client: &str, seq: u64) {
        if let Some(seqs) = self.0.get_mut(client) {
            seqs.remove(&seq);
        }
    }
}

/// Sends the corrective prompt for an agent's current stuck/loop warning. The warning is marked
/// answered first; a failure puts it back for the next scan.
pub async fn fix_alert(app: &Arc<App>, key: &str) -> Result<()> {
    if app.store.settings().auto_fix == crate::store::AutoFix::Off {
        bail!("Auto fix is off: the warning is only shown");
    }
    if crate::monitor::is_outside(key) {
        bail!("This agent runs outside tmux: mobimux can only read it");
    }
    let fix = app
        .stuck
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .fix(key)
        .ok_or_else(|| anyhow!("That agent has no stuck or loop warning now"))?;
    let seq = app
        .auto_fix_seq
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Err(e) = prompt(app, key, AUTO_FIX_CLIENT, seq, &fix.text).await {
        app.stuck
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .undo(key, fix.signature);
        return Err(e);
    }
    Ok(())
}

/// Sends a prompt to an agent: pasted as one piece, then Enter. Returns false when this
/// browser already sent it, or took it back (same sequence number).
pub async fn prompt(app: &Arc<App>, key: &str, client: &str, seq: u64, text: &str) -> Result<bool> {
    let rec = pane(app, key)?;
    let text = text.trim_end_matches(['\r', '\n']);
    if text.trim().is_empty() {
        bail!("Nothing to send");
    }
    let settled = app
        .prompts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settle(client, seq, Fate::Typed);
    if settled.is_some() {
        return Ok(false);
    }
    // A command may print what its agent keeps nowhere: the screen before it, to tell.
    let before = crate::printed::before(&rec, text).await;
    if text.starts_with('/') {
        tracing::info!(
            key,
            command = text,
            watched = before.is_some(),
            "typing a command"
        );
    }
    let sent = async {
        rec.server.paste(&rec.info.pane_id, text).await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        rec.server.send_keys(&rec.info.pane_id, &["Enter"]).await
    }
    .await;
    if let Err(e) = sent {
        app.prompts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forget(client, seq);
        return Err(e);
    }
    if let Some(before) = before {
        tokio::spawn(crate::printed::watch(
            app.clone(),
            key.to_string(),
            rec.clone(),
            text.to_string(),
            before,
        ));
    }
    if let Some(agent) = rec.agent {
        tokio::spawn(confirm_submit(
            agent.plugin,
            rec.server,
            rec.info.pane_id,
            text.to_string(),
        ));
    }
    Ok(true)
}

/// Sees through a prompt sent to the agent in pane `key` before mobimux restarted: Enter again if
/// it still sits in the input box, as after any prompt.
pub fn finish_prompt(app: &App, key: &str, text: &str) {
    let Some(rec) = app.pane(key) else {
        return;
    };
    if let Some(agent) = rec.agent {
        tokio::spawn(confirm_submit(
            agent.plugin,
            rec.server,
            rec.info.pane_id,
            text.to_string(),
        ));
    }
}

/// Takes back a prompt the browser sent, unless it was typed already: returns whether it was.
pub fn withdraw(app: &App, client: &str, seq: u64) -> bool {
    let was = app
        .prompts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settle(client, seq, Fate::Withdrawn);
    was == Some(Fate::Typed)
}

/// Presses Enter again while the prompt still sits in the agent's input box.
async fn confirm_submit(plugin: Arc<dyn AgentPlugin>, server: Server, pane: String, text: String) {
    let mut waited = 0;
    for &at in SUBMIT_CHECKS {
        tokio::time::sleep(Duration::from_millis(at - waited)).await;
        waited = at;
        let Ok(screen) = server.screen_text(&pane).await else {
            return;
        };
        let held = plugin
            .input_text(&screen)
            .is_some_and(|input| screen::holds_prompt(&input, &text));
        if !held {
            return;
        }
        tracing::info!(pane, "prompt still in the input box; pressing Enter again");
        if server.send_keys(&pane, &["Enter"]).await.is_err() {
            return;
        }
    }
}

/// Gives `input` to the dialog on screen, if the same dialog is still there and offers it.
pub async fn answer(app: &Arc<App>, key: &str, input: DialogInput<'_>, sig: &str) -> Result<()> {
    let rec = pane(app, key)?;
    let plugin = rec
        .agent
        .as_ref()
        .map(|a| a.plugin.clone())
        .context("No agent runs in that pane")?;
    let text = rec.server.screen_text(&rec.info.pane_id).await?;
    let Some(d) = plugin.dialog(&text).filter(|d| d.sig == sig) else {
        bail!("That question is no longer on screen; nothing was sent");
    };
    let offered = match &input {
        DialogInput::Pick(n) => d.options.iter().any(|o| o.n == *n),
        DialogInput::Text(n, _) => d.options.iter().any(|o| o.n == *n && o.free),
        DialogInput::Next | DialogInput::Back => d.nav,
        DialogInput::Cancel => true,
    };
    let keys = plugin.dialog_keys(&text, &input);
    if !offered || keys.is_empty() {
        bail!("That question does not take this answer; nothing was sent");
    }
    for (i, k) in keys.iter().enumerate() {
        // The agent redraws between keys (a picked option opens its text box).
        if i > 0 {
            tokio::time::sleep(KEY_GAP).await;
        }
        match k {
            Key::Text(t) => rec.server.send_literal(&rec.info.pane_id, t).await?,
            Key::Named(name, times) => {
                rec.server
                    .send_key_times(&rec.info.pane_id, name, *times)
                    .await?
            }
        }
    }
    app.refresh.notify_one();
    Ok(())
}

/// The pause between the keys of one answer.
const KEY_GAP: Duration = Duration::from_millis(250);

/// The least time between two Escs of one interrupt: two closer together open Claude Code's
/// Rewind menu.
const ESC_GAP: Duration = Duration::from_millis(500);
/// How long to wait for a step of an interrupt to show: leaving insert mode, or the agent
/// stopping.
const LEAVE_WAIT: Duration = Duration::from_secs(1);
const STOP_WAIT: Duration = Duration::from_secs(8);
/// How often to look while waiting.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// Interrupts the agent's turn, as Esc does in the agent: only while it works, and once however
/// often it is asked. A press while an interrupt is under way, until mobimux sees the agent stop,
/// does nothing; so does one while it is not working, where Esc would mean something else (two
/// open Claude Code's Rewind menu). In a vim-style insert mode it leaves the mode first, then
/// enters it again.
pub async fn interrupt(app: &Arc<App>, key: &str) -> Result<()> {
    let rec = pane(app, key)?;
    let agent = rec.agent.as_ref().context("No agent runs in that pane")?;
    if agent.state != State::Working {
        return Ok(());
    }
    let Some(_claim) = Interrupting::claim(app, key) else {
        return Ok(());
    };
    let plugin = &agent.plugin;
    let (server, pane_id) = (&rec.server, rec.info.pane_id.as_str());
    let insert = plugin.insert_mode(&server.screen_text(pane_id).await?);
    if insert {
        server.send_keys(pane_id, &["Escape"]).await?;
        let pressed = tokio::time::Instant::now();
        let left = until(LEAVE_WAIT, || async {
            server
                .screen_text(pane_id)
                .await
                .is_ok_and(|s| !plugin.insert_mode(&s))
        })
        .await;
        if !left {
            bail!("The agent did not leave its insert mode, so it was not interrupted");
        }
        tokio::time::sleep_until(pressed + ESC_GAP).await;
    }
    server.send_keys(pane_id, &["Escape"]).await?;
    if insert {
        tokio::time::sleep(KEY_GAP).await;
        server.send_keys(pane_id, &["i"]).await?;
    }
    let stopped = until(STOP_WAIT, || async {
        app.refresh.notify_one();
        app.pane(key)
            .and_then(|p| p.agent)
            .is_none_or(|a| a.state != State::Working)
    })
    .await;
    if !stopped {
        bail!("The agent is still working after Esc");
    }
    Ok(())
}

/// Whether `done` comes true within `wait`, looking every `LOOK_EVERY`.
async fn until<F: Future<Output = bool>>(wait: Duration, done: impl Fn() -> F) -> bool {
    let end = tokio::time::Instant::now() + wait;
    loop {
        if done().await {
            return true;
        }
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// A pane being interrupted, until dropped.
struct Interrupting<'a> {
    app: &'a App,
    key: String,
}

impl<'a> Interrupting<'a> {
    fn claim(app: &'a App, key: &str) -> Option<Self> {
        let mut set = app.interrupting.lock().unwrap_or_else(|e| e.into_inner());
        set.insert(key.to_string()).then(|| Interrupting {
            app,
            key: key.to_string(),
        })
    }
}

impl Drop for Interrupting<'_> {
    fn drop(&mut self) {
        self.app
            .interrupting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Stops an agent's background task by ending its process (with what it started), as the
/// agent's own task stop would. The agent then records how it ended.
pub async fn stop_task(app: &Arc<App>, key: &str, id: &str) -> Result<()> {
    let rec = pane(app, key)?;
    let agent = rec.agent.context("No agent runs in that pane")?;
    let task = agent
        .located
        .tasks
        .iter()
        .find(|t| t.id == id)
        .cloned()
        .context("That task is not in the conversation")?;
    if task.ended.is_some() {
        bail!("That task has ended already");
    }
    let (plugin, agent_pid) = (agent.plugin.clone(), agent.process.0);
    tokio::task::spawn_blocking(move || {
        let table = ProcTable::scan();
        let found = table
            .all()
            .filter(|p| p.ppid == agent_pid)
            .filter(|p| procs::args(p.pid).is_some_and(|a| plugin.runs_task(&task, &a)))
            .max_by_key(|p| p.start)
            .map(|p| p.pid);
        let Some(pid) = found else {
            bail!("Its process was not found, so nothing was stopped");
        };
        tracing::info!(task = task.id, pid, "stopping a background task");
        procs::terminate(&table, pid).context("Stopping its process")
    })
    .await??;
    app.stopped_tasks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_string());
    Ok(())
}

/// Types raw bytes into the pane, as a terminal would.
pub async fn keys(app: &Arc<App>, key: &str, data: &str) -> Result<()> {
    let rec = pane(app, key)?;
    if data.is_empty() {
        return Ok(());
    }
    rec.server
        .send_bytes(&rec.info.pane_id, data.as_bytes())
        .await
}

/// Clears a terminal's visible screen and scrollback, leaving its shell and processes running.
/// The clear sequences are written to the pane's terminal, not typed into it, so a running
/// program does not echo a `^L`; a shell at its prompt is then asked to redraw it.
pub async fn clear_terminal(app: &Arc<App>, key: &str) -> Result<()> {
    use std::io::Write;
    let rec = pane(app, key)?;
    rec.server.clear_history(&rec.info.pane_id).await?;
    if rec.info.pane_tty.starts_with("/dev/")
        && let Ok(mut tty) = std::fs::OpenOptions::new()
            .write(true)
            .open(&rec.info.pane_tty)
    {
        let _ = tty.write_all(b"\x1b[H\x1b[2J\x1b[3J");
    }
    if rec.agent.is_none() && tmux::at_shell_prompt(&rec.info) {
        rec.server.send_keys(&rec.info.pane_id, &["C-l"]).await?;
    }
    let _ = app
        .terminal_clears
        .send(pane_key(&rec.server, &rec.info.pane_id));
    Ok(())
}

/// Runs `reset` at a shell's prompt, after cancelling whatever was typed there. Refuses while a
/// command is in front, so the text goes to the shell and not to a running program.
pub async fn reset_terminal(app: &Arc<App>, key: &str) -> Result<()> {
    let rec = pane(app, key)?;
    if rec.agent.is_some() || !tmux::at_shell_prompt(&rec.info) {
        bail!("The shell is busy");
    }
    rec.server.send_keys(&rec.info.pane_id, &["C-c"]).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    rec.server.send_literal(&rec.info.pane_id, "reset").await?;
    rec.server.send_keys(&rec.info.pane_id, &["Enter"]).await?;
    Ok(())
}

/// Fits the pane's window to the browser's terminal size.
pub async fn fit(app: &Arc<App>, key: &str, cols: u32, rows: u32) -> Result<()> {
    let rec = pane(app, key)?;
    // Even at the size it has, so it keeps it while the page shows it.
    app.fit(&rec, cols.clamp(20, 500), rows.clamp(5, 300)).await
}

/// What the user asks to start.
pub struct Start<'a> {
    /// An agent's id, or `shell`.
    pub agent: &'a str,
    pub dir: &'a str,
    /// The session's name; empty for one made up from the agent and folder.
    pub name: &'a str,
    /// The session's labels: an agent started with labels that have instructions is given them.
    pub labels: &'a [String],
    /// What an agent is asked first; empty for nothing.
    pub prompt: &'a str,
    /// The model, as the agent's command line names it; empty for the agent's own.
    pub model: &'a str,
}

/// A session `create_on` started: its first pane's key.
pub struct Created {
    pub pane: String,
}

/// Starts an agent (or a shell) in a new session on the user's default tmux server, with its
/// labels. Returns the new pane's key.
pub async fn create(app: &Arc<App>, s: &Start<'_>) -> Result<String> {
    let server = Server {
        socket: tmux::socket_dir(app.uid).join("default"),
    };
    Ok(create_on(app, &server, s, &[]).await?.pane)
}

/// Starts an agent (or a shell) on `server`, with extra tmux session options. Returns the new
/// session and its first pane.
pub async fn create_on(
    app: &Arc<App>,
    server: &Server,
    s: &Start<'_>,
    options: &[(&str, &str)],
) -> Result<Created> {
    // `~/…` and relative folders are taken from the home folder, as the start sheet completes them.
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let base = home.clone().unwrap_or_else(|| PathBuf::from("/"));
    let dir = crate::files::resolve(&base, home.as_deref(), s.dir.trim())
        .with_context(|| format!("No such folder: {}", s.dir.trim()))?;
    if !dir.is_absolute() || !dir.is_dir() {
        bail!("No such folder: {}", dir.display());
    }
    let argv = if s.agent == "shell" {
        vec![std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())]
    } else {
        let plugin = app.plugin(s.agent).context("Unknown agent")?;
        let program = crate::procs::find_program(plugin.command())
            .with_context(|| format!("`{}` is not installed", plugin.command()))?;
        let instructions = app.store.instructions_for(s.labels);
        let prompt = Some(s.prompt.trim()).filter(|p| !p.is_empty());
        let model = Some(s.model.trim()).filter(|m| !m.is_empty());
        // Only a model the harness itself offers: no other argument can ride along.
        if let Some(m) = model {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            if !plugin
                .start_models(&home)
                .await
                .iter()
                .any(|known| known == m)
            {
                bail!("{} has no model {m}", plugin.id());
            }
        }
        let mut argv = vec![program.to_string_lossy().into_owned()];
        argv.extend(plugin.start_args(model, instructions.as_deref(), prompt));
        argv
    };
    let name = session_name(s.name, s.agent, &dir);
    let new = server
        .new_owned_session(&name, &dir, &argv, options)
        .await?;
    // Creation sets the project folder: the chosen directory, then any project folders of the
    // labels it starts with (the last non-empty one wins). Empty stays empty.
    let mut followups = SessionFollowups {
        project_dir: if s.dir.trim().is_empty() {
            String::new()
        } else {
            dir.to_string_lossy().into_owned()
        },
        ..SessionFollowups::default()
    };
    let label_projects = app.store.label_projects();
    for label in s.labels {
        if let Some(project) = label_projects.get(label).filter(|p| !p.is_empty()) {
            followups.project_dir = project.clone();
        }
    }
    server
        .set_session_option(
            &new.session,
            tmux::FOLLOWUPS_OPTION,
            &serde_json::to_string(&followups)?,
        )
        .await?;
    if !s.labels.is_empty() {
        app.store
            .set_session_labels(&session_key(&server.name(), &name), s.labels)?;
    }
    app.refresh.notify_one();
    Ok(Created {
        pane: pane_key(server, &new.pane),
    })
}

/// Ends the session's subprocesses, leaving its panes and their agents running. The pane's own
/// process is never signalled; when it wraps an agent, that agent is spared too.
pub async fn end_subprocesses(app: &Arc<App>, key: &str) -> Result<usize> {
    let parent = pane(app, key)?;
    let all = app.panes();
    let panes: Vec<PaneRec> = all
        .values()
        .filter(|r| {
            r.server.name() == parent.server.name() && r.info.session_id == parent.info.session_id
        })
        .cloned()
        .collect();
    let table = ProcTable::scan();
    let mut roots = Vec::new();
    for rec in &panes {
        let agent = rec.agent.as_ref().map(|a| a.process.0);
        let mut direct: Vec<u32> = table
            .subtree(rec.info.pane_pid)
            .into_iter()
            .skip(1)
            .filter(|p| p.ppid == rec.info.pane_pid)
            .map(|p| p.pid)
            .collect();
        if let Some(agent) = agent {
            direct.retain(|pid| *pid != agent);
            direct.extend(
                table
                    .subtree(agent)
                    .into_iter()
                    .skip(1)
                    .filter(|p| p.ppid == agent)
                    .map(|p| p.pid),
            );
        }
        roots.extend(direct);
    }
    roots.sort_unstable();
    roots.dedup();
    let mut ended = 0;
    for pid in roots {
        if procs::terminate(&table, pid).is_ok() {
            ended += 1;
        }
    }
    // The session's nested reviewer/remediation sessions are its subagents: end them too, but
    // never the parent session itself.
    let mut subagents = HashSet::new();
    for rec in all.values() {
        let Some(info) = rec.info.followup.as_ref() else {
            continue;
        };
        if info.parent == parent.info.session_id && rec.server.name() == parent.server.name() {
            subagents.insert(rec.info.session_id.clone());
        }
    }
    for session_id in subagents {
        if let Some(rec) = all
            .values()
            .find(|r| r.server.name() == parent.server.name() && r.info.session_id == session_id)
            && rec.server.kill_session(&session_id).await.is_ok()
        {
            ended += 1;
        }
    }
    tracing::info!(session = %parent.info.session_name, ended, "ended subprocesses");
    app.refresh.notify_one();
    Ok(ended)
}

/// Whether `pid` is a process the pane's subprocess list may end: a live descendant, not the
/// pane's own process and not its agent.
fn check_subprocess(table: &ProcTable, pane_pid: u32, agent: Option<u32>, pid: u32) -> Result<()> {
    if pid == pane_pid {
        bail!("That is the pane's own process");
    }
    if Some(pid) == agent {
        bail!("That is the session's own agent");
    }
    if !table.subtree(pane_pid).iter().any(|p| p.pid == pid) {
        bail!("That process is no longer running under this pane");
    }
    Ok(())
}

/// Ends one subprocess of the pane and its children, leaving the session and its agent.
pub async fn end_process(app: &Arc<App>, key: &str, pid: u32) -> Result<()> {
    let rec = pane(app, key)?;
    let table = ProcTable::scan();
    let agent = rec.agent.as_ref().map(|a| a.process.0);
    check_subprocess(&table, rec.info.pane_pid, agent, pid)?;
    procs::terminate(&table, pid)?;
    tracing::info!(pane = %key, pid, "ended subprocess");
    app.refresh.notify_one();
    Ok(())
}

/// Archives the session holding the pane (off the home page's list until unarchived), or
/// unarchives it.
pub async fn archive(app: &Arc<App>, key: &str, on: bool) -> Result<()> {
    let rec = pane(app, key)?;
    let session = &rec.info.session_id;
    if on {
        rec.server
            .set_session_option(session, tmux::ARCHIVED_OPTION, "1")
            .await?;
    } else {
        rec.server
            .unset_session_option(session, tmux::ARCHIVED_OPTION)
            .await?;
    }
    app.refresh.notify_one();
    Ok(())
}

/// Pins the session holding the pane to the top of the home page, or unpins it.
pub fn pin(app: &Arc<App>, key: &str, on: bool) -> Result<()> {
    let rec = pane(app, key)?;
    app.store
        .set_pinned(&session_key(&rec.server.name(), &rec.info.session_name), on)?;
    app.refresh.notify_one();
    Ok(())
}

/// Ends a session mobimux started.
pub async fn kill(app: &Arc<App>, key: &str) -> Result<()> {
    let rec = pane(app, key)?;
    rec.server.kill_session(&rec.info.session_id).await?;
    app.refresh.notify_one();
    Ok(())
}

/// Renames the session holding the pane, and moves its labels along.
pub async fn rename(app: &Arc<App>, key: &str, name: &str) -> Result<()> {
    let rec = pane(app, key)?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        bail!("A session name needs 1 to 64 characters");
    }
    if name.chars().any(|c| c.is_control() || c == ':' || c == '.') {
        bail!("A session name cannot contain a colon, a dot, or control characters");
    }
    if name == rec.info.session_name {
        return Ok(());
    }
    rec.server
        .rename_session(&rec.info.session_id, name)
        .await?;
    let server = rec.server.name();
    let (from, to) = (
        session_key(&server, &rec.info.session_name),
        session_key(&server, name),
    );
    app.store.rename_session(&from, &to)?;
    if let Some(push) = &app.push {
        push.rename_session(&from, &to)?;
    }
    app.refresh.notify_one();
    Ok(())
}

/// The session's follow-up choices, read back from tmux so a label change does not overwrite a
/// project folder saved moments earlier.
async fn followups_for(rec: &PaneRec) -> SessionFollowups {
    if let Some(text) = rec
        .server
        .session_option(&rec.info.session_id, tmux::FOLLOWUPS_OPTION)
        .await
        && let Ok(config) = serde_json::from_str(&text)
    {
        return config;
    }
    rec.info.followups.clone()
}

/// Gives the session holding the pane exactly these labels. A label newly given to the session
/// applies its project folder once; later label edits do not change it.
pub async fn set_labels(app: &Arc<App>, key: &str, labels: &[String]) -> Result<()> {
    let rec = pane(app, key)?;
    let key = session_key(&rec.server.name(), &rec.info.session_name);
    let old = app.store.session_labels(&key);
    app.store.set_session_labels(&key, labels)?;
    let label_projects = app.store.label_projects();
    let mut project = None;
    for label in labels {
        if old.contains(label) {
            continue;
        }
        if let Some(dir) = label_projects.get(label).filter(|p| !p.is_empty()) {
            project = Some(dir.clone());
        }
    }
    if let Some(project) = project {
        let mut followups = followups_for(&rec).await;
        followups.project_dir = project;
        rec.server
            .set_session_option(
                &rec.info.session_id,
                tmux::FOLLOWUPS_OPTION,
                &serde_json::to_string(&followups)?,
            )
            .await?;
    }
    app.refresh.notify_one();
    Ok(())
}

/// Applies a label's project folder to every live session that currently has the label.
pub async fn apply_label_project(app: &Arc<App>, name: &str, project_dir: &str) -> Result<()> {
    let project_dir = project_dir.trim();
    if project_dir.is_empty() {
        bail!("Set a project folder first");
    }
    app.store.set_label_project(name, project_dir)?;
    let panes = app.panes();
    let mut seen = HashSet::new();
    for rec in panes.values() {
        let key = session_key(&rec.server.name(), &rec.info.session_name);
        if !app.store.session_labels(&key).iter().any(|l| l == name) {
            continue;
        }
        if !seen.insert((rec.server.name(), rec.info.session_id.clone())) {
            continue;
        }
        let mut followups = followups_for(rec).await;
        followups.project_dir = project_dir.to_string();
        rec.server
            .set_session_option(
                &rec.info.session_id,
                tmux::FOLLOWUPS_OPTION,
                &serde_json::to_string(&followups)?,
            )
            .await?;
    }
    app.refresh.notify_one();
    Ok(())
}

/// Creates or changes a label, giving it to the sessions of the panes in `add` and taking it
/// from those in `remove`.
pub async fn save_label(
    app: &Arc<App>,
    from: Option<&str>,
    name: &str,
    instructions: &str,
    project_dir: &str,
    add: &[String],
    remove: &[String],
) -> Result<()> {
    let add_recs: Vec<PaneRec> = add.iter().map(|k| pane(app, k)).collect::<Result<_>>()?;
    let was_labelled: Vec<bool> = add_recs
        .iter()
        .map(|rec| {
            app.store
                .session_labels(&session_key(&rec.server.name(), &rec.info.session_name))
                .iter()
                .any(|l| l == name)
        })
        .collect();
    let keys = |panes: &[String]| -> Result<Vec<String>> {
        panes
            .iter()
            .map(|k| pane(app, k).map(|r| session_key(&r.server.name(), &r.info.session_name)))
            .collect()
    };
    app.store.save_label(&crate::store::LabelEdit {
        from,
        name,
        instructions,
        project_dir,
        add: &keys(add)?,
        remove: &keys(remove)?,
    })?;
    let project_dir = project_dir.trim();
    if !project_dir.is_empty() {
        let mut seen = HashSet::new();
        for (rec, had) in add_recs.iter().zip(was_labelled) {
            if had || !seen.insert((rec.server.name(), rec.info.session_id.clone())) {
                continue;
            }
            let mut followups = followups_for(rec).await;
            followups.project_dir = project_dir.to_string();
            rec.server
                .set_session_option(
                    &rec.info.session_id,
                    tmux::FOLLOWUPS_OPTION,
                    &serde_json::to_string(&followups)?,
                )
                .await?;
        }
    }
    app.refresh.notify_one();
    Ok(())
}

/// Starts an aside: a copy of the pane agent's conversation, in a new session of the same tmux
/// server, asked `question` about the reply at event `at` (`reply`, which answered `prompt`).
/// Returns the new pane's key.
pub async fn aside(
    app: &Arc<App>,
    key: &str,
    at: usize,
    prompt: &str,
    reply: &str,
    question: &str,
) -> Result<String> {
    let rec = pane(app, key)?;
    let question = question.trim();
    if question.is_empty() {
        bail!("Ask a question first");
    }
    let agent = rec.agent.as_ref().context("No agent in that pane")?;
    let transcript = agent
        .located
        .transcript
        .as_ref()
        .context("This agent's conversation file is unknown, so it cannot be copied")?;
    let first = aside_prompt(prompt, reply, question);
    let args = agent
        .plugin
        .aside_args(transcript, &first)
        .context("This agent cannot copy its conversation")?;
    let program = crate::procs::find_program(agent.plugin.command())
        .with_context(|| format!("`{}` is not installed", agent.plugin.command()))?;
    let dir = agent
        .cwd
        .clone()
        .unwrap_or_else(|| PathBuf::from(&rec.info.path));
    let argv: Vec<String> = std::iter::once(program.to_string_lossy().into_owned())
        .chain(args)
        .collect();
    let name = session_name(
        &format!(
            "aside-{}-{}",
            clean_name(&rec.info.session_name, 16),
            stamp()
        ),
        "",
        &dir,
    );
    let at = at.to_string();
    let of = transcript.to_string_lossy();
    let new = rec
        .server
        .new_owned_session(
            &name,
            &dir,
            &argv,
            &[
                (tmux::ASIDE_OF_OPTION, &of),
                (tmux::ASIDE_AT_OPTION, &at),
                (tmux::ASIDE_QUESTION_OPTION, &one_line(question, 200)),
            ],
        )
        .await?;
    app.refresh.notify_one();
    Ok(pane_key(&rec.server, &new.pane))
}

fn one_line(s: &str, max: usize) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// `text` as a Markdown quote, cut to `ASIDE_QUOTE` characters.
fn quote(text: &str) -> String {
    let text = text.trim();
    let mut cut: String = text.chars().take(ASIDE_QUOTE).collect();
    if text.chars().count() > ASIDE_QUOTE {
        cut.push_str(" …");
    }
    cut.lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first prompt of an aside: what it is, the reply it is about (last, so it reads as the
/// subject), the prompt that reply answered, and the question.
fn aside_prompt(prompt: &str, reply: &str, question: &str) -> String {
    format!(
        "Aside: this is a side question about one of your earlier replies in this conversation. \
         Answer it here, without changing any files or carrying on with the main task.\n\n\
         That reply answered this prompt:\n{}\n\nThe reply:\n{}\n\nQuestion: {question}",
        quote(prompt),
        quote(reply)
    )
}

/// Remembers that the user has seen an agent's latest reply: an aside's in its own session, any
/// other's in the store, by its conversation.
pub async fn seen(app: &Arc<App>, key: &str) -> Result<()> {
    let rec = pane(app, key)?;
    let Some(agent) = &rec.agent else {
        return Ok(());
    };
    let Some(mark) = reply_mark(agent) else {
        return Ok(());
    };
    match (&rec.info.aside, &agent.located.transcript) {
        (Some(aside), _) if mark != aside.seen => {
            rec.server
                .set_session_option(&rec.info.session_id, tmux::ASIDE_SEEN_OPTION, &mark)
                .await?;
        }
        (None, Some(t)) => {
            let t = t.to_string_lossy();
            if app.store.seen(&t).as_deref() == Some(mark.as_str()) {
                return Ok(());
            }
            app.store.set_seen(&t, &mark)?;
        }
        _ => return Ok(()),
    }
    app.refresh.notify_one();
    Ok(())
}

/// Characters safe in a tmux session name, at most `max` of them.
fn clean_name(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(max)
        .collect()
}

/// Four digits that differ between sessions started at different seconds.
fn stamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() % 10000)
        .unwrap_or(0)
}

/// A tmux session name from the user's choice, or `<agent>-<folder>`, with only safe characters
/// and a suffix that keeps it unique enough.
pub(crate) fn session_name(wanted: &str, agent: &str, dir: &Path) -> String {
    let clean = |s: &str| clean_name(s, 32);
    let wanted = clean(wanted.trim());
    if !wanted.trim_matches('-').is_empty() {
        return wanted;
    }
    let folder = dir
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("{}-{}-{}", clean(agent), clean(&folder), stamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_prompt_is_settled_once() {
        let mut l = Ledger::default();
        assert_eq!(l.settle("a", 5, Fate::Typed), None);
        // Sent again (a retry, or a resend after reconnecting): not typed twice.
        assert_eq!(l.settle("a", 5, Fate::Typed), Some(Fate::Typed));
        // An earlier prompt arriving after a later one is still typed.
        assert_eq!(l.settle("a", 4, Fate::Typed), None);
        // Taken back before it arrived: it is not typed when it does.
        assert_eq!(l.settle("a", 6, Fate::Withdrawn), None);
        assert_eq!(l.settle("a", 6, Fate::Typed), Some(Fate::Withdrawn));
        // Taken back too late.
        assert_eq!(l.settle("a", 5, Fate::Withdrawn), Some(Fate::Typed));
        // A prompt that failed is forgotten, so a retry types it.
        l.forget("a", 4);
        assert_eq!(l.settle("a", 4, Fate::Typed), None);
        // Other browsers have their own numbers.
        assert_eq!(l.settle("b", 5, Fate::Typed), None);
        for seq in 100..100 + LEDGER_KEEP as u64 + 10 {
            l.settle("a", seq, Fate::Typed);
        }
        assert_eq!(l.0["a"].len(), LEDGER_KEEP);
    }

    #[test]
    fn session_names_are_safe() {
        assert_eq!(
            session_name("my work!", "claude", Path::new("/x")),
            "my-work-"
        );
        let auto = session_name("  ", "pi", Path::new("/home/u/my.proj"));
        assert!(auto.starts_with("pi-my-proj-"), "{auto}");
        assert!(auto.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn subprocesses_are_only_the_panes_descendants_not_its_agent() {
        use crate::procs::Proc;
        let mut table = ProcTable::default();
        for (pid, ppid, comm) in [
            (1, 0, "init"),
            (10, 1, "bash"),
            (11, 10, "pi"),
            (12, 11, "sleep"),
            (13, 12, "child"),
            (20, 1, "other"),
        ] {
            table.insert(Proc {
                pid,
                ppid,
                comm: comm.into(),
                start: 0,
            });
        }
        assert!(check_subprocess(&table, 10, Some(11), 12).is_ok());
        assert!(check_subprocess(&table, 10, Some(11), 13).is_ok());
        assert!(check_subprocess(&table, 10, Some(11), 11).is_err());
        assert!(check_subprocess(&table, 10, Some(11), 10).is_err());
        assert!(check_subprocess(&table, 10, Some(11), 20).is_err());
        assert!(check_subprocess(&table, 10, Some(11), 99).is_err());
    }

    #[test]
    fn an_aside_prompt_quotes_the_reply_and_its_prompt() {
        let p = aside_prompt(
            "fix the build\nthen test",
            "Fixed it.\nUsed tokio.",
            "why tokio?",
        );
        assert!(p.starts_with("Aside: "), "{p}");
        assert!(
            p.contains("prompt:\n> fix the build\n> then test\n\n"),
            "{p}"
        );
        assert!(
            p.contains("The reply:\n> Fixed it.\n> Used tokio.\n\nQuestion: "),
            "{p}"
        );
        assert!(p.ends_with("Question: why tokio?"), "{p}");
    }
}
