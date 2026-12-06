//! A snapshot of the process table, and what mobimux reads about one process. The readings are
//! the platform's: `/proc` on Linux, libproc and `sysctl` on macOS.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

pub use platform::{cwd, env_var, owner};

/// Walks stop after this many processes, so a fork bomb in a pane cannot stall a scan.
const MAX_WALK_NODES: usize = 256;
/// Walks stop this many levels below the pane's process.
const MAX_WALK_DEPTH: usize = 8;
/// Walks up from a process stop this many levels up.
const MAX_ANCESTORS: usize = 64;

/// One process, as far as mobimux needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// The name the process goes by, which it can set as its title: on Linux the kernel's short
    /// name (`/proc/<pid>/comm`), on macOS the last part of its first argument.
    pub comm: String,
    /// When it started, which with the pid names one process for good: on Linux clock ticks since
    /// boot (field 22 of `/proc/<pid>/stat`), on macOS microseconds since the Unix epoch.
    pub start: u64,
}

/// Every process on the machine at one moment, with parent-to-children links.
#[derive(Default)]
pub struct ProcTable {
    procs: HashMap<u32, Proc>,
    children: HashMap<u32, Vec<u32>>,
}

impl ProcTable {
    /// Every process now. Processes that exit mid-scan are skipped.
    pub fn scan() -> Self {
        let mut table = Self::default();
        for p in platform::all() {
            table.insert(p);
        }
        table
    }

    fn insert(&mut self, p: Proc) {
        self.children.entry(p.ppid).or_default().push(p.pid);
        self.procs.insert(p.pid, p);
    }

    /// Every process.
    pub fn all(&self) -> impl Iterator<Item = &Proc> {
        self.procs.values()
    }

    /// Whether the process, or one of its ancestors up to `MAX_ANCESTORS` levels up, is `wanted`.
    /// A process deeper than that counts as having one: these walks err on the side of "yes".
    pub fn has_ancestor(&self, pid: u32, wanted: impl Fn(&Proc) -> bool) -> bool {
        let mut at = pid;
        for _ in 0..MAX_ANCESTORS {
            let Some(p) = self.procs.get(&at) else {
                return false;
            };
            if wanted(p) {
                return true;
            }
            if p.ppid == 0 || p.ppid == at {
                return false;
            }
            at = p.ppid;
        }
        true
    }

    /// The process and its descendants, breadth first (nearest first), within the walk bounds.
    pub fn subtree(&self, root: u32) -> Vec<&Proc> {
        let mut out = Vec::new();
        let mut queue = VecDeque::from([(root, 0usize)]);
        while let Some((pid, depth)) = queue.pop_front() {
            if out.len() >= MAX_WALK_NODES {
                break;
            }
            let Some(p) = self.procs.get(&pid) else {
                continue;
            };
            out.push(p);
            if depth < MAX_WALK_DEPTH {
                for &child in self.children.get(&pid).into_iter().flatten() {
                    queue.push_back((child, depth + 1));
                }
            }
        }
        out
    }
}

/// Finds a program on `PATH`, or in `~/.local/bin` and `~/bin`, which a service's minimal `PATH`
/// often lacks.
pub fn find_program(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .chain(home.iter().map(|h| h.join(".local/bin")))
        .chain(home.iter().map(|h| h.join("bin")))
        .map(|d| d.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// A process's arguments, as it was started.
pub fn args(pid: u32) -> Option<Vec<String>> {
    platform::args(pid)
}

/// Ends a process and what it started, with SIGTERM: its whole process group when it leads one,
/// else it and its descendants one by one (never a group it only belongs to, which may hold its
/// parent).
pub fn terminate(table: &ProcTable, pid: u32) -> std::io::Result<()> {
    let id = libc::pid_t::try_from(pid).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    // SAFETY: getpgid and kill take a pid and touch no memory of ours.
    let leads = unsafe { libc::getpgid(id) } == id;
    let targets: Vec<libc::pid_t> = if leads {
        vec![-id]
    } else {
        table
            .subtree(pid)
            .iter()
            .filter_map(|p| libc::pid_t::try_from(p.pid).ok())
            .collect()
    };
    for t in targets {
        // SAFETY: as above.
        if unsafe { libc::kill(t, libc::SIGTERM) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ESRCH) {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// When a process started, in seconds since the Unix epoch.
pub fn start_unix_secs(start: u64) -> f64 {
    platform::start_unix_secs(start)
}

/// A process's start written the way agents record their own in their records, for plugins to
/// tell one process from a later one with the same pid.
pub fn start_label(start: u64) -> String {
    platform::start_label(start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_this_process() {
        let me = std::process::id();
        let t = ProcTable::scan();
        let p = t
            .all()
            .find(|p| p.pid == me)
            .expect("this process is in the table");
        // SAFETY: getppid has no preconditions and cannot fail.
        assert_eq!(p.ppid, unsafe { libc::getppid() } as u32);
        assert!(!p.comm.is_empty());
        // SAFETY: getuid has no preconditions and cannot fail.
        assert_eq!(owner(me), Some(unsafe { libc::getuid() }));
        assert_eq!(cwd(me), std::env::current_dir().ok());
        assert_eq!(env_var(me, "PATH"), std::env::var("PATH").ok());
        let started = start_unix_secs(p.start);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        assert!(
            started <= now + 1.0 && started > now - 3600.0,
            "{started} vs {now}"
        );
    }

    #[test]
    fn subtree_is_breadth_first_and_bounded() {
        let mut t = ProcTable::default();
        let mk = |pid, ppid| Proc {
            pid,
            ppid,
            comm: format!("p{pid}"),
            start: 0,
        };
        t.insert(mk(1, 0));
        t.insert(mk(2, 1));
        t.insert(mk(3, 2));
        t.insert(mk(4, 1));
        let order: Vec<u32> = t.subtree(1).iter().map(|p| p.pid).collect();
        assert_eq!(order, vec![1, 2, 4, 3]);
        assert!(t.subtree(99).is_empty());
    }

    #[test]
    fn finds_ancestors() {
        let mut t = ProcTable::default();
        let mk = |pid, ppid, comm: &str| Proc {
            pid,
            ppid,
            comm: comm.into(),
            start: 0,
        };
        t.insert(mk(1, 0, "init"));
        t.insert(mk(10, 1, "tmux: server"));
        t.insert(mk(11, 10, "bash"));
        t.insert(mk(12, 11, "claude"));
        t.insert(mk(20, 1, "orchestrator"));
        t.insert(mk(21, 20, "claude"));
        let tmux = |p: &Proc| p.comm.starts_with("tmux");
        assert!(t.has_ancestor(12, tmux));
        assert!(!t.has_ancestor(21, tmux));
        assert!(t.has_ancestor(21, |p| p.pid == 21));
        assert!(!t.has_ancestor(99, tmux));
    }
}
