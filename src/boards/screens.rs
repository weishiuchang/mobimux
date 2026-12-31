//! The screens a session's board is seen on, as their pages report them, so its agent can design
//! for the one in the user's hand and learn how its canvases came out there.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

/// How long an agent's call waits for a screen to draw its new canvas.
const DRAW_WAIT: Duration = Duration::from_millis(1500);
const MAX_SIDE: u32 = 20_000;
const MAX_WORD: usize = 40;
const MAX_LIST: usize = 12;
const MAX_FIX: usize = 200;
/// The most sessions whose last prompt is remembered.
const MAX_PROMPTED: usize = 64;

/// What a page says of its screen, in CSS pixels.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Report {
    /// Its model, or phone, tablet or computer.
    device: String,
    /// The board's room, between the chat's header and its composer.
    width: u32,
    height: u32,
    touch: bool,
    theme: String,
    text: u32,
    /// Whether the board covers the chat; false while it is put aside or there is none.
    showing: bool,
    /// The canvases it has, by `rev`, whether or not they are in sight.
    #[serde(default)]
    held: Vec<u64>,
    /// The canvases drawn now.
    #[serde(default)]
    canvases: Vec<Drawn>,
}

#[derive(Clone, Debug, Deserialize)]
struct Drawn {
    rev: u64,
    name: String,
    /// The room it has, and how large it came out.
    width: u32,
    height: u32,
    content_width: u32,
    content_height: u32,
    /// What the page would not show.
    #[serde(default)]
    removed: Vec<String>,
    /// What is hard to read or tap, as the page measured it.
    #[serde(default)]
    fix: Vec<String>,
}

struct Screen {
    pane: String,
    /// The login its page belongs to, which a new connection of the same device keeps.
    login: String,
    report: Report,
    since: Instant,
    jarvis: bool,
}

/// Where a session's latest prompt was sent from.
struct Prompted {
    login: String,
    report: Report,
    at: Instant,
}

#[derive(Default)]
struct Inner {
    screens: BTreeMap<u64, Screen>,
    next: u64,
    prompted: HashMap<String, Prompted>,
    /// Prompts, by seat, whose page has not said yet what screen it is on.
    waiting: HashMap<u64, (String, Instant)>,
}

#[derive(Default)]
pub struct Screens {
    inner: Mutex<Inner>,
    changed: watch::Sender<()>,
}

/// One page's place among the screens, given up when its connection ends.
pub struct Seat {
    screens: Arc<Screens>,
    id: u64,
    login: String,
    /// Whether Jarvis listens through this device.
    jarvis: AtomicBool,
}

fn short(word: &str) -> String {
    word.chars()
        .filter(|c| !c.is_control())
        .take(MAX_WORD)
        .collect()
}

impl Report {
    /// The report, with nothing in it larger than a screen's could be.
    fn bounded(mut self) -> Self {
        self.device = short(&self.device);
        self.theme = short(&self.theme);
        for n in [&mut self.width, &mut self.height, &mut self.text] {
            *n = (*n).min(MAX_SIDE);
        }
        self.held.truncate(super::MAX_VIEWS);
        self.canvases.truncate(super::MAX_VIEWS);
        for c in &mut self.canvases {
            c.name = c.name.chars().take(super::MAX_NAME).collect();
            c.removed.truncate(MAX_LIST);
            for r in &mut c.removed {
                *r = short(r);
            }
            c.fix.truncate(MAX_LIST);
            for f in &mut c.fix {
                *f = f
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_FIX)
                    .collect();
            }
        }
        self
    }

    fn told(&self) -> Value {
        json!({
            "device": self.device,
            "board_width": self.width,
            "board_height": self.height,
            "orientation": if self.width > self.height { "landscape" } else { "portrait" },
            "touch": self.touch,
            "theme": self.theme,
            "text_px": self.text,
        })
    }
}

impl Drawn {
    fn told(&self) -> Value {
        let mut out = json!({
            "view": self.name,
            "room": format!("{}x{}", self.width, self.height),
            "drawn": format!("{}x{}", self.content_width, self.content_height),
        });
        // A pixel or two is rounding.
        if self.content_width > self.width + 2 {
            out["problem"] = json!("Wider than the screen: it is cut off or scrolls sideways.");
        } else if self.content_height > self.height + 2 {
            out["scrolls"] = json!(true);
        }
        if !self.fix.is_empty() {
            out["to_fix"] = json!(self.fix);
        }
        if !self.removed.is_empty() {
            out["removed_as_not_allowed"] = json!(self.removed);
        }
        out
    }
}

