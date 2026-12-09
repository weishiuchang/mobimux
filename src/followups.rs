//! Follow-ups: after a session stops, start its enabled reviewers; when they all finish, let the
//! optional AI remediation edit the folder, then run the git and shell actions and notify. Every
//! session starts from the same defaults and keeps its own choices in its tmux options, so nothing
//! runs until it is switched on there.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::actions::{self, Start};
use crate::agents::kit::one_line;
use crate::app::App;
use crate::git::{self, Baseline};
use crate::monitor::{PaneRec, State};
use crate::push::{Kind, Note};
use crate::store::{self, AiAction, FollowupActions, FollowupConfig, SessionFollowups};
use crate::tmux::{self, FollowupInfo, Server};

/// Longest prompt passed as an argv entry. A process with a very long command line can be killed
/// at exec on this host, so longer prompts are pasted into the agent's input instead.
const MAX_ARGV_PROMPT: usize = 1000;

/// The session's configured project folder, resolved from its tmux path (`~` from home, relative
/// paths from the session's folder). None when it is empty or cannot be resolved.
fn resolve_project_dir(rec: &PaneRec, typed: &str) -> Option<PathBuf> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    crate::files::resolve(Path::new(&rec.info.path), home.as_deref(), typed)
}

pub(crate) fn configured_project_dir(rec: &PaneRec) -> Option<PathBuf> {
    resolve_project_dir(rec, &rec.info.followups.project_dir)
}

/// Where this session's reviewers and actions run: its project folder, or its current folder.
pub(crate) fn project_dir(rec: &PaneRec) -> PathBuf {
    configured_project_dir(rec).unwrap_or_else(|| PathBuf::from(&rec.info.path))
}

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
    /// The session's project folder, where the reviewers and actions run.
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
    /// The remediation agent, present from just before its session is started until the run ends.
    #[serde(default)]
    pub ai: Option<RunReviewer>,
    /// The folder immediately before remediation, for including its edits in `git add`.
    #[serde(default)]
    pub ai_baseline: Option<Baseline>,
    pub state: RunState,
    pub actions: Vec<ActionResult>,
    /// Set before git and shell actions start, so a restart cannot run them twice.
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
    pub ai: Option<ReviewerView>,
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

impl RunReviewer {
    fn view(&self) -> ReviewerView {
        ReviewerView {
            id: self.id.clone(),
            name: self.name.clone(),
            agent: self.agent.clone(),
            state: self.state,
            pane: self.pane.clone(),
            reply: self.reply.clone(),
            error: self.error.clone(),
        }
    }
}

