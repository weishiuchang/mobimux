//! Boards: a page an agent designs for its session, such as a recipe's ingredients and steps. The
//! agent gives it through mobimux's MCP server: lists that mobimux draws, and canvases of the
//! agent's own HTML, which the page sanitizes and keeps inside the board.
//!
//! A board belongs to its session's pane and to the agent process that made it, and every device
//! sees the same step and ticks. Taps and spoken words change it here, without the agent. Boards
//! are saved at each change, so they outlive a restart of mobimux.

pub mod screens;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};

use crate::connector::AgentIdentity;

/// What every board tool's name starts with; no connection may take it.
pub const PREFIX: &str = "board";
const MAX_VIEWS: usize = 4;
const MAX_ITEMS: usize = 60;
const MAX_TITLE: usize = 120;
const MAX_NAME: usize = 24;
const MAX_TEXT: usize = 600;
/// How long a pane may be missing from scans before its board is dropped.
const GONE_AFTER: Duration = Duration::from_secs(10);

/// The most HTML in one canvas, in bytes.
const MAX_HTML: usize = 64 * 1024;
/// The most toggles or values one canvas keeps, and the longest key.
const MAX_KEYS: usize = 200;
const MAX_KEY: usize = 40;

/// What agents are told about boards when they connect. The first line stands alone: some agents
/// show their model no more than that.
pub const INSTRUCTIONS: &str = include_str!("instructions.txt");
/// How to design a board, as `board_show` describes itself.
const DESIGN: &str = include_str!("design.txt");

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// Ticked, in a checklist.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Checklist,
    Steps,
    Canvas,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct View {
    name: String,
    #[serde(rename = "type")]
    kind: Kind,
    /// A list's items; on a canvas, what is said at each of its stops.
    items: Vec<Item>,
    /// The step or stop the user is at.
    at: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    canvas: Option<Canvas>,
}

/// An agent's own design, and what in it changes without a new one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Canvas {
    /// Untrusted: only the page's sanitizer makes it fit to show.
    html: Arc<str>,
    /// Names this HTML, so a page is sent it once.
    rev: u64,
    on: BTreeSet<String>,
    values: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Layout {
    /// Two views side by side where there is room, else one at a time.
    #[default]
    Auto,
    Single,
    /// Every view at once: side by side, or one above the other on a phone.
    Split,
}

