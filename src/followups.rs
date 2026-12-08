//! Follow-ups: after a session stops, start the reviewers that session enabled; when they all
//! finish, run its actions and notify. Every session starts from the same defaults and keeps its
//! own choices in its tmux options, so nothing runs until it is switched on there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::actions::{self, Start};
use crate::app::App;
use crate::git::{self, Baseline};
use crate::monitor::{PaneRec, State};
use crate::push::{Kind, Note};
use crate::store::{self, FollowupActions, FollowupConfig, SessionFollowups};
use crate::tmux::{self, FollowupInfo, Server};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewerState {
    Starting,
    Working,
    Asking,
    Idle,
    Ended,
    Failed,
}

impl ReviewerState {
    fn done(self) -> bool {
        matches!(
            self,
            ReviewerState::Idle | ReviewerState::Ended | ReviewerState::Failed
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReviewer {
    pub id: String,
    pub name: String,
    pub agent: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub prompt: String,
    pub session: String,
    pub pane: Option<String>,
    pub state: ReviewerState,
    pub reply: Option<String>,
    pub error: Option<String>,
    pub started: u64,
    pub ended: Option<u64>,
    pub seen_working: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionResult {
    pub action: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Running,
    Done,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    /// The parent session's key when the run started, for display.
    pub parent: String,
    pub parent_name: String,
    pub parent_agent: String,
    pub parent_pane: String,
    /// The folder the reviewers run in.
    #[serde(default)]
    pub cwd: String,
    /// tmux server name and session id, stable across a rename.
    pub server: String,
    pub parent_session_id: String,
    pub created: u64,
    /// The folder's git state when the reviewers started, for the post-action guard.
    pub baseline: Baseline,
    /// The files that changed while the agent worked, for staging and reviewer context.
    #[serde(default)]
    pub changed_files: Vec<String>,
    pub reviewers: Vec<RunReviewer>,
    /// The actions this run will perform, with only the enabled ones present.
    #[serde(default)]
    pub post_actions: FollowupActions,
    pub state: RunState,
    pub actions: Vec<ActionResult>,
    /// Set before post-actions start, so a restart cannot run them twice.
    pub actions_started: bool,
    pub notified: bool,
}

/// A run as the page sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunView {
    pub id: String,
    pub parent: String,
    pub parent_name: String,
    pub created: u64,
    pub state: RunState,
    pub reviewers: Vec<ReviewerView>,
    pub actions: Vec<ActionResult>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReviewerView {
    pub id: String,
    pub name: String,
    pub agent: String,
    pub state: ReviewerState,
    pub pane: Option<String>,
    pub reply: Option<String>,
    pub error: Option<String>,
}

impl Run {
    fn view(&self) -> RunView {
        RunView {
            id: self.id.clone(),
            parent: self.parent.clone(),
            parent_name: self.parent_name.clone(),
            created: self.created,
            state: self.state,
            reviewers: self
                .reviewers
                .iter()
                .map(|r| ReviewerView {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    agent: r.agent.clone(),
                    state: r.state,
                    pane: r.pane.clone(),
                    reply: r.reply.clone(),
                    error: r.error.clone(),
                })
                .collect(),
            actions: self
                .actions
                .iter()
                .map(|a| ActionResult {
                    action: a.action.clone(),
                    ok: a.ok,
                    detail: a.detail.chars().take(2000).collect(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedRuns {
    #[serde(default)]
    runs: Vec<Run>,
    #[serde(default)]
    next: u64,
}

/// The runs, saved beside the state file so a restart does not lose a run or send its actions
/// twice.
pub struct Runs {
    saved: SavedRuns,
    path: PathBuf,
}

impl Runs {
    fn open(path: &Path) -> Self {
        let saved = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Runs {
            saved,
            path: path.to_path_buf(),
        }
    }

    fn save(&self) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.saved)?;
        crate::store::write_private(&self.path, &bytes)
    }

    fn next_id(&mut self, unix: u64) -> String {
        self.saved.next += 1;
        format!("f{unix}-{}", self.saved.next)
    }

    /// Keeps every running run and the newest 100 finished ones.
    fn prune(&mut self) {
        if self.saved.runs.len() <= 100 {
            return;
        }
        let mut active = Vec::new();
        let mut done = Vec::new();
        for run in self.saved.runs.drain(..) {
            if run.state == RunState::Running || (run.actions_started && !run.notified) {
                active.push(run);
            } else {
                done.push(run);
            }
        }
        done.sort_by_key(|r| std::cmp::Reverse(r.created));
        done.truncate(100);
        self.saved.runs = active.into_iter().chain(done).collect();
    }

    fn active_for_parent(&self, server: &str, session_id: &str) -> bool {
        self.saved.runs.iter().any(|r| {
            (r.state == RunState::Running || (r.actions_started && !r.notified))
                && r.server == server
                && r.parent_session_id == session_id
        })
    }

    fn get(&self, id: &str) -> Option<&Run> {
        self.saved.runs.iter().find(|r| r.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Run> {
        self.saved.runs.iter_mut().find(|r| r.id == id)
    }

    /// The newest runs, for the page.
    fn view(&self) -> Vec<RunView> {
        let mut runs: Vec<&Run> = self.saved.runs.iter().collect();
        runs.sort_by_key(|r| std::cmp::Reverse(r.created));
        runs.into_iter().take(50).map(Run::view).collect()
    }
}

struct Track {
    state: State,
    generation: u64,
    baseline: Option<Baseline>,
    baseline_pending: bool,
    /// The agent worked since it last stopped, as notifications count it.
    worked: bool,
    idle_since: Option<Instant>,
}

/// What the monitor must do after a scan: capture a baseline, or consider starting a run.
pub enum Event {
    Baseline {
        pane: String,
        cwd: PathBuf,
        generation: u64,
    },
    Trigger {
        pane: String,
        baseline: Option<Baseline>,
    },
}

/// A run to start, as the monitor sees it.
pub struct Trigger {
    pub pane: String,
    pub baseline: Option<Baseline>,
}

pub struct Engine {
    runs: Runs,
    tracks: HashMap<String, Track>,
    /// Runs whose post-actions are being finalized in a background task, so a scan does not
    /// start them twice.
    finalizing: std::collections::HashSet<String>,
}

impl Engine {
    pub fn open(path: &Path) -> Self {
        Engine {
            runs: Runs::open(path),
            tracks: HashMap::new(),
            finalizing: std::collections::HashSet::new(),
        }
    }

    pub fn save(&self) -> Result<()> {
        self.runs.save()
    }

    pub fn view(&self) -> Vec<RunView> {
        self.runs.view()
    }

    /// The same stop as a "When an agent stops" notification (`notify::STOP_QUIET`): after the
    /// agent worked, once it has been idle for four seconds. A question resets the work, and an
    /// agent met already idle is not news. A session with reviewers or actions switched on starts
    /// a run then; a baseline is captured when its files-changed condition or staging needs one.
    pub fn observe(
        &mut self,
        panes: &HashMap<String, PaneRec>,
        defaults: &FollowupConfig,
        now: Instant,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        let mut live = std::collections::HashSet::new();
        for (key, rec) in panes {
            let Some(agent) = rec.agent.as_ref() else {
                continue;
            };
            // Reviewer sessions are leaves: they never trigger follow-ups of their own.
            if rec.info.followup.is_some() {
                continue;
            }
            live.insert(key.clone());
            let effective = rec.info.followups.effective(defaults);
            let active = !effective.reviewers.is_empty() || effective.actions.any();
            let needs_baseline = active
                && (rec.info.followups.files_changed
                    || effective.actions.add.as_ref().is_some_and(|a| !a.all));
            let track = self.tracks.entry(key.clone()).or_insert_with(|| Track {
                state: agent.state,
                generation: 0,
                baseline: None,
                baseline_pending: false,
                worked: agent.state == State::Working,
                idle_since: None,
            });
            match agent.state {
                State::Working => {
                    if track.state != State::Working {
                        track.generation += 1;
                        track.baseline = None;
                        track.baseline_pending = false;
                    }
                    track.worked = true;
                    track.idle_since = None;
                }
                State::Asking => {
                    track.worked = false;
                    track.idle_since = None;
                    track.baseline = None;
                    track.baseline_pending = false;
                }
                State::Idle => {
                    if track.worked {
                        let since = *track.idle_since.get_or_insert(now);
                        if now.duration_since(since) >= crate::notify::STOP_QUIET {
                            track.worked = false;
                            track.idle_since = None;
                            if active {
                                if rec.info.followups.files_changed {
                                    if let Some(base) = track.baseline.clone() {
                                        events.push(Event::Trigger {
                                            pane: key.clone(),
                                            baseline: Some(base),
                                        });
                                    }
                                } else {
                                    events.push(Event::Trigger {
                                        pane: key.clone(),
                                        baseline: track.baseline.clone(),
                                    });
                                }
                            }
                        }
                    } else {
                        track.idle_since = None;
                    }
                }
            }
            track.state = agent.state;
            if agent.state == State::Working
                && needs_baseline
                && track.baseline.is_none()
                && !track.baseline_pending
            {
                track.baseline_pending = true;
                events.push(Event::Baseline {
                    pane: key.clone(),
                    cwd: PathBuf::from(&rec.info.path),
                    generation: track.generation,
                });
            }
        }
        self.tracks.retain(|k, _| live.contains(k));
        events
    }

    pub fn set_baseline(&mut self, pane: &str, generation: u64, baseline: Baseline) {
        if let Some(track) = self.tracks.get_mut(pane)
            && track.generation == generation
        {
            track.baseline = Some(baseline);
            track.baseline_pending = false;
        }
    }

    /// A session switched on a files-changed condition or staging while working: start its
    /// baseline now.
    fn note_session(&mut self, pane: &str, needs_baseline: bool, cwd: &Path) -> Option<Event> {
        if !needs_baseline {
            return None;
        }
        let track = self.tracks.get_mut(pane)?;
        if track.state != State::Working || track.baseline.is_some() {
            return None;
        }
        track.baseline_pending = true;
        Some(Event::Baseline {
            pane: pane.to_string(),
            cwd: cwd.to_path_buf(),
            generation: track.generation,
        })
    }
}

fn unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Saves a session's follow-up choices in its tmux options.
pub async fn save_session(app: &Arc<App>, pane: &str, config: SessionFollowups) -> Result<()> {
    let rec = app.pane(pane).context("that session is gone")?;
    let defaults = app.store.settings().followup_defaults;
    let effective = config.effective(&defaults);
    let check = FollowupConfig {
        reviewers: effective.reviewers.clone(),
        actions: effective.actions.clone(),
    };
    store::validate_action_options(&check.actions)?;
    for r in &check.reviewers {
        if r.agent.trim().is_empty() || app.plugin(&r.agent).is_none() {
            bail!("A reviewer names an unknown agent");
        }
        if r.prompt.chars().count() > 4000 {
            bail!("A reviewer's prompt can be at most 4000 characters");
        }
    }
    let value = serde_json::to_string(&config)?;
    rec.server
        .set_session_option(&rec.info.session_id, tmux::FOLLOWUPS_OPTION, &value)
        .await?;
    let needs_baseline = (!effective.reviewers.is_empty() || effective.actions.any())
        && (config.files_changed || effective.actions.add.as_ref().is_some_and(|a| !a.all));
    let event = app
        .followups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note_session(pane, needs_baseline, Path::new(&rec.info.path));
    if let Some(event) = event {
        capture_baseline(app, event).await;
    }
    app.refresh.notify_one();
    Ok(())
}

/// Captures a baseline the monitor asked for and stores it if the agent has not moved on.
pub async fn capture_baseline(app: &Arc<App>, event: Event) {
    if let Event::Baseline {
        pane,
        cwd,
        generation,
    } = event
    {
        let baseline = git::snapshot(&cwd).await;
        app.followups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_baseline(&pane, generation, baseline);
    }
}

/// Starts a run from a monitor trigger.
pub async fn start_trigger(app: &Arc<App>, trigger: Trigger) -> Result<()> {
    start_run(app, trigger, false).await
}

/// Starts a session's follow-up now, from its Follow-ups sheet.
pub async fn run_now(app: &Arc<App>, pane: &str) -> Result<()> {
    let rec = app.pane(pane).context("that session is gone")?;
    if rec.agent.is_none() {
        bail!("That session has no agent");
    }
    if rec.info.followup.is_some() {
        bail!("A reviewer cannot start follow-ups");
    }
    let defaults = app.store.settings().followup_defaults;
    let effective = rec.info.followups.effective(&defaults);
    if effective.reviewers.is_empty() && !effective.actions.any() {
        bail!("Switch on a reviewer or an action first");
    }
    if app
        .followups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runs
        .active_for_parent(&rec.server.name(), &rec.info.session_id)
    {
        bail!("A follow-up is already running for this session");
    }
    start_run(
        app,
        Trigger {
            pane: pane.to_string(),
            baseline: None,
        },
        true,
    )
    .await
}

/// Starts a run from a trigger, unless its files-changed condition is not met or a run is already
/// active for the session.
async fn start_run(app: &Arc<App>, trigger: Trigger, manual: bool) -> Result<()> {
    let Some(rec) = app.pane(&trigger.pane) else {
        return Ok(());
    };
    let Some(agent) = rec.agent.as_ref() else {
        return Ok(());
    };
    let defaults = app.store.settings().followup_defaults;
    let effective = rec.info.followups.effective(&defaults);
    if effective.reviewers.is_empty() && !effective.actions.any() {
        if manual {
            bail!("Switch on a reviewer or an action first");
        }
        return Ok(());
    }
    if app
        .followups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runs
        .active_for_parent(&rec.server.name(), &rec.info.session_id)
    {
        return Ok(());
    }
    let cwd = PathBuf::from(&rec.info.path);
    let current = git::snapshot(&cwd).await;
    let changed_files = trigger
        .baseline
        .as_ref()
        .map(|base| base.changed_files(&current))
        .unwrap_or_else(|| current.files.clone());
    if !manual && rec.info.followups.files_changed {
        let Some(base) = trigger.baseline.as_ref() else {
            return Ok(());
        };
        if !base.repo || !current.repo || base.fingerprint == current.fingerprint {
            return Ok(());
        }
    }
    let now = unix();
    let (run_id, reviewer_names) = {
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        let run_id = engine.runs.next_id(now);
        let names = effective
            .reviewers
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let wanted = format!("{}-{}-{}-{}", rec.info.session_name, r.name, i, run_id);
                actions::session_name(&wanted, "", Path::new(""))
            })
            .collect::<Vec<_>>();
        (run_id, names)
    };
    let run = Run {
        id: run_id.clone(),
        parent: crate::store::session_key(&rec.server.name(), &rec.info.session_name),
        parent_name: rec.info.session_name.clone(),
        parent_agent: agent.plugin.id().to_string(),
        parent_pane: trigger.pane.clone(),
        cwd: rec.info.path.clone(),
        server: rec.server.name(),
        parent_session_id: rec.info.session_id.clone(),
        created: now,
        baseline: current,
        changed_files,
        reviewers: effective
            .reviewers
            .iter()
            .zip(&reviewer_names)
            .map(|(r, name)| RunReviewer {
                id: r.id.clone(),
                name: r.name.clone(),
                agent: r.agent.clone(),
                model: r.model.clone(),
                prompt: r.prompt.clone(),
                session: name.clone(),
                pane: None,
                state: ReviewerState::Starting,
                reply: None,
                error: None,
                started: now,
                ended: None,
                seen_working: false,
            })
            .collect(),
        post_actions: effective.actions,
        state: RunState::Running,
        actions: Vec::new(),
        actions_started: false,
        notified: false,
    };
    {
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        engine.runs.saved.runs.push(run.clone());
        engine.runs.prune();
        if let Err(e) = engine.save() {
            tracing::warn!("saving follow-up run: {e:#}");
        }
    }
    for (reviewer, name) in run.reviewers.iter().zip(&reviewer_names) {
        let result = spawn_reviewer(app, &run, reviewer, name).await;
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = engine
            .runs
            .get_mut(&run_id)
            .and_then(|r| r.reviewers.iter_mut().find(|x| x.id == reviewer.id))
        {
            match result {
                Ok(pane) => r.pane = Some(pane),
                Err(e) => {
                    r.state = ReviewerState::Failed;
                    r.error = Some(format!("{e:#}"));
                    r.ended = Some(now);
                }
            }
        }
        if let Err(e) = engine.save() {
            tracing::warn!("saving follow-up reviewer: {e:#}");
        }
    }
    app.refresh.notify_one();
    Ok(())
}

async fn spawn_reviewer(
    app: &Arc<App>,
    run: &Run,
    reviewer: &RunReviewer,
    session_name: &str,
) -> Result<String> {
    let server = Server {
        socket: tmux::socket_dir(app.uid).join(&run.server),
    };
    let cwd = run.cwd.clone();
    let mut prompt = reviewer.prompt.trim().to_string();
    if !prompt.is_empty() {
        prompt.push_str("\n\n");
    }
    prompt.push_str(&format!(
        "You are the {} reviewer in a follow-up run for {}.\nFolder: {}\n",
        reviewer.name, run.parent_name, cwd
    ));
    if let Some(head) = &run.baseline.head {
        prompt.push_str(&format!("Baseline commit: {head}\n"));
    }
    if !run.changed_files.is_empty() {
        prompt.push_str("Files changed while it worked:\n");
        for path in run.changed_files.iter().take(50) {
            prompt.push_str(&format!("- {path}\n"));
        }
        if run.changed_files.len() > 50 {
            prompt.push_str(&format!("- … and {} more\n", run.changed_files.len() - 50));
        }
    }
    prompt.push_str(
        "\nReview only: do not edit files, commit, push, or end the session. Report what you find with file and line references.",
    );
    let info = FollowupInfo {
        run: run.id.clone(),
        reviewer: reviewer.id.clone(),
        name: reviewer.name.clone(),
        parent: run.parent_session_id.clone(),
        parent_pane: run.parent_pane.clone(),
    };
    let info = serde_json::to_string(&info)?;
    let created = actions::create_on(
        app,
        &server,
        &Start {
            agent: &reviewer.agent,
            dir: &cwd,
            name: session_name,
            labels: &[],
            prompt: &prompt,
            model: &reviewer.model,
        },
        &[(tmux::FOLLOWUP_OPTION, &info)],
    )
    .await?;
    Ok(created.pane)
}

/// Updates reviewer states from the latest scan and returns the runs ready to finalize.
fn update_states(
    engine: &mut Engine,
    panes: &HashMap<String, PaneRec>,
    now: u64,
) -> (Vec<String>, bool) {
    let mut ready = Vec::new();
    let mut changed = false;
    for run in &mut engine.runs.saved.runs {
        if run.state == RunState::Done {
            if !run.notified {
                ready.push(run.id.clone());
            }
            continue;
        }
        for reviewer in &mut run.reviewers {
            if reviewer.state.done() {
                continue;
            }
            let Some(pane) = reviewer.pane.as_ref() else {
                continue;
            };
            match panes.get(pane) {
                Some(rec) => match rec.agent.as_ref() {
                    Some(agent) => {
                        if agent.reply.is_some() {
                            reviewer.reply = agent.reply.clone();
                        }
                        match agent.state {
                            State::Working => {
                                if reviewer.state != ReviewerState::Working {
                                    reviewer.state = ReviewerState::Working;
                                    changed = true;
                                }
                                reviewer.seen_working = true;
                            }
                            State::Asking => {
                                if reviewer.state != ReviewerState::Asking {
                                    reviewer.state = ReviewerState::Asking;
                                    changed = true;
                                }
                            }
                            State::Idle => {
                                if reviewer.seen_working {
                                    reviewer.state = ReviewerState::Idle;
                                    reviewer.ended = Some(now);
                                    changed = true;
                                } else if now.saturating_sub(reviewer.started) > 60 {
                                    reviewer.state = ReviewerState::Failed;
                                    reviewer.error =
                                        Some("the reviewer never started working".into());
                                    reviewer.ended = Some(now);
                                    changed = true;
                                }
                            }
                        }
                    }
                    None => {
                        if now.saturating_sub(reviewer.started) > 30 {
                            reviewer.state = ReviewerState::Failed;
                            reviewer.error = Some("the reviewer's agent did not start".into());
                            reviewer.ended = Some(now);
                            changed = true;
                        }
                    }
                },
                None => {
                    // A just-created session may not be in this scan yet.
                    if now.saturating_sub(reviewer.started) > 30 {
                        reviewer.state = ReviewerState::Ended;
                        reviewer.ended = Some(now);
                        changed = true;
                    }
                }
            }
        }
        if run.reviewers.iter().all(|r| r.state.done()) {
            run.state = RunState::Done;
            changed = true;
            ready.push(run.id.clone());
        }
    }
    (ready, changed)
}

/// Updates all runs from a scan and saves. Runs that are done are finalized in the background,
/// so a long shell action never stalls the monitor.
pub async fn update(app: &Arc<App>, panes: &HashMap<String, PaneRec>, now: u64) {
    let (ready, changed) = {
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        let (ready, changed) = update_states(&mut engine, panes, now);
        if changed && let Err(e) = engine.save() {
            tracing::warn!("saving follow-up runs: {e:#}");
        }
        let ready = ready
            .into_iter()
            .filter(|id| engine.finalizing.insert(id.clone()))
            .collect::<Vec<_>>();
        (ready, changed)
    };
    for id in ready {
        let app = app.clone();
        tokio::spawn(async move {
            finalize(&app, &id).await;
            app.followups
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finalizing
                .remove(&id);
            app.refresh.notify_one();
        });
    }
    if changed {
        app.refresh.notify_one();
    }
}

/// Runs the session's post-actions and sends the one completion notification.
async fn finalize(app: &Arc<App>, id: &str) {
    let Some(run) = app
        .followups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runs
        .get(id)
        .cloned()
    else {
        return;
    };
    if run.notified {
        return;
    }
    let all_ok = run.reviewers.iter().all(|r| r.state == ReviewerState::Idle);
    let mut results = Vec::new();
    if run.actions_started {
        results.push(ActionResult {
            action: "actions".into(),
            ok: false,
            detail: "mobimux restarted while the post-actions were running; check the folder"
                .into(),
        });
    } else {
        {
            let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(r) = engine.runs.get_mut(id) {
                r.actions_started = true;
            }
            if let Err(e) = engine.save() {
                tracing::warn!("saving follow-up actions: {e:#}");
            }
        }
        results = run_actions(app, &run, all_ok).await;
    }
    let body = notification_body(&run, all_ok, &results);
    {
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = engine.runs.get_mut(id) {
            r.actions = results;
            r.notified = true;
            r.state = RunState::Done;
        }
        if let Err(e) = engine.save() {
            tracing::warn!("saving follow-up result: {e:#}");
        }
    }
    if let Some(push) = &app.push {
        let note = Note {
            kind: Kind::Followup,
            pane: run.parent_pane.clone(),
            title: run.parent_name.clone(),
            body,
            agent: run.parent_agent.clone(),
            repeats_reply: false,
            dialog: None,
            url: Some(format!("#/followups/{}", run.id)),
        };
        push.notify(note, Some(&run.parent));
    }
    app.refresh.notify_one();
}

fn notification_body(run: &Run, all_ok: bool, results: &[ActionResult]) -> String {
    let mut body = if all_ok {
        if run.reviewers.is_empty() {
            format!("Follow-up for {}: actions finished", run.parent_name)
        } else {
            format!(
                "Follow-up for {}: {} reviewer{} finished",
                run.parent_name,
                run.reviewers.len(),
                if run.reviewers.len() == 1 { "" } else { "s" }
            )
        }
    } else {
        format!("Follow-up for {} finished with problems", run.parent_name)
    };
    for r in results {
        if r.ok {
            if !r.detail.is_empty() {
                body.push_str(&format!(" · {}", r.detail));
            }
        } else {
            body.push_str(&format!(" · {} failed: {}", r.action, r.detail));
        }
    }
    body
}

/// Runs the session's actions in order, stopping at the first failure. The guard checks the
/// parent is still idle, no other agent in the folder is working, and the repository is as the
/// reviewers saw it.
async fn run_actions(app: &Arc<App>, run: &Run, all_ok: bool) -> Vec<ActionResult> {
    let mut results = Vec::new();
    if !all_ok {
        results.push(ActionResult {
            action: "reviewers".into(),
            ok: false,
            detail: "a reviewer did not finish".into(),
        });
        return results;
    }
    let Some(parent) = find_parent(app, run) else {
        results.push(ActionResult {
            action: "guard".into(),
            ok: false,
            detail: "the parent session is gone".into(),
        });
        return results;
    };
    if parent
        .agent
        .as_ref()
        .is_some_and(|a| a.state != State::Idle)
    {
        results.push(ActionResult {
            action: "guard".into(),
            ok: false,
            detail: "the parent session is working again".into(),
        });
        return results;
    }
    let cwd = PathBuf::from(&parent.info.path);
    let busy = app.panes().values().any(|rec| {
        rec.info.path == parent.info.path
            && rec
                .agent
                .as_ref()
                .is_some_and(|a| a.state == State::Working)
    });
    if busy {
        results.push(ActionResult {
            action: "guard".into(),
            ok: false,
            detail: "another agent in the folder is working".into(),
        });
        return results;
    }
    let actions = &run.post_actions;
    let has_git = actions.branch.is_some()
        || actions.add.is_some()
        || actions.commit.is_some()
        || actions.push.is_some();
    if has_git {
        let current = git::snapshot(&cwd).await;
        if !current.repo || current.fingerprint != run.baseline.fingerprint {
            results.push(ActionResult {
                action: "guard".into(),
                ok: false,
                detail: "the folder changed while the reviewers were running".into(),
            });
            return results;
        }
    }
    let branch_name = actions.branch.as_ref().map(|b| expand(&b.name, run, true));
    if actions.branch.is_some() {
        let name = branch_name.clone().unwrap_or_default();
        match git::branch(&cwd, &name).await {
            Ok(detail) => results.push(ActionResult {
                action: "git branch".into(),
                ok: true,
                detail,
            }),
            Err(e) => {
                results.push(ActionResult {
                    action: "git branch".into(),
                    ok: false,
                    detail: format!("{e:#}"),
                });
                return results;
            }
        }
    }
    if let Some(add) = &actions.add {
        match git::add(&cwd, &run.changed_files, add.all).await {
            Ok(detail) => results.push(ActionResult {
                action: "git add".into(),
                ok: true,
                detail,
            }),
            Err(e) => {
                results.push(ActionResult {
                    action: "git add".into(),
                    ok: false,
                    detail: format!("{e:#}"),
                });
                return results;
            }
        }
    }
    if let Some(commit) = &actions.commit {
        let message = expand(&commit.message, run, false);
        match git::commit(&cwd, &message).await {
            Ok(detail) => results.push(ActionResult {
                action: "git commit".into(),
                ok: true,
                detail,
            }),
            Err(e) => {
                results.push(ActionResult {
                    action: "git commit".into(),
                    ok: false,
                    detail: format!("{e:#}"),
                });
                return results;
            }
        }
    }
    if let Some(push) = &actions.push {
        match git::push(&cwd, branch_name.as_deref(), push.force).await {
            Ok(detail) => results.push(ActionResult {
                action: "git push".into(),
                ok: true,
                detail,
            }),
            Err(e) => {
                results.push(ActionResult {
                    action: "git push".into(),
                    ok: false,
                    detail: format!("{e:#}"),
                });
                return results;
            }
        }
    }
    if let Some(shell) = &actions.shell {
        let command = expand(&shell.command, run, false);
        match git::shell(&cwd, &command, shell.timeout_secs).await {
            Ok(detail) => results.push(ActionResult {
                action: "shell".into(),
                ok: true,
                detail,
            }),
            Err(e) => results.push(ActionResult {
                action: "shell".into(),
                ok: false,
                detail: format!("{e:#}"),
            }),
        }
    }
    results
}

fn find_parent(app: &App, run: &Run) -> Option<PaneRec> {
    if let Some(rec) = app.pane(&run.parent_pane)
        && rec.info.session_id == run.parent_session_id
    {
        return Some(rec);
    }
    app.panes()
        .values()
        .find(|rec| rec.server.name() == run.server && rec.info.session_id == run.parent_session_id)
        .cloned()
}

fn expand(template: &str, run: &Run, branch: bool) -> String {
    let date = utc_date(run.created);
    let value = |v: &str| {
        if branch {
            v.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/') {
                        c
                    } else {
                        '-'
                    }
                })
                .collect()
        } else {
            v.to_string()
        }
    };
    template
        .replace("{session}", &value(&run.parent_name))
        .replace("{recipe}", &value("follow-up"))
        .replace("{run}", &value(&run.id))
        .replace("{date}", &date)
        .replace("{folder}", &value(&run.cwd))
}

/// `unix` as a UTC `YYYY-MM-DD` date, without a date crate.
fn utc_date(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Located, registry};
    use crate::monitor::AgentRec;
    use crate::store::{FollowupActions, Reviewer, ReviewerOverride, SessionActions};
    use crate::tmux::PaneInfo;

    fn defaults() -> FollowupConfig {
        FollowupConfig {
            reviewers: vec![Reviewer {
                id: "r0".into(),
                name: "Code reviewer".into(),
                agent: "claude".into(),
                model: String::new(),
                prompt: "review".into(),
            }],
            actions: FollowupActions::default(),
        }
    }

    fn session(files_changed: bool) -> SessionFollowups {
        let mut reviewers = std::collections::BTreeMap::new();
        reviewers.insert(
            "r0".to_string(),
            ReviewerOverride {
                enabled: true,
                ..ReviewerOverride::default()
            },
        );
        SessionFollowups {
            reviewers,
            actions: SessionActions::default(),
            files_changed,
        }
    }

    fn pane(
        state: State,
        failed: Option<&str>,
        followups: SessionFollowups,
        reviewer: bool,
    ) -> PaneRec {
        PaneRec {
            server: Server {
                socket: "/tmp/tmux-test/default".into(),
            },
            info: PaneInfo {
                session_name: "api".into(),
                session_id: "$1".into(),
                owned: true,
                window_index: 0,
                window_name: "w".into(),
                pane_index: 0,
                pane_id: "%1".into(),
                pane_pid: 1,
                command: "claude".into(),
                path: "/tmp".into(),
                dead: false,
                archived: false,
                created: 0,
                fitted: false,
                pane_tty: String::new(),
                aside: None,
                activity: 0,
                followups,
                followup: reviewer.then(|| FollowupInfo {
                    run: "f1-1".into(),
                    reviewer: "r0".into(),
                    name: "Code reviewer".into(),
                    parent: "$2".into(),
                    parent_pane: "default:2".into(),
                }),
            },
            agent: Some(AgentRec {
                plugin: registry()[0].clone(),
                process: (1, 1),
                located: Located::default(),
                state,
                dialog: None,
                preview: None,
                thinking: None,
                reply: None,
                failed: failed.map(str::to_string),
                footer: Vec::new(),
                panel: None,
                cwd: Some("/tmp".into()),
                context: None,
                since: 0,
                active_since: 0,
                unread: false,
                progress: 0,
                looped: None,
                alert: None,
            }),
        }
    }

    #[test]
    fn default_reviewers_cover_security_and_responsiveness() {
        let defaults = crate::store::default_followups();
        assert_eq!(defaults.reviewers.len(), 3);
        assert_eq!(defaults.reviewers[0].name, "Code reviewer");
        assert!(defaults.reviewers.iter().all(|r| r.agent == "pi"));
        assert!(defaults.reviewers[0].prompt.contains("security"));
        assert!(defaults.reviewers[0].prompt.contains("tokens"));
        assert!(defaults.reviewers[0].prompt.contains("passwords"));
        assert_eq!(defaults.reviewers[1].name, "Performance reviewer");
        assert!(defaults.reviewers[1].prompt.contains("responsiveness"));
        assert_eq!(defaults.reviewers[2].name, "Document reviewer");
    }

    #[test]
    fn a_finished_turn_triggers_once_with_its_baseline() {
        let dir = std::env::temp_dir().join(format!("mobimux-followups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut engine = Engine::open(&dir.join("followups.json"));
        let defaults = defaults();
        let now = Instant::now();
        let mut panes = HashMap::new();
        panes.insert(
            "default:1".to_string(),
            pane(State::Working, None, session(true), false),
        );
        let events = engine.observe(&panes, &defaults, now);
        assert!(matches!(events.as_slice(), [Event::Baseline { .. }]));
        engine.set_baseline(
            "default:1",
            0,
            Baseline {
                repo: true,
                fingerprint: 1,
                ..Baseline::default()
            },
        );
        assert!(engine.observe(&panes, &defaults, now).is_empty());
        panes.insert(
            "default:1".to_string(),
            pane(State::Idle, None, session(true), false),
        );
        // The stop is the same four quiet seconds as a stop notification.
        assert!(engine.observe(&panes, &defaults, now).is_empty());
        let events = engine.observe(&panes, &defaults, now + crate::notify::STOP_QUIET);
        assert!(matches!(
            events.as_slice(),
            [Event::Trigger {
                baseline: Some(_),
                ..
            }]
        ));
        assert!(
            engine
                .observe(&panes, &defaults, now + crate::notify::STOP_QUIET)
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_turn_triggers_after_the_stop_but_a_reviewer_does_not() {
        let dir = std::env::temp_dir().join(format!("mobimux-followups-f-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut engine = Engine::open(&dir.join("followups.json"));
        let defaults = defaults();
        let now = Instant::now();
        let mut panes = HashMap::new();
        panes.insert(
            "default:1".to_string(),
            pane(State::Working, Some("interrupted"), session(false), false),
        );
        assert!(engine.observe(&panes, &defaults, now).is_empty());
        panes.insert(
            "default:1".to_string(),
            pane(State::Idle, Some("interrupted"), session(false), false),
        );
        assert!(engine.observe(&panes, &defaults, now).is_empty());
        assert!(matches!(
            engine
                .observe(&panes, &defaults, now + crate::notify::STOP_QUIET)
                .as_slice(),
            [Event::Trigger { .. }]
        ));
        panes.insert(
            "default:2".to_string(),
            pane(State::Working, None, session(false), true),
        );
        assert!(engine.observe(&panes, &defaults, now).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_question_resets_the_stop_like_a_notification() {
        let dir = std::env::temp_dir().join(format!("mobimux-followups-q-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut engine = Engine::open(&dir.join("followups.json"));
        let defaults = defaults();
        let now = Instant::now();
        let mut panes = HashMap::new();
        panes.insert(
            "default:1".to_string(),
            pane(State::Working, None, session(false), false),
        );
        assert!(engine.observe(&panes, &defaults, now).is_empty());
        panes.insert(
            "default:1".to_string(),
            pane(State::Asking, None, session(false), false),
        );
        assert!(
            engine
                .observe(&panes, &defaults, now + crate::notify::STOP_QUIET)
                .is_empty()
        );
        panes.insert(
            "default:1".to_string(),
            pane(State::Idle, None, session(false), false),
        );
        assert!(
            engine
                .observe(
                    &panes,
                    &defaults,
                    now + crate::notify::STOP_QUIET + crate::notify::STOP_QUIET
                )
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_can_switch_on_only_actions() {
        let defaults = defaults();
        let mut config = SessionFollowups {
            files_changed: false,
            ..SessionFollowups::default()
        };
        config.actions.shell.enabled = true;
        config.actions.shell.options = Some(store::ShellAction {
            command: "true".into(),
            timeout_secs: 1,
        });
        let effective = config.effective(&defaults);
        assert!(effective.reviewers.is_empty());
        assert!(effective.actions.shell.is_some());
        assert!(effective.actions.any());
    }

    #[test]
    fn expands_placeholders_and_sanitizes_branch_names() {
        let run = Run {
            id: "f1-2".into(),
            parent: "default/api".into(),
            parent_name: "api refactor".into(),
            parent_agent: "claude".into(),
            parent_pane: "default:1".into(),
            cwd: "/tmp".into(),
            server: "default".into(),
            parent_session_id: "$1".into(),
            created: 0,
            baseline: Baseline::default(),
            changed_files: Vec::new(),
            reviewers: Vec::new(),
            post_actions: FollowupActions::default(),
            state: RunState::Running,
            actions: Vec::new(),
            actions_started: false,
            notified: false,
        };
        assert_eq!(
            expand("{session}-{date}", &run, true),
            "api-refactor-1970-01-01"
        );
        assert_eq!(
            expand("{recipe} for {session}", &run, false),
            "follow-up for api refactor"
        );
    }

    #[test]
    fn a_reviewer_is_done_only_in_a_terminal_state() {
        assert!(!ReviewerState::Working.done());
        assert!(!ReviewerState::Asking.done());
        assert!(ReviewerState::Idle.done());
        assert!(ReviewerState::Ended.done());
        assert!(ReviewerState::Failed.done());
    }
}
