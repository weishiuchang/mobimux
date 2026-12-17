//! Opt-in continuation of ordinary idle tmux agents, with follow-ups taking precedence and a
//! bounded no-tools circuit breaker. Session choices live in tmux, so they end with the session.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::monitor::{PaneRec, State};

pub const OPTION: &str = "@mobimux-idle-reprompt";
const CLIENT: &str = "idle-reprompt";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Defaults {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_delay")]
    pub idle_secs: u64,
    #[serde(default = "default_prompt")]
    pub prompt: String,
    #[serde(default = "default_max")]
    pub max_consecutive: u32,
    #[serde(default = "default_true")]
    pub stop_without_tools: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Defaults {
            enabled: false,
            idle_secs: default_delay(),
            prompt: default_prompt(),
            max_consecutive: default_max(),
            stop_without_tools: true,
        }
    }
}

fn default_delay() -> u64 {
    60
}
fn default_prompt() -> String {
    "continue".into()
}
fn default_max() -> u32 {
    3
}
fn default_true() -> bool {
    true
}

/// Every field except the on/off choice may follow the global default. None means no override.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub idle_secs: Option<u64>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub max_consecutive: Option<u32>,
    #[serde(default)]
    pub stop_without_tools: Option<bool>,
}

pub struct Effective {
    pub enabled: bool,
    pub idle_secs: u64,
    pub prompt: String,
    pub max_consecutive: u32,
    pub stop_without_tools: bool,
}

impl SessionConfig {
    pub fn effective(&self, defaults: &Defaults) -> Effective {
        Effective {
            enabled: self.enabled.unwrap_or(defaults.enabled),
            idle_secs: self.idle_secs.unwrap_or(defaults.idle_secs),
            prompt: self
                .prompt
                .clone()
                .unwrap_or_else(|| defaults.prompt.clone()),
            max_consecutive: self.max_consecutive.unwrap_or(defaults.max_consecutive),
            stop_without_tools: self
                .stop_without_tools
                .unwrap_or(defaults.stop_without_tools),
        }
    }
}