impl Run {
    fn view(&self) -> RunView {
        RunView {
            id: self.id.clone(),
            parent: self.parent.clone(),
            parent_name: self.parent_name.clone(),
            created: self.created,
            state: self.state,
            reviewers: self.reviewers.iter().map(RunReviewer::view).collect(),
            ai: self.ai.as_ref().map(RunReviewer::view),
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

    /// Keeps only runs that are still going (or whose completion has not been notified). Finished
    /// runs are dropped the next time a run starts; there is no history to browse.
    fn prune(&mut self) {
        self.saved
            .runs
            .retain(|r| r.state == RunState::Running || (r.actions_started && !r.notified));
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
    /// The project folder the baseline was taken in, so a change resets it.
    cwd: Option<PathBuf>,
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
    /// Runs whose AI start or final actions are in a background task, so a scan cannot start
    /// another one.
    finalizing: HashSet<String>,
    /// AI phases that were active when this process opened the saved runs. Their tmux sessions
    /// may have kept editing while mobimux was down, so fail rather than resume or repeat them.
    interrupted_ai: HashSet<String>,
}

impl Engine {
    pub fn open(path: &Path) -> Self {
        let runs = Runs::open(path);
        let interrupted_ai = runs
            .saved
            .runs
            .iter()
            .filter(|r| {
                r.state == RunState::Running && r.ai.as_ref().is_some_and(|ai| !ai.state.done())
            })
            .map(|r| r.id.clone())
            .collect();
        Engine {
            runs,
            tracks: HashMap::new(),
            finalizing: HashSet::new(),
            interrupted_ai,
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
            // Reviewer and remediation sessions are leaves: they never trigger their own follow-ups.
            if rec.info.followup.is_some() {
                continue;
            }
            live.insert(key.clone());
            let effective = rec.info.followups.effective(defaults);
            let active = !rec.info.followups.project_dir.trim().is_empty()
                && (!effective.reviewers.is_empty() || effective.actions.any());
            let needs_baseline = active
                && (rec.info.followups.files_changed
                    || effective.actions.add.as_ref().is_some_and(|a| !a.all));
            let project = project_dir(rec);
            let track = self.tracks.entry(key.clone()).or_insert_with(|| Track {
                state: agent.state,
                generation: 0,
                baseline: None,
                baseline_pending: false,
                cwd: None,
                worked: agent.state == State::Working,
                idle_since: None,
            });
            if track.cwd.as_ref() != Some(&project) {
                track.cwd = Some(project.clone());
                track.baseline = None;
                track.baseline_pending = false;
            }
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
                    cwd: project,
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
        let cwd = cwd.to_path_buf();
        let track = self.tracks.get_mut(pane)?;
        if track.cwd.as_ref() != Some(&cwd) {
            track.cwd = Some(cwd.clone());
            track.baseline = None;
            track.baseline_pending = false;
        }
        if track.state != State::Working || track.baseline.is_some() {
            return None;
        }
        track.baseline_pending = true;
        Some(Event::Baseline {
            pane: pane.to_string(),
            cwd,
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
    if check
        .actions
        .ai
        .as_ref()
        .is_some_and(|a| app.plugin(&a.agent).is_none())
    {
        bail!("The AI remediation action names an unknown agent");
    }
    for r in &check.reviewers {
        if r.agent.trim().is_empty() || app.plugin(&r.agent).is_none() {
            bail!("A reviewer names an unknown agent");
        }
        if r.prompt.chars().count() > 4000 {
            bail!("A reviewer's prompt can be at most 4000 characters");
        }
    }
    let any_enabled = !effective.reviewers.is_empty() || effective.actions.any();
    if config.project_dir.trim().is_empty() && any_enabled {
        let old = &rec.info.followups;
        if !old.project_dir.trim().is_empty() {
            bail!("Clear reviewers and actions before clearing the project folder");
        }
        let enabling_reviewer = config
            .reviewers
            .iter()
            .any(|(id, r)| r.enabled && !old.reviewers.get(id).is_some_and(|was| was.enabled));
        let enabling_action = [
            (config.actions.branch.enabled, old.actions.branch.enabled),
            (config.actions.ai.enabled, old.actions.ai.enabled),
            (config.actions.add.enabled, old.actions.add.enabled),
            (config.actions.commit.enabled, old.actions.commit.enabled),
            (config.actions.push.enabled, old.actions.push.enabled),
            (config.actions.shell.enabled, old.actions.shell.enabled),
        ]
        .into_iter()
        .any(|(now, was)| now && !was);
        if enabling_reviewer || enabling_action {
            bail!("Set a project folder before enabling reviewers or actions");
        }
    }
    if any_enabled
        && !config.project_dir.trim().is_empty()
        && !resolve_project_dir(&rec, &config.project_dir).is_some_and(|p| p.is_dir())
    {
        bail!(
            "Project folder does not exist: {}",
            config.project_dir.trim()
        );
    }
    let value = serde_json::to_string(&config)?;
    rec.server
        .set_session_option(&rec.info.session_id, tmux::FOLLOWUPS_OPTION, &value)
        .await?;
    let needs_baseline = any_enabled
        && !config.project_dir.trim().is_empty()
        && (config.files_changed || effective.actions.add.as_ref().is_some_and(|a| !a.all));
    let event = app
        .followups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note_session(pane, needs_baseline, &project_dir(&rec));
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
        bail!("A follow-up reviewer or remediation session cannot start follow-ups");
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
    if rec.info.followups.project_dir.trim().is_empty() {
        if manual {
            bail!("Set a project folder before running reviewers or actions");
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
    let cwd = project_dir(&rec);
    if !cwd.is_dir() {
        if manual {
            bail!("Project folder does not exist: {}", cwd.display());
        }
        return Ok(());
    }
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
        cwd: cwd.to_string_lossy().into_owned(),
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
        ai: None,
        ai_baseline: None,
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

fn reviewer_prompt(run: &Run, reviewer: &RunReviewer) -> String {
    let mut prompt = reviewer.prompt.trim().to_string();
    if !prompt.is_empty() {
        prompt.push_str("\n\n");
    }
    prompt.push_str(&format!(
        "You are the {} reviewer in a follow-up run for {}.\nFolder: {}\n",
        reviewer.name, run.parent_name, run.cwd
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
    prompt
}

async fn spawn_reviewer(
    app: &Arc<App>,
    run: &Run,
    reviewer: &RunReviewer,
    session_name: &str,
) -> Result<String> {
    spawn_followup_session(
        app,
        run,
        reviewer,
        session_name,
        &reviewer_prompt(run, reviewer),
    )
    .await
}

/// Waits until the monitor sees the new session's agent, so a long prompt can be pasted into its
/// input rather than passed as argv. The paste itself goes through tmux's stdin buffer.
async fn wait_for_agent(app: &Arc<App>, pane: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(rec) = app.pane(pane)
            && rec.agent.is_some()
        {
            // Let the TUI draw; confirm_submit presses Enter again if the prompt is still there.
            tokio::time::sleep(Duration::from_millis(300)).await;
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("the agent did not start");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Starts one marked reviewer or remediation session through the ordinary agent/model path. Long
/// prompts are pasted after the agent starts, so their text never rides in argv.
async fn spawn_followup_session(
    app: &Arc<App>,
    run: &Run,
    tracked: &RunReviewer,
    session_name: &str,
    prompt: &str,
) -> Result<String> {
    let server = Server {
        socket: tmux::socket_dir(app.uid).join(&run.server),
    };
    let info = FollowupInfo {
        run: run.id.clone(),
        reviewer: tracked.id.clone(),
        name: tracked.name.clone(),
        parent: run.parent_session_id.clone(),
        parent_pane: run.parent_pane.clone(),
        cwd: run.cwd.clone(),
    };
    let info = serde_json::to_string(&info)?;
    let (argv_prompt, paste) = if prompt.len() > MAX_ARGV_PROMPT {
        ("", Some(prompt))
    } else {
        (prompt, None)
    };
    let created = actions::create_on(
        app,
        &server,
        &Start {
            agent: &tracked.agent,
            dir: &run.cwd,
            name: session_name,
            labels: &[],
            prompt: argv_prompt,
            model: &tracked.model,
        },
        &[(tmux::FOLLOWUP_OPTION, &info)],
    )
    .await?;
    if let Some(text) = paste {
        let sent = async {
            wait_for_agent(app, &created.pane).await?;
            let client = format!("followup-{}-{}", run.id, tracked.id);
            actions::prompt(app, &created.pane, &client, 0, text).await?;
            Ok(())
        }
        .await;
        if let Err(e) = sent {
            let _ = server.run(&["kill-session", "-t", session_name]).await;
            return Err(e);
        }
    }
    Ok(created.pane)
}

#[derive(Debug, PartialEq, Eq)]
enum RunStep {
    StartAi(String),
    Finalize(String),
}

impl RunStep {
    fn id(&self) -> &str {
        match self {
            RunStep::StartAi(id) | RunStep::Finalize(id) => id,
        }
    }
}

/// A reviewer session currently associated with a parent session, with the transcript mobimux
/// has already resolved for its chat view.
#[derive(Clone, Debug)]
struct LiveReviewer {
    name: String,
    agent: String,
    session: String,
    pane: String,
    state: Option<State>,
    transcript: Option<PathBuf>,
}

/// The live reviewer sessions associated with the run's parent session. This is the tmux/pane
/// association, so it includes reviewers from every run and excludes remediation sessions.
fn live_reviewers(panes: &HashMap<String, PaneRec>, run: &Run) -> Vec<LiveReviewer> {
    let mut reviewers: Vec<_> = panes
        .iter()
        .filter_map(|(pane, rec)| {
            if rec.server.name() != run.server {
                return None;
            }
            let info = rec.info.followup.as_ref()?;
            if info.parent != run.parent_session_id || info.reviewer == "ai" {
                return None;
            }
            // Reviewers belong to the project they were started in, not just the session.
            let reviewer_cwd = if info.cwd.is_empty() {
                rec.info.path.as_str()
            } else {
                info.cwd.as_str()
            };
            if reviewer_cwd != run.cwd {
                return None;
            }
            let agent = rec.agent.as_ref();
            Some(LiveReviewer {
                name: info.name.clone(),
                agent: agent
                    .map(|a| a.plugin.id().to_string())
                    .unwrap_or_else(|| "unknown".into()),
                session: rec.info.session_name.clone(),
                pane: pane.clone(),
                state: agent.map(|a| a.state),
                transcript: agent.and_then(|a| a.located.transcript.clone()),
            })
        })
        .collect();
    reviewers.sort_by(|a, b| (&a.name, &a.session, &a.pane).cmp(&(&b.name, &b.session, &b.pane)));
    reviewers
}

fn state_label(state: Option<State>) -> &'static str {
    match state {
        Some(State::Working) => "working",
        Some(State::Asking) => "asking",
        Some(State::Idle) => "idle",
        None => "unknown",
    }
}

/// The AI phase when there is nothing to remediate: recorded as a finished no-op, with no session.
fn skipped_ai(config: &AiAction, now: u64, reason: &str) -> RunReviewer {
    RunReviewer {
        id: "ai".into(),
        name: config.name.clone(),
        agent: config.agent.clone(),
        model: config.model.clone(),
        prompt: config.prompt.clone(),
        session: String::new(),
        pane: None,
        state: ReviewerState::Idle,
        reply: Some(reason.into()),
        error: None,
        started: now,
        ended: Some(now),
        seen_working: true,
    }
}

/// Advances one reviewer or remediation agent from the monitor's latest scan. A reply is also
/// evidence that it worked, so even a turn that starts and finishes between two scans completes.
fn update_tracked_agent(
    tracked: &mut RunReviewer,
    panes: &HashMap<String, PaneRec>,
    now: u64,
    role: &str,
) -> bool {
    if tracked.state.done() {
        return false;
    }
    let Some(pane) = tracked.pane.as_ref() else {
        return false;
    };
    let mut changed = false;
    match panes.get(pane) {
        Some(rec) => match rec.agent.as_ref() {
            Some(agent) => {
                if agent.reply.is_some() {
                    if tracked.reply != agent.reply {
                        tracked.reply = agent.reply.clone();
                        changed = true;
                    }
                    if !tracked.seen_working {
                        tracked.seen_working = true;
                        changed = true;
                    }
                }
                match agent.state {
                    State::Working => {
                        if tracked.state != ReviewerState::Working {
                            tracked.state = ReviewerState::Working;
                            changed = true;
                        }
                        if !tracked.seen_working {
                            tracked.seen_working = true;
                            changed = true;
                        }
                    }
                    State::Asking => {
                        if tracked.state != ReviewerState::Asking {
                            tracked.state = ReviewerState::Asking;
                            changed = true;
                        }
                    }
                    State::Idle => {
                        if tracked.seen_working {
                            tracked.state = ReviewerState::Idle;
                            tracked.ended = Some(now);
                            changed = true;
                        } else if now.saturating_sub(tracked.started) > 60 {
                            tracked.state = ReviewerState::Failed;
                            tracked.error = Some(format!("the {role} never started working"));
                            tracked.ended = Some(now);
                            changed = true;
                        }
                    }
                }
            }
            None => {
                if now.saturating_sub(tracked.started) > 30 {
                    tracked.state = ReviewerState::Failed;
                    tracked.error = Some(format!("the {role}'s agent did not start"));
                    tracked.ended = Some(now);
                    changed = true;
                }
            }
        },
        None => {
            // A just-created session may not be in this scan yet.
            if now.saturating_sub(tracked.started) > 30 {
                tracked.state = ReviewerState::Ended;
                tracked.ended = Some(now);
                changed = true;
            }
        }
    }
    changed
}

/// Updates reviewer and AI states from the latest scan. AI starts only after every reviewer has
/// finished idle; only a terminal AI phase lets the run proceed to its git and shell actions.
fn update_states(
    engine: &mut Engine,
    panes: &HashMap<String, PaneRec>,
    now: u64,
) -> (Vec<RunStep>, bool) {
    let mut steps = Vec::new();
    let mut changed = false;
    for run in &mut engine.runs.saved.runs {
        if run.state == RunState::Done {
            if !run.notified {
                steps.push(RunStep::Finalize(run.id.clone()));
            }
            continue;
        }
        for reviewer in &mut run.reviewers {
            changed |= update_tracked_agent(reviewer, panes, now, "reviewer");
        }
        if !run.reviewers.iter().all(|r| r.state.done()) {
            continue;
        }
        if engine.interrupted_ai.remove(&run.id)
            && let Some(ai) = run.ai.as_mut()
            && !ai.state.done()
        {
            ai.state = ReviewerState::Failed;
            ai.error = Some(
                "mobimux restarted during AI remediation; the session was not rerun and later actions were skipped"
                    .into(),
            );
            ai.ended = Some(now);
            changed = true;
        }
        if let Some(config) = run.post_actions.ai.as_ref()
            && run.reviewers.iter().all(|r| r.state == ReviewerState::Idle)
            && !run.actions_started
        {
            // Remediation reads the live reviewer sessions associated with this session. With none
            // (or none whose transcript mobimux could resolve), record a clear no-op instead of
            // starting an agent with nothing to read.
            if run.ai.is_none() {
                let reviewers = live_reviewers(panes, run);
                let reason = if reviewers.is_empty() {
                    Some("Skipped: no reviewer sessions are associated with this session.")
                } else if reviewers.iter().all(|r| r.transcript.is_none()) {
                    Some("Skipped: reviewer transcripts are not available.")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    run.ai = Some(skipped_ai(config, now, reason));
                    changed = true;
                }
            }
            match run.ai.as_mut() {
                None => steps.push(RunStep::StartAi(run.id.clone())),
                Some(ai) => {
                    changed |= update_tracked_agent(ai, panes, now, "AI remediation action");
                    if ai.state.done() {
                        steps.push(RunStep::Finalize(run.id.clone()));
                    }
                }
            }
        } else if run.ai.as_ref().is_none_or(|ai| ai.state.done()) {
            steps.push(RunStep::Finalize(run.id.clone()));
        }
    }
    (steps, changed)
}

/// Updates all runs from a scan and saves. Starting an agent and running actions stay in
/// background tasks, so model discovery or a long shell action never stalls the monitor.
pub async fn update(app: &Arc<App>, panes: &HashMap<String, PaneRec>, now: u64) {
    let (steps, changed) = {
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        let (steps, changed) = update_states(&mut engine, panes, now);
        if changed && let Err(e) = engine.save() {
            tracing::warn!("saving follow-up runs: {e:#}");
        }
        let steps = steps
            .into_iter()
            .filter(|step| engine.finalizing.insert(step.id().to_string()))
            .collect::<Vec<_>>();
        (steps, changed)
    };
    for step in steps {
        let app = app.clone();
        tokio::spawn(async move {
            match &step {
                RunStep::StartAi(id) => start_ai(&app, id).await,
                RunStep::Finalize(id) => finalize(&app, id).await,
            }
            app.followups
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finalizing
                .remove(step.id());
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
    let all_ok = reviews_and_ai_succeeded(&run);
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

/// The prompt for an AI remediation action: the user's own, the run's context, the live reviewer
/// transcripts, and the instruction to edit without committing.
fn ai_prompt(run: &Run, ai: &AiAction, reviewers: &[LiveReviewer]) -> String {
    let mut prompt = ai.prompt.trim().to_string();
    if !prompt.is_empty() {
        prompt.push_str("\n\n");
    }
    prompt.push_str(&format!(
        "You are the {} action in a follow-up run for {}.\nRun: {}\nFolder: {}\nParent session: {}\n",
        ai.name, run.parent_name, run.id, run.cwd, run.parent_name
    ));
    if let Some(head) = &run.baseline.head {
        prompt.push_str(&format!("Baseline commit: {head}\n"));
    }
    if !run.changed_files.is_empty() {
        prompt.push_str("Files changed while the agent worked:\n");
        for path in run.changed_files.iter().take(50) {
            prompt.push_str(&format!("- {path}\n"));
        }
        if run.changed_files.len() > 50 {
            prompt.push_str(&format!("- … and {} more\n", run.changed_files.len() - 50));
        }
    }
    prompt.push_str("\nReviewer transcripts (live sessions associated with this session):\n");
    if reviewers.is_empty() {
        prompt.push_str("(none)\n");
    }
    for reviewer in reviewers {
        prompt.push_str(&format!(
            "\n## {} ({}, {})\nSession: {}\nPane: {}\n",
            reviewer.name,
            reviewer.agent,
            state_label(reviewer.state),
            reviewer.session,
            reviewer.pane
        ));
        match &reviewer.transcript {
            Some(path) => prompt.push_str(&format!("Transcript: {}\n", path.display())),
            None => prompt.push_str("Transcript: unavailable\n"),
        }
    }
    prompt.push_str(
        "\nRead each reviewer transcript for its full findings. If a transcript is unavailable or unreadable, say so and continue with the others. Address the findings by editing files in the working folder. Do not commit, push, or end the session. Report what you changed and any findings you did not address.",
    );
    prompt
}

/// Records the AI phase before starting its one session, so overlapping scans and restarts cannot
/// launch another. The monitor owns every later state transition; this task only creates it.
async fn start_ai(app: &Arc<App>, id: &str) {
    let (mut run, tracked, config) = {
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        let Some(run) = engine.runs.get_mut(id) else {
            return;
        };
        if run.ai.is_some()
            || run.actions_started
            || run.notified
            || !run.reviewers.iter().all(|r| r.state == ReviewerState::Idle)
        {
            return;
        }
        let Some(config) = run.post_actions.ai.clone() else {
            return;
        };
        let session_name = actions::session_name(
            &format!("{}-{}-{}", run.parent_name, config.name, run.id),
            "",
            Path::new(""),
        );
        let tracked = RunReviewer {
            id: "ai".into(),
            name: config.name.clone(),
            agent: config.agent.clone(),
            model: config.model.clone(),
            prompt: config.prompt.clone(),
            session: session_name,
            pane: None,
            state: ReviewerState::Starting,
            reply: None,
            error: None,
            started: unix(),
            ended: None,
            seen_working: false,
        };
        run.ai = Some(tracked.clone());
        let snapshot = run.clone();
        if let Err(e) = engine.save() {
            if let Some(ai) = engine.runs.get_mut(id).and_then(|run| run.ai.as_mut()) {
                ai.state = ReviewerState::Failed;
                ai.error = Some(format!(
                    "could not save the AI start before creating it: {e:#}"
                ));
                ai.ended = Some(unix());
            }
            tracing::warn!("saving follow-up AI start: {e:#}");
            drop(engine);
            app.refresh.notify_one();
            return;
        }
        (snapshot, tracked, config)
    };

    let before = match parent_guard(app, &run) {
        Ok(cwd) => {
            run.cwd = cwd.to_string_lossy().into_owned();
            if has_git_actions(&run.post_actions) {
                let current = git::snapshot(&cwd).await;
                if !current.repo || current.fingerprint != run.baseline.fingerprint {
                    fail_ai(
                        app,
                        id,
                        "the folder changed while the reviewers were running",
                    );
                    return;
                }
                Some(current)
            } else {
                None
            }
        }
        Err(error) => {
            fail_ai(app, id, &error);
            return;
        }
    };
    {
        let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(run) = engine.runs.get_mut(id) {
            run.ai_baseline = before;
        }
        if let Err(e) = engine.save() {
            tracing::warn!("saving follow-up AI baseline: {e:#}");
        }
    }
    let reviewers = {
        let panes = app.panes();
        live_reviewers(&panes, &run)
    };
    if reviewers.is_empty() || reviewers.iter().all(|r| r.transcript.is_none()) {
        let reason = if reviewers.is_empty() {
            "no reviewer sessions are associated with this session"
        } else {
            "reviewer transcripts are not available"
        };
        fail_ai(app, id, reason);
        return;
    }
    let result = spawn_followup_session(
        app,
        &run,
        &tracked,
        &tracked.session,
        &ai_prompt(&run, &config, &reviewers),
    )
    .await;
    let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ai) = engine.runs.get_mut(id).and_then(|run| run.ai.as_mut()) {
        match result {
            Ok(pane) => {
                ai.pane = Some(pane);
                ai.started = unix();
            }
            Err(e) => {
                ai.state = ReviewerState::Failed;
                ai.error = Some(format!("{e:#}"));
                ai.ended = Some(unix());
            }
        }
    }
    if let Err(e) = engine.save() {
        tracing::warn!("saving follow-up AI session: {e:#}");
    }
    app.refresh.notify_one();
}

fn fail_ai(app: &Arc<App>, id: &str, error: &str) {
    let mut engine = app.followups.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(ai) = engine
        .runs
        .get_mut(id)
        .and_then(|run| run.ai.as_mut())
        .filter(|ai| !ai.state.done())
    {
        ai.state = ReviewerState::Failed;
        ai.error = Some(error.to_string());
        ai.ended = Some(unix());
    }
    if let Err(e) = engine.save() {
        tracing::warn!("saving follow-up AI failure: {e:#}");
    }
    app.refresh.notify_one();
}

fn reviews_and_ai_succeeded(run: &Run) -> bool {
    run.reviewers.iter().all(|r| r.state == ReviewerState::Idle)
        && match (&run.post_actions.ai, &run.ai) {
            (None, _) => true,
            (Some(_), Some(ai)) => ai.state == ReviewerState::Idle,
            (Some(_), None) => false,
        }
}

fn ai_action_result(run: &Run) -> Option<ActionResult> {
    let config = run.post_actions.ai.as_ref()?;
    let Some(ai) = run.ai.as_ref() else {
        return Some(ActionResult {
            action: config.name.clone(),
            ok: false,
            detail: "AI remediation did not start".into(),
        });
    };
    let ok = ai.state == ReviewerState::Idle;
    let detail = if ok {
        let summary = one_line(ai.reply.as_deref().unwrap_or(""));
        if summary.is_empty() {
            "finished".into()
        } else {
            summary
        }
    } else if let Some(error) = &ai.error {
        error.clone()
    } else if ai.state == ReviewerState::Ended {
        "the session ended before remediation finished".into()
    } else {
        "remediation did not finish".into()
    };
    Some(ActionResult {
        action: ai.name.clone(),
        ok,
        detail,
    })
}

fn has_git_actions(actions: &FollowupActions) -> bool {
    actions.branch.is_some()
        || actions.add.is_some()
        || actions.commit.is_some()
        || actions.push.is_some()
}

/// Checks the guards shared by AI and the final actions. The separate repository check happens
/// before AI, while its changes are still unexpected rather than the work the run asked for.
fn parent_guard(app: &App, run: &Run) -> Result<PathBuf, String> {
    let parent = find_parent(app, run).ok_or_else(|| "the parent session is gone".to_string())?;
    if parent
        .agent
        .as_ref()
        .is_some_and(|a| a.state != State::Idle)
    {
        return Err("the parent session is working again".into());
    }
    let cwd = PathBuf::from(&run.cwd);
    if project_dir(&parent) != cwd {
        return Err("the session's project folder changed".into());
    }
    let busy = app.panes().values().any(|rec| {
        project_dir(rec) == cwd
            && rec
                .agent
                .as_ref()
                .is_some_and(|a| a.state == State::Working)
    });
    if busy {
        return Err("another agent in the folder is working".into());
    }
    Ok(cwd)
}

/// Runs the git and shell actions after remediation, stopping at the first failure.
async fn run_actions(app: &Arc<App>, run: &Run, all_ok: bool) -> Vec<ActionResult> {
    let mut results: Vec<ActionResult> = ai_action_result(run).into_iter().collect();
    if !all_ok {
        if run.reviewers.iter().any(|r| r.state != ReviewerState::Idle) {
            results.push(ActionResult {
                action: "reviewers".into(),
                ok: false,
                detail: "a reviewer did not finish".into(),
            });
        }
        return results;
    }
    let cwd = match parent_guard(app, run) {
        Ok(cwd) => cwd,
        Err(error) => {
            results.push(ActionResult {
                action: "guard".into(),
                ok: false,
                detail: error,
            });
            return results;
        }
    };
    let actions = &run.post_actions;
    if actions.ai.is_none() && has_git_actions(actions) {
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
    let mut files_to_add = run.changed_files.clone();
    if run.ai.is_some()
        && let Some(add) = &actions.add
        && !add.all
    {
        let Some(before) = run.ai_baseline.as_ref() else {
            results.push(ActionResult {
                action: "guard".into(),
                ok: false,
                detail:
                    "the folder state before AI remediation is unknown; its edits were not staged"
                        .into(),
            });
            return results;
        };
        let after = git::snapshot(&cwd).await;
        files_to_add.extend(before.changed_files(&after));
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
        files_to_add.sort();
        files_to_add.dedup();
        match git::add(&cwd, &files_to_add, add.all).await {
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
            project_dir: "/tmp".into(),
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
                    cwd: "/tmp".into(),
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
                model: None,
                provider: None,
                since: 0,
                active_since: 0,
                unread: false,
                progress: 0,
                looped: None,
                alert: None,
            }),
        }
    }

    fn tracked(id: &str, pane: Option<&str>, state: ReviewerState) -> RunReviewer {
        RunReviewer {
            id: id.into(),
            name: if id == "ai" {
                "AI remediation"
            } else {
                "Code reviewer"
            }
            .into(),
            agent: "pi".into(),
            model: String::new(),
            prompt: "review".into(),
            session: format!("api-{id}"),
            pane: pane.map(str::to_string),
            state,
            reply: None,
            error: None,
            started: 10,
            ended: None,
            seen_working: state == ReviewerState::Working,
        }
    }

    fn remediation_run() -> Run {
        Run {
            id: "f-test".into(),
            parent: "default/api".into(),
            parent_name: "api".into(),
            parent_agent: "claude".into(),
            parent_pane: "default:parent".into(),
            cwd: "/tmp".into(),
            server: "default".into(),
            parent_session_id: "$1".into(),
            created: 0,
            baseline: Baseline::default(),
            changed_files: Vec::new(),
            reviewers: Vec::new(),
            post_actions: FollowupActions {
                ai: Some(AiAction::default()),
                ..FollowupActions::default()
            },
            ai: None,
            ai_baseline: None,
            state: RunState::Running,
            actions: Vec::new(),
            actions_started: false,
            notified: false,
        }
    }

    fn agent_at(state: State, reply: Option<&str>, reviewer: bool) -> PaneRec {
        let mut rec = pane(state, None, session(false), reviewer);
        rec.agent.as_mut().unwrap().reply = reply.map(str::to_string);
        rec
    }

    fn live_reviewer(
        name: &str,
        session_name: &str,
        transcript: Option<&str>,
        state: State,
    ) -> PaneRec {
        let mut rec = pane(state, None, SessionFollowups::default(), true);
        rec.info.session_name = session_name.into();
        let info = rec.info.followup.as_mut().unwrap();
        info.name = name.into();
        info.reviewer = name.to_lowercase().replace(' ', "-");
        info.parent = "$1".into();
        rec.agent.as_mut().unwrap().located.transcript = transcript.map(PathBuf::from);
        rec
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
    fn ai_action_uses_its_defaults_and_reviewer_field_limits() {
        let mut config = SessionFollowups::default();
        config.actions.ai.enabled = true;
        let effective = config.effective(&defaults());
        let ai = effective.actions.ai.as_ref().unwrap();
        assert_eq!(ai.name, "AI remediation");
        assert_eq!(ai.agent, "pi");
        assert_eq!(ai.model, "");
        assert_eq!(
            ai.prompt,
            "Address the reviewers' findings and report what you change."
        );
        store::validate_action_options(&effective.actions).unwrap();

        let mut invalid = effective.actions.clone();
        invalid.ai.as_mut().unwrap().name = "x".repeat(41);
        assert!(store::validate_action_options(&invalid).is_err());
        let mut invalid = effective.actions.clone();
        invalid.ai.as_mut().unwrap().prompt = "x".repeat(4001);
        assert!(store::validate_action_options(&invalid).is_err());
    }

    #[test]
    fn finished_runs_are_dropped_when_the_next_starts() {
        let mut engine = Engine::open(Path::new("/unused/followups.json"));
        let mut done = remediation_run();
        done.state = RunState::Done;
        done.notified = true;
        engine.runs.saved.runs.push(done);
        engine.runs.prune();
        assert!(engine.runs.saved.runs.is_empty());
        engine.runs.saved.runs.push(remediation_run());
        engine.runs.prune();
        assert_eq!(engine.runs.saved.runs.len(), 1);
    }

    #[test]
    fn ai_without_live_reviewers_is_skipped_without_a_session() {
        let mut engine = Engine::open(Path::new("/unused/followups.json"));
        engine.runs.saved.runs.push(remediation_run());
        let (steps, changed) = update_states(&mut engine, &HashMap::new(), 11);
        assert!(changed);
        assert_eq!(steps, [RunStep::Finalize("f-test".into())]);
        let run = engine.runs.get("f-test").unwrap();
        let ai = run.ai.as_ref().unwrap();
        assert_eq!(ai.state, ReviewerState::Idle);
        assert!(ai.pane.is_none());
        assert_eq!(
            ai.reply.as_deref(),
            Some("Skipped: no reviewer sessions are associated with this session.")
        );
        assert!(ai_action_result(run).unwrap().ok);
    }

    #[test]
    fn live_reviewers_are_found_across_runs_for_the_same_session() {
        let run = remediation_run();
        let code = live_reviewer(
            "Code reviewer",
            "api-code",
            Some("/tmp/code.jsonl"),
            State::Idle,
        );
        let perf = live_reviewer(
            "Performance reviewer",
            "api-perf",
            Some("/tmp/perf.jsonl"),
            State::Working,
        );
        let mut other = live_reviewer(
            "Other reviewer",
            "api-other",
            Some("/tmp/other.jsonl"),
            State::Idle,
        );
        other.info.followup.as_mut().unwrap().parent = "$2".into();
        let mut ai = live_reviewer(
            "AI remediation",
            "api-ai",
            Some("/tmp/ai.jsonl"),
            State::Idle,
        );
        ai.info.followup.as_mut().unwrap().reviewer = "ai".into();
        let mut wrong_project = live_reviewer(
            "Wrong project",
            "api-wrong",
            Some("/tmp/wrong.jsonl"),
            State::Idle,
        );
        wrong_project.info.followup.as_mut().unwrap().cwd = "/tmp/other".into();
        let panes = HashMap::from([
            ("default:82".into(), code),
            ("default:83".into(), perf),
            ("default:84".into(), other),
            ("default:85".into(), ai),
            ("default:86".into(), wrong_project),
        ]);
        let reviewers = live_reviewers(&panes, &run);
        assert_eq!(reviewers.len(), 2);
        assert_eq!(reviewers[0].name, "Code reviewer");
        assert_eq!(
            reviewers[0].transcript,
            Some(PathBuf::from("/tmp/code.jsonl"))
        );
        assert_eq!(reviewers[1].name, "Performance reviewer");
        assert_eq!(reviewers[1].state, Some(State::Working));
    }

    #[tokio::test]
    async fn start_run_persists_the_project_folder_for_actions_and_guards() {
        let root = std::env::temp_dir().join(format!(
            "mobimux-followups-start-run-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let state = root.join("state");
        let project = root.join("project");
        let session_folder = root.join("session");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&session_folder).unwrap();
        let app = App::new(
            crate::app::Net {
                allowed_hosts: Vec::new(),
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: crate::secure::Identity::open(&state).unwrap(),
            },
            crate::store::Store::open(&state.join("state.json")),
            None,
            Arc::new(crate::auth::Auth::open(&state)),
            crate::devices::Devices::open(&state),
        );
        let mut followups = SessionFollowups {
            files_changed: false,
            project_dir: project.to_string_lossy().into_owned(),
            ..SessionFollowups::default()
        };
        followups.actions.shell.enabled = true;
        followups.actions.shell.options = Some(store::ShellAction {
            command: "pwd".into(),
            timeout_secs: 1,
        });
        let mut rec = pane(State::Idle, None, followups, false);
        rec.info.path = session_folder.to_string_lossy().into_owned();
        app.set_panes(
            HashMap::from([("default:1".to_string(), rec)]),
            HashMap::new(),
        );

        start_run(
            &app,
            Trigger {
                pane: "default:1".into(),
                baseline: None,
            },
            true,
        )
        .await
        .unwrap();

        let saved = Runs::open(&state.join("followups.json"));
        assert_eq!(saved.saved.runs.len(), 1);
        let run = &saved.saved.runs[0];
        assert_eq!(run.cwd, project.to_string_lossy().as_ref());
        assert_eq!(expand("{folder}", run, false), run.cwd);
        assert_eq!(parent_guard(&app, run), Ok(project.clone()));
        let results = run_actions(&app, run, true).await;
        assert_eq!(results.len(), 1);
        assert!(results[0].ok, "{}", results[0].detail);
        let actual_project = std::fs::canonicalize(&project).unwrap();
        assert_eq!(results[0].detail, actual_project.to_string_lossy().as_ref());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_dir_defaults_to_the_session_folder_and_honours_an_override() {
        let mut rec = pane(State::Idle, None, session(false), false);
        rec.info.path = "/tmp/session".into();
        rec.info.followups.project_dir = String::new();
        assert_eq!(project_dir(&rec), PathBuf::from("/tmp/session"));
        rec.info.followups.project_dir = "/tmp/project".into();
        assert_eq!(project_dir(&rec), PathBuf::from("/tmp/project"));
        rec.info.followups.project_dir = "~/project".into();
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        assert_eq!(project_dir(&rec), home.join("project"));
    }

    #[test]
    fn ai_starts_with_live_reviewer_transcripts() {
        let mut engine = Engine::open(Path::new("/unused/followups.json"));
        engine.runs.saved.runs.push(remediation_run());
        let reviewer = live_reviewer(
            "Code reviewer",
            "api-code",
            Some("/tmp/code.jsonl"),
            State::Idle,
        );
        let panes = HashMap::from([("default:82".into(), reviewer)]);
        let (steps, _) = update_states(&mut engine, &panes, 11);
        assert_eq!(steps, [RunStep::StartAi("f-test".into())]);
    }

    #[test]
    fn ai_prompt_lists_live_reviewer_transcripts() {
        let run = remediation_run();
        let reviewer = live_reviewer(
            "Code reviewer",
            "api-code",
            Some("/tmp/code.jsonl"),
            State::Idle,
        );
        let reviewers = live_reviewers(&HashMap::from([("default:82".into(), reviewer)]), &run);
        let prompt = ai_prompt(&run, run.post_actions.ai.as_ref().unwrap(), &reviewers);
        assert!(prompt.contains("Address the reviewers' findings"));
        assert!(prompt.contains("Parent session: api"));
        assert!(prompt.contains("Code reviewer (claude, idle)"));
        assert!(prompt.contains("Session: api-code"));
        assert!(prompt.contains("Pane: default:82"));
        assert!(prompt.contains("Transcript: /tmp/code.jsonl"));
        assert!(!prompt.contains("Parent session transcript"));
        assert!(!prompt.contains("tmux capture-pane"));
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
            ai: None,
            ai_baseline: None,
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
    fn ai_action_prompt_carries_run_context_and_live_transcripts() {
        let ai = AiAction {
            name: "Fix findings".into(),
            agent: "pi".into(),
            model: String::new(),
            prompt: "Fix what the reviewers found.".into(),
        };
        let mut run = Run {
            id: "f1-3".into(),
            parent: "default/api".into(),
            parent_name: "api".into(),
            parent_agent: "claude".into(),
            parent_pane: "default:1".into(),
            cwd: "/tmp".into(),
            server: "default".into(),
            parent_session_id: "$1".into(),
            created: 0,
            baseline: Baseline::default(),
            changed_files: vec!["src/lib.rs".into()],
            reviewers: Vec::new(),
            post_actions: FollowupActions::default(),
            ai: None,
            ai_baseline: None,
            state: RunState::Running,
            actions: Vec::new(),
            actions_started: false,
            notified: false,
        };
        run.baseline.head = Some("0123456789abcdef".into());
        let reviewers = vec![
            LiveReviewer {
                name: "Code reviewer".into(),
                agent: "pi".into(),
                session: "api-review".into(),
                pane: "default:82".into(),
                state: Some(State::Idle),
                transcript: Some(PathBuf::from("/tmp/reviewer.jsonl")),
            },
            LiveReviewer {
                name: "Performance reviewer".into(),
                agent: "pi".into(),
                session: "api-performance".into(),
                pane: "default:83".into(),
                state: Some(State::Working),
                transcript: None,
            },
        ];
        let prompt = ai_prompt(&run, &ai, &reviewers);
        assert!(prompt.contains("Fix what the reviewers found."));
        assert!(prompt.contains("Run: f1-3\nFolder: /tmp"));
        assert!(prompt.contains("Baseline commit: 0123456789abcdef"));
        assert!(prompt.contains("Files changed while the agent worked:\n- src/lib.rs"));
        assert!(prompt.contains("Code reviewer (pi, idle)"));
        assert!(prompt.contains("Session: api-review"));
        assert!(prompt.contains("Transcript: /tmp/reviewer.jsonl"));
        assert!(prompt.contains("Performance reviewer (pi, working)"));
        assert!(prompt.contains("Transcript: unavailable"));
        assert!(!prompt.contains("Parent session transcript"));
        assert!(!prompt.contains("tmux capture-pane"));
    }

    #[test]
    fn ai_waits_for_reviewers_starts_once_and_completes() {
        let mut engine = Engine::open(Path::new("/unused/followups.json"));
        let mut run = remediation_run();
        run.reviewers = vec![tracked(
            "r0",
            Some("default:reviewer"),
            ReviewerState::Starting,
        )];
        engine.runs.saved.runs.push(run);
        let mut working = agent_at(State::Working, None, true);
        working.info.followup.as_mut().unwrap().parent = "$1".into();
        working.agent.as_mut().unwrap().located.transcript =
            Some(PathBuf::from("/tmp/reviewer.jsonl"));
        let mut panes = HashMap::from([("default:reviewer".to_string(), working)]);
        let (steps, _) = update_states(&mut engine, &panes, 11);
        assert!(steps.is_empty());

        let mut idle = agent_at(State::Idle, Some("fix src/lib.rs"), true);
        idle.info.followup.as_mut().unwrap().parent = "$1".into();
        idle.agent.as_mut().unwrap().located.transcript =
            Some(PathBuf::from("/tmp/reviewer.jsonl"));
        panes.insert("default:reviewer".into(), idle);
        let (steps, _) = update_states(&mut engine, &panes, 12);
        assert_eq!(steps, [RunStep::StartAi("f-test".into())]);
        let run = engine.runs.get_mut("f-test").unwrap();
        assert_eq!(run.reviewers[0].state, ReviewerState::Idle);
        run.ai = Some(tracked("ai", Some("default:ai"), ReviewerState::Starting));
        panes.insert("default:ai".into(), agent_at(State::Working, None, true));
        assert!(update_states(&mut engine, &panes, 13).0.is_empty());
        assert!(update_states(&mut engine, &panes, 14).0.is_empty());

        panes.insert(
            "default:ai".into(),
            agent_at(State::Idle, Some("edited src/lib.rs"), true),
        );
        let (steps, _) = update_states(&mut engine, &panes, 15);
        assert_eq!(steps, [RunStep::Finalize("f-test".into())]);
        let run = engine.runs.get("f-test").unwrap();
        assert_eq!(run.state, RunState::Running);
        assert_eq!(run.ai.as_ref().unwrap().state, ReviewerState::Idle);
        let result = ai_action_result(run).unwrap();
        assert!(result.ok);
        assert_eq!(result.detail, "edited src/lib.rs");
    }

    #[test]
    fn ai_completes_when_work_and_idle_fall_between_scans() {
        let mut engine = Engine::open(Path::new("/unused/followups.json"));
        let mut run = remediation_run();
        run.ai = Some(tracked("ai", Some("default:ai"), ReviewerState::Starting));
        engine.runs.saved.runs.push(run);
        let panes = HashMap::from([(
            "default:ai".to_string(),
            agent_at(State::Idle, Some("done"), true),
        )]);
        let (steps, _) = update_states(&mut engine, &panes, 11);
        assert_eq!(steps, [RunStep::Finalize("f-test".into())]);
        assert_eq!(
            engine
                .runs
                .get("f-test")
                .unwrap()
                .ai
                .as_ref()
                .unwrap()
                .state,
            ReviewerState::Idle
        );
    }

    #[test]
    fn ai_failure_stops_before_the_git_actions() {
        let mut engine = Engine::open(Path::new("/unused/followups.json"));
        let mut run = remediation_run();
        run.ai = Some(tracked("ai", Some("default:ai"), ReviewerState::Working));
        engine.runs.saved.runs.push(run);
        let (steps, _) = update_states(&mut engine, &HashMap::new(), 41);
        assert_eq!(steps, [RunStep::Finalize("f-test".into())]);
        let run = engine.runs.get("f-test").unwrap();
        assert_eq!(run.ai.as_ref().unwrap().state, ReviewerState::Ended);
        assert!(!reviews_and_ai_succeeded(run));
        assert!(!run.actions_started);
        let result = ai_action_result(run).unwrap();
        assert!(!result.ok);
        assert!(result.detail.contains("ended before remediation finished"));
    }

    #[test]
    fn restart_fails_an_active_ai_phase_without_starting_another() {
        let dir = std::env::temp_dir().join(format!("mobimux-followups-ai-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("followups.json");
        let mut engine = Engine::open(&path);
        let mut run = remediation_run();
        run.ai = Some(tracked("ai", Some("default:ai"), ReviewerState::Working));
        engine.runs.saved.runs.push(run);
        engine.save().unwrap();
        let mut engine = Engine::open(&path);
        let panes = HashMap::from([(
            "default:ai".to_string(),
            agent_at(State::Working, None, true),
        )]);
        let (steps, _) = update_states(&mut engine, &panes, 11);
        assert_eq!(steps, [RunStep::Finalize("f-test".into())]);
        let ai = engine.runs.get("f-test").unwrap().ai.as_ref().unwrap();
        assert_eq!(ai.state, ReviewerState::Failed);
        assert!(ai.error.as_ref().unwrap().contains("was not rerun"));
        let _ = std::fs::remove_dir_all(dir);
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
