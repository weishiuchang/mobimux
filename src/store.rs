//! What the user set up that tmux cannot hold: labels on sessions and their instructions, pins, and
//! settings. Kept in one JSON file under the user's state folder, written whole on every change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// The longest label name.
const LABEL_MAX: usize = 40;
/// The longest instructions a label gives the agents it starts.
const INSTRUCTIONS_MAX: usize = 2000;
/// The most start templates, the longest name, and the longest first prompt.
const TEMPLATES_MAX: usize = 20;
const TEMPLATE_NAME_MAX: usize = 40;
const TEMPLATE_PROMPT_MAX: usize = 4000;
/// The most of the user's own saved prompts (the defaults are always included too), and the
/// longest one.
const PROMPTS_MAX: usize = 12;
const PROMPT_MAX: usize = 500;
/// Saved prompts until the user changes them.
pub const DEFAULT_PROMPTS: &[&str] = &[
    "continue",
    "yes",
    "no",
    "run the tests",
    "commit this",
    "/compact",
    "/model",
    "/thinking",
    "/mcp",
    "/restart",
    "/reload",
    "/usage",
    "/session",
];
/// The most conversations whose seen reply is remembered.
const SEEN_MAX: usize = 200;
/// What mobimux does when an agent looks stuck or looping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoFix {
    /// Only show the warning.
    Off,
    /// Show the warning and ask before sending a corrective prompt.
    #[default]
    Prompt,
    /// Send one corrective prompt without asking.
    Auto,
}

/// The follow-up defaults every session starts from: reviewer prompts and action options.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FollowupConfig {
    #[serde(default)]
    pub reviewers: Vec<Reviewer>,
    #[serde(default)]
    pub actions: FollowupActions,
}

/// One reviewer a follow-up can start: its name, agent, model (empty for the agent's own), and
/// prompt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reviewer {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub agent: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub prompt: String,
}

/// What a follow-up does after all its reviewers finish. Each is absent until switched on for a
/// session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FollowupActions {
    #[serde(default)]
    pub branch: Option<BranchAction>,
    #[serde(default)]
    pub ai: Option<AiAction>,
    #[serde(default)]
    pub add: Option<AddAction>,
    #[serde(default)]
    pub commit: Option<CommitAction>,
    #[serde(default)]
    pub push: Option<PushAction>,
    #[serde(default)]
    pub shell: Option<ShellAction>,
}

impl FollowupActions {
    pub fn any(&self) -> bool {
        self.branch.is_some()
            || self.ai.is_some()
            || self.add.is_some()
            || self.commit.is_some()
            || self.push.is_some()
            || self.shell.is_some()
    }
}

/// An AI remediation action: an agent started with the reviewers' findings, with the same
/// name/agent/model/prompt fields as a reviewer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiAction {
    #[serde(default = "default_ai_name")]
    pub name: String,
    #[serde(default = "default_ai_agent")]
    pub agent: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_ai_prompt")]
    pub prompt: String,
}

impl Default for AiAction {
    fn default() -> Self {
        AiAction {
            name: default_ai_name(),
            agent: default_ai_agent(),
            model: String::new(),
            prompt: default_ai_prompt(),
        }
    }
}

fn default_ai_name() -> String {
    "AI remediation".into()
}

fn default_ai_agent() -> String {
    "pi".into()
}

