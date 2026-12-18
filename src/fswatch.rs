//! Event-driven single-file watching (`kqueue` on macOS, `inotify` on Linux) for active chat
//! transcripts and agent status receipts. Dropping a `FileWatch` releases its OS watch at once.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ::notify::event::ModifyKind;
use ::notify::{
    Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher,
};
use tokio::sync::Notify;

fn core_config() -> Config {
    // Exclude ACCESS_OPEN/ACCESS_CLOSE so reading a watched transcript on Linux inotify never
    // wakes its own watcher in a tight loop.
    Config::default().with_event_kinds(EventKindMask::CORE)
}

type Stamp = Option<(u64, SystemTime, u64)>;

fn file_stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    Some((meta.ino(), mtime, meta.len()))
}

/// Watches one file for changes and coalesces bursts into a single `Notify` wakeup.
pub struct FileWatch {
    _watcher: RecommendedWatcher,
    notify: Arc<Notify>,
    rebind: Arc<AtomicBool>,
}

impl FileWatch {
    /// Watches an appended file (such as a transcript JSONL). When `path` does not exist yet,
    /// watches its parent directory non-recursively and asks the caller to rebind once created.
    pub fn file(path: &Path) -> Option<Self> {
        let notify = Arc::new(Notify::new());
        let rebind = Arc::new(AtomicBool::new(false));
        let target = path.to_path_buf();
        let file_exists = target.is_file();
        let watch_target = if file_exists {
            target.clone()
        } else {
            target.parent()?.to_path_buf()
        };
        if !watch_target.exists() {
            return None;
        }
        let target_name = target.file_name().map(|n| n.to_os_string());
        let parent_name = watch_target.file_name().map(|n| n.to_os_string());
        let notify_cb = notify.clone();
        let rebind_cb = rebind.clone();
        let mut watcher = RecommendedWatcher::new(
            move |res: ::notify::Result<Event>| {
                let Ok(ev) = res else { return };
                if matches!(ev.kind, EventKind::Access(_)) {
                    return;
                }
                if file_exists {
                    if matches!(
                        ev.kind,
                        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
                    ) {
                        rebind_cb.store(true, Ordering::Relaxed);
                    }
                    notify_cb.notify_one();
                } else {
                    let relevant = ev.paths.is_empty()
                        || ev.paths.iter().any(|p| {
                            let name = p.file_name();
                            name == target_name.as_deref() || name == parent_name.as_deref()
                        });
                    if relevant && target.is_file() {
                        rebind_cb.store(true, Ordering::Relaxed);
                        notify_cb.notify_one();
                    }
                }
            },
            core_config(),
        )
        .ok()?;
        watcher
            .watch(&watch_target, RecursiveMode::NonRecursive)
            .ok()?;
        if !file_exists && path.is_file() {
            rebind.store(true, Ordering::Relaxed);
            notify.notify_one();
        }
        Some(Self {
            _watcher: watcher,
            notify,
            rebind,
        })
    }

    /// Watches an atomically-replaced file (`write(tmp) + rename(tmp, path)`) by observing its
    /// parent directory non-recursively and waking only when `path`'s `(inode, mtime, size)`
    /// actually changes, so unrelated sibling files never cause wakeups.
    pub fn atomic_file(path: &Path) -> Option<Self> {
        let parent = path.parent()?;
        if !parent.is_dir() {
            return None;
        }
        let notify = Arc::new(Notify::new());
        let rebind = Arc::new(AtomicBool::new(false));
        let target = path.to_path_buf();
        let target_name = target.file_name().map(|n| n.to_os_string());
        let parent_name = parent.file_name().map(|n| n.to_os_string());
        let last = Arc::new(Mutex::new(file_stamp(&target)));
        let notify_cb = notify.clone();
        let mut watcher = RecommendedWatcher::new(
            move |res: ::notify::Result<Event>| {
                let Ok(ev) = res else { return };
                if matches!(ev.kind, EventKind::Access(_)) {
                    return;
                }
                let relevant = ev.paths.is_empty()
                    || ev.paths.iter().any(|p| {
                        let name = p.file_name();
                        name == target_name.as_deref() || name == parent_name.as_deref()
                    });
                if !relevant {
                    return;
                }
                let cur = file_stamp(&target);
                let mut guard = last.lock().unwrap_or_else(|e| e.into_inner());
                if *guard != cur {
                    *guard = cur;
                    notify_cb.notify_one();
                }
            },
            core_config(),
        )
        .ok()?;
        watcher.watch(parent, RecursiveMode::NonRecursive).ok()?;
        Some(Self {
            _watcher: watcher,
            notify,
            rebind,
        })
    }

    /// Waits for the next coalesced change notification.
    pub async fn changed(&self) {
        self.notify.notified().await;
    }

    /// Whether the watched path appeared or was renamed/replaced and should be rebound.
    pub fn needs_rebind(&self) -> bool {
        self.rebind.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::FileWatch;
    use std::io::Write;
    use std::time::Duration;

    #[tokio::test]
    async fn file_watch_wakes_on_append() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-fswatch-append-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chat.jsonl");
        std::fs::write(&path, "{\"k\":\"user\"}\n").unwrap();

        let watch = FileWatch::file(&path).expect("watcher created");
        let waiter = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(3), watch.changed())
                .await
                .is_ok()
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{{\"k\":\"assistant\"}}").unwrap();
        f.flush().unwrap();

        assert!(waiter.await.unwrap(), "append must wake FileWatch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn atomic_file_watch_wakes_on_rename_and_ignores_siblings() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-fswatch-atomic-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("123.json");
        let sibling = dir.join("999.json");
        std::fs::write(&target, r#"{"status":"working"}"#).unwrap();

        let watch = FileWatch::atomic_file(&target).expect("atomic watcher created");
        // Writing a sibling file must not trigger a wakeup.
        std::fs::write(&sibling, r#"{"status":"idle"}"#).unwrap();
        let sibling_woke = tokio::time::timeout(Duration::from_millis(200), watch.changed())
            .await
            .is_ok();
        assert!(!sibling_woke, "sibling writes must not wake target watch");

        // Atomic write + rename onto target must wake promptly.
        let waiter = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(3), watch.changed())
                .await
                .is_ok()
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let tmp = dir.join("123.json.tmp");
        std::fs::write(&tmp, r#"{"status":"idle"}"#).unwrap();
        std::fs::rename(&tmp, &target).unwrap();

        assert!(waiter.await.unwrap(), "atomic rename must wake FileWatch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_watch_ignores_read_only_open() {
        let dir = std::env::temp_dir().join(format!(
            "mobimux-fswatch-read-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chat.jsonl");
        std::fs::write(&path, "{\"k\":\"user\"}\n").unwrap();

        let watch = FileWatch::file(&path).expect("watcher created");
        // Opening and reading the watched file must not re-wake the watch on inotify or kqueue.
        let _ = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::read_to_string(&path).unwrap();
        let read_woke = tokio::time::timeout(Duration::from_millis(200), watch.changed())
            .await
            .is_ok();
        assert!(!read_woke, "read-only open must not wake FileWatch");

        let waiter = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(3), watch.changed())
                .await
                .is_ok()
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{{\"k\":\"assistant\"}}").unwrap();
        f.flush().unwrap();

        assert!(waiter.await.unwrap(), "append must still wake FileWatch");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
