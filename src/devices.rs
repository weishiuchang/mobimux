//! The devices connected to mobimux: each open WebSocket while it lasts, and the last few that
//! ended, for the connected devices page. Kept in `devices.json` beside the other state, so the
//! history outlives a restart; the open ones are only in memory, since a restart closes them.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::store::write_private;

/// Ended connections kept.
pub const HISTORY_MAX: usize = 10;
/// A device that reconnects this soon after its last connection ended, from the same address and
/// browser, continues that connection in the history: a phone's page drops its socket whenever
/// the screen sleeps, and each short stretch on its own would push the rest out.
const RESUME_SECS: u64 = 5 * 60;
/// A user agent longer than this is cut: it is shown, and saved, as it came.
const AGENT_MAX: usize = 300;

/// One connection, open or ended. Times are seconds since the Unix epoch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Conn {
    #[serde(default)]
    pub id: u64,
    /// The name of the passkey the device unlocked with; None once that passkey is removed.
    /// Locked pages are not kept: they close at once.
    pub device: Option<String>,
    /// The id of that passkey (base64url, not a secret), to tell passkeys apart and remove one.
    #[serde(default)]
    pub key: Option<String>,
    pub ip: String,
    /// The tailnet login, when the connection came through tailscale serve.
    pub user: Option<String>,
    pub user_agent: String,
    pub since: u64,
    /// When it ended; None while open.
    pub until: Option<u64>,
}

pub struct Devices {
    path: PathBuf,
    next: AtomicU64,
    live: Mutex<Vec<Conn>>,
    past: Mutex<VecDeque<Conn>>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Devices {
    /// Opens `devices.json` in `dir`, or starts with no history.
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("devices.json");
        let past: VecDeque<Conn> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Devices {
            path,
            next: AtomicU64::new(1),
            live: Mutex::default(),
            past: Mutex::new(past.into_iter().take(HISTORY_MAX).collect()),
        }
    }

    /// A connection opened; returns its id, for `closed`.
    pub fn opened(
        &self,
        key: Option<(String, String)>,
        ip: String,
        user: Option<String>,
        user_agent: &str,
    ) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (key, device) = key.unzip();
        lock(&self.live).push(Conn {
            id,
            device,
            key,
            ip,
            user,
            user_agent: user_agent.chars().take(AGENT_MAX).collect(),
            since: now(),
            until: None,
        });
        id
    }

    /// A connection ended: it moves to the history, newest first, or continues the device's
    /// latest one there when it came back soon (see `RESUME_SECS`).
    pub fn closed(&self, id: u64) {
        let Some(mut c) = ({
            let mut live = lock(&self.live);
            live.iter().position(|c| c.id == id).map(|i| live.remove(i))
        }) else {
            return;
        };
        c.until = Some(now());
        let mut past = lock(&self.past);
        remember(&mut past, c);
        let saved: Vec<&Conn> = past.iter().collect();
        if let Err(e) = serde_json::to_vec_pretty(&saved)
            .map_err(anyhow::Error::from)
            .and_then(|b| write_private(&self.path, &b))
        {
            tracing::warn!("could not save the device history: {e:#}");
        }
    }

    /// The open connections, oldest first, and the history, newest first.
    pub fn list(&self) -> (Vec<Conn>, Vec<Conn>) {
        (
            lock(&self.live).clone(),
            lock(&self.past).iter().cloned().collect(),
        )
    }
}

/// Puts an ended connection in the history: merged into the newest entry when it is the same
/// device back soon, else in front; at most `HISTORY_MAX` kept.
fn remember(past: &mut VecDeque<Conn>, c: Conn) {
    if let Some(last) = past.front_mut()
        && last.device == c.device
        && last.key == c.key
        && last.ip == c.ip
        && last.user_agent == c.user_agent
        && last
            .until
            .is_some_and(|u| c.since.saturating_sub(u) <= RESUME_SECS)
    {
        last.until = c.until;
        return;
    }
    past.push_front(Conn { id: 0, ..c });
    past.truncate(HISTORY_MAX);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(device: &str, ip: &str, since: u64, until: u64) -> Conn {
        Conn {
            id: 7,
            device: Some(device.into()),
            key: Some(format!("{device}-key")),
            ip: ip.into(),
            user: None,
            user_agent: "Chrome".into(),
            since,
            until: Some(until),
        }
    }

    #[test]
    fn a_device_back_soon_continues_its_connection() {
        let mut past = VecDeque::new();
        remember(&mut past, conn("phone", "100.1.1.1", 1000, 1100));
        // The screen slept for two minutes.
        remember(&mut past, conn("phone", "100.1.1.1", 1220, 1500));
        assert_eq!(past.len(), 1);
        assert_eq!((past[0].since, past[0].until), (1000, Some(1500)));
        // Back after an hour: a new entry.
        remember(&mut past, conn("phone", "100.1.1.1", 5100, 5200));
        // Another device in between keeps them apart.
        remember(&mut past, conn("laptop", "100.1.1.2", 5210, 5300));
        remember(&mut past, conn("phone", "100.1.1.1", 5310, 5400));
        assert_eq!(past.len(), 4);
        assert_eq!(past[0].device.as_deref(), Some("phone"));
        assert_eq!(past[0].id, 0);
    }

    #[test]
    fn keeps_the_last_ten() {
        let mut past = VecDeque::new();
        for i in 0..15 {
            remember(
                &mut past,
                conn(&format!("d{i}"), "ip", i * 10_000, i * 10_000 + 5),
            );
        }
        assert_eq!(past.len(), HISTORY_MAX);
        assert_eq!(past[0].device.as_deref(), Some("d14"));
    }

    #[test]
    fn open_connections_move_to_the_history_and_are_saved() {
        let dir = std::env::temp_dir().join(format!("mobimux-devices-{}", std::process::id()));
        let d = Devices::open(&dir);
        let a = d.opened(
            Some(("k1".into(), "phone".into())),
            "100.1.1.1".into(),
            None,
            "Mozilla/5.0",
        );
        let b = d.opened(None, "100.1.1.2".into(), None, "curl");
        assert_ne!(a, b);
        assert_eq!(d.list().0.len(), 2);
        d.closed(a);
        let (live, past) = d.list();
        assert_eq!((live.len(), past.len()), (1, 1));
        assert_eq!(Devices::open(&dir).list().1, past);
        std::fs::remove_dir_all(&dir).ok();
    }
}