impl Inner {
    /// The screens on `pane`'s chat, the one last prompted from first.
    fn on(&self, pane: &str) -> Vec<&Screen> {
        let prompted = self.prompted.get(pane);
        let mut on: Vec<&Screen> = self.screens.values().filter(|s| s.pane == pane).collect();
        on.sort_by_key(|s| {
            let theirs = prompted.is_some_and(|p| p.login == s.login);
            std::cmp::Reverse((theirs, s.since))
        });
        on
    }

    /// Records where a prompt came from, once its page has said what screen it is on: a page that
    /// comes back on line sends the prompts it kept first.
    fn settle(&mut self, seat: u64) {
        let (Some(s), Some((pane, at))) = (self.screens.get(&seat), self.waiting.get(&seat)) else {
            return;
        };
        if s.pane != *pane {
            return;
        }
        let now = Prompted {
            login: s.login.clone(),
            report: s.report.clone(),
            at: *at,
        };
        let pane = pane.clone();
        self.waiting.remove(&seat);
        // Another device may have prompted since.
        if self.prompted.get(&pane).is_some_and(|p| p.at > now.at) {
            return;
        }
        self.prompted.insert(pane, now);
        if self.prompted.len() > MAX_PROMPTED {
            let oldest = self.prompted.iter().min_by_key(|(_, p)| p.at);
            if let Some(oldest) = oldest.map(|(pane, _)| pane.clone()) {
                self.prompted.remove(&oldest);
            }
        }
    }
}

impl Screens {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn seat(self: &Arc<Self>, login: &str) -> Seat {
        let mut inner = self.lock();
        inner.next += 1;
        Seat {
            screens: self.clone(),
            id: inner.next,
            login: login.to_string(),
            jarvis: AtomicBool::new(false),
        }
    }