fn default_ai_prompt() -> String {
    "Address the reviewers' findings and report what you change.".into()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BranchAction {
    #[serde(default = "default_branch_name")]
    pub name: String,
}

impl Default for BranchAction {
    fn default() -> Self {
        BranchAction {
            name: default_branch_name(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AddAction {
    /// `git add -A`, rather than only the files changed while the agent worked.
    #[serde(default)]
    pub all: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommitAction {
    #[serde(default = "default_commit_message")]
    pub message: String,
}

impl Default for CommitAction {
    fn default() -> Self {
        CommitAction {
            message: default_commit_message(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PushAction {
    /// Force with a lease, refusing when the remote moved.
    #[serde(default)]
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShellAction {
    pub command: String,
    #[serde(default = "default_shell_timeout")]
    pub timeout_secs: u64,
}

impl Default for ShellAction {
    fn default() -> Self {
        ShellAction {
            command: String::new(),
            timeout_secs: default_shell_timeout(),
        }
    }
}

/// A session's own follow-up choices: which reviewers and actions are on, and any settings that
/// override the defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionFollowups {
    #[serde(default)]
    pub reviewers: BTreeMap<String, ReviewerOverride>,
    #[serde(default)]
    pub actions: SessionActions,
    #[serde(default = "default_true")]
    pub files_changed: bool,
    /// Where reviewers and actions run. Empty means the session's current folder.
    #[serde(default)]
    pub project_dir: String,
}

impl Default for SessionFollowups {
    fn default() -> Self {
        SessionFollowups {
            reviewers: BTreeMap::new(),
            actions: SessionActions::default(),
            files_changed: true,
            project_dir: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewerOverride {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionActions {
    #[serde(default)]
    pub branch: ActionToggle<BranchAction>,
    #[serde(default)]
    pub ai: ActionToggle<AiAction>,
    #[serde(default)]
    pub add: ActionToggle<AddAction>,
    #[serde(default)]
    pub commit: ActionToggle<CommitAction>,
    #[serde(default)]
    pub push: ActionToggle<PushAction>,
    #[serde(default)]
    pub shell: ActionToggle<ShellAction>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionToggle<T> {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub options: Option<T>,
}

impl<T> Default for ActionToggle<T> {
    fn default() -> Self {
        ActionToggle {
            enabled: false,
            options: None,
        }
    }
}

/// The reviewers and actions a session's choices amount to, with the defaults filled in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectiveFollowups {
    pub reviewers: Vec<Reviewer>,
    pub actions: FollowupActions,
    pub files_changed: bool,
}

impl SessionFollowups {
    pub fn effective(&self, defaults: &FollowupConfig) -> EffectiveFollowups {
        let reviewers = defaults
            .reviewers
            .iter()
            .filter_map(|r| {
                let over = self.reviewers.get(&r.id)?;
                if !over.enabled {
                    return None;
                }
                let mut reviewer = r.clone();
                if let Some(agent) = &over.agent {
                    reviewer.agent = agent.clone();
                }
                if let Some(model) = &over.model {
                    reviewer.model = model.clone();
                }
                if let Some(prompt) = &over.prompt {
                    reviewer.prompt = prompt.clone();
                }
                Some(reviewer)
            })
            .collect();
        fn action<T: Clone + Default>(toggle: &ActionToggle<T>, default: &Option<T>) -> Option<T> {
            if !toggle.enabled {
                None
            } else {
                Some(
                    toggle
                        .options
                        .clone()
                        .or_else(|| default.clone())
                        .unwrap_or_default(),
                )
            }
        }
        EffectiveFollowups {
            reviewers,
            actions: FollowupActions {
                branch: action(&self.actions.branch, &defaults.actions.branch),
                ai: action(&self.actions.ai, &defaults.actions.ai),
                add: action(&self.actions.add, &defaults.actions.add),
                commit: action(&self.actions.commit, &defaults.actions.commit),
                push: action(&self.actions.push, &defaults.actions.push),
                shell: action(&self.actions.shell, &defaults.actions.shell),
            },
            files_changed: self.files_changed,
        }
    }
}

fn default_branch_name() -> String {
    "{session}-{date}".to_string()
}

fn default_commit_message() -> String {
    "mobimux: follow-up for {session}".to_string()
}

fn default_shell_timeout() -> u64 {
    600
}

fn default_true() -> bool {
    true
}

/// The reviewers and action options every session starts from.
pub fn default_followups() -> FollowupConfig {
    FollowupConfig {
        reviewers: vec![
            Reviewer {
                id: "r0".into(),
                name: "Code reviewer".into(),
                agent: "pi".into(),
                model: String::new(),
                prompt: "Review the changes for correctness, regressions, security, and missing tests. Check for tokens, passwords, or other secrets that might be committed or are already checked in. Report findings with file and line references.".into(),
            },
            Reviewer {
                id: "r1".into(),
                name: "Performance reviewer".into(),
                agent: "pi".into(),
                model: String::new(),
                prompt: "Review the changes for performance and responsiveness, including latency, unnecessary work, and scalability. Report findings with file and line references.".into(),
            },
            Reviewer {
                id: "r2".into(),
                name: "Document reviewer".into(),
                agent: "pi".into(),
                model: String::new(),
                prompt: "Review the changes for documentation, comments, and user-facing text that should be updated. Report findings with file and line references.".into(),
            },
        ],
        actions: FollowupActions::default(),
    }
}

/// Explicit default start profile used by Jarvis mode when starting a session by voice.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JarvisStartProfile {
    pub agent: String,
    #[serde(default)]
    pub model: String,
    pub dir: String,
    #[serde(default)]
    pub labels: Vec<String>,
}

/// Server-wide settings for always-listening Jarvis mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JarvisSettings {
    #[serde(default = "default_jarvis_wake_phrases")]
    pub wake_phrases: Vec<String>,
    #[serde(default = "default_jarvis_sleep_phrases")]
    pub sleep_phrases: Vec<String>,
    #[serde(default = "default_jarvis_checkin_secs")]
    pub checkin_secs: u16,
    #[serde(default = "default_jarvis_chatter_cap_secs")]
    pub chatter_cap_secs: u16,
    #[serde(default = "default_speaker_gate_enabled")]
    pub speaker_gate_enabled: bool,
    #[serde(default = "default_speaker_gate_threshold")]
    pub speaker_gate_threshold: u8,
    /// Whether what Jarvis hears and does is kept for a day.
    #[serde(default)]
    pub history: bool,
    #[serde(default)]
    pub start: Option<JarvisStartProfile>,
}

fn default_jarvis_wake_phrases() -> Vec<String> {
    vec!["computer".to_string()]
}

fn default_jarvis_sleep_phrases() -> Vec<String> {
    [
        "thank you",
        "thanks",
        "thanks computer",
        "thank you computer",
        "that's all",
        "that is all",
        "stand by",
        "standby",
        "never mind",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect()
}

fn default_jarvis_checkin_secs() -> u16 {
    45
}

fn default_jarvis_chatter_cap_secs() -> u16 {
    240
}

fn default_speaker_gate_enabled() -> bool {
    true
}

fn default_speaker_gate_threshold() -> u8 {
    60
}

impl Default for JarvisSettings {
    fn default() -> Self {
        JarvisSettings {
            wake_phrases: default_jarvis_wake_phrases(),
            sleep_phrases: default_jarvis_sleep_phrases(),
            checkin_secs: default_jarvis_checkin_secs(),
            chatter_cap_secs: default_jarvis_chatter_cap_secs(),
            speaker_gate_enabled: default_speaker_gate_enabled(),
            speaker_gate_threshold: default_speaker_gate_threshold(),
            history: false,
            start: None,
        }
    }
}

fn clean_jarvis_phrase(raw: &str, kind: &str) -> Result<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let len = collapsed.chars().count();
    if !(2..=40).contains(&len) {
        bail!("Each {kind} phrase must be 2 to 40 characters");
    }
    if !collapsed
        .chars()
        .all(|c| c.is_alphabetic() || matches!(c, ' ' | '\'' | '’' | '-'))
    {
        bail!("Each {kind} phrase may contain only letters, spaces, apostrophes, or hyphens");
    }
    Ok(collapsed)
}

/// Validates and normalizes `JarvisSettings`. `valid_agents` lists the registered agent ids.
pub fn validate_jarvis(cfg: &JarvisSettings, valid_agents: &[&str]) -> Result<JarvisSettings> {
    let mut wake_phrases = Vec::new();
    let mut seen_wake = BTreeSet::new();
    for raw in &cfg.wake_phrases {
        let p = clean_jarvis_phrase(raw, "wake")?;
        if seen_wake.insert(p.to_lowercase()) {
            wake_phrases.push(p);
        }
    }
    if wake_phrases.is_empty() || wake_phrases.len() > 8 {
        bail!("Jarvis needs 1 to 8 wake phrases");
    }

    let mut sleep_phrases = Vec::new();
    let mut seen_sleep = BTreeSet::new();
    for raw in &cfg.sleep_phrases {
        let p = clean_jarvis_phrase(raw, "sleep")?;
        if seen_sleep.insert(p.to_lowercase()) {
            sleep_phrases.push(p);
        }
    }
    if sleep_phrases.len() > 12 {
        bail!("Jarvis allows at most 12 sleep phrases");
    }

    if cfg.checkin_secs != 0 && !(15..=180).contains(&cfg.checkin_secs) {
        bail!("Check-in delay must be 0 (off) or between 15 and 180 seconds");
    }
    if !(60..=600).contains(&cfg.chatter_cap_secs) {
        bail!("Idle chatter cap must be between 60 and 600 seconds");
    }
    if !(30..=95).contains(&cfg.speaker_gate_threshold) {
        bail!("Speaker gate threshold must be between 30 and 95 percent");
    }

    let start = match &cfg.start {
        None => None,
        Some(p) => {
            let agent = p.agent.trim();
            let dir = p.dir.trim();
            let model = p.model.trim();
            if agent.is_empty() && dir.is_empty() {
                None
            } else {
                if agent.is_empty() || !valid_agents.contains(&agent) {
                    bail!("Choose a valid agent for the Jarvis default start profile");
                }
                if dir.is_empty()
                    || dir.chars().count() > 1024
                    || dir.chars().any(|c| c.is_control())
                {
                    bail!("Choose a valid folder for the Jarvis default start profile");
                }
                if model.chars().count() > 200 || model.chars().any(|c| c.is_control()) {
                    bail!("Invalid model name in Jarvis start profile");
                }
                let mut labels = p
                    .labels
                    .iter()
                    .map(|l| clean_label(l))
                    .collect::<Result<Vec<_>>>()?;
                labels.sort_by_key(|l| l.to_lowercase());
                labels.dedup();
                Some(JarvisStartProfile {
                    agent: agent.to_string(),
                    model: model.to_string(),
                    dir: dir.to_string(),
                    labels,
                })
            }
        }
    };

    Ok(JarvisSettings {
        wake_phrases,
        sleep_phrases,
        checkin_secs: cfg.checkin_secs,
        chatter_cap_secs: cfg.chatter_cap_secs,
        speaker_gate_enabled: cfg.speaker_gate_enabled,
        speaker_gate_threshold: cfg.speaker_gate_threshold,
        history: cfg.history,
        start,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// The user's own saved prompts; the defaults are merged in on read.
    #[serde(default)]
    pub prompts: Vec<String>,
    /// Default prompts the user switched off, by name. Empty means all are on.
    #[serde(default)]
    pub prompts_off: Vec<String>,
    /// Next prompts suggested after each turn.
    #[serde(default)]
    pub suggest: Suggest,
    /// What to do when an agent looks stuck or looping.
    #[serde(default)]
    pub auto_fix: AutoFix,
    /// What the user starts often, each started with one tap.
    #[serde(default)]
    pub templates: Vec<Template>,
    /// Follow-up defaults: reviewer prompts and action options for every session.
    #[serde(default = "default_followups")]
    pub followup_defaults: FollowupConfig,
    /// Defaults for opt-in idle re-prompting.
    #[serde(default)]
    pub idle_defaults: crate::idle::Defaults,
    /// Preferred global speaker voice for the local Jarvis voice daemon (shared with Read aloud).
    #[serde(default = "default_voice")]
    pub voice: String,
    /// Server-wide settings for always-listening Jarvis mode.
    #[serde(default)]
    pub jarvis: JarvisSettings,
}

fn default_voice() -> String {
    "eponine".to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            prompts: default_prompts(),
            prompts_off: Vec::new(),
            suggest: Suggest::default(),
            auto_fix: AutoFix::Prompt,
            templates: Vec::new(),
            followup_defaults: default_followups(),
            idle_defaults: crate::idle::Defaults::default(),
            voice: default_voice(),
            jarvis: JarvisSettings::default(),
        }
    }
}

/// A start the user saved: the agent (or `shell`), its folder, the new session's name (empty for
/// one made up) and labels, the prompt it is sent first (empty for none), and the model (empty for
/// the agent's own).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    pub agent: String,
    pub dir: String,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub model: String,
}

/// Suggested next prompts: whether they are made, and how many per turn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suggest {
    pub on: bool,
    #[serde(default = "default_suggest_count")]
    pub count: u8,
}

fn default_suggest_count() -> u8 {
    crate::suggest::DEFAULT_COUNT
}

impl Default for Suggest {
    fn default() -> Self {
        Suggest {
            on: true,
            count: crate::suggest::DEFAULT_COUNT,
        }
    }
}

pub fn default_prompts() -> Vec<String> {
    DEFAULT_PROMPTS.iter().map(|p| p.to_string()).collect()
}

/// The user's own prompts first, then the defaults that are switched on (without repeats).
fn merge_prompts(saved: &[String], off: &[String]) -> Vec<String> {
    let mut prompts: Vec<String> = saved
        .iter()
        .filter(|p| !DEFAULT_PROMPTS.contains(&p.as_str()))
        .cloned()
        .collect();
    for p in default_prompts() {
        if !off.contains(&p) && !prompts.iter().any(|own| own == &p) {
            prompts.push(p);
        }
    }
    prompts
}

/// Checks a follow-up configuration: reviewer names, agents, prompts and action options.
pub fn validate_followups(config: &FollowupConfig) -> Result<()> {
    if config.reviewers.is_empty() || config.reviewers.len() > 4 {
        bail!("Follow-ups need 1 to 4 reviewers");
    }
    let mut ids = BTreeSet::new();
    for r in &config.reviewers {
        if r.name.trim().is_empty() || r.name.chars().count() > 40 {
            bail!("Each reviewer needs a name of 1 to 40 characters");
        }
        if r.agent.trim().is_empty() {
            bail!("Each reviewer needs an agent");
        }
        if r.prompt.chars().count() > 4000 {
            bail!("A reviewer's prompt can be at most 4000 characters");
        }
        if !r.id.is_empty() && !ids.insert(r.id.clone()) {
            bail!("Two reviewers have the same id");
        }
    }
    validate_action_options(&config.actions)
}

/// Checks the options of the actions a session switched on.
pub fn validate_action_options(actions: &FollowupActions) -> Result<()> {
    if let Some(a) = &actions.branch
        && (a.name.trim().is_empty() || a.name.chars().count() > 200)
    {
        bail!("A branch name needs 1 to 200 characters");
    }
    if let Some(a) = &actions.ai {
        if a.name.trim().is_empty() || a.name.chars().count() > 40 {
            bail!("An AI action needs a name of 1 to 40 characters");
        }
        if a.agent.trim().is_empty() {
            bail!("An AI action needs an agent");
        }
        if a.prompt.chars().count() > 4000 {
            bail!("An AI action's prompt can be at most 4000 characters");
        }
    }
    if let Some(a) = &actions.commit
        && (a.message.trim().is_empty() || a.message.chars().count() > 500)
    {
        bail!("A commit message needs 1 to 500 characters");
    }
    if let Some(a) = &actions.shell
        && (a.command.trim().is_empty()
            || a.command.chars().count() > 4000
            || !(1..=3600).contains(&a.timeout_secs))
    {
        bail!("A shell command needs 1 to 4000 characters and a timeout of 1 to 3600 seconds");
    }
    Ok(())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    /// Every label, sorted, including ones no session has.
    labels: Vec<String>,
    /// Labels per session, keyed by `<server>/<session name>`. Kept for sessions that are gone,
    /// since a session started again under the same name (after a reboot) is the same work.
    sessions: BTreeMap<String, Vec<String>>,
    /// What each label tells the agents started with it, by label.
    #[serde(default)]
    instructions: BTreeMap<String, String>,
    /// The project folder a label gives sessions when it is applied, by label.
    #[serde(default)]
    label_projects: BTreeMap<String, String>,
    /// Labels whose sessions Jarvis attaches to when the user opens them.
    #[serde(default)]
    label_jarvis: BTreeSet<String>,
    /// Sessions with a choice of their own about that, keyed like `sessions`.
    #[serde(default)]
    jarvis_open: BTreeMap<String, bool>,
    /// Sessions pinned to the top of the home page, keyed like `sessions`.
    #[serde(default)]
    pinned: BTreeSet<String>,
    #[serde(default)]
    settings: Settings,
    /// The latest reply the user has seen, by the transcript of its conversation: a mark from
    /// `monitor::reply_mark`.
    #[serde(default)]
    seen: BTreeMap<String, String>,
}

pub struct Store {
    path: PathBuf,
    data: Mutex<Data>,
}

/// Makes a folder only the user can open, or makes an existing one so.
pub fn private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("making {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("making {} private", dir.display()))
}

/// Writes a file only the user can read, in a folder only the user can open, replacing it whole:
/// a reader sees the old content or the new, never a mix.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    private_dir(path.parent().context("the file has no folder")?)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The key labels are kept under for a session.
pub fn session_key(server: &str, session: &str) -> String {
    format!("{server}/{session}")
}

fn clean_label(name: &str) -> Result<String> {
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(LABEL_MAX)
        .collect();
    if name.is_empty() {
        bail!("A label needs a name");
    }
    Ok(name)
}

/// Renames a label on sessions, templates, and the list. Renaming onto an existing label merges the
/// two. `Store::save_label` gives the new name its settings.
fn rename_in(d: &mut Data, from: &str, to: &str) {
    let templates = d.settings.templates.iter_mut().map(|t| &mut t.labels);
    let jarvis = d.settings.jarvis.start.iter_mut().map(|s| &mut s.labels);
    for list in d.sessions.values_mut().chain(templates).chain(jarvis) {
        for l in list.iter_mut().filter(|l| *l == from) {
            *l = to.to_string();
        }
        list.sort_by_key(|x| x.to_lowercase());
        list.dedup();
    }
    for l in d.labels.iter_mut().filter(|l| *l == from) {
        *l = to.to_string();
    }
}

/// A label to create or change: see `Store::save_label`. What is None stays as `from` has it.
#[derive(Default)]
pub struct LabelEdit<'a> {
    /// The label's current name; None for a new label.
    pub from: Option<&'a str>,
    pub name: &'a str,
    pub instructions: Option<&'a str>,
    /// The project folder the label gives sessions when applied; empty for none.
    pub project_dir: Option<&'a str>,
    /// Whether Jarvis attaches to the label's sessions when the user opens them.
    pub jarvis_open: Option<bool>,
    /// Sessions to give the label, and sessions to take it from: panes for `actions::save_label`,
    /// session keys for `Store::save_label`.
    pub add: &'a [String],
    pub remove: &'a [String],
}

/// The folder mobimux keeps its state in: `$XDG_STATE_HOME/mobimux`, or `~/.local/state/mobimux`.
pub fn default_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mobimux")
}

impl Store {
    /// Opens the store at its usual place: `state.json` in `default_dir()`.
    pub fn open_default() -> Self {
        Self::open(&default_dir().join("state.json"))
    }

    pub fn open(path: &Path) -> Self {
        let data = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<Data>(&s).ok())
            .unwrap_or_default();
        Store {
            path: path.to_path_buf(),
            data: Mutex::new(data),
        }
    }

    /// The file the store is kept in.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes the data and writes it out, only when it changed; nothing changes if writing
    /// fails.
    fn change(&self, f: impl FnOnce(&mut Data) -> Result<()>) -> Result<()> {
        let mut data = self.lock();
        let before = serde_json::to_string(&*data)?;
        f(&mut data)?;
        data.labels.sort_by_key(|l| l.to_lowercase());
        data.labels.dedup();
        data.sessions.retain(|_, l| !l.is_empty());
        let Data {
            labels,
            instructions,
            label_projects,
            label_jarvis,
            ..
        } = &mut *data;
        instructions.retain(|l, i| !i.is_empty() && labels.contains(l));
        label_projects.retain(|l, p| !p.is_empty() && labels.contains(l));
        label_jarvis.retain(|l| labels.contains(l));
        if serde_json::to_string(&*data)? == before {
            return Ok(());
        }
        if let Err(e) = self.write(&data) {
            *data = serde_json::from_str(&before)?;
            return Err(e);
        }
        Ok(())
    }

    fn write(&self, data: &Data) -> Result<()> {
        write_private(&self.path, serde_json::to_string_pretty(data)?.as_bytes())
            .context("saving mobimux state")
    }

    pub fn labels(&self) -> Vec<String> {
        self.lock().labels.clone()
    }

    pub fn session_labels(&self, key: &str) -> Vec<String> {
        self.lock().sessions.get(key).cloned().unwrap_or_default()
    }

    /// Every label's instructions, by label; labels without any are left out.
    pub fn instructions(&self) -> BTreeMap<String, String> {
        self.lock().instructions.clone()
    }

    /// Every label's project folder, by label; labels without one are left out.
    pub fn label_projects(&self) -> BTreeMap<String, String> {
        self.lock().label_projects.clone()
    }

    /// The labels whose sessions Jarvis attaches to when the user opens them.
    pub fn label_jarvis(&self) -> BTreeSet<String> {
        self.lock().label_jarvis.clone()
    }

    /// The session's own choice about Jarvis attaching when it is opened; None follows its labels.
    pub fn jarvis_open(&self, key: &str) -> Option<bool> {
        self.lock().jarvis_open.get(key).copied()
    }

    pub fn set_jarvis_open(&self, key: &str, on: Option<bool>) -> Result<()> {
        self.change(|d| {
            match on {
                Some(on) => d.jarvis_open.insert(key.to_string(), on),
                None => d.jarvis_open.remove(key),
            };
            Ok(())
        })
    }

    /// Sets a label's project folder, or clears it when `project_dir` is empty.
    pub fn set_label_project(&self, name: &str, project_dir: &str) -> Result<()> {
        self.change(|d| {
            if !d.labels.iter().any(|l| l == name) {
                bail!("No label named {name}");
            }
            let project_dir = project_dir.trim();
            if project_dir.is_empty() {
                d.label_projects.remove(name);
            } else {
                d.label_projects
                    .insert(name.to_string(), project_dir.to_string());
            }
            Ok(())
        })
    }

    /// The instructions of these labels, in their order, each once; None when none has any.
    pub fn instructions_for(&self, labels: &[String]) -> Option<String> {
        let data = self.lock();
        let mut seen = BTreeSet::new();
        let parts: Vec<&str> = labels
            .iter()
            .filter(|l| seen.insert(l.as_str()))
            .filter_map(|l| data.instructions.get(l).map(String::as_str))
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    pub fn pinned(&self, key: &str) -> bool {
        self.lock().pinned.contains(key)
    }

    /// Pins a session to the top of the home page, or unpins it.
    pub fn set_pinned(&self, key: &str, on: bool) -> Result<()> {
        self.change(|d| {
            if on {
                d.pinned.insert(key.to_string());
            } else {
                d.pinned.remove(key);
            }
            Ok(())
        })
    }

    /// Saves a start template, replacing the one of the same name.
    pub fn save_template(&self, t: &Template) -> Result<()> {
        let name = t.name.trim();
        if name.is_empty() || name.chars().count() > TEMPLATE_NAME_MAX {
            bail!("A template needs a name of 1 to {TEMPLATE_NAME_MAX} characters");
        }
        if t.prompt.chars().count() > TEMPLATE_PROMPT_MAX {
            bail!("A template's prompt can be at most {TEMPLATE_PROMPT_MAX} characters");
        }
        let mut labels = t
            .labels
            .iter()
            .map(|l| clean_label(l))
            .collect::<Result<Vec<_>>>()?;
        labels.sort_by_key(|l| l.to_lowercase());
        labels.dedup();
        let t = Template {
            name: name.to_string(),
            agent: t.agent.clone(),
            dir: t.dir.trim().to_string(),
            session: t.session.trim().to_string(),
            labels,
            prompt: t.prompt.trim().to_string(),
            model: t.model.trim().to_string(),
        };
        self.change(|d| {
            let list = &mut d.settings.templates;
            match list.iter().position(|x| x.name == t.name) {
                Some(i) => list[i] = t,
                None if list.len() >= TEMPLATES_MAX => {
                    bail!("At most {TEMPLATES_MAX} start templates")
                }
                None => list.push(t),
            }
            d.labels
                .extend(list.iter().flat_map(|x| x.labels.iter().cloned()));
            Ok(())
        })
    }

    pub fn delete_template(&self, name: &str) -> Result<()> {
        self.change(|d| {
            d.settings.templates.retain(|t| t.name != name);
            Ok(())
        })
    }

    /// The mark of the latest reply the user has seen in the conversation kept in `transcript`.
    pub fn seen(&self, transcript: &str) -> Option<String> {
        self.lock().seen.get(transcript).cloned()
    }

    /// Remembers that the user has seen the reply `mark` in the conversation kept in `transcript`.
    pub fn set_seen(&self, transcript: &str, mark: &str) -> Result<()> {
        self.change(|d| {
            d.seen.insert(transcript.to_string(), mark.to_string());
            Ok(())
        })
    }

    /// Starts remembering the seen reply of each conversation open now that it has none for:
    /// `live` holds (transcript, latest reply mark if it has a reply). A conversation met for the
    /// first time counts as read up to its latest reply, so only replies that come after mobimux
    /// first saw it count as new. Past `SEEN_MAX` conversations, those not open now are forgotten.
    pub fn keep_seen(&self, live: &[(String, Option<String>)]) -> Result<()> {
        {
            let data = self.lock();
            if live.iter().all(|(t, _)| data.seen.contains_key(t)) {
                return Ok(());
            }
        }
        self.change(|d| {
            for (t, mark) in live {
                d.seen
                    .entry(t.clone())
                    .or_insert_with(|| mark.clone().unwrap_or_default());
            }
            if d.seen.len() > SEEN_MAX {
                d.seen.retain(|t, _| live.iter().any(|(l, _)| l == t));
            }
            Ok(())
        })
    }

    pub fn settings(&self) -> Settings {
        let mut settings = self.lock().settings.clone();
        settings.prompts = merge_prompts(&settings.prompts, &settings.prompts_off);
        settings
    }

    /// Gives a session exactly these labels, creating any that are new.
    pub fn set_session_labels(&self, key: &str, labels: &[String]) -> Result<()> {
        let mut clean = labels
            .iter()
            .map(|l| clean_label(l))
            .collect::<Result<Vec<_>>>()?;
        clean.sort_by_key(|l| l.to_lowercase());
        clean.dedup();
        self.change(|d| {
            d.labels.extend(clean.iter().cloned());
            d.sessions.insert(key.to_string(), clean);
            Ok(())
        })
    }

    /// Creates a label (`from` None) or changes one, all at once: its name, its instructions
    /// (empty for none), its project folder, whether Jarvis attaches to its sessions, and the
    /// sessions it is given to or taken from, keyed like `session_labels`. A new label may not take an existing label's name; renaming onto one
    /// merges the two, and the settings are those of `from` with this edit's.
    pub fn save_label(&self, edit: &LabelEdit<'_>) -> Result<()> {
        let name = clean_label(edit.name)?;
        if edit
            .instructions
            .is_some_and(|i| i.trim().chars().count() > INSTRUCTIONS_MAX)
        {
            bail!("Instructions can be at most {INSTRUCTIONS_MAX} characters");
        }
        self.change(|d| {
            let exists = |d: &Data, l: &str| d.labels.iter().any(|x| x == l);
            let kept = |of: &BTreeMap<String, String>, new: Option<&str>| match new {
                Some(new) => new.trim().to_string(),
                None => edit
                    .from
                    .and_then(|l| of.get(l).cloned())
                    .unwrap_or_default(),
            };
            let instructions = kept(&d.instructions, edit.instructions);
            let project_dir = kept(&d.label_projects, edit.project_dir);
            let jarvis_open = edit
                .jarvis_open
                .unwrap_or_else(|| edit.from.is_some_and(|l| d.label_jarvis.contains(l)));
            match edit.from {
                Some(from) if !exists(d, from) => bail!("No label named {from}"),
                Some(from) => rename_in(d, from, &name),
                None if exists(d, &name) => bail!("A label named {name} already exists"),
                None => d.labels.push(name.clone()),
            }
            d.instructions.insert(name.clone(), instructions);
            d.label_projects.insert(name.clone(), project_dir);
            if jarvis_open {
                d.label_jarvis.insert(name.clone());
            } else {
                d.label_jarvis.remove(&name);
            }
            for key in edit.add {
                let list = d.sessions.entry(key.clone()).or_default();
                list.push(name.clone());
                list.sort_by_key(|x| x.to_lowercase());
                list.dedup();
            }
            for key in edit.remove {
                if let Some(list) = d.sessions.get_mut(key) {
                    list.retain(|x| *x != name);
                }
            }
            Ok(())
        })
    }

    /// Deletes a label and takes it off every session.
    pub fn delete_label(&self, name: &str) -> Result<()> {
        self.change(|d| {
            d.labels.retain(|l| l != name);
            d.label_projects.remove(name);
            let templates = d.settings.templates.iter_mut().map(|t| &mut t.labels);
            let jarvis = d.settings.jarvis.start.iter_mut().map(|s| &mut s.labels);
            for l in d.sessions.values_mut().chain(templates).chain(jarvis) {
                l.retain(|x| x != name);
            }
            Ok(())
        })
    }

    /// Moves a session's labels, pin and Jarvis choice to its new name.
    pub fn rename_session(&self, from: &str, to: &str) -> Result<()> {
        self.change(|d| {
            if let Some(l) = d.sessions.remove(from) {
                d.sessions.insert(to.to_string(), l);
            }
            if d.pinned.remove(from) {
                d.pinned.insert(to.to_string());
            }
            if let Some(on) = d.jarvis_open.remove(from) {
                d.jarvis_open.insert(to.to_string(), on);
            }
            Ok(())
        })
    }

    /// Replaces the saved prompts: each trimmed, empty ones and repeats dropped.
    pub fn set_prompts(&self, prompts: &[String]) -> Result<()> {
        let mut clean: Vec<String> = Vec::new();
        for p in prompts {
            let p = p.trim();
            if p.chars().count() > PROMPT_MAX {
                bail!("A saved prompt can be at most {PROMPT_MAX} characters");
            }
            if !p.is_empty() && !clean.iter().any(|c| c == p) {
                clean.push(p.to_string());
            }
        }
        // The defaults are always in the list; only the user's own prompts are stored.
        let own: Vec<String> = clean
            .into_iter()
            .filter(|p| !DEFAULT_PROMPTS.contains(&p.as_str()))
            .collect();
        if own.len() > PROMPTS_MAX {
            bail!("At most {PROMPTS_MAX} saved prompts of your own");
        }
        self.change(|d| {
            d.settings.prompts = own;
            Ok(())
        })
    }

    /// Switches one default prompt on or off for every device. Off defaults are remembered; a
    /// default added later starts on, like the ones here now.
    pub fn set_default_prompt(&self, name: &str, on: bool) -> Result<()> {
        if !DEFAULT_PROMPTS.contains(&name) {
            bail!("There is no default prompt called {name}");
        }
        self.change(|d| {
            d.settings.prompts_off.retain(|p| p != name);
            if !on {
                d.settings.prompts_off.push(name.to_string());
            }
            Ok(())
        })
    }

    pub fn set_auto_fix(&self, mode: AutoFix) -> Result<()> {
        self.change(|d| {
            d.settings.auto_fix = mode;
            Ok(())
        })
    }

    pub fn save_idle_defaults(&self, config: crate::idle::Defaults) -> Result<()> {
        crate::idle::validate(&config)?;
        self.change(|d| {
            d.settings.idle_defaults = config;
            Ok(())
        })
    }

    /// Saves the follow-up defaults every session starts from.
    pub fn save_followup_defaults(&self, config: &FollowupConfig) -> Result<()> {
        validate_followups(config)?;
        let mut config = config.clone();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        for (i, r) in config.reviewers.iter_mut().enumerate() {
            if r.id.is_empty() {
                r.id = format!("r{nanos:x}{i}");
            }
            r.name = r.name.trim().to_string();
        }
        if let Some(ai) = config.actions.ai.as_mut() {
            ai.name = ai.name.trim().to_string();
        }
        self.change(|d| {
            d.settings.followup_defaults = config;
            Ok(())
        })
    }

    pub fn set_suggest(&self, on: bool, count: Option<u8>) -> Result<()> {
        if let Some(c) = count
            && !(crate::suggest::MIN_COUNT..=crate::suggest::MAX_COUNT).contains(&c)
        {
            bail!(
                "Suggested prompts count must be between {} and {}",
                crate::suggest::MIN_COUNT,
                crate::suggest::MAX_COUNT
            );
        }
        self.change(|d| {
            d.settings.suggest.on = on;
            if let Some(c) = count {
                d.settings.suggest.count = c;
            }
            Ok(())
        })
    }

    /// Saves the global speaker voice name used by the optional local voice daemon.
    pub fn set_voice(&self, voice: &str) -> Result<()> {
        let clean = voice.trim();
        if clean.is_empty() || clean.chars().count() > 64 || clean.chars().any(|c| c.is_control()) {
            bail!("Invalid voice name");
        }
        self.change(|d| {
            d.settings.voice = clean.to_string();
            Ok(())
        })
    }

    /// Validates and persists server-wide Jarvis settings.
    pub fn set_jarvis(
        &self,
        cfg: &JarvisSettings,
        valid_agents: &[&str],
    ) -> Result<JarvisSettings> {
        let clean = validate_jarvis(cfg, valid_agents)?;
        self.change(|d| {
            if let Some(start) = &clean.start {
                d.labels.extend(start.labels.iter().cloned());
            }
            d.settings.jarvis = clean.clone();
            Ok(())
        })?;
        Ok(clean)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_private_folder_is_made_private_even_when_it_was_not() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("mobimux-private-{}", std::process::id()));
        let dir = root.join("a/b");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        super::private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(mode, 0o700);
    }

    use super::*;

    fn store() -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-store-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("state.json");
        (Store::open(&path), dir)
    }

    fn edit<'a>(
        from: Option<&'a str>,
        name: &'a str,
        instructions: &'a str,
        add: &'a [String],
        remove: &'a [String],
    ) -> LabelEdit<'a> {
        LabelEdit {
            from,
            name,
            instructions: Some(instructions),
            project_dir: None,
            jarvis_open: None,
            add,
            remove,
        }
    }

    #[test]
    fn label_project_folders_persist_and_follow_rename_and_delete() {
        let (s, dir) = store();
        let edit = |from, name, project_dir| LabelEdit {
            from,
            name,
            project_dir: Some(project_dir),
            ..LabelEdit::default()
        };
        s.save_label(&edit(None, "work", "/tmp/work")).unwrap();
        assert_eq!(
            s.label_projects().get("work").map(String::as_str),
            Some("/tmp/work")
        );
        s.save_label(&edit(Some("work"), "job", "/tmp/work"))
            .unwrap();
        assert!(!s.label_projects().contains_key("work"));
        assert_eq!(
            s.label_projects().get("job").map(String::as_str),
            Some("/tmp/work")
        );
        s.save_label(&edit(Some("job"), "job", "")).unwrap();
        assert!(!s.label_projects().contains_key("job"));
        s.save_label(&edit(None, "work", "/tmp/work")).unwrap();
        s.set_label_project("work", "/tmp/other").unwrap();
        assert_eq!(
            s.label_projects().get("work").map(String::as_str),
            Some("/tmp/other")
        );
        s.delete_label("work").unwrap();
        assert!(!s.label_projects().contains_key("work"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn saving_one_setting_of_a_label_keeps_the_others() {
        let (s, dir) = store();
        let work = ["default/api".to_string()];
        s.save_label(&LabelEdit {
            name: "work",
            instructions: Some("use pnpm"),
            project_dir: Some("/tmp/work"),
            jarvis_open: Some(true),
            add: &work,
            ..LabelEdit::default()
        })
        .unwrap();
        let change = |edit: LabelEdit<'_>| s.save_label(&edit).unwrap();
        change(LabelEdit {
            from: Some("work"),
            name: "job",
            ..LabelEdit::default()
        });
        change(LabelEdit {
            from: Some("job"),
            name: "job",
            project_dir: Some("/tmp/job"),
            ..LabelEdit::default()
        });
        assert_eq!(s.labels(), ["job"]);
        assert_eq!(s.instructions()["job"], "use pnpm");
        assert_eq!(s.label_projects()["job"], "/tmp/job");
        assert!(s.label_jarvis().contains("job"));
        assert_eq!(s.session_labels("default/api"), ["job"]);
        // A merge takes the renamed label's settings.
        s.save_label(&edit(None, "other", "npm", &[], &[])).unwrap();
        change(LabelEdit {
            from: Some("job"),
            name: "other",
            ..LabelEdit::default()
        });
        assert_eq!(s.instructions()["other"], "use pnpm");
        assert_eq!(s.label_projects()["other"], "/tmp/job");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jarvis_on_open_follows_its_label_and_session() {
        let (s, dir) = store();
        let edit = |from, name, jarvis_open| LabelEdit {
            from,
            name,
            jarvis_open,
            ..LabelEdit::default()
        };
        let on = |s: &Store| s.label_jarvis().into_iter().collect::<Vec<_>>();
        s.save_label(&edit(None, "cooking", Some(true))).unwrap();
        s.save_label(&edit(None, "home", Some(false))).unwrap();
        assert_eq!(on(&s), ["cooking"]);
        s.save_label(&edit(Some("cooking"), "kitchen", Some(true)))
            .unwrap();
        assert_eq!(on(&s), ["kitchen"]);
        // Merged onto a label, what was saved with the merge counts.
        s.save_label(&edit(Some("home"), "kitchen", Some(false)))
            .unwrap();
        assert!(on(&s).is_empty());
        s.save_label(&edit(Some("kitchen"), "kitchen", Some(true)))
            .unwrap();
        // Left out, a rename or a merge keeps what the renamed label has.
        s.save_label(&edit(Some("kitchen"), "food", None)).unwrap();
        assert_eq!(on(&s), ["food"]);
        s.save_label(&edit(None, "home", None)).unwrap();
        assert_eq!(on(&s), ["food"]);
        s.save_label(&edit(Some("home"), "home", Some(true)))
            .unwrap();
        s.save_label(&edit(Some("food"), "food", Some(false)))
            .unwrap();
        assert_eq!(on(&s), ["home"]);
        assert!(
            s.save_label(&edit(Some("gone"), "gone", Some(true)))
                .is_err()
        );
        s.delete_label("home").unwrap();
        assert!(on(&s).is_empty());

        assert_eq!(s.jarvis_open("default/api"), None);
        s.set_jarvis_open("default/api", Some(false)).unwrap();
        s.rename_session("default/api", "default/backend").unwrap();
        let again = Store::open(&dir.join("state.json"));
        assert_eq!(again.jarvis_open("default/api"), None);
        assert_eq!(again.jarvis_open("default/backend"), Some(false));
        again.set_jarvis_open("default/backend", None).unwrap();
        assert_eq!(again.jarvis_open("default/backend"), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn labels_follow_renames_and_survive_a_reload() {
        let (s, dir) = store();
        s.set_session_labels("default/api", &["work".into(), " urgent ".into()])
            .unwrap();
        s.set_session_labels("default/notes", &["work".into()])
            .unwrap();
        s.save_label(&edit(None, "later", "", &[], &[])).unwrap();
        assert!(s.save_label(&edit(None, "later", "", &[], &[])).is_err());
        assert_eq!(s.labels(), ["later", "urgent", "work"]);

        s.save_label(&edit(Some("work"), "urgent", "", &[], &[]))
            .unwrap();
        assert_eq!(s.session_labels("default/api"), ["urgent"]);
        assert_eq!(s.labels(), ["later", "urgent"]);

        s.rename_session("default/api", "default/backend").unwrap();
        assert!(s.session_labels("default/api").is_empty());
        assert_eq!(s.session_labels("default/backend"), ["urgent"]);

        s.delete_label("urgent").unwrap();
        let again = Store::open(&dir.join("state.json"));
        assert_eq!(again.labels(), ["later"]);
        assert!(again.session_labels("default/notes").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn instructions_sessions_and_pins_follow_their_label_and_session() {
        let (s, dir) = store();
        s.set_session_labels("default/api", &["work".into(), "rust".into()])
            .unwrap();
        assert!(
            s.save_label(&edit(Some("nope"), "x", "", &[], &[]))
                .is_err()
        );
        let long = "x".repeat(2001);
        assert!(
            s.save_label(&edit(Some("work"), "work", &long, &[], &[]))
                .is_err()
        );
        s.save_label(&edit(Some("work"), "work", " use pnpm ", &[], &[]))
            .unwrap();
        s.save_label(&edit(Some("rust"), "rust", "no unsafe", &[], &[]))
            .unwrap();
        assert_eq!(
            s.instructions_for(&["work".into(), "rust".into(), "work".into()])
                .as_deref(),
            Some("use pnpm\n\nno unsafe")
        );
        assert_eq!(s.instructions_for(&["other".into()]), None);
        // Merged onto a label, the instructions saved with the merge stay.
        s.save_label(&edit(Some("rust"), "work", "merged", &[], &[]))
            .unwrap();
        assert_eq!(s.labels(), ["work"]);
        assert_eq!(s.session_labels("default/api"), ["work"]);
        assert_eq!(
            s.instructions().get("work").map(String::as_str),
            Some("merged")
        );
        s.save_label(&edit(Some("work"), "work", "", &[], &[]))
            .unwrap();
        assert!(s.instructions().is_empty());
        // Given to one session and taken from another in the same save.
        let add = ["default/notes".to_string()];
        let remove = ["default/api".to_string()];
        s.save_label(&edit(Some("work"), "work", "again", &add, &remove))
            .unwrap();
        assert!(s.session_labels("default/api").is_empty());
        assert_eq!(s.session_labels("default/notes"), ["work"]);
        s.delete_label("work").unwrap();
        assert!(s.instructions().is_empty());

        s.set_pinned("default/api", true).unwrap();
        s.rename_session("default/api", "default/backend").unwrap();
        assert!(!s.pinned("default/api"));
        assert!(Store::open(&dir.join("state.json")).pinned("default/backend"));
        s.set_pinned("default/backend", false).unwrap();
        assert!(!s.pinned("default/backend"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn templates_replace_by_name_and_follow_labels() {
        let (s, dir) = store();
        let t = |name: &str, labels: &[&str]| Template {
            name: name.into(),
            agent: "pi".into(),
            dir: "/src/api ".into(),
            session: String::new(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            prompt: " review the diff ".into(),
            model: " opus ".into(),
        };
        s.save_template(&t(" API review ", &["work"])).unwrap();
        assert_eq!(s.labels(), ["work"]);
        let saved = &s.settings().templates[0];
        assert_eq!(
            (saved.name.as_str(), saved.dir.as_str()),
            ("API review", "/src/api")
        );
        assert_eq!(saved.prompt, "review the diff");
        assert_eq!(saved.model, "opus");
        s.save_template(&t("API review", &["rust"])).unwrap();
        assert_eq!(s.settings().templates.len(), 1);
        s.save_label(&edit(Some("rust"), "systems", "", &[], &[]))
            .unwrap();
        assert_eq!(s.settings().templates[0].labels, ["systems"]);
        s.delete_label("systems").unwrap();
        assert!(s.settings().templates[0].labels.is_empty());
        assert!(s.save_template(&t(" ", &[])).is_err());
        for i in 1..20 {
            s.save_template(&t(&format!("t{i}"), &[])).unwrap();
        }
        assert!(s.save_template(&t("one too many", &[])).is_err());
        s.delete_template("API review").unwrap();
        let reopened = Store::open(&dir.join("state.json")).settings();
        assert_eq!(reopened.templates.len(), 19);
        // The model is kept with the rest of a template.
        assert!(reopened.templates.iter().all(|t| t.model == "opus"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn auto_fix_starts_at_prompt_and_is_kept() {
        let (s, dir) = store();
        assert_eq!(s.settings().auto_fix, AutoFix::Prompt);
        s.set_auto_fix(AutoFix::Auto).unwrap();
        assert_eq!(
            Store::open(&dir.join("state.json")).settings().auto_fix,
            AutoFix::Auto
        );
        s.set_auto_fix(AutoFix::Off).unwrap();
        assert_eq!(s.settings().auto_fix, AutoFix::Off);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_prompts() {
        let (s, dir) = store();
        assert_eq!(s.settings().prompts, DEFAULT_PROMPTS);
        s.set_prompts(&[
            " go on ".into(),
            "".into(),
            "go on".into(),
            "ship it".into(),
            "/compact".into(),
        ])
        .unwrap();
        assert_eq!(
            s.settings().prompts,
            [vec!["go on".into(), "ship it".into()], default_prompts()].concat()
        );
        assert_eq!(
            DEFAULT_PROMPTS[..4],
            ["continue", "yes", "no", "run the tests"]
        );
        assert!(s.set_prompts(&["x".repeat(501)]).is_err());
        assert!(
            s.set_prompts(&(0..13).map(|i| i.to_string()).collect::<Vec<_>>())
                .is_err()
        );
        s.set_prompts(&[]).unwrap();
        assert_eq!(
            Store::open(&dir.join("state.json")).settings().prompts,
            default_prompts()
        );
        // A default switched off leaves the merged list; switched on, it is back in place.
        s.set_default_prompt("/compact", false).unwrap();
        assert!(!s.settings().prompts.iter().any(|p| p == "/compact"));
        assert_eq!(
            Store::open(&dir.join("state.json")).settings().prompts,
            s.settings().prompts
        );
        s.set_default_prompt("/compact", true).unwrap();
        assert!(s.settings().prompts.iter().any(|p| p == "/compact"));
        assert!(s.set_default_prompt("no such default", false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seen_replies_start_read_and_follow_the_user() {
        let (s, dir) = store();
        s.keep_seen(&[("/t/a.jsonl".into(), Some("m1".into()))])
            .unwrap();
        assert_eq!(s.seen("/t/a.jsonl").as_deref(), Some("m1"));
        // A later reply does not move what the user saw.
        s.keep_seen(&[("/t/a.jsonl".into(), Some("m2".into()))])
            .unwrap();
        assert_eq!(s.seen("/t/a.jsonl").as_deref(), Some("m1"));
        s.set_seen("/t/a.jsonl", "m2").unwrap();
        assert_eq!(
            Store::open(&dir.join("state.json"))
                .seen("/t/a.jsonl")
                .as_deref(),
            Some("m2")
        );
        // A conversation without a reply yet: its first reply will be new.
        s.keep_seen(&[("/t/b.jsonl".into(), None)]).unwrap();
        assert_eq!(s.seen("/t/b.jsonl").as_deref(), Some(""));
        // Past the most kept, only the conversations open now stay.
        let many: Vec<(String, Option<String>)> =
            (0..=SEEN_MAX).map(|i| (format!("/t/{i}"), None)).collect();
        s.keep_seen(&many).unwrap();
        assert_eq!(s.seen("/t/a.jsonl"), None);
        assert_eq!(s.seen("/t/7").as_deref(), Some(""));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_is_written_when_nothing_changed() {
        let (s, dir) = store();
        s.keep_seen(&[]).unwrap();
        assert!(!dir.join("state.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn refuses_empty_labels() {
        let (s, dir) = store();
        assert!(s.save_label(&edit(None, "  ", "", &[], &[])).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn suggest_count_defaults_validates_and_persists() {
        let (s, dir) = store();
        assert!(s.settings().suggest.on);
        assert_eq!(s.settings().suggest.count, 3);
        assert!(s.set_suggest(true, Some(0)).is_err());
        assert!(s.set_suggest(true, Some(11)).is_err());
        s.set_suggest(true, Some(5)).unwrap();
        assert_eq!(
            Store::open(&dir.join("state.json"))
                .settings()
                .suggest
                .count,
            5
        );
        s.set_suggest(false, None).unwrap();
        let reloaded = Store::open(&dir.join("state.json")).settings().suggest;
        assert!(!reloaded.on);
        assert_eq!(reloaded.count, 5);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn jarvis_settings_validate_persist_and_follow_labels() {
        let (s, dir) = store();
        let def = s.settings().jarvis;
        assert_eq!(def.wake_phrases, vec!["computer"]);
        assert_eq!(def.checkin_secs, 45);
        assert_eq!(def.chatter_cap_secs, 240);
        assert!(def.speaker_gate_enabled);
        assert_eq!(def.speaker_gate_threshold, 60);
        let legacy: JarvisSettings = serde_json::from_str("{}").unwrap();
        assert!(legacy.speaker_gate_enabled);
        assert_eq!(legacy.speaker_gate_threshold, 60);
        assert!(def.start.is_none());

        let agents = ["agent-a", "agent-b"];
        let mut bad = def.clone();
        bad.wake_phrases = vec![];
        assert!(s.set_jarvis(&bad, &agents).is_err());

        let mut bad = def.clone();
        bad.wake_phrases = vec!["x".into()];
        assert!(s.set_jarvis(&bad, &agents).is_err());

        let mut bad = def.clone();
        bad.wake_phrases = vec!["hello!".into()];
        assert!(s.set_jarvis(&bad, &agents).is_err());

        let mut bad = def.clone();
        bad.checkin_secs = 10;
        assert!(s.set_jarvis(&bad, &agents).is_err());

        let mut bad = def.clone();
        bad.chatter_cap_secs = 30;
        assert!(s.set_jarvis(&bad, &agents).is_err());

        let mut bad = def.clone();
        bad.speaker_gate_threshold = 29;
        assert!(s.set_jarvis(&bad, &agents).is_err());
        bad.speaker_gate_threshold = 96;
        assert!(s.set_jarvis(&bad, &agents).is_err());

        let mut bad = def.clone();
        bad.start = Some(JarvisStartProfile {
            agent: "shell".into(),
            model: String::new(),
            dir: "~".into(),
            labels: vec![],
        });
        assert!(s.set_jarvis(&bad, &agents).is_err());

        let good = JarvisSettings {
            wake_phrases: vec![" Computer ".into(), "computer".into(), "Hey Jarvis".into()],
            sleep_phrases: vec!["thank you".into(), "that's all".into()],
            checkin_secs: 0,
            chatter_cap_secs: 180,
            speaker_gate_enabled: false,
            speaker_gate_threshold: 82,
            history: true,
            start: Some(JarvisStartProfile {
                agent: "agent-a".into(),
                model: "fast-model".into(),
                dir: "~/kitchen".into(),
                labels: vec!["cooking".into()],
            }),
        };
        let saved = s.set_jarvis(&good, &agents).unwrap();
        assert_eq!(saved.wake_phrases, vec!["Computer", "Hey Jarvis"]);
        assert_eq!(s.labels(), vec!["cooking"]);

        s.save_label(&edit(Some("cooking"), "kitchen", "", &[], &[]))
            .unwrap();
        assert_eq!(
            s.settings().jarvis.start.as_ref().unwrap().labels,
            vec!["kitchen"]
        );
        let reloaded = Store::open(&dir.join("state.json")).settings().jarvis;
        assert_eq!(reloaded.checkin_secs, 0);
        assert_eq!(reloaded.chatter_cap_secs, 180);
        assert!(!reloaded.speaker_gate_enabled);
        assert_eq!(reloaded.speaker_gate_threshold, 82);
        assert_eq!(reloaded.start.as_ref().unwrap().labels, vec!["kitchen"]);

        s.delete_label("kitchen").unwrap();
        assert!(
            s.settings()
                .jarvis
                .start
                .as_ref()
                .unwrap()
                .labels
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