/// Where the agent last pointed: an item's number, or a `data-id` on a canvas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Focus {
    view: usize,
    target: String,
    /// The board's `opened` then, so pointing at the same place again shows.
    n: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Board {
    id: u64,
    title: String,
    views: Vec<View>,
    layout: Layout,
    /// The view shown.
    view: usize,
    /// The view of steps shown last, which "next" comes back to.
    steps: usize,
    focus: Option<Focus>,
    /// Counts the times the agent or the user's words moved it. A page that put the board aside
    /// shows it again once this grows.
    opened: u64,
    /// Taken off every screen, and kept for the user to open again.
    #[serde(default)]
    closed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Kept {
    identity: AgentIdentity,
    board: Board,
}

/// What a page asks of a board. Each names its target, so one sent twice changes nothing more.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Act {
    Open,
    Close,
    View { view: usize },
    Step { view: usize, step: usize },
    Check { view: usize, item: usize, on: bool },
    Toggle { view: usize, key: String, on: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Said {
    Next,
    Back,
    Repeat,
    Open,
    Close,
    Step(usize),
    View(usize),
    Read(usize),
}

// ---- What agents send ----

#[derive(Deserialize)]
#[serde(untagged)]
enum ItemIn {
    Text(String),
    Full {
        text: String,
        #[serde(default)]
        detail: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewIn {
    name: String,
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(default)]
    items: Vec<ItemIn>,
    #[serde(default)]
    html: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShowIn {
    title: String,
    views: Vec<ViewIn>,
    #[serde(default)]
    layout: Layout,
}

/// A tick on a checklist's item, or a toggle on a canvas.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkIn {
    view: String,
    #[serde(default)]
    item: Option<usize>,
    #[serde(default)]
    key: Option<String>,
    on: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FocusIn {
    view: String,
    #[serde(default)]
    item: Option<usize>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetIn {
    view: String,
    values: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateIn {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    views: Vec<ViewIn>,
    #[serde(default)]
    open: bool,
    #[serde(default)]
    show: Option<String>,
    #[serde(default)]
    step: Option<usize>,
    #[serde(default)]
    remove: Vec<String>,
    #[serde(default)]
    layout: Option<Layout>,
    #[serde(default)]
    mark: Vec<MarkIn>,
    #[serde(default)]
    focus: Option<FocusIn>,
    #[serde(default)]
    set: Vec<SetIn>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadIn {
    #[serde(default)]
    html: bool,
}

/// One line of plain text, or why it cannot be shown.
fn line(what: &str, text: &str, max: usize) -> Result<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.is_empty() {
        bail!("{what} is empty.");
    }
    if text.chars().count() > max {
        bail!("{what} is longer than {max} characters: split or shorten it.");
    }
    Ok(text)
}

impl ViewIn {
    /// The view to show; `rev` names its HTML, if it has any.
    fn check(self, rev: u64) -> Result<View> {
        let name = line("A view's name", &self.name, MAX_NAME)?;
        if words(&name).is_empty() {
            bail!("A view's name needs letters or digits, as the owner says it aloud.");
        }
        if fixed(&words(&name)).is_some() {
            bail!(
                "\"{name}\" is a word that moves through the steps: name the view something else."
            );
        }
        let canvas = match (self.kind, self.html) {
            (Kind::Canvas, Some(html)) if html.len() <= MAX_HTML && !html.trim().is_empty() => {
                Some(Canvas {
                    html: html.into(),
                    rev,
                    on: BTreeSet::new(),
                    values: BTreeMap::new(),
                })
            }
            (Kind::Canvas, _) => {
                bail!("The canvas \"{name}\" needs html, at most {MAX_HTML} bytes.")
            }
            (_, Some(_)) => bail!("Only a view of type canvas takes html."),
            (_, None) => None,
        };
        if (self.items.is_empty() && canvas.is_none()) || self.items.len() > MAX_ITEMS {
            bail!("The view \"{name}\" needs 1 to {MAX_ITEMS} items.");
        }
        let items = self
            .items
            .into_iter()
            .map(|item| {
                let (text, detail) = match item {
                    ItemIn::Text(text) => (text, None),
                    ItemIn::Full { text, detail } => (text, detail),
                };
                Ok(Item {
                    text: line("An item's text", &text, MAX_TEXT)?,
                    detail: detail
                        .filter(|d| !d.trim().is_empty())
                        .map(|d| line("An item's detail", &d, MAX_TEXT))
                        .transpose()?,
                    done: false,
                })
            })
            .collect::<Result<_>>()?;
        Ok(View {
            name,
            kind: self.kind,
            items,
            at: 0,
            canvas,
        })
    }
}

fn check_views(views: &[View]) -> Result<()> {
    if views.is_empty() || views.len() > MAX_VIEWS {
        bail!("A board has 1 to {MAX_VIEWS} views.");
    }
    for (i, v) in views.iter().enumerate() {
        if v.items.is_empty()
            && v.canvas
                .as_ref()
                .is_some_and(|c| c.html.contains("data-stop"))
        {
            bail!("\"{}\" has data-stop: give it one item per stop.", v.name);
        }
        if views[..i].iter().any(|o| words(&o.name) == words(&v.name)) {
            bail!("Two views are named \"{}\".", v.name);
        }
    }
    Ok(())
}

// ---- What the user says ----

/// Text as the voice service compares it: lowercase words, one space apart.
fn words(text: &str) -> String {
    text.to_lowercase()
        .replace('’', "'")
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '\''))
        .map(|w| w.trim_matches('\''))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

const NUMBERS: [&str; 20] = [
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
];

const NEXT: &[&str] = &["next", "next step", "next one", "go next", "what's next"];
const BACK: &[&str] = &[
    "back",
    "go back",
    "previous",
    "previous step",
    "back a step",
];
const REPEAT: &[&str] = &[
    "repeat",
    "repeat that",
    "repeat the step",
    "say that again",
    "read that again",
    "read it again",
    "read it",
];

/// An item as Jarvis reads it.
fn spoken(item: &Item) -> String {
    let mut said = item.text.clone();
    if let Some(detail) = &item.detail {
        if !said.ends_with(['.', '!', '?']) {
            said.push('.');
        }
        said.push(' ');
        said.push_str(detail);
    }
    said
}

const OPEN: &[&str] = &[
    "open the board",
    "open board",
    "reopen the board",
    "show the board",
    "show me the board",
    "bring back the board",
    "bring the board back",
];
const CLOSE: &[&str] = &["close the board", "close board", "hide the board"];

/// The words that work on every board.
fn fixed(said: &str) -> Option<Said> {
    [
        (NEXT, Said::Next),
        (BACK, Said::Back),
        (REPEAT, Said::Repeat),
        (OPEN, Said::Open),
        (CLOSE, Said::Close),
    ]
    .into_iter()
    .find_map(|(phrases, what)| phrases.contains(&said).then_some(what))
}

impl View {
    /// Whether "next" moves through it: steps, or a canvas with stops.
    fn walks(&self) -> bool {
        self.kind != Kind::Checklist && !self.items.is_empty()
    }
}

impl Canvas {
    fn turn(&mut self, key: &str, on: bool) -> Result<()> {
        let key = line("A key", key, MAX_KEY)?;
        if on && self.on.len() >= MAX_KEYS {
            bail!("A canvas keeps at most {MAX_KEYS} toggles.");
        }
        if on {
            self.on.insert(key);
        } else {
            self.on.remove(&key);
        }
        Ok(())
    }
}

impl Board {
    fn named(&self, name: &str) -> Result<usize> {
        self.views
            .iter()
            .position(|v| words(&v.name) == words(name))
            .with_context(|| format!("There is no view named \"{name}\"."))
    }

    /// The view of steps the words are about: the one shown last, else the first.
    fn steps(&self) -> Option<usize> {
        let is_steps = |v: &View| v.walks();
        if self.views.get(self.steps).is_some_and(is_steps) {
            return Some(self.steps);
        }
        self.views.iter().position(is_steps)
    }

    fn go(&mut self, view: usize) {
        self.view = view;
        if self.views[view].walks() {
            self.steps = view;
        }
    }

    /// Everything the user can say to this board, each a whole utterance.
    fn phrases(&self) -> Vec<(String, Said)> {
        let mut out: Vec<(String, Said)> = Vec::new();
        let mut add = |phrase: String, what: Said| {
            if !out.iter().any(|(p, _)| *p == phrase) {
                out.push((phrase, what));
            }
        };
        for p in OPEN {
            add((*p).to_string(), Said::Open);
        }
        // Nothing moves out of sight.
        if self.closed {
            return out;
        }
        for p in CLOSE {
            add((*p).to_string(), Said::Close);
        }
        let steps = self.steps();
        for (phrases, what) in [
            (NEXT, Said::Next),
            (BACK, Said::Back),
            (REPEAT, Said::Repeat),
        ] {
            if steps.is_some() || what == Said::Repeat {
                for p in phrases {
                    add((*p).to_string(), what);
                }
            }
        }
        for (i, v) in self.views.iter().enumerate() {
            let name = words(&v.name);
            for lead in ["", "show ", "show the ", "show me the ", "go to the "] {
                add(format!("{lead}{name}"), Said::View(i));
            }
            for lead in ["read ", "read the ", "read me the "] {
                add(format!("{lead}{name}"), Said::Read(i));
            }
        }
        for n in 0..steps.map_or(0, |i| self.views[i].items.len()) {
            let digits = (n + 1).to_string();
            for number in NUMBERS.get(n).copied().into_iter().chain([digits.as_str()]) {
                add(format!("step {number}"), Said::Step(n));
                add(format!("go to step {number}"), Said::Step(n));
            }
        }
        out
    }

    /// Reads a view aloud: the step shown, or what is left of a checklist.
    fn read(&self, view: usize) -> String {
        let v = &self.views[view];
        match v.kind {
            Kind::Canvas => v.items.get(v.at).map(spoken).unwrap_or_default(),
            Kind::Steps => {
                format!(
                    "Step {} of {}. {}",
                    v.at + 1,
                    v.items.len(),
                    spoken(&v.items[v.at])
                )
            }
            Kind::Checklist => {
                let left: Vec<&str> = v
                    .items
                    .iter()
                    .filter(|i| !i.done)
                    .map(|i| i.text.trim_end_matches('.'))
                    .collect();
                if left.is_empty() {
                    "Everything is ticked.".into()
                } else {
                    format!("{}.", left.join(". "))
                }
            }
        }
    }

    /// Does what the user said, and returns what to say back: empty when the screen says it.
    fn say(&mut self, said: Said) -> String {
        let shown = self.view;
        if let (Said::Next | Said::Back | Said::Step(_), Some(i)) = (said, self.steps()) {
            self.go(i);
            let v = &mut self.views[i];
            match said {
                Said::Step(n) => v.at = n.min(v.items.len() - 1),
                // From another view, the first word only comes back to the step left at.
                _ if shown != i => {}
                Said::Next if v.at + 1 >= v.items.len() => return "That was the last step.".into(),
                Said::Next => v.at += 1,
                _ if v.at == 0 => return "This is the first step.".into(),
                _ => v.at -= 1,
            }
            return self.read(i);
        }
        match said {
            Said::Repeat => self.read(self.view),
            Said::Read(i) => {
                self.go(i);
                self.read(i)
            }
            Said::View(i) => {
                self.go(i);
                match self.views[i].kind {
                    Kind::Steps => self.read(i),
                    Kind::Checklist | Kind::Canvas => String::new(),
                }
            }
            Said::Open | Said::Close => {
                self.closed = said == Said::Close;
                String::new()
            }
            Said::Next | Said::Back | Said::Step(_) => String::new(),
        }
    }

    /// Puts a view in, over one of the same name: its step and its ticks stay.
    fn put(&mut self, mut new: View) {
        let Some(i) = self
            .views
            .iter()
            .position(|v| words(&v.name) == words(&new.name))
        else {
            self.views.push(new);
            return;
        };
        let old = &self.views[i];
        if let (Some(new), Some(old)) = (&mut new.canvas, &old.canvas) {
            new.on = old.on.clone();
            new.values = old.values.clone();
        }
        if new.canvas.is_some() && old.canvas.is_some() && new.items.is_empty() {
            new.items = old.items.clone();
        }
        new.at = old.at.min(new.items.len().saturating_sub(1));
        // Each tick goes to one item, so a line that is listed twice is not ticked twice.
        let mut ticked: Vec<&str> = old
            .items
            .iter()
            .filter(|o| o.done && new.kind == Kind::Checklist)
            .map(|o| o.text.as_str())
            .collect();
        for item in &mut new.items {
            if let Some(i) = ticked.iter().position(|t| *t == item.text) {
                ticked.swap_remove(i);
                item.done = true;
            }
        }
        self.views[i] = new;
    }

    /// What an agent reads of its board, its canvases' HTML only when asked for.
    fn told(&self, html: bool) -> Value {
        let views: Vec<Value> = self
            .views
            .iter()
            .map(|v| {
                let mut view = json!({"name": v.name, "type": v.kind, "items": v.items});
                if v.walks() {
                    view["current_step"] = json!(v.at + 1);
                }
                if let Some(c) = &v.canvas {
                    view["toggled_on"] = json!(c.on);
                    view["values"] = json!(c.values);
                    if html {
                        view["html"] = json!(c.html);
                    }
                }
                view
            })
            .collect();
        json!({
            "title": self.title,
            "layout": self.layout,
            "closed_by_owner_or_you": self.closed,
            "showing": self.views[self.view].name,
            "views": views,
        })
    }

    /// The board for a page, without the HTML of the canvases it has already, whose names are in
    /// `sent`; those of the canvases shown now are left there.
    pub fn for_page(&self, sent: &mut Vec<u64>) -> Value {
        let mut light = self.clone();
        for c in light.views.iter_mut().filter_map(|v| v.canvas.as_mut()) {
            if sent.contains(&c.rev) {
                c.html = "".into();
            }
        }
        let mut out = json!(light);
        let mut now = Vec::new();
        for (i, c) in self.views.iter().enumerate() {
            let Some(c) = &c.canvas else { continue };
            if sent.contains(&c.rev) {
                out["views"][i]["canvas"]["html"] = Value::Null;
            }
            now.push(c.rev);
        }
        *sent = now;
        out
    }

    /// Whether a saved board can be shown: every index is inside it.
    fn sound(&self) -> bool {
        check_views(&self.views).is_ok()
            && self.view < self.views.len()
            && self.views.iter().all(|v| {
                v.at < v.items.len().max(1) && (v.kind == Kind::Canvas) == v.canvas.is_some()
            })
    }
}

// ---- All the boards ----

#[derive(Default)]
struct Inner {
    boards: BTreeMap<String, Kept>,
    missing_since: HashMap<String, Instant>,
    last_id: u64,
}

/// How long the file waits for the next change, so a run of taps is one write.
const SAVE_WAIT: Duration = Duration::from_millis(300);

type Saved = BTreeMap<String, Kept>;

/// The boards' file. A thread of its own writes it, only while there is something to write, so no
/// tap or spoken word waits for the disk.
struct File {
    path: PathBuf,
    /// The newest boards not yet written, and whether the thread runs.
    waiting: Mutex<(Option<Saved>, bool)>,
}

impl File {
    fn lock(&self) -> MutexGuard<'_, (Option<Saved>, bool)> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(self: &Arc<Self>, boards: Saved) {
        let mut waiting = self.lock();
        waiting.0 = Some(boards);
        if std::mem::replace(&mut waiting.1, true) {
            return;
        }
        let file = self.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(SAVE_WAIT);
                let mut waiting = file.lock();
                let Some(boards) = waiting.0.take() else {
                    waiting.1 = false;
                    return;
                };
                drop(waiting);
                let written = serde_json::to_vec(&boards)
                    .map_err(anyhow::Error::from)
                    .and_then(|bytes| crate::store::write_private(&file.path, &bytes));
                if let Err(e) = written {
                    tracing::warn!("could not save the boards: {e:#}");
                }
            }
        });
    }
}

pub struct Boards {
    file: Arc<File>,
    inner: Mutex<Inner>,
    /// Counts every change, for Jarvis.
    pub changed: watch::Sender<u64>,
    pub screens: Arc<screens::Screens>,
    /// Wakes the chat pages of a pane.
    chats: broadcast::Sender<String>,
}

impl Boards {
    pub fn open(path: &Path, chats: broadcast::Sender<String>) -> Self {
        let mut boards: BTreeMap<String, Kept> = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("could not read {}: {e}", path.display());
                BTreeMap::new()
            }),
            Err(_) => BTreeMap::new(),
        };
        boards.retain(|_, k| k.board.sound());
        Boards {
            file: Arc::new(File {
                path: path.to_path_buf(),
                waiting: Mutex::default(),
            }),
            inner: Mutex::new(Inner {
                boards,
                ..Inner::default()
            }),
            changed: watch::Sender::new(0),
            screens: Arc::default(),
            chats,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tells the pages and Jarvis about the change to `panes`, and saves the boards.
    fn moved(&self, inner: MutexGuard<'_, Inner>, panes: &[&str]) {
        // Queued under the lock, so the newest boards are the last written.
        self.file.save(inner.boards.clone());
        drop(inner);
        self.changed.send_modify(|n| *n += 1);
        for pane in panes {
            let _ = self.chats.send((*pane).to_string());
        }
    }

    /// Changes a pane's board; writes and tells nobody when nothing changed.
    fn edit<T>(&self, pane: &str, f: impl FnOnce(&mut Board) -> Result<T>) -> Result<T> {
        let mut inner = self.lock();
        let kept = inner
            .boards
            .get_mut(pane)
            .context("There is no board: none was shown.")?;
        let mut next = kept.board.clone();
        let out = f(&mut next)?;
        if next != kept.board {
            kept.board = next;
            self.moved(inner, &[pane]);
        }
        Ok(out)
    }

    /// A pane's board, as its chat page gets it.
    pub fn board(&self, pane: &str) -> Option<Board> {
        self.lock().boards.get(pane).map(|k| k.board.clone())
    }

    /// The phrases Jarvis listens for while he is attached to `pane`.
    pub fn phrases(&self, pane: &str) -> Vec<String> {
        self.lock()
            .boards
            .get(pane)
            .map(|k| k.board.phrases().into_iter().map(|(p, _)| p).collect())
            .unwrap_or_default()
    }

    /// Does what the user said to a pane's board; returns what to say back.
    pub fn said(&self, pane: &str, phrase: &str) -> Result<String> {
        self.edit(pane, |board| {
            let said = board
                .phrases()
                .into_iter()
                .find_map(|(p, what)| (p == phrase).then_some(what))
                .context("The board has no such words.")?;
            // A page that put the board aside shows it again.
            board.opened += 1;
            Ok(board.say(said))
        })
    }

    /// Does what a page asked, unless the board it showed is gone.
    pub fn act(&self, pane: &str, id: u64, act: Act) {
        let _ = self.edit(pane, |b| {
            // The agent may have shown another since this page drew it.
            if b.id != id {
                return Ok(());
            }
            match act {
                Act::Open => {
                    b.closed = false;
                    b.opened += 1;
                }
                Act::Close => b.closed = true,
                Act::View { view } if view < b.views.len() => b.go(view),
                Act::Step { view, step } => {
                    if let Some(v) = b.views.get_mut(view)
                        && v.walks()
                        && step < v.items.len()
                    {
                        v.at = step;
                        b.go(view);
                    }
                }
                Act::Check { view, item, on } => {
                    if let Some(v) = b.views.get_mut(view)
                        && v.kind == Kind::Checklist
                        && let Some(i) = v.items.get_mut(item)
                    {
                        i.done = on;
                    }
                }
                Act::Toggle { view, key, on } => {
                    if let Some(c) = b.views.get_mut(view).and_then(|v| v.canvas.as_mut()) {
                        c.turn(&key, on)?;
                    }
                }
                Act::View { .. } => {}
            }
            Ok(())
        });
    }

    /// Drops the boards whose pane is gone or whose agent is another process now.
    /// `agent_in` gives the agent running in a pane now.
    pub fn observe(&self, agent_in: impl Fn(&str) -> Option<AgentIdentity>) {
        let mut inner = self.lock();
        if inner.boards.is_empty() {
            return;
        }
        let Inner {
            boards,
            missing_since,
            ..
        } = &mut *inner;
        let mut gone = Vec::new();
        for (pane, kept) in boards.iter() {
            match agent_in(pane) {
                Some(agent) if agent != kept.identity => gone.push(pane.clone()),
                Some(_) => {
                    missing_since.remove(pane);
                }
                None => {
                    let since = missing_since
                        .entry(pane.clone())
                        .or_insert_with(Instant::now);
                    if since.elapsed() > GONE_AFTER {
                        gone.push(pane.clone());
                    }
                }
            }
        }
        for pane in &gone {
            boards.remove(pane);
            missing_since.remove(pane);
        }
        if !gone.is_empty() {
            let gone: Vec<&str> = gone.iter().map(String::as_str).collect();
            self.moved(inner, &gone);
        }
    }

    // ---- The agents' tools ----

    /// Runs a board tool for the agent in `pane`; what it is told.
    pub fn call(
        &self,
        pane: &str,
        identity: &AgentIdentity,
        tool: &str,
        args: Value,
    ) -> Result<Value> {
        // A program that outlived its agent has no say over the next agent's board.
        let theirs = self
            .lock()
            .boards
            .get(pane)
            .is_some_and(|k| k.identity != *identity);
        if theirs && tool != "board_show" {
            bail!("There is no board of yours.");
        }
        match tool {
            "board_show" => {
                let args: ShowIn = serde_json::from_value(args)?;
                self.show(pane, identity, args)
            }
            "board_update" => {
                let args: UpdateIn = serde_json::from_value(args)?;
                self.update(pane, args)
            }
            "board_read" => {
                let args: ReadIn = serde_json::from_value(args)?;
                Ok(self
                    .board(pane)
                    .map_or_else(|| json!({"board": null}), |b| b.told(args.html)))
            }
            "board_close" => {
                self.edit(pane, |b| {
                    b.closed = true;
                    Ok(())
                })?;
                Ok(json!({"note": "Closed. The owner can open it again."}))
            }
            _ => bail!("There is no tool named {tool}."),
        }
    }

    /// Runs a tool for the agent in `pane`, and tells it of the screens the board is on. A new
    /// canvas is given a moment to be drawn, so the agent hears how it came out.
    pub async fn answer(
        &self,
        pane: &str,
        identity: &AgentIdentity,
        name: &str,
        args: Value,
    ) -> Result<String> {
        let revs = |b: Option<Board>| -> Vec<u64> {
            let views = b.map(|b| b.views).unwrap_or_default();
            views
                .iter()
                .filter_map(|v| Some(v.canvas.as_ref()?.rev))
                .collect()
        };
        let before = revs(self.board(pane));
        let mut told = self.call(pane, identity, name, args)?;
        let now = revs(self.board(pane));
        if now.iter().any(|rev| !before.contains(rev)) {
            self.screens.drawn(pane, &now).await;
        }
        told["screens"] = self.screens.told(pane, &now);
        Ok(told.to_string())
    }

    /// A number no board or canvas had before, with room after it for each view of a call.
    fn next_id(&self) -> u64 {
        let mut inner = self.lock();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
        inner.last_id = now.max(inner.last_id + 1 + MAX_VIEWS as u64);
        inner.last_id
    }

    fn show(&self, pane: &str, identity: &AgentIdentity, args: ShowIn) -> Result<Value> {
        let title = line("The title", &args.title, MAX_TITLE)?;
        let rev = self.next_id();
        let views = args
            .views
            .into_iter()
            .zip(rev..)
            .map(|(v, rev)| v.check(rev))
            .collect::<Result<Vec<_>>>()?;
        check_views(&views)?;
        let mut inner = self.lock();
        let board = Board {
            id: rev,
            title,
            views,
            view: 0,
            steps: 0,
            layout: args.layout,
            focus: None,
            opened: 1,
            closed: false,
        };
        inner.boards.insert(
            pane.to_string(),
            Kept {
                identity: identity.clone(),
                board,
            },
        );
        inner.missing_since.remove(pane);
        self.moved(inner, &[pane]);
        Ok(
            json!({"note": "Shown. Check in screens how it came out, and fix what does not fit. Then keep \
            driving it, without asking. Keep your reply short and do not repeat the board in it."}),
        )
    }

    fn update(&self, pane: &str, args: UpdateIn) -> Result<Value> {
        let title = args
            .title
            .map(|t| line("The title", &t, MAX_TITLE))
            .transpose()?;
        let rev = self.next_id();
        let views = args
            .views
            .into_iter()
            .zip(rev..)
            .map(|(v, rev)| v.check(rev))
            .collect::<Result<Vec<_>>>()?;
        self.edit(pane, |b| {
            if b.closed && !args.open {
                bail!("The board is closed. Give open: true only if the owner asks for it back.");
            }
            b.closed = false;
            for name in &args.remove {
                let i = b.named(name)?;
                b.views.remove(i);
                let shift = |at: &mut usize| *at -= usize::from(*at > i);
                shift(&mut b.view);
                shift(&mut b.steps);
                b.focus = None;
            }
            if let Some(title) = title {
                b.title = title;
            }
            for v in views {
                b.put(v);
            }
            check_views(&b.views)?;
            b.view = b.view.min(b.views.len() - 1);
            if let Some(layout) = args.layout {
                b.layout = layout;
            }
            for mark in args.mark {
                let i = b.named(&mark.view)?;
                let v = &mut b.views[i];
                match (&mut v.canvas, mark.key, mark.item) {
                    (Some(c), Some(key), None) => c.turn(&key, mark.on)?,
                    (None, None, Some(n)) if v.kind == Kind::Checklist => {
                        let count = v.items.len();
                        v.items
                            .get_mut(n.wrapping_sub(1))
                            .with_context(|| format!("\"{}\" has items 1 to {count}.", v.name))?
                            .done = mark.on;
                    }
                    _ => bail!("Mark a checklist by item, and a canvas by key."),
                }
            }
            for set in args.set {
                let i = b.named(&set.view)?;
                let c = b.views[i].canvas.as_mut();
                let c = c.context("Only a canvas has values.")?;
                for (key, text) in set.values {
                    let text = line("A value", &text, MAX_TEXT)?;
                    c.values.insert(line("A key", &key, MAX_KEY)?, text);
                }
                if c.values.len() > MAX_KEYS {
                    bail!("A canvas keeps at most {MAX_KEYS} values.");
                }
            }
            let moves =
                args.open || args.show.is_some() || args.step.is_some() || args.focus.is_some();
            b.opened += u64::from(moves);
            if let Some(name) = args.show {
                let i = b.named(&name)?;
                b.go(i);
            }
            if let Some(step) = args.step {
                let i = b.steps().context("The board has no steps.")?;
                let v = &mut b.views[i];
                if step == 0 || step > v.items.len() {
                    bail!("\"{}\" has steps 1 to {}.", v.name, v.items.len());
                }
                v.at = step - 1;
                b.go(i);
            }
            if let Some(f) = args.focus {
                let view = b.named(&f.view)?;
                let v = &b.views[view];
                let target = match (v.kind, f.item, f.id) {
                    (Kind::Checklist, Some(n), None) if (1..=v.items.len()).contains(&n) => {
                        n.to_string()
                    }
                    (Kind::Canvas, None, Some(id)) => line("An id", &id, MAX_KEY)?,
                    _ => bail!("Point at a checklist's item by number, or a canvas's data-id."),
                };
                b.go(view);
                let n = b.opened;
                b.focus = Some(Focus { view, target, n });
            }
            Ok(b.told(false))
        })
    }
}

