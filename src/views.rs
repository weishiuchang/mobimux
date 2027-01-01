//! What one browser is looking at: a session in chat mode, or a tmux pane in terminal mode.
//! Each view is a task that polls its source and sends only what changed.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::mpsc;

use crate::agents::Transcript;
use crate::agents::{Answered, Ev};
use crate::app::App;
use crate::monitor::{self, State, TreeAgent};
use crate::screen;
use crate::suggest;

const CHAT_INTERVAL: Duration = Duration::from_millis(400);
const TERM_INTERVAL: Duration = Duration::from_millis(100);
/// Events sent per page of chat history.
const PAGE: usize = 150;
/// A pane missing this long is gone (a new session can take a moment to appear).
const GONE_AFTER: Duration = Duration::from_secs(6);
/// A transcript is read this much at a time, so memory holds a piece of a long one, not all of it.
const READ_CHUNK: u64 = 1 << 20;
/// Lines of terminal history sent when a terminal view opens.
const HISTORY_LINES: u32 = 2000;

pub type Out = mpsc::Sender<String>;

/// What a browser asks of an open chat view.
pub enum ChatReq {
    /// The page of events before this index.
    Older(usize),
    /// The whole conversation, as Markdown.
    Export,
}

/// Follows a transcript file from where it last read.
pub(crate) struct Follower {
    path: PathBuf,
    offset: u64,
    partial: Vec<u8>,
    parser: Box<dyn Transcript>,
}

impl Follower {
    pub(crate) fn new(path: PathBuf, parser: Box<dyn Transcript>) -> Self {
        Follower {
            path,
            offset: 0,
            partial: Vec::new(),
            parser,
        }
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(crate) fn events(&self) -> &[Ev] {
        self.parser.events()
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.parser.epoch()
    }

    pub(crate) fn poll(&mut self) {
        let Ok(mut file) = File::open(&self.path) else {
            return;
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            return;
        };
        if len < self.offset {
            // Replaced or truncated: nothing read so far still holds.
            self.offset = 0;
            self.partial.clear();
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        // To the end, a piece at a time: the whole history is there before the first page goes
        // out, and memory holds one piece, not the file.
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let Ok(n) = file.by_ref().take(READ_CHUNK).read_to_end(&mut buf) else {
                return;
            };
            if n == 0 {
                return;
            }
            self.offset += n as u64;
            self.partial.extend_from_slice(&buf);
            if let Some(last_newline) = self.partial.iter().rposition(|&b| b == b'\n') {
                for line in self.partial[..last_newline].split(|&b| b == b'\n') {
                    if !line.is_empty() {
                        self.parser.feed(&String::from_utf8_lossy(line));
                    }
                }
                self.partial.drain(..=last_newline);
            }
        }
    }
}

fn dialog_question_only(
    prev: &serde_json::Value,
    cur: &serde_json::Value,
) -> Option<(String, String)> {
    let prev_dialog = prev.get("dialog")?.as_object()?;
    let cur_dialog = cur.get("dialog")?.as_object()?;
    let prev_sig = prev_dialog.get("sig")?.as_str()?;
    let cur_sig = cur_dialog.get("sig")?.as_str()?;
    if prev_sig.is_empty() || prev_sig != cur_sig {
        return None;
    }
    let prev_question = prev_dialog.get("question")?.as_str()?;
    let cur_question = cur_dialog.get("question")?.as_str()?;
    if prev_question == cur_question {
        return None;
    }

    let mut stripped_prev = prev.clone();
    let mut stripped_cur = cur.clone();
    for meta in [&mut stripped_prev, &mut stripped_cur] {
        meta["dialog"]["question"] = json!("");
        if let Some(question) = meta.pointer_mut("/agent/dialog/question") {
            *question = json!("");
        }
    }
    (stripped_prev == stripped_cur).then(|| (cur_sig.to_string(), cur_question.to_string()))
}

fn selected_conversation<'a>(
    agent: Option<&'a crate::connector::Agent>,
    sub: Option<&str>,
) -> Option<&'a crate::connector::ConversationRef> {
    match sub {
        Some(id) => agent
            .and_then(|a| a.subagents.iter().find(|s| s.id == id))
            .map(|s| &s.conversation),
        None => agent.map(|a| &a.conversation),
    }
}

