//! State shared by the monitor and every browser connection.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Instant;

use tokio::sync::{Notify, watch};

use crate::actions::Ledger;
use crate::agents::{self, AgentPlugin};
use crate::auth::Auth;
use crate::monitor::{AgentRec, Outside, PaneRec, Tree};
use crate::push::Push;
use crate::queue::Queues;
use crate::store::Store;

pub struct App {
    pub uid: u32,
    pub hostname: String,
    pub plugins: Vec<Arc<dyn AgentPlugin>>,
    panes: RwLock<Arc<HashMap<String, PaneRec>>>,
    /// Agents outside tmux, kept apart from the panes so no action on a pane can reach them.
    outside: RwLock<Arc<Outside>>,
    /// The latest suggested next prompts of each conversation.
    suggestions: Mutex<crate::suggest::Cache>,
    /// The latest tree, as browsers see it.
    pub tree: watch::Sender<Arc<Tree>>,
    /// Asks the monitor to refresh now rather than at its next tick.
    pub refresh: Notify,
    /// What became of each browser's recent prompts: none is typed twice, or after it was taken
    /// back.
    pub prompts: Mutex<Ledger>,
    /// Prompts waiting for their agents to finish a turn.
    queues: Mutex<Queues>,
    /// The panes whose agents are being interrupted: a press meanwhile does nothing.
    pub interrupting: Mutex<HashSet<String>>,
    /// The background tasks mobimux stopped, by id. Their agents record them as failed (their
    /// process was ended), so mobimux says what happened. Forgotten on restart.
    pub stopped_tasks: Mutex<HashSet<String>>,
    /// Host names the server answers to, besides the loopback ones.
    pub allowed_hosts: Vec<String>,
    /// Whether requests from the public internet, through Tailscale Funnel, are answered.
    pub allow_funnel: bool,
    /// Labels and settings.
    pub store: Store,
    /// The address the server listens on, unless it does not (`--no-listen`).
    pub listen: Option<SocketAddr>,
    /// The relay phones reach mobimux through, when there is one.
    pub relay: Option<Arc<crate::relay::Relay>>,
    /// mobimux's own key, which every page's channel is sealed to.
    pub identity: crate::secure::Identity,
    pub started: Instant,
    /// Notifications on the user's phones, unless their key could not be set up.
    pub push: Option<Arc<Push>>,
    /// Passkeys and logins.
    pub auth: Arc<Auth>,
    /// Connections open now, and the last few that ended.
    pub devices: crate::devices::Devices,
}

/// How phones reach mobimux, and the key their channels are sealed to.
pub struct Net {
    pub allowed_hosts: Vec<String>,
    pub allow_funnel: bool,
    pub listen: Option<SocketAddr>,
    pub relay: Option<Arc<crate::relay::Relay>>,
    pub identity: crate::secure::Identity,
}

impl App {
    pub fn new(
        net: Net,
        store: Store,
        push: Option<Push>,
        auth: Arc<Auth>,
        devices: crate::devices::Devices,
    ) -> Arc<Self> {
        let Net {
            allowed_hosts,
            allow_funnel,
            listen,
            relay,
            identity,
        } = net;
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let hostname = hostname().unwrap_or_else(|| "localhost".into());
        let plugins = agents::registry();
        let (tree, _) = watch::channel(Arc::new(Tree::empty(&hostname, &plugins, &store)));
        Arc::new(App {
            uid,
            hostname,
            plugins,
            panes: RwLock::default(),
            outside: RwLock::default(),
            suggestions: Mutex::default(),
            tree,
            refresh: Notify::new(),
            prompts: Mutex::default(),
            // Saved beside the state file, so queued prompts outlive a restart.
            queues: Mutex::new(Queues::open(&store.path().with_file_name("queues.json"))),
            interrupting: Mutex::default(),
            stopped_tasks: Mutex::default(),
            allowed_hosts,
            allow_funnel,
            store,
            listen,
            relay,
            identity,
            started: Instant::now(),
            push: push.map(Arc::new),
            auth,
            devices,
        })
    }

    pub fn panes(&self) -> Arc<HashMap<String, PaneRec>> {
        self.panes.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn pane(&self, key: &str) -> Option<PaneRec> {
        self.panes().get(key).cloned()
    }

    /// An agent outside tmux, to read only.
    pub fn outside(&self, key: &str) -> Option<AgentRec> {
        self.outside
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    pub fn set_panes(&self, panes: HashMap<String, PaneRec>, outside: Outside) {
        *self.panes.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(panes);
        *self.outside.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(outside);
    }

    pub fn suggestions(&self) -> MutexGuard<'_, crate::suggest::Cache> {
        self.suggestions.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn queues(&self) -> MutexGuard<'_, Queues> {
        self.queues.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn plugin(&self, id: &str) -> Option<Arc<dyn AgentPlugin>> {
        self.plugins.iter().find(|p| p.id() == id).cloned()
    }
}

/// The machine's name.
fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer holds its length in bytes; gethostname NUL-ends what fits.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    (!name.is_empty()).then_some(name)
}
