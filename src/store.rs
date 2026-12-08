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
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            prompts: default_prompts(),
            prompts_off: Vec::new(),
            suggest: Suggest::default(),
            auto_fix: AutoFix::Prompt,
            templates: Vec::new(),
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

/// Suggested next prompts: whether they are made, and how, per agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suggest {
    pub on: bool,
    /// Command lines the user set, by agent; the others use the agent's default.
    #[serde(default)]
    pub commands: BTreeMap<String, String>,
}

impl Default for Suggest {
    fn default() -> Self {
        Suggest {
            on: true,
            commands: BTreeMap::new(),
        }
    }
}

/// The longest suggestion command line kept.
const COMMAND_MAX: usize = 1000;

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

/// Renames a label everywhere: on sessions, templates, and the list. Renaming onto an existing
/// label merges the two.
fn rename_in(d: &mut Data, from: &str, to: &str) {
    let templates = d.settings.templates.iter_mut().map(|t| &mut t.labels);
    for list in d.sessions.values_mut().chain(templates) {
        for l in list.iter_mut().filter(|l| *l == from) {
            *l = to.to_string();
        }
        list.sort_by_key(|x| x.to_lowercase());
        list.dedup();
    }
    for l in d.labels.iter_mut().filter(|l| *l == from) {
        *l = to.to_string();
    }
    d.instructions.remove(from);
}

/// A label to create or change: see `Store::save_label`.
pub struct LabelEdit<'a> {
    /// The label's current name; None for a new label.
    pub from: Option<&'a str>,
    pub name: &'a str,
    pub instructions: &'a str,
    /// Sessions to give the label, and sessions to take it from.
    pub add: &'a [String],
    pub remove: &'a [String],
}

impl Store {
    /// Opens the store at its usual place: `$XDG_STATE_HOME/mobimux/state.json`, or
    /// `~/.local/state/mobimux/state.json`.
    pub fn open_default() -> Self {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
            .unwrap_or_else(|| PathBuf::from("."));
        Self::open(&base.join("mobimux").join("state.json"))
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
            ..
        } = &mut *data;
        instructions.retain(|l, i| !i.is_empty() && labels.contains(l));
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
    /// (empty for none), and the sessions it is given to or taken from, keyed like
    /// `session_labels`. A new label may not take an existing label's name; renaming onto one
    /// merges the two, keeping these instructions.
    pub fn save_label(&self, edit: &LabelEdit<'_>) -> Result<()> {
        let name = clean_label(edit.name)?;
        let instructions = edit.instructions.trim();
        if instructions.chars().count() > INSTRUCTIONS_MAX {
            bail!("Instructions can be at most {INSTRUCTIONS_MAX} characters");
        }
        self.change(|d| {
            let exists = |d: &Data, l: &str| d.labels.iter().any(|x| x == l);
            match edit.from {
                Some(from) if !exists(d, from) => bail!("No label named {from}"),
                Some(from) => rename_in(d, from, &name),
                None if exists(d, &name) => bail!("A label named {name} already exists"),
                None => d.labels.push(name.clone()),
            }
            d.instructions
                .insert(name.clone(), instructions.to_string());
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
            let templates = d.settings.templates.iter_mut().map(|t| &mut t.labels);
            for l in d.sessions.values_mut().chain(templates) {
                l.retain(|x| x != name);
            }
            Ok(())
        })
    }

    /// Moves a session's labels and pin to its new name.
    pub fn rename_session(&self, from: &str, to: &str) -> Result<()> {
        self.change(|d| {
            if let Some(l) = d.sessions.remove(from) {
                d.sessions.insert(to.to_string(), l);
            }
            if d.pinned.remove(from) {
                d.pinned.insert(to.to_string());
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

    pub fn set_suggest(&self, on: bool) -> Result<()> {
        self.change(|d| {
            d.settings.suggest.on = on;
            Ok(())
        })
    }

    /// Sets an agent's suggestion command line; `None` goes back to the agent's default.
    pub fn set_suggest_command(&self, agent: &str, command: Option<&str>) -> Result<()> {
        let command = command.map(str::trim);
        if let Some(c) = command {
            if c.chars().count() > COMMAND_MAX {
                bail!("A command can be at most {COMMAND_MAX} characters");
            }
            if crate::suggest::split_command(c)?.is_empty() {
                bail!("The command is empty");
            }
        }
        self.change(|d| {
            match command {
                Some(c) => d
                    .settings
                    .suggest
                    .commands
                    .insert(agent.to_string(), c.to_string()),
                None => d.settings.suggest.commands.remove(agent),
            };
            Ok(())
        })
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
            instructions,
            add,
            remove,
        }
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
            agent: "claude".into(),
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
}