/// Chat mode for a pane, an agent outside tmux, or one of their agents' subagents.
pub async fn chat(
    app: Arc<App>,
    key: String,
    sub: Option<String>,
    out: Out,
    mut requests: mpsc::Receiver<ChatReq>,
) {
    let mut follower: Option<Follower> = None;
    let mut cached_conv: Option<(crate::connector::ConversationRef, Option<String>)> = None;
    let mut sent = 0usize; // events already sent
    let mut first = 0usize; // index of the oldest event the browser has
    let mut epoch = u64::MAX;
    let mut last_meta = String::new();
    let mut last_meta_value: Option<serde_json::Value> = None;
    let mut last_usage = String::new();
    let mut last_suggest = String::new();
    let mut last_screen = String::new();
    let mut remote_after: Option<String> = None;
    let mut remote_done = false;
    let mut remote_epoch = u64::MAX;
    let mut remote_sent = 0usize;
    let mut remote_first = 0usize;
    let mut remote_signature: Option<(State, u64)> = None;
    let mut remote_events: Vec<Ev> = Vec::new();
    let mut missing_since: Option<Instant> = None;
    let mut chat_rx = app.chat_notify.subscribe();
    let mut transcript_watch: Option<(PathBuf, crate::fswatch::FileWatch)> = None;
    let mut status_watch: Option<(PathBuf, crate::fswatch::FileWatch)> = None;
    let mut status_proc: Option<(String, u32, u64)> = None;
    let mut cached_status_path: Option<PathBuf> = None;
    // The board last sent. None until the first, so a page that reconnects learns of one closed.
    let mut last_board: Option<Option<crate::boards::Board>> = None;
    // The boards' count of changes when this one was last looked at.
    let mut last_boards: Option<u64> = None;
    let mut sent_canvases = Vec::new();

    loop {
        // A session is found by its connector key; an agent outside tmux is read only.
        let found = app.session(&key);
        if found.is_none() {
            let since = *missing_since.get_or_insert_with(Instant::now);
            if since.elapsed() > GONE_AFTER {
                let _ = out
                    .send(json!({"t": "gone", "pane": key}).to_string())
                    .await;
                return;
            }
            tokio::time::sleep(CHAT_INTERVAL).await;
            continue;
        }
        missing_since = None;

        let rec = found.as_ref();
        let outside =
            rec.is_some_and(|r| matches!(r.location, crate::connector::Location::Process));
        let agent = rec.and_then(|r| r.agent.as_ref());
        let tree_agent = agent.map(|a| {
            if outside {
                TreeAgent::of(a)
            } else {
                monitor::agent_for_pane(&app, &key, a)
            }
        });
        // A new turn or new connector progress can bring events after the last page.
        let signature = agent.map(|a| (a.state, a.progress));
        if signature != remote_signature {
            remote_signature = signature;
            remote_done = false;
            remote_after = None;
        }
        let conv = selected_conversation(agent, sub.as_deref());
        let conversation = match conv {
            Some(c) => match &cached_conv {
                Some((cached, id)) if cached == c => id.clone(),
                _ => {
                    let id = c.id();
                    cached_conv = Some((c.clone(), id.clone()));
                    id
                }
            },
            None => None,
        };
        let path = conv.and_then(|c| c.path().map(Path::to_path_buf));

        let sessions = app.sessions();
        let asides = match (&sub, agent.and_then(|a| a.transcript())) {
            (None, Some(t)) => monitor::asides_of(&sessions, t),
            _ => Vec::new(),
        };
        // For an aside: the pane whose conversation it was forked from, if that is still open.
        let aside = rec.and_then(|r| r.info.aside.as_ref()).map(|a| {
            let main = sessions.iter().find_map(|(k, r)| {
                let t = r.agent.as_ref()?.transcript()?;
                (Some(t) == a.of.path()).then(|| k.clone())
            });
            json!({"main": main, "at": a.at, "question": a.question})
        });
        drop(sessions);
        let meta_val = json!({
            "t": "chat.meta",
            "pane": key,
            "connector": rec.map(|r| r.connector.id()),
            "caps": rec.map(|r| r.caps()),
            "conversation": conversation,
            "sub": sub,
            "session": if outside {
                agent.map(monitor::outside_name).unwrap_or_default()
            } else {
                rec.map(|r| r.info.name.clone()).unwrap_or_default()
            },
            "owned": rec.is_some_and(|r| r.info.owned),
            // When the session was created (seconds since the epoch), for its uptime. An agent
            // outside tmux has no session mobimux can date.
            "created": if outside {
                None
            } else {
                rec.map(|r| r.info.created)
            },
            "cwd": if outside {
                agent
                    .and_then(|a| a.cwd.as_ref())
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                rec.and_then(|r| r.info.cwd.as_ref())
                    .or_else(|| agent.and_then(|a| a.cwd.as_ref()))
                    .map(|c| c.to_string_lossy().into_owned())
                    .unwrap_or_default()
            },
            // The key its session's own settings are kept under (a subagent's is its session's).
            // An agent outside tmux has none.
            "session_key": if outside {
                None
            } else {
                rec.map(|r| r.info.labels_key.clone())
            },
            // Run by another application, outside tmux: read only.
            "outside": outside,
            "agent": tree_agent,
            "state": agent.map_or(State::Idle, |a| a.state),
            "dialog": agent.and_then(|a| a.dialog.clone()),
            "source": if path.is_some()
                || agent.is_some_and(|a| {
                    matches!(
                        a.conversation,
                        crate::connector::ConversationRef::Connector { .. }
                    )
                })
            {
                "transcript"
            } else {
                "screen"
            },
            "asides": asides,
            "aside": aside,
            "queue": if sub.is_none() && rec.is_some_and(|r| r.caps().prompt) {
                app.queues().view(&key)
            } else {
                None
            },
            // The session's follow-up choices, including the project folder the chat's session
            // sheet shares with Follow-ups. An agent outside tmux has none.
            "followups": if rec.is_some_and(|r| r.caps().followups) {
                rec.map(|r| r.info.followups.clone())
            } else {
                None
            },
            // What the terminal shows below the agent's input box (not a subagent's).
            "footer": agent.filter(|_| sub.is_none()).map_or(&[][..], |a| &a.footer[..]),
            // What the agent shows in place of its input box (not in a subagent's chat).
            "panel": agent.filter(|_| sub.is_none()).and_then(|a| a.panel.as_ref()),
            // What it printed on its screen for commands and kept nowhere, in the conversation
            // shown (not in a subagent's).
            "printed": match (&sub, &path) {
                (None, Some(conversation)) if rec.is_some_and(|r| r.tmux().is_some()) => {
                    app.printed(&key, conversation)
                }
                _ => Vec::new(),
            },
            // Where the agent's token figures come from, for the context and tokens sheet.
            "usage_note": agent.and_then(|a| a.plugin.as_ref()).map(|p| p.usage_note()),
            // What the session page can type for the agent.
            "commands": {
                "clear": agent
                    .filter(|_| rec.is_some_and(|r| r.tmux().is_some()))
                    .and_then(|a| a.plugin.as_ref())
                    .and_then(|p| p.clear_command()),
                "reload": agent
                    .filter(|_| rec.is_some_and(|r| r.tmux().is_some()))
                    .and_then(|a| a.plugin.as_ref())
                    .and_then(|p| p.reload_command()),
            },
        });
        let meta = meta_val.to_string();
        let next_meta = (meta, meta_val);
        // First tick sends `chat.meta` before `chat.reset` so the page knows the session before
        // rendering history; later ticks defer metadata updates until after `chat.append` so a
        // reply arrives before the `idle` state flip.
        let deferred_meta = if last_meta.is_empty() {
            if out.send(next_meta.0.clone()).await.is_err() {
                return;
            }
            last_meta = next_meta.0.clone();
            last_meta_value = Some(next_meta.1.clone());
            None
        } else if next_meta.0 != last_meta {
            let question_only = last_meta_value
                .as_ref()
                .and_then(|prev| dialog_question_only(prev, &next_meta.1));
            Some(match question_only {
                Some((sig, question)) => json!({
                    "t": "chat.dialog",
                    "pane": key,
                    "sub": sub,
                    "sig": sig,
                    "question": question,
                })
                .to_string(),
                None => next_meta.0.clone(),
            })
        } else {
            None
        };

        let boards_now = *app.boards.changed.borrow();
        if sub.is_none() && last_boards != Some(boards_now) {
            last_boards = Some(boards_now);
            let board = app.boards.board(&key);
            if last_board.as_ref() != Some(&board) {
                let m = json!({"t": "chat.board", "pane": key, "sub": sub, "board": board.as_ref().map(|b| b.for_page(&mut sent_canvases))});
                if out.send(m.to_string()).await.is_err() {
                    return;
                }
                last_board = Some(board);
            }
        }

        let watch_transcript = path.clone();
        // Resolve the receipt path once per (harness, pid, start) so steady-state ticks never
        // re-read process environments on every poll.
        let cur_status_proc = sub
            .is_none()
            .then(|| {
                agent.and_then(|a| {
                    let (pid, start) = a.process()?;
                    Some((a.harness.clone(), pid, start))
                })
            })
            .flatten();
        if cur_status_proc != status_proc {
            cached_status_path = cur_status_proc.as_ref().and_then(|(_, pid, _)| {
                agent
                    .and_then(|a| a.plugin.as_ref())
                    .and_then(|plugin| plugin.status_file(*pid))
            });
            status_proc = cur_status_proc;
        }
        let watch_status = cached_status_path.clone();

        match path {
            Some(path) => {
                let mut f = match follower.take() {
                    Some(f) if f.path == path => f,
                    _ => {
                        epoch = u64::MAX;
                        last_screen.clear();
                        Follower {
                            path,
                            offset: 0,
                            partial: Vec::new(),
                            // A transcript path only comes from an agent's plugin.
                            parser: agent
                                .and_then(|a| a.plugin.as_ref())
                                .expect("transcript without an agent plugin")
                                .transcript(),
                        }
                    }
                };
                f = match tokio::task::spawn_blocking(move || {
                    f.poll();
                    f
                })
                .await
                {
                    Ok(f) => f,
                    Err(_) => return,
                };
                let events = f.parser.events();
                let msg = if f.parser.epoch() != epoch {
                    epoch = f.parser.epoch();
                    first = events.len().saturating_sub(PAGE);
                    sent = events.len();
                    // The prompt of the turn the page starts inside, so it can have its footer.
                    let lead =
                        events[..first]
                            .iter()
                            .enumerate()
                            .rev()
                            .find_map(|(i, ev)| match ev {
                                Ev::User { text, .. } => Some(json!({"index": i, "text": text})),
                                _ => None,
                            });
                    Some(
                        json!({"t": "chat.reset", "pane": key, "sub": sub, "start": first, "events": &events[first..], "lead": lead}),
                    )
                } else if events.len() > sent {
                    let appended = &events[sent..];
                    let m =
                        json!({"t": "chat.append", "pane": key, "sub": sub, "events": appended});
                    sent = events.len();
                    Some(m)
                } else {
                    None
                };
                let usage =
                    json!({"t": "chat.usage", "pane": key, "sub": sub, "usage": f.parser.usage()})
                        .to_string();
                // Next prompts, for a pane's agent that finished a turn with a reply.
                let settings = app.store.settings();
                let turn = match (agent, rec, &sub) {
                    // Suggestions run the agent's own program, so only a tmux agent can have
                    // them; an agent outside tmux is read only.
                    (Some(a), Some(r), None)
                        if r.tmux().is_some() && settings.suggest.on && a.state == State::Idle =>
                    {
                        suggest::last_turn(events).map(|(p, r)| (a, p, r))
                    }
                    _ => None,
                };
                let items = turn
                    .and_then(|(a, prompt, reply)| {
                        let plugin = a.plugin.clone()?;
                        let process = a.process()?;
                        let count = usize::from(settings.suggest.count)
                            .clamp(suggest::MIN_COUNT as usize, suggest::MAX_COUNT as usize);
                        let turn_key = suggest::turn_key(prompt, &reply, count);
                        Some(suggest::for_turn(&app, &key, &f.path, turn_key, || {
                            suggest::Job {
                                plugin,
                                process,
                                usage: f.parser.usage().clone(),
                                prompt: prompt.to_string(),
                                reply,
                                saved: settings.prompts.clone(),
                                count,
                            }
                        }))
                    })
                    .unwrap_or_default();
                let suggested =
                    json!({"t": "chat.suggest", "pane": key, "sub": sub, "items": items})
                        .to_string();
                follower = Some(f);
                if let Some(m) = msg
                    && out.send(m.to_string()).await.is_err()
                {
                    return;
                }
                if usage != last_usage {
                    if out.send(usage.clone()).await.is_err() {
                        return;
                    }
                    last_usage = usage;
                }
                if suggested != last_suggest {
                    if out.send(suggested.clone()).await.is_err() {
                        return;
                    }
                    last_suggest = suggested;
                }
            }
            None => {
                follower = None;
                epoch = u64::MAX;
                last_suggest.clear();
                // A connector-backed conversation (hosted or ephemeral aside) streams through its
                // connector's `read_conversation`.
                let managed =
                    rec.is_some_and(|r| matches!(r.location, crate::connector::Location::Managed));
                if let (Some(rec), Some(agent)) = (rec, agent)
                    && (managed || !remote_done)
                    && matches!(
                        agent.conversation,
                        crate::connector::ConversationRef::Connector { .. }
                    )
                {
                    let managed_cursor =
                        (managed && remote_epoch != u64::MAX).then(|| remote_sent.to_string());
                    let cursor = if managed {
                        managed_cursor.as_deref()
                    } else {
                        remote_after.as_deref()
                    };
                    match rec
                        .connector
                        .read_conversation(rec, sub.as_deref(), cursor)
                        .await
                    {
                        Ok(page) => {
                            if managed {
                                let msg = if page.epoch != remote_epoch {
                                    let full = if cursor.is_some() {
                                        rec.connector
                                            .read_conversation(rec, sub.as_deref(), None)
                                            .await
                                            .unwrap_or(page)
                                    } else {
                                        page
                                    };
                                    remote_epoch = full.epoch;
                                    remote_events = full.events;
                                    remote_first = remote_events.len().saturating_sub(PAGE);
                                    remote_sent = remote_events.len();
                                    let lead = remote_events[..remote_first]
                                        .iter()
                                        .enumerate()
                                        .rev()
                                        .find_map(|(i, ev)| match ev {
                                            Ev::User { text, .. } => {
                                                Some(json!({"index": i, "text": text}))
                                            }
                                            _ => None,
                                        });
                                    if let Some(u) = full.usage {
                                        let usage = json!({
                                            "t": "chat.usage",
                                            "pane": key,
                                            "sub": sub,
                                            "usage": u,
                                        })
                                        .to_string();
                                        if usage != last_usage {
                                            if out.send(usage.clone()).await.is_err() {
                                                return;
                                            }
                                            last_usage = usage;
                                        }
                                    }
                                    Some(json!({
                                        "t": "chat.reset",
                                        "pane": key,
                                        "sub": sub,
                                        "start": remote_first,
                                        "events": &remote_events[remote_first..],
                                        "lead": lead,
                                    }))
                                } else {
                                    if let Some(u) = page.usage {
                                        let usage = json!({
                                            "t": "chat.usage",
                                            "pane": key,
                                            "sub": sub,
                                            "usage": u,
                                        })
                                        .to_string();
                                        if usage != last_usage {
                                            if out.send(usage.clone()).await.is_err() {
                                                return;
                                            }
                                            last_usage = usage;
                                        }
                                    }
                                    if !page.events.is_empty() {
                                        let start = remote_events.len();
                                        remote_events.extend(page.events);
                                        remote_sent = remote_events.len();
                                        let appended = &remote_events[start..];
                                        Some(json!({
                                            "t": "chat.append",
                                            "pane": key,
                                            "sub": sub,
                                            "events": appended,
                                        }))
                                    } else {
                                        None
                                    }
                                };
                                if let Some(m) = msg
                                    && out.send(m.to_string()).await.is_err()
                                {
                                    return;
                                }
                            } else {
                                if cursor.is_none() {
                                    remote_events.clear();
                                }
                                remote_events.extend(page.events);
                                remote_after = page.next;
                                remote_done = remote_after.is_none();
                                remote_first = 0;
                                remote_sent = remote_events.len();
                                let m = json!({
                                    "t": "chat.reset",
                                    "pane": key,
                                    "sub": sub,
                                    "start": 0,
                                    "events": remote_events.clone(),
                                    "next": remote_after,
                                });
                                if out.send(m.to_string()).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            tracing::debug!(key, "reading a connector conversation: {e:#}");
                            remote_done = true;
                        }
                    }
                } else {
                    last_usage.clear();
                }
                // An agent outside tmux is listed only with its conversation: no screen to read.
                if let Some(rec) = rec
                    && let Some(tmux) = rec.tmux()
                    && let Ok(text) = tmux.server.screen_text(&tmux.pane.pane_id).await
                    && text != last_screen
                {
                    let m = json!({"t": "chat.screen", "pane": key, "sub": sub, "blocks": screen::blocks(&text)});
                    if out.send(m.to_string()).await.is_err() {
                        return;
                    }
                    last_screen = text;
                }
            }
        }

        if let Some(meta) = deferred_meta {
            if out.send(meta).await.is_err() {
                return;
            }
            last_meta = next_meta.0;
            last_meta_value = Some(next_meta.1);
        }

        // Keep OS file watches bound only to this view's active transcript and status receipt.
        match &watch_transcript {
            Some(p) => {
                let keep = transcript_watch
                    .as_ref()
                    .is_some_and(|(cur, w)| cur == p && !w.needs_rebind());
                if !keep {
                    transcript_watch = crate::fswatch::FileWatch::file(p).map(|w| (p.clone(), w));
                }
            }
            None => transcript_watch = None,
        }
        match &watch_status {
            Some(p) => {
                let keep = status_watch
                    .as_ref()
                    .is_some_and(|(cur, w)| cur == p && !w.needs_rebind());
                if !keep {
                    status_watch =
                        crate::fswatch::FileWatch::atomic_file(p).map(|w| (p.clone(), w));
                }
            }
            None => status_watch = None,
        }

        let wait_transcript = async {
            match &transcript_watch {
                Some((_, w)) => w.changed().await,
                None => std::future::pending().await,
            }
        };
        let wait_status = async {
            match &status_watch {
                Some((_, w)) => w.changed().await,
                None => std::future::pending().await,
            }
        };

        tokio::select! {
            _ = tokio::time::sleep(CHAT_INTERVAL) => {}
            _ = wait_transcript => {}
            _ = wait_status => {
                app.refresh.notify_one();
            }
            _ = wait_chat_key(&mut chat_rx, &key) => {}
            Some(req) = requests.recv() => {
                let (events, cur_first) = match &follower {
                    Some(f) => (f.parser.events(), &mut first),
                    None if !remote_events.is_empty() => (remote_events.as_slice(), &mut remote_first),
                    None => continue,
                };
                let m = match req {
                    ChatReq::Older(before) => {
                        let before = before.min(*cur_first).min(events.len());
                        let start = before.saturating_sub(PAGE);
                        *cur_first = start;
                        json!({"t": "chat.older", "pane": key, "sub": sub, "start": start, "events": &events[start..before]})
                    }
                    ChatReq::Export => {
                        let kind = agent.map_or("agent", |a| a.harness.as_str());
                        json!({"t": "chat.export", "pane": key, "sub": sub, "text": markdown(events, kind)})
                    }
                };
                if out.send(m.to_string()).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// A conversation as Markdown, for sharing: prompts and answers in full, tool calls as one line
/// each, thinking and tool output left out.
fn markdown(events: &[Ev], agent: &str) -> String {
    let mut out = String::new();
    for ev in events {
        match ev {
            Ev::User { text, .. } => out.push_str(&format!("**You:**\n\n{}\n\n", text.trim())),
            Ev::Answer { answers, .. } => {
                out.push_str(&format!("**You:**\n\n{}\n\n", Answered::markdown(answers)))
            }
            Ev::Assistant { text, .. } => {
                out.push_str(&format!("**{agent}:**\n\n{}\n\n", text.trim()))
            }
            Ev::Tool { name, summary, .. } => out.push_str(&format!("- `{name}` {summary}\n\n")),
            Ev::Status { text } => out.push_str(&format!("_{}_\n\n", text.trim())),
            Ev::Note { from, text } => out.push_str(&format!("_[{from}] {}_\n\n", text.trim())),
            Ev::Error { text, .. } => out.push_str(&format!("**Error:** {}\n\n", text.trim())),
            Ev::Thinking { .. } | Ev::Result { .. } => {}
        }
    }
    out
}

/// Waits for `chat_notify` to mention `key`, ignoring updates for other sessions.
async fn wait_chat_key(rx: &mut tokio::sync::broadcast::Receiver<String>, key: &str) {
    loop {
        match rx.recv().await {
            Ok(changed) if changed == key => return,
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => return,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// Terminal mode for a pane: its history once, then every change of its screen.
pub async fn terminal(app: Arc<App>, key: String, out: Out) {
    let rec = match app.pane(&key) {
        Some(rec) => rec,
        None => {
            // A newly created shell pane can open before the monitor's refresh finishes.
            let mut tree = app.tree.subscribe();
            let deadline = tokio::time::Instant::now() + GONE_AFTER;
            loop {
                if let Some(rec) = app.pane(&key) {
                    break rec;
                }
                match tokio::time::timeout_at(deadline, tree.changed()).await {
                    Ok(Ok(())) => continue,
                    _ => {
                        let _ = out
                            .send(json!({"t": "gone", "pane": key}).to_string())
                            .await;
                        return;
                    }
                }
            }
        }
    };
    let history = rec
        .tmux_pane()
        .server
        .history(&rec.tmux_pane().pane.pane_id, HISTORY_LINES)
        .await
        .unwrap_or_default();
    let light = rec.agent.as_ref().is_some_and(|a| {
        let plugin = a.plugin.as_ref().zip(a.identity.process());
        plugin.is_some_and(|(plugin, (pid, _))| plugin.light_screen(pid))
    });
    let meta = json!({
        "t": "term.meta",
        "pane": key,
        "session": rec.info.name,
        "agent": rec.agent.as_ref().map(TreeAgent::of),
        "light": light,
        "history": history,
    });
    // The window is fitted to the page's screen while the page shows it.
    let _viewing = app.viewing(&rec);
    if out.send(meta.to_string()).await.is_err() {
        return;
    }
    let mut last: Option<crate::tmux::Frame> = None;
    let mut failures = 0;
    let mut clears = app.terminal_clears.subscribe();
    loop {
        match rec
            .tmux_pane()
            .server
            .screen_frame(&rec.tmux_pane().pane.pane_id)
            .await
        {
            Ok(frame) => {
                failures = 0;
                if last.as_ref() != Some(&frame) {
                    let m = frame_message(last.as_ref(), &frame);
                    if out.send(m.to_string()).await.is_err() {
                        return;
                    }
                    last = Some(frame);
                }
            }
            Err(_) => {
                failures += 1;
                if failures > 20 {
                    let _ = out
                        .send(json!({"t": "gone", "pane": key}).to_string())
                        .await;
                    return;
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(TERM_INTERVAL) => {}
            cleared = clears.recv() => {
                match cleared {
                    Ok(k) if k == key => {
                        // The page clears xterm; the next frame is a whole one, so its screen
                        // comes back (with the shell's prompt redrawn, if it is at one).
                        last = None;
                        if out
                            .send(json!({"t": "term.clear", "pane": key}).to_string())
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    }
}

/// A whole screen when there is no earlier frame of the same size, otherwise only the rows that
/// changed.
fn frame_message(prev: Option<&crate::tmux::Frame>, f: &crate::tmux::Frame) -> serde_json::Value {
    let mut m = json!({
        "t": "term.frame",
        "cx": f.cursor_x,
        "cy": f.cursor_y,
        "w": f.width,
        "h": f.height,
        "cursor": f.cursor_visible,
        "mode": f.in_mode,
    });
    match prev {
        Some(p) if (p.width, p.height, p.rows.len()) == (f.width, f.height, f.rows.len()) => {
            let changed: Vec<(usize, &String)> = f
                .rows
                .iter()
                .enumerate()
                .filter(|(i, r)| p.rows[*i] != **r)
                .collect();
            m["changed"] = json!(changed);
        }
        _ => m["rows"] = json!(f.rows),
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::{
        Agent, Capabilities, ConversationRef, Location, Session, SessionInfo, Subagent,
    };
    use crate::tmux::Frame;

    fn frame(rows: &[&str]) -> Frame {
        Frame {
            rows: rows.iter().map(|r| r.to_string()).collect(),
            cursor_x: 0,
            cursor_y: 0,
            width: 10,
            height: rows.len() as u32,
            cursor_visible: true,
            in_mode: false,
        }
    }

    #[test]
    fn selected_conversation_finds_the_named_subagent() {
        let subagent_path = PathBuf::from("/tmp/subagent.jsonl");
        let mut agent = Agent::local(
            crate::agents::registry().pop().unwrap(),
            (1, 1),
            Default::default(),
            State::Idle,
        );
        agent.subagents.push(Subagent {
            id: "sub".into(),
            kind: "worker".into(),
            description: String::new(),
            done: false,
            tool_use_id: None,
            conversation: ConversationRef::File(subagent_path),
        });
        assert_eq!(
            selected_conversation(Some(&agent), Some("sub")),
            Some(&agent.subagents[0].conversation)
        );
        assert_eq!(selected_conversation(Some(&agent), Some("missing")), None);
    }

    async fn next_chat_message(rx: &mut mpsc::Receiver<String>, kind: &str) -> serde_json::Value {
        loop {
            let raw = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {kind}"))
                .unwrap_or_else(|| panic!("chat closed while waiting for {kind}"));
            let message: serde_json::Value = serde_json::from_str(&raw).unwrap();
            if message["t"] == kind {
                return message;
            }
        }
    }

    #[tokio::test]
    async fn chat_meta_tracks_the_selected_conversation() {
        let dir = std::env::temp_dir().join(format!("mobimux-views-conv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::new(
            crate::app::Net {
                allowed_hosts: vec![],
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(&dir).unwrap(),
            },
            crate::store::Store::open(&dir.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&dir)),
            crate::devices::Devices::open(&dir),
        );
        let first = dir.join("first.jsonl");
        let second = dir.join("second.jsonl");
        std::fs::write(&first, "").unwrap();
        std::fs::write(&second, "").unwrap();
        let first_conversation = ConversationRef::File(first.clone());
        let second_conversation = ConversationRef::File(second);
        let key = "proc:1-1".to_string();
        let agent = Agent::local(
            app.plugins[0].clone(),
            (1, 1),
            crate::agents::Located {
                transcript: Some(first),
                ..Default::default()
            },
            State::Idle,
        );
        let mut session = Session {
            key: key.clone(),
            connector: app.connector("tmux").unwrap(),
            info: SessionInfo {
                id: key.clone(),
                name: "outside".into(),
                created: 0,
                owned: false,
                archived: false,
                cwd: Some(dir.clone()),
                caps: Capabilities::read_only(),
                labels_key: key.clone(),
                followups: Default::default(),
                idle: Default::default(),
                followup: None,
                aside: None,
            },
            location: Location::Process,
            agent: Some(agent),
        };
        app.upsert_session(session.clone());

        let (out, mut rx) = mpsc::channel(32);
        let (_request_tx, requests) = mpsc::channel(1);
        let view = tokio::spawn(chat(app.clone(), key.clone(), None, out, requests));

        let initial = next_chat_message(&mut rx, "chat.meta").await;
        assert_eq!(initial["conversation"], json!(first_conversation.id()));
        next_chat_message(&mut rx, "chat.reset").await;

        session.agent.as_mut().unwrap().conversation = second_conversation.clone();
        app.upsert_session(session.clone());
        app.chat_notify.send(key.clone()).unwrap();
        next_chat_message(&mut rx, "chat.reset").await;
        let switched = next_chat_message(&mut rx, "chat.meta").await;
        assert_eq!(switched["conversation"], json!(second_conversation.id()));
        assert_ne!(initial["conversation"], switched["conversation"]);

        session.agent.as_mut().unwrap().conversation = ConversationRef::None;
        app.upsert_session(session.clone());
        app.chat_notify.send(key.clone()).unwrap();
        let cleared = next_chat_message(&mut rx, "chat.meta").await;
        assert!(cleared["conversation"].is_null());
        assert_eq!(cleared["source"], "screen");

        view.abort();
        let _ = view.await;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exports_prompts_and_answers_as_markdown() {
        let events = [
            Ev::User {
                text: "why?".into(),
                at: None,
            },
            Ev::Thinking { text: "hmm".into() },
            Ev::Tool {
                id: "1".into(),
                name: "Read".into(),
                summary: "src/main.rs".into(),
                input: None,
                diff: None,
            },
            Ev::Result {
                id: "1".into(),
                text: "fn main".into(),
                error: false,
            },
            Ev::Answer {
                answers: vec![Answered {
                    question: "Which?".into(),
                    answer: "That one".into(),
                    note: None,
                }],
                at: None,
            },
            Ev::Assistant {
                text: "Because.".into(),
                at: None,
            },
        ];
        assert_eq!(
            markdown(&events, "pi"),
            "**You:**\n\nwhy?\n\n- `Read` src/main.rs\n\n**You:**\n\n> Which?\n\nThat one\n\n**pi:**\n\nBecause.\n\n"
        );
    }

    #[test]
    fn sends_only_changed_rows_after_the_first_frame() {
        let a = frame(&["one", "two"]);
        let b = frame(&["one", "TWO"]);
        assert_eq!(frame_message(None, &a)["rows"], json!(["one", "two"]));
        let m = frame_message(Some(&a), &b);
        assert_eq!(m["changed"], json!([[1, "TWO"]]));
        assert!(m.get("rows").is_none());
    }

    fn dialog_meta() -> serde_json::Value {
        json!({
            "t": "chat.meta",
            "state": "asking",
            "queue": [],
            "footer": [],
            "dialog": {
                "sig": "dialog-1",
                "question": "Automatically blocking in 1:28",
                "options": ["Yes", "No"],
            },
            "agent": {
                "dialog": {
                    "sig": "dialog-1",
                    "question": "Automatically blocking in 1:28",
                    "options": ["Yes", "No"],
                }
            }
        })
    }

    #[test]
    fn dialog_ticks_can_send_only_the_new_question() {
        let prev = dialog_meta();
        let mut cur = prev.clone();
        cur["dialog"]["question"] = json!("Automatically blocking in 1:27");
        cur["agent"]["dialog"]["question"] = json!("Automatically blocking in 1:27");
        assert_eq!(
            dialog_question_only(&prev, &cur),
            Some((
                "dialog-1".to_string(),
                "Automatically blocking in 1:27".to_string()
            ))
        );

        let mut top_only = prev.clone();
        top_only["dialog"]["question"] = json!("Automatically blocking in 1:27");
        assert_eq!(
            dialog_question_only(&prev, &top_only),
            Some((
                "dialog-1".to_string(),
                "Automatically blocking in 1:27".to_string()
            ))
        );
    }

    #[test]
    fn any_other_meta_change_sends_the_full_meta() {
        let prev = dialog_meta();
        let mut cur = prev.clone();
        cur["dialog"]["question"] = json!("Automatically blocking in 1:27");
        cur["agent"]["dialog"]["question"] = json!("Automatically blocking in 1:27");

        let mut sig = cur.clone();
        sig["dialog"]["sig"] = json!("dialog-2");
        let mut state = cur.clone();
        state["state"] = json!("working");
        let mut queue = cur.clone();
        queue["queue"] = json!(["next"]);
        let mut footer = cur.clone();
        footer["footer"] = json!(["insert mode"]);
        let mut options = cur.clone();
        options["dialog"]["options"] = json!(["Yes", "Cancel"]);
        let mut empty_sig = cur.clone();
        empty_sig["dialog"]["sig"] = json!("");
        empty_sig["agent"]["dialog"]["sig"] = json!("");
        for changed in [sig, state, queue, footer, options, empty_sig] {
            assert_eq!(dialog_question_only(&prev, &changed), None);
        }

        let mut without_dialog = prev.clone();
        without_dialog["dialog"] = serde_json::Value::Null;
        assert_eq!(dialog_question_only(&without_dialog, &cur), None);
        assert_eq!(dialog_question_only(&prev, &without_dialog), None);
        assert_eq!(dialog_question_only(&prev, &prev), None);
    }
}