/// The board tools, as `tools/list` gives them. `meta` is what the agent's plugin wants on them.
pub fn tools(meta: Option<Value>) -> Vec<Value> {
    let views = json!({
        "type": "array",
        "maxItems": MAX_VIEWS,
        "items": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "maxLength": MAX_NAME, "description": "One or two plain words; the owner says it aloud to go there."},
                "type": {"type": "string", "enum": ["canvas", "steps", "checklist"], "description": "canvas: your own design. steps, checklist: plain lists that mobimux draws."},
                "html": {"type": "string", "description": "A canvas's HTML, with its <style>."},
                "items": {
                    "type": "array",
                    "maxItems": MAX_ITEMS,
                    "description": "The steps or the list. On a canvas: what is read aloud at stop 1, 2, 3…, one for each data-stop.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "text": {"type": "string", "maxLength": MAX_TEXT, "description": "Plain text, without a number. For a step: one action, with its exact amounts."},
                            "detail": {"type": "string", "maxLength": MAX_TEXT, "description": "Smaller text below: why, or how to tell it is done."},
                        },
                        "required": ["text"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["name", "type"],
            "additionalProperties": false,
        },
    });
    let layout = json!({"type": "string", "enum": ["auto", "single", "split"], "description": "auto: two views side by side on a wide screen, else one at a time. split: every view at once, stacked on a phone. single: one at a time."});
    let name = json!({"type": "string", "description": "A view's name."});
    let tool = |name: &str, about: &str, input: Value, reads: bool| {
        let mut tool = json!({
            "name": name,
            "description": about,
            "inputSchema": input,
            "annotations": {"readOnlyHint": reads, "destructiveHint": false, "openWorldHint": false},
        });
        if let Some(meta) = &meta {
            tool["_meta"] = meta.clone();
        }
        tool
    };
    vec![
        tool(
            "board_show",
            DESIGN,
            json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "maxLength": MAX_TITLE},
                    "views": views,
                    "layout": layout,
                },
                "required": ["title", "views"],
                "additionalProperties": false,
            }),
            false,
        ),
        tool(
            "board_update",
            "Works the board on the owner's screen: go to a view or step, tick and toggle, point at something (it scrolls there and flashes), change live values, rearrange, or redesign a view. Use it unasked, whenever what they say or do makes another view, step or mark the right one. A view given here replaces the one of the same name, keeping their step, ticks and toggles, or is added. Everything in one call shows at once. Fails while the board is closed, unless open is true.",
            json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "maxLength": MAX_TITLE},
                    "views": views,
                    "remove": {"type": "array", "items": name, "description": "Views to take away."},
                    "layout": layout,
                    "open": {"type": "boolean", "description": "Brings back a closed board as it was. Only when the owner asks for it."},
                    "show": {"type": "string", "description": "The view to go to."},
                    "step": {"type": "integer", "minimum": 1, "description": "The step or stop to go to."},
                    "mark": {
                        "type": "array",
                        "description": "Ticks a checklist's item (item, from 1) or a canvas's data-toggle (key).",
                        "items": {
                            "type": "object",
                            "properties": {"view": name, "item": {"type": "integer", "minimum": 1}, "key": {"type": "string"}, "on": {"type": "boolean"}},
                            "required": ["view", "on"],
                            "additionalProperties": false,
                        },
                    },
                    "focus": {
                        "type": "object",
                        "description": "Scrolls to a checklist's item (item, from 1) or a canvas's data-id (id), and flashes it.",
                        "properties": {"view": name, "item": {"type": "integer", "minimum": 1}, "id": {"type": "string"}},
                        "required": ["view"],
                        "additionalProperties": false,
                    },
                    "set": {
                        "type": "array",
                        "description": "New text for a canvas's data-value elements, by key.",
                        "items": {
                            "type": "object",
                            "properties": {"view": name, "values": {"type": "object", "additionalProperties": {"type": "string"}}},
                            "required": ["view", "values"],
                            "additionalProperties": false,
                        },
                    },
                },
                "additionalProperties": false,
            }),
            false,
        ),
        tool(
            "board_read",
            "Reads what the owner has on the board now: the view and step they are at, their ticks and toggles. They tap and speak to it without you, so read it first whenever they write to you while a board is up.",
            json!({
                "type": "object",
                "properties": {"html": {"type": "boolean", "description": "Also the canvases' HTML, to change a design you no longer have."}},
                "additionalProperties": false,
            }),
            true,
        ),
        tool(
            "board_close",
            "Takes the board off the screen, once what it was for is over. The owner can open it again.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: AgentIdentity = AgentIdentity::Process { pid: 7, start: 1 };

    /// A test's folder, removed once its boards are written, or the write would make it again.
    struct Dir(PathBuf, Vec<Arc<File>>);

    impl Drop for Dir {
        fn drop(&mut self) {
            self.1.iter().for_each(|f| written(f));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn written(file: &File) {
        crate::testutil::until_sync(Duration::from_secs(5), || !file.lock().1);
    }

    fn boards(name: &str) -> (Boards, Dir) {
        let dir = std::env::temp_dir().join(format!("mobimux-test-{name}-{}", std::process::id()));
        let (chats, _) = broadcast::channel(8);
        let b = Boards::open(&dir.join("boards.json"), chats);
        let file = b.file.clone();
        (b, Dir(dir, vec![file]))
    }

    fn soup() -> Value {
        json!({"title": "Garlic soup", "views": [
            {"name": "Ingredients", "type": "checklist", "items": ["3 cloves garlic", {"text": "1 tbsp oil"}]},
            {"name": "Steps", "type": "steps", "items": [
                {"text": "Chop the garlic", "detail": "Small pieces cook evenly."}, "Heat the oil.", "Fry it."]},
        ]})
    }

    #[test]
    fn words_walk_through_the_steps_and_stop_at_the_ends() {
        let (b, _dir) = boards("boards-walk");
        b.call("p", &ME, "board_show", soup()).unwrap();
        let say = |w: &str| b.said("p", w).unwrap();
        assert_eq!(
            say("next"),
            "Step 1 of 3. Chop the garlic. Small pieces cook evenly."
        );
        assert_eq!(say("back"), "This is the first step.");
        assert_eq!(say("next step"), "Step 2 of 3. Heat the oil.");
        // Looking at the ingredients keeps the place, and the next word only comes back to it.
        assert_eq!(say("show me the ingredients"), "");
        assert_eq!(b.board("p").unwrap().view, 0);
        assert_eq!(say("next"), "Step 2 of 3. Heat the oil.");
        assert_eq!(say("go to step three"), "Step 3 of 3. Fry it.");
        assert_eq!(say("next"), "That was the last step.");
        assert_eq!(
            say("step 1"),
            "Step 1 of 3. Chop the garlic. Small pieces cook evenly."
        );
        assert!(b.said("p", "step four").is_err());
        assert!(b.said("p", "next door").is_err());
    }

    #[test]
    fn a_checklist_is_read_without_what_is_ticked() {
        let (b, _dir) = boards("boards-read");
        b.call("p", &ME, "board_show", soup()).unwrap();
        let id = b.board("p").unwrap().id;
        assert_eq!(
            b.said("p", "read the ingredients").unwrap(),
            "3 cloves garlic. 1 tbsp oil."
        );
        b.act(
            "p",
            id,
            Act::Check {
                view: 0,
                item: 0,
                on: true,
            },
        );
        assert_eq!(b.said("p", "repeat").unwrap(), "1 tbsp oil.");
        b.act(
            "p",
            id,
            Act::Check {
                view: 0,
                item: 1,
                on: true,
            },
        );
        assert_eq!(b.said("p", "repeat").unwrap(), "Everything is ticked.");
    }

    #[test]
    fn a_canvas_keeps_its_state_over_a_redesign_and_is_sent_once() {
        let (b, _dir) = boards("boards-canvas");
        let canvas = |html: &str| json!({"name": "Trip", "type": "canvas", "html": html, "items": ["Leeds first.", "Then York."]});
        b.call(
            "p",
            &ME,
            "board_show",
            json!({"title": "T", "views": [canvas("<b>1</b>")]}),
        )
        .unwrap();
        let id = b.board("p").unwrap().id;
        assert_eq!(b.said("p", "next").unwrap(), "Then York.");
        assert_eq!(b.said("p", "trip").unwrap(), "");
        b.act(
            "p",
            id,
            Act::Toggle {
                view: 0,
                key: "hotel".into(),
                on: true,
            },
        );
        let mut sent = Vec::new();
        let page = b.board("p").unwrap().for_page(&mut sent);
        assert_eq!(page["views"][0]["canvas"]["html"], "<b>1</b>");
        let page = b.board("p").unwrap().for_page(&mut sent);
        assert_eq!(page["views"][0]["canvas"]["html"], Value::Null);
        assert_eq!(page["views"][0]["canvas"]["on"], json!(["hotel"]));

        let update = json!({"views": [canvas("<b>2</b>")], "set": [{"view": "trip", "values": {"cost": "£40"}}]});
        let told = b
            .call("p", &ME, "board_update", update)
            .unwrap()
            .to_string();
        assert!(told.contains("hotel") && told.contains("£40") && !told.contains("<b>"));
        let page = b.board("p").unwrap().for_page(&mut sent);
        assert_eq!(page["views"][0]["canvas"]["html"], "<b>2</b>");
        assert_eq!(page["views"][0]["at"], 1);
        assert!(
            b.call("p", &ME, "board_read", json!({"html": true}))
                .unwrap()
                .to_string()
                .contains("<b>2</b>")
        );
    }

    #[test]
    fn a_canvas_with_stops_has_an_item_for_each_and_keeps_them() {
        let (b, _dir) = boards("boards-stops");
        let html = "<p data-stop=1>a</p><p data-stop=2>b</p>";
        let show = |view: Value| {
            b.call(
                "p",
                &ME,
                "board_show",
                json!({"title": "T", "views": [view]}),
            )
        };
        assert!(show(json!({"name": "A", "type": "canvas", "html": html})).is_err());
        show(json!({"name": "A", "type": "canvas", "html": html, "items": ["a", "b"]})).unwrap();
        b.said("p", "next").unwrap();
        let redesign =
            json!({"views": [{"name": "A", "type": "canvas", "html": format!("<b>{html}</b>")}]});
        b.call("p", &ME, "board_update", redesign).unwrap();
        let v = &b.board("p").unwrap().views[0];
        assert_eq!((v.at, v.items.len()), (1, 2));
    }

    #[test]
    fn an_agent_ticks_points_and_rearranges_and_brings_the_board_back() {
        let (b, _dir) = boards("boards-drive");
        b.call("p", &ME, "board_show", soup()).unwrap();
        let update = |args: Value| b.call("p", &ME, "board_update", args);
        let opened = || b.board("p").unwrap().opened;
        update(
            json!({"mark": [{"view": "ingredients", "item": 2, "on": true}], "layout": "split"}),
        )
        .unwrap();
        assert!(b.board("p").unwrap().views[0].items[1].done);
        // Only a move brings back a board the user put aside.
        assert_eq!(opened(), 1);
        for n in 1..3 {
            update(json!({"focus": {"view": "ingredients", "item": 1}})).unwrap();
            let board = b.board("p").unwrap();
            assert_eq!((board.focus.unwrap().n, board.opened), (1 + n, 1 + n));
        }
        update(json!({"show": "steps", "remove": ["ingredients"]})).unwrap();
        let board = b.board("p").unwrap();
        assert_eq!((board.views.len(), board.view), (1, 0));
        assert!(board.sound());
        for bad in [
            json!({"remove": ["steps"]}),
            json!({"mark": [{"view": "steps", "item": 1, "on": true}]}),
            json!({"focus": {"view": "steps", "id": "x"}}),
            json!({"set": [{"view": "steps", "values": {"a": "b"}}]}),
        ] {
            assert!(update(bad).is_err());
        }
    }

    #[test]
    fn what_agents_are_told_is_not_cut_short() {
        // Some agents cut both at 4,096 characters, and the connections follow the instructions.
        assert!(INSTRUCTIONS.chars().count() < 3000);
        assert!(DESIGN.chars().count() < 4000);
        assert!(INSTRUCTIONS.lines().next().unwrap().contains("board_show"));
        for tool in tools(None) {
            assert!(tool["description"].as_str().unwrap().chars().count() < 4000);
        }
    }

    #[test]
    fn an_update_keeps_the_step_and_the_ticks() {
        let (b, _dir) = boards("boards-update");
        b.call("p", &ME, "board_show", soup()).unwrap();
        let id = b.board("p").unwrap().id;
        b.act(
            "p",
            id,
            Act::Check {
                view: 0,
                item: 0,
                on: true,
            },
        );
        b.act("p", id, Act::Step { view: 1, step: 2 });
        let changed = json!({"views": [
            {"name": "ingredients", "type": "checklist", "items": ["1 tbsp butter", "3 cloves garlic"]},
            {"name": "Steps", "type": "steps", "items": ["Chop.", "Fry in butter."]},
        ]});
        let told = b.call("p", &ME, "board_update", changed).unwrap();
        assert_eq!(told["views"][1]["current_step"], 2);
        let views = b.board("p").unwrap().views;
        assert_eq!(views.len(), 2);
        assert_eq!(
            views[0].items.iter().map(|i| i.done).collect::<Vec<_>>(),
            [false, true]
        );
        // A refused update changes nothing.
        let before = b.board("p");
        for bad in [
            json!({"title": "x", "step": 9}),
            json!({"title": "x", "show": "gravy"}),
            json!({"html": "<b>"}),
        ] {
            assert!(b.call("p", &ME, "board_update", bad).is_err());
        }
        assert_eq!(b.board("p"), before);
    }

    #[test]
    fn what_a_board_cannot_show_is_refused() {
        let (b, _dir) = boards("boards-refuse");
        let one = |name: &str, items: Value| json!({"title": "T", "views": [{"name": name, "type": "steps", "items": items}]});
        for bad in [
            one("Next", json!(["a"])),
            one("!!", json!(["a"])),
            one("Steps", json!([])),
            one("Steps", json!([" "])),
            one("Steps", json!(["a".repeat(MAX_TEXT + 1)])),
            one("Steps", json!(vec!["a"; MAX_ITEMS + 1])),
            json!({"title": "T", "views": []}),
            json!({"title": "T", "views": [{"name": "A", "type": "canvas"}]}),
            json!({"title": "T", "views": [{"name": "A", "type": "canvas", "html": "x".repeat(MAX_HTML + 1)}]}),
            json!({"title": "T", "views": [{"name": "A", "type": "steps", "items": ["a"], "html": "x"}]}),
        ] {
            assert!(b.call("p", &ME, "board_show", bad).is_err());
        }
        let mut twice = soup();
        twice["views"][1]["name"] = json!("ingredients");
        assert!(b.call("p", &ME, "board_show", twice).is_err());
        assert_eq!(b.board("p"), None);
    }

    #[test]
    fn a_closed_board_stays_closed_and_an_old_page_cannot_touch_a_new_one() {
        let (b, _dir) = boards("boards-close");
        b.call("p", &ME, "board_show", soup()).unwrap();
        let old = b.board("p").unwrap().id;
        b.call("p", &ME, "board_show", soup()).unwrap();
        b.act("p", old, Act::Close);
        let id = b.board("p").unwrap().id;
        assert_ne!(id, old);
        // Out of range, or the wrong kind of view: nothing moves.
        let before = b.board("p");
        b.act("p", id, Act::View { view: 9 });
        b.act("p", id, Act::Step { view: 1, step: 9 });
        b.act("p", id, Act::Step { view: 0, step: 1 });
        b.act(
            "p",
            id,
            Act::Check {
                view: 1,
                item: 0,
                on: true,
            },
        );
        assert_eq!(b.board("p"), before);
        // Closed, it is kept as it was, and only being asked for brings it back.
        b.said("p", "step two").unwrap();
        b.act("p", id, Act::Close);
        let update = |args: Value| b.call("p", &ME, "board_update", args);
        assert!(update(json!({"step": 1})).is_err());
        assert!(b.said("p", "next").is_err());
        assert!(b.phrases("p").contains(&"open the board".to_string()));
        b.act("p", id, Act::Open);
        let back = b.board("p").unwrap();
        assert!(!back.closed && back.views[1].at == 1);
        b.said("p", "close the board").unwrap();
        assert!(b.board("p").unwrap().closed);
        b.said("p", "open the board").unwrap();
        assert!(!b.board("p").unwrap().closed);
        b.call("p", &ME, "board_close", json!({})).unwrap();
        update(json!({"open": true})).unwrap();
        assert!(!b.board("p").unwrap().closed);
    }

    #[test]
    fn a_board_outlives_a_restart_but_not_its_agent() {
        let (b, mut dir) = boards("boards-restart");
        b.call("p", &ME, "board_show", soup()).unwrap();
        b.said("p", "step two").unwrap();
        written(&b.file);
        let (chats, _) = broadcast::channel(8);
        let again = Boards::open(&dir.0.join("boards.json"), chats);
        dir.1.push(again.file.clone());
        assert_eq!(again.board("p"), b.board("p"));
        // Not seen for a moment, as before the first scan, is not gone.
        again.observe(|_| None);
        assert!(again.board("p").is_some());
        again.observe(|_| Some(ME));
        assert!(again.lock().missing_since.is_empty());
        let long_ago = Instant::now().checked_sub(GONE_AFTER * 2).unwrap();
        again.lock().missing_since.insert("p".into(), long_ago);
        again.observe(|_| None);
        assert_eq!(again.board("p"), None);

        let other = AgentIdentity::Process { pid: 8, start: 2 };
        b.observe(|_| Some(ME));
        assert!(b.call("p", &other, "board_close", json!({})).is_err());
        assert!(b.board("p").is_some());
        b.observe(|_| Some(other.clone()));
        assert_eq!(b.board("p"), None);
    }

    #[test]
    fn next_comes_back_to_the_steps_shown_last() {
        let (b, _dir) = boards("boards-two");
        let two = json!({"title": "Pizza", "views": [
            {"name": "Dough", "type": "steps", "items": ["Mix.", "Knead."]},
            {"name": "Sauce", "type": "steps", "items": ["Simmer."]},
            {"name": "Cooks' notes", "type": "checklist", "items": ["Salt", "Salt"]},
        ]});
        b.call("p", &ME, "board_show", two).unwrap();
        b.said("p", "sauce").unwrap();
        b.said("p", "cooks notes").unwrap();
        assert_eq!(b.said("p", "next").unwrap(), "Step 1 of 1. Simmer.");
        let id = b.board("p").unwrap().id;
        b.act(
            "p",
            id,
            Act::Check {
                view: 2,
                item: 0,
                on: true,
            },
        );
        let same = json!({"views": [{"name": "cooks' notes", "type": "checklist", "items": ["Salt", "Salt"]}]});
        b.call("p", &ME, "board_update", same).unwrap();
        let ticks = b.board("p").unwrap().views[2]
            .items
            .iter()
            .filter(|i| i.done)
            .count();
        assert_eq!(ticks, 1);
    }
}