    /// What an agent is told of the screens on `pane`'s chat. The one in use is where the user sent
    /// their latest prompt from; it comes first. Only the canvases `revs` are the board's now.
    pub fn told(&self, pane: &str, revs: &[u64]) -> Value {
        let inner = self.lock();
        let prompted = inner.prompted.get(pane);
        let on = inner.on(pane);
        let here = prompted.is_some_and(|p| on.first().is_some_and(|s| p.login == s.login));
        let listed: Vec<Value> = on
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut out = s.report.told();
                out["in_use"] = json!(i == 0 && (here || prompted.is_none()));
                out["jarvis_listening_here"] = json!(s.jarvis);
                out["board_showing"] = json!(s.report.showing);
                out["canvases"] = s
                    .report
                    .canvases
                    .iter()
                    .filter(|c| revs.contains(&c.rev))
                    .map(Drawn::told)
                    .collect();
                out
            })
            .collect();
        let mut out = json!({ "on_now": listed });
        // The phone went back in a pocket, or its page shows something else.
        if let Some(p) = prompted.filter(|_| !here) {
            out["last_prompt_from_a_screen_now_off"] = p.report.told();
        }
        out
    }

    /// The user prompted `pane`'s agent from the page in `seat`, typed or through its Jarvis.
    pub fn prompted(&self, seat: u64, pane: &str) {
        let mut inner = self.lock();
        inner
            .waiting
            .insert(seat, (pane.to_string(), Instant::now()));
        inner.settle(seat);
    }

    /// Waits until the screen in use has the canvases `revs`, and has measured those in sight.
    pub async fn drawn(&self, pane: &str, revs: &[u64]) {
        let mut changed = self.changed.subscribe();
        let wait = async {
            loop {
                let there = self
                    .lock()
                    .on(pane)
                    .first()
                    .is_none_or(|s| revs.iter().all(|rev| s.report.held.contains(rev)));
                if there || changed.changed().await.is_err() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(DRAW_WAIT, wait).await;
    }
}

impl Seat {
    pub fn report(&self, pane: String, report: Report) {
        let report = report.bounded();
        let mut inner = self.screens.lock();
        match inner.screens.get_mut(&self.id) {
            Some(s) if s.pane == pane => s.report = report,
            _ => {
                let screen = Screen {
                    pane,
                    login: self.login.clone(),
                    report,
                    since: Instant::now(),
                    jarvis: self.jarvis.load(Ordering::Relaxed),
                };
                inner.screens.insert(self.id, screen);
            }
        }
        inner.settle(self.id);
        drop(inner);
        self.screens.changed.send_replace(());
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// The user prompted `pane`'s agent from this page.
    pub fn prompted(&self, pane: &str) {
        self.screens.prompted(self.id, pane);
    }

    /// Whether Jarvis listens through this screen's device.
    pub fn jarvis(&self, on: bool) {
        // Asked after every message, the microphone's included.
        if self.jarvis.swap(on, Ordering::Relaxed) == on {
            return;
        }
        if let Some(s) = self.screens.lock().screens.get_mut(&self.id) {
            s.jarvis = on;
        }
    }

    /// This page shows another chat than `pane`, or none.
    pub fn leave(&self, pane: Option<&str>) {
        let mut inner = self.screens.lock();
        let gone = |s: &Screen| Some(s.pane.as_str()) != pane;
        if !inner.screens.get(&self.id).is_some_and(gone) {
            return;
        }
        inner.screens.remove(&self.id);
        drop(inner);
        self.screens.changed.send_replace(());
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.leave(None);
        self.screens.lock().waiting.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(device: &str, width: u32) -> Report {
        serde_json::from_value(json!({
            "device": device, "width": width, "height": 600, "touch": true, "theme": "dark",
            "text": 20, "showing": true, "held": [5],
            "canvases": [{"rev": 5, "name": "Dish", "width": width, "height": 500,
                "content_width": 900, "content_height": 500, "removed": ["script"], "fix": ["Text cut off: \"x\""]}],
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn an_agent_hears_of_the_screen_in_use_first_and_of_what_did_not_fit() {
        let screens = Arc::new(Screens::default());
        let (phone, tablet) = (screens.seat("a"), screens.seat("b"));
        let other = screens.seat("c");
        phone.report("p".into(), report("Pixel", 400));
        tablet.report("p".into(), report("Tab", 1200));
        other.report("q".into(), report("Laptop", 1500));
        phone.prompted("p");
        let told = screens.told("p", &[5]);
        let on = told["on_now"].as_array().unwrap();
        assert_eq!(on.len(), 2);
        assert_eq!(
            (&on[0]["device"], &on[0]["in_use"]),
            (&json!("Pixel"), &json!(true))
        );
        assert!(on[0]["canvases"][0]["problem"].is_string());
        assert_eq!(
            on[0]["canvases"][0]["removed_as_not_allowed"],
            json!(["script"])
        );
        assert_eq!(on[0]["canvases"][0]["to_fix"][0], "Text cut off: \"x\"");
        assert_eq!(on[1]["orientation"], "landscape");
        assert!(on[1]["canvases"][0]["problem"].is_null());

        // Both see it, so neither wait runs its time out.
        let start = Instant::now();
        screens.drawn("p", &[5]).await;
        screens.drawn("nobody", &[5]).await;
        assert!(start.elapsed() < DRAW_WAIT);

        // The next prompt comes from the tablet, by voice, whatever is tapped on the phone.
        tablet.leave(Some("p"));
        tablet.jarvis(true);
        screens.prompted(tablet.id(), "p");
        // Measurements of a design since replaced are not passed off as the new one's.
        assert_eq!(screens.told("p", &[6])["on_now"][0]["canvases"], json!([]));
        assert_eq!(screens.told("p", &[5])["on_now"][0]["device"], "Tab");

        // Out of sight and back on a new connection, it is still the one.
        drop(tablet);
        let told = screens.told("p", &[5]);
        assert_eq!(told["on_now"][0]["in_use"], false);
        assert_eq!(told["last_prompt_from_a_screen_now_off"]["device"], "Tab");
        let tablet = screens.seat("b");
        // A prompt kept while off line comes before the page says what screen it is on.
        phone.prompted("p");
        tablet.prompted("p");
        tablet.report("p".into(), report("Tab", 800));
        phone.report("p".into(), report("Pixel", 410));
        let told = screens.told("p", &[5]);
        assert_eq!(
            (
                &told["on_now"][0]["board_width"],
                &told["on_now"][0]["in_use"]
            ),
            (&json!(800), &json!(true))
        );
    }
}