pub fn validate(config: &Defaults) -> Result<()> {
    if !(1..=86400).contains(&config.idle_secs) {
        bail!("Idle delay must be between 1 second and 24 hours");
    }
    if config.prompt.trim().is_empty() || config.prompt.chars().count() > 4000 {
        bail!("The idle re-prompt needs 1 to 4000 characters");
    }
    if !(1..=100).contains(&config.max_consecutive) {
        bail!("Max consecutive re-prompts must be between 1 and 100");
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct IdleStart {
    tick: Instant,
    at_ms: u64,
}

struct Track {
    worked: bool,
    idle_since: Option<IdleStart>,
    awaiting_progress: Option<u64>,
    /// The user-turn fingerprint at the last automatic prompt's latest progress, not its text.
    auto_prompt: Option<crate::connector::UserPrompt>,
    consecutive: u32,
    stopped: Option<String>,
}

impl Track {
    fn new(agent: &crate::connector::Agent) -> Self {
        Track {
            worked: agent.state == State::Working,
            idle_since: None,
            awaiting_progress: None,
            auto_prompt: None,
            consecutive: 0,
            stopped: None,
        }
    }
}

#[derive(Default)]
pub struct Engine {
    tracks: HashMap<String, Track>,
}

#[derive(PartialEq, Serialize)]
pub struct View {
    pub enabled: bool,
    pub armed: bool,
    pub due_at: u64,
    pub count: u32,
    pub max: u32,
    pub stopped: Option<String>,
}

struct Fire {
    pane: String,
    prompt: String,
    seq: u64,
}

impl Engine {
    pub fn reset_user(&mut self, pane: &str, agent: Option<&crate::connector::Agent>) {
        if let Some(track) = self.tracks.get_mut(pane) {
            track.consecutive = 0;
            track.stopped = None;
            track.awaiting_progress = None;
            track.auto_prompt = agent.and_then(|a| a.user_prompt);
            track.worked = agent.is_some_and(|a| a.state == State::Working);
            track.idle_since = None;
        }
    }

    pub fn reset_config(&mut self, pane: &str, agent: Option<&crate::connector::Agent>) {
        self.reset_user(pane, agent);
        if let Some(track) = self.tracks.get_mut(pane) {
            track.worked = false;
        }
    }

    pub fn view(&self, pane: &str, rec: &PaneRec, defaults: &Defaults) -> View {
        let config = rec.info.idle.effective(defaults);
        let track = self.tracks.get(pane);
        let armed = config.enabled
            && track.is_some_and(|t| t.worked && t.idle_since.is_some() && t.stopped.is_none());
        View {
            enabled: config.enabled,
            armed,
            due_at: track.and_then(|t| t.idle_since).map_or(0, |start| {
                start.at_ms + config.idle_secs.saturating_mul(1000)
            }),
            count: track.map_or(0, |t| t.consecutive),
            max: config.max_consecutive,
            stopped: track.and_then(|t| t.stopped.clone()),
        }
    }

    fn observe(
        &mut self,
        panes: &HashMap<String, PaneRec>,
        defaults: &Defaults,
        app: &App,
        now: Instant,
    ) -> Vec<Fire> {
        let mut fires = Vec::new();
        let mut live = HashSet::new();
        for (key, rec) in panes {
            let Some(agent) = &rec.agent else { continue };
            if rec.info.aside.is_some() || rec.info.followup.is_some() {
                continue;
            }
            live.insert(key.clone());
            let track = self
                .tracks
                .entry(key.clone())
                .or_insert_with(|| Track::new(agent));
            if track.awaiting_progress.is_some() {
                // The first new prompt after firing is this automation's own; remember it once.
                track.auto_prompt = agent.user_prompt;
            } else if track.consecutive > 0 && track.auto_prompt != agent.user_prompt {
                // A later user prompt, including one typed directly in a terminal, resets the circuit.
                track.consecutive = 0;
                track.stopped = None;
                track.auto_prompt = agent.user_prompt;
            }
            let config = rec.info.idle.effective(defaults);
            match agent.state {
                State::Working => {
                    track.worked = true;
                    track.idle_since = None;
                }
                State::Asking => {
                    track.worked = false;
                    track.idle_since = None;
                    track.awaiting_progress = None;
                }
                State::Idle => {
                    if agent.failed.is_some() {
                        track.worked = false;
                        track.idle_since = None;
                        track.awaiting_progress = None;
                        continue;
                    }
                    if let Some(progress) = track.awaiting_progress {
                        if agent.progress == progress {
                            track.idle_since = None;
                            continue;
                        }
                        track.awaiting_progress = None;
                        if config.stop_without_tools && agent.turn_tools == 0 {
                            track.stopped =
                                Some("Stopped: the last re-prompt produced no tool calls".into());
                            track.worked = false;
                            continue;
                        }
                    }
                    if !track.worked || !config.enabled || track.stopped.is_some() {
                        track.idle_since = None;
                        continue;
                    }
                    if track.consecutive >= config.max_consecutive {
                        track.stopped = Some(format!(
                            "Stopped after {} consecutive re-prompts",
                            config.max_consecutive
                        ));
                        track.idle_since = None;
                        continue;
                    }
                    if crate::usage::waiting(app, key)
                        || app.queues().view(key).is_some()
                        || app
                            .followups
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .active_for_session(&rec.tmux_pane().server.name(), &rec.info.id)
                    {
                        track.idle_since = None;
                        continue;
                    }
                    let start = *track.idle_since.get_or_insert_with(|| IdleStart {
                        tick: now,
                        at_ms: wall_millis(SystemTime::now()),
                    });
                    let followups_configured = {
                        let effective = rec
                            .info
                            .followups
                            .effective(&app.store.settings().followup_defaults);
                        !effective.reviewers.is_empty() || effective.actions.any()
                    };
                    let delay = config
                        .idle_secs
                        .max(if followups_configured { 5 } else { 1 });
                    if now.duration_since(start.tick) < Duration::from_secs(delay) {
                        continue;
                    }
                    track.consecutive += 1;
                    track.awaiting_progress = Some(agent.progress);
                    track.auto_prompt = agent.user_prompt;
                    track.idle_since = None;
                    fires.push(Fire {
                        pane: key.clone(),
                        prompt: config.prompt,
                        seq: app
                            .idle_seq
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                    });
                }
            }
        }
        self.tracks.retain(|key, _| live.contains(key));
        fires
    }
}

/// Evaluates one scan and sends due re-prompts through the ordinary prompt path.
pub async fn run(app: &Arc<App>) {
    let defaults = app.store.settings().idle_defaults;
    let fires = app.idle.lock().unwrap_or_else(|e| e.into_inner()).observe(
        &app.panes(),
        &defaults,
        app,
        Instant::now(),
    );
    for fire in fires {
        if let Err(e) =
            crate::actions::prompt(app, &fire.pane, CLIENT, fire.seq, &fire.prompt).await
        {
            tracing::warn!(pane = fire.pane, "idle re-prompt failed: {e:#}");
            let mut engine = app.idle.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(track) = engine.tracks.get_mut(&fire.pane) {
                track.stopped = Some(format!("Could not send the idle re-prompt: {e}"));
                track.awaiting_progress = None;
            }
        }
    }
}

/// Saves this session's tmux-local choices. Changing them always disarms an idle session.
pub async fn save_session(app: &Arc<App>, pane: &str, config: SessionConfig) -> Result<()> {
    let rec = app.pane(pane).context("That session is gone")?;
    let defaults = app.store.settings().idle_defaults;
    validate(&Defaults {
        enabled: config.enabled.unwrap_or(defaults.enabled),
        idle_secs: config.effective(&defaults).idle_secs,
        prompt: config.effective(&defaults).prompt,
        max_consecutive: config.effective(&defaults).max_consecutive,
        stop_without_tools: config.effective(&defaults).stop_without_tools,
    })?;
    rec.tmux_pane()
        .server
        .set_session_option(&rec.info.id, OPTION, &serde_json::to_string(&config)?)
        .await?;
    app.idle
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reset_config(pane, rec.agent.as_ref());
    app.refresh.notify_one();
    Ok(())
}

pub fn note_user_prompt(app: &App, pane: &str) {
    let agent = app.pane(pane).and_then(|rec| rec.agent);
    app.idle
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reset_user(pane, agent.as_ref());
}

pub fn view(app: &App, pane: &str, rec: &PaneRec) -> View {
    let defaults = app.store.settings().idle_defaults;
    app.idle
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .view(pane, rec, &defaults)
}

fn wall_millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{self, Located};
    use crate::app::{App, Net};
    use crate::auth::Auth;
    use crate::devices::Devices;
    use crate::secure::Identity;
    use crate::store::Store;
    use crate::tmux::{PaneInfo, Server};
    use std::path::Path;

    fn test_app(dir: &Path) -> Arc<App> {
        App::new(
            Net {
                allowed_hosts: Vec::new(),
                allow_funnel: false,
                listen: Vec::new(),
                relay: None,
                identity: Identity::open(dir).unwrap(),
            },
            Store::open(&dir.join("state.json")),
            None,
            Arc::new(Auth::open(dir)),
            Devices::open(dir),
        )
    }

    fn rec() -> PaneRec {
        let connector: Arc<dyn crate::connector::Connector> =
            Arc::new(crate::connector::Tmux::new());
        let agent = crate::connector::Agent::local(
            agents::registry()[0].clone(),
            (10, 99),
            Located::default(),
            State::Working,
        );
        let mut rec = crate::connector::tmux::session(
            connector,
            "test:1".into(),
            Server {
                socket: "/nowhere".into(),
            },
            PaneInfo {
                session_name: "alpha".into(),
                session_id: "$1".into(),
                owned: true,
                window_index: 0,
                window_name: "w".into(),
                window_layout: String::new(),
                pane_index: 0,
                pane_id: "%1".into(),
                pane_pid: 1,
                command: "x".into(),
                path: "/".into(),
                dead: false,
                archived: false,
                created: 0,
                fitted: false,
                activity: 0,
                pane_tty: String::new(),
                followups: Default::default(),
                idle: SessionConfig {
                    enabled: Some(true),
                    idle_secs: Some(1),
                    ..Default::default()
                },
                followup: None,
            },
            Some(agent),
        );
        rec.info.idle = SessionConfig {
            enabled: Some(true),
            idle_secs: Some(1),
            ..Default::default()
        };
        rec
    }

    #[test]
    fn prompts_only_after_work_and_stops_a_reply_without_tools() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-idle-engine-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = test_app(&dir);
        let mut engine = Engine::default();
        let t0 = Instant::now();
        let rec = rec();
        engine.observe(
            &HashMap::from([("test:1".into(), rec.clone())]),
            &Defaults::default(),
            &app,
            t0,
        );
        let mut idle = rec;
        idle.agent.as_mut().unwrap().state = State::Idle;
        let panes = HashMap::from([("test:1".into(), idle.clone())]);
        assert!(
            engine
                .observe(
                    &panes,
                    &Defaults::default(),
                    &app,
                    t0 + Duration::from_millis(500)
                )
                .is_empty()
        );
        let fires = engine.observe(
            &panes,
            &Defaults::default(),
            &app,
            t0 + Duration::from_secs(2),
        );
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].prompt, "continue");
        assert!(
            engine
                .observe(
                    &panes,
                    &Defaults::default(),
                    &app,
                    t0 + Duration::from_secs(4)
                )
                .is_empty()
        );
        idle.agent.as_mut().unwrap().progress = 1;
        idle.agent.as_mut().unwrap().turn_tools = 0;
        let panes = HashMap::from([("test:1".into(), idle)]);
        assert!(
            engine
                .observe(
                    &panes,
                    &Defaults::default(),
                    &app,
                    t0 + Duration::from_secs(5)
                )
                .is_empty()
        );
        let track = &engine.tracks["test:1"];
        assert!(
            track
                .stopped
                .as_deref()
                .is_some_and(|s| s.contains("no tool calls"))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_agent_met_idle_is_never_armed() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-idle-startup-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = test_app(&dir);
        let mut engine = Engine::default();
        let mut rec = rec();
        rec.agent.as_mut().unwrap().state = State::Idle;
        let panes = HashMap::from([("test:1".into(), rec)]);
        let now = Instant::now();
        assert!(
            engine
                .observe(&panes, &Defaults::default(), &app, now)
                .is_empty()
        );
        assert!(
            engine
                .observe(
                    &panes,
                    &Defaults::default(),
                    &app,
                    now + Duration::from_secs(10)
                )
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_fire_has_a_fresh_ledger_sequence_after_a_user_reset() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-idle-sequence-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = test_app(&dir);
        let mut engine = Engine::default();
        let mut ledger = crate::actions::Ledger::default();
        let t0 = Instant::now();
        let working = rec();
        let mut seqs = Vec::new();
        for cycle in 0..2 {
            engine.observe(
                &HashMap::from([("test:1".into(), working.clone())]),
                &Defaults::default(),
                &app,
                t0 + Duration::from_secs(cycle * 10),
            );
            let mut idle = working.clone();
            idle.agent.as_mut().unwrap().state = State::Idle;
            let panes = HashMap::from([("test:1".into(), idle)]);
            engine.observe(
                &panes,
                &Defaults::default(),
                &app,
                t0 + Duration::from_secs(cycle * 10),
            );
            let fires = engine.observe(
                &panes,
                &Defaults::default(),
                &app,
                t0 + Duration::from_secs(cycle * 10 + 2),
            );
            assert_eq!(fires.len(), 1);
            assert_eq!(
                ledger.settle(CLIENT, fires[0].seq, crate::actions::Fate::Typed),
                None
            );
            seqs.push(fires[0].seq);
            engine.reset_user("test:1", working.agent.as_ref());
        }
        assert_ne!(seqs[0], seqs[1]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn idle_view_repeats_one_stable_deadline() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-idle-deadline-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let app = test_app(&dir);
        let mut engine = Engine::default();
        let t0 = Instant::now();
        let mut current = rec();
        engine.observe(
            &HashMap::from([("test:1".into(), current.clone())]),
            &Defaults::default(),
            &app,
            t0,
        );
        current.agent.as_mut().unwrap().state = State::Idle;
        let panes = HashMap::from([("test:1".into(), current.clone())]);
        engine.observe(&panes, &Defaults::default(), &app, t0);
        let first = engine.view("test:1", &current, &Defaults::default());
        engine.observe(
            &panes,
            &Defaults::default(),
            &app,
            t0 + Duration::from_millis(500),
        );
        let later = engine.view("test:1", &current, &Defaults::default());
        assert!(first.armed);
        assert!(first.due_at > 0);
        assert_eq!(first.due_at, later.due_at);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn defaults_are_safe_and_session_overrides_are_optional() {
        let defaults = Defaults::default();
        assert!(!defaults.enabled);
        assert_eq!(defaults.idle_secs, 60);
        assert_eq!(defaults.prompt, "continue");
        assert_eq!(defaults.max_consecutive, 3);
        assert!(defaults.stop_without_tools);
        let own = SessionConfig {
            enabled: Some(true),
            idle_secs: Some(5),
            ..Default::default()
        };
        let effective = own.effective(&defaults);
        assert!(effective.enabled);
        assert_eq!(effective.idle_secs, 5);
        assert_eq!(effective.max_consecutive, 3);
    }

    #[test]
    fn invalid_delays_prompts_and_limits_are_refused() {
        assert!(
            validate(&Defaults {
                idle_secs: 0,
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            validate(&Defaults {
                prompt: " ".into(),
                ..Default::default()
            })
            .is_err()
        );
        assert!(
            validate(&Defaults {
                max_consecutive: 0,
                ..Default::default()
            })
            .is_err()
        );
    }
}
