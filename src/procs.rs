//! A snapshot of the process table, and what mobimux reads about one process. The readings are
//! the platform's: `/proc` on Linux, sysinfo on macOS.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(test)]
pub use platform::cwd;
pub use platform::{env_var, owner};

/// The process and its ancestors, read one process at a time (cheaper than a [`ProcTable`] scan
/// for one process), within `MAX_ANCESTORS` levels.
pub fn ancestors(pid: u32) -> HashSet<u32> {
    let mut out = HashSet::new();
    let mut at = pid;
    for _ in 0..MAX_ANCESTORS {
        if at == 0 || !out.insert(at) {
            break;
        }
        match platform::parent(at) {
            Some(p) => at = p,
            None => break,
        }
    }
    out
}

/// Walks stop after this many processes, so a fork bomb in a pane cannot stall a scan.
pub const MAX_WALK_NODES: usize = 256;
/// Walks stop this many levels below the pane's process.
pub const MAX_WALK_DEPTH: usize = 8;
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
    /// boot (field 22 of `/proc/<pid>/stat`), on macOS seconds since the Unix epoch.
    pub start: u64,
}

/// Every live process on the machine at one moment, with parent-to-children links. Zombies have
/// exited and are left out.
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

    pub(crate) fn insert(&mut self, p: Proc) {
        self.children.entry(p.ppid).or_default().push(p.pid);
        self.procs.insert(p.pid, p);
    }

    pub fn get(&self, pid: u32) -> Option<&Proc> {
        self.procs.get(&pid)
    }

    /// Every process.
    pub fn all(&self) -> impl Iterator<Item = &Proc> {
        self.procs.values()
    }

    /// The process and its ancestors, nearest first, within `MAX_ANCESTORS` levels.
    pub fn ancestor_pids(&self, pid: u32) -> HashSet<u32> {
        let mut out = HashSet::new();
        let mut at = pid;
        for _ in 0..MAX_ANCESTORS {
            let Some(p) = self.procs.get(&at) else {
                break;
            };
            out.insert(at);
            if p.ppid == 0 || p.ppid == at {
                break;
            }
            at = p.ppid;
        }
        out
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

    /// A process's children in a stable order: by start time, then pid, so a new process
    /// appends after its older siblings and the order does not depend on the platform's process
    /// map iteration. All are from the same scan, so every child is in `procs`.
    fn children_by_age(&self, pid: u32) -> Vec<u32> {
        let mut children: Vec<u32> = self
            .children
            .get(&pid)
            .into_iter()
            .flatten()
            .copied()
            .collect();
        children.sort_unstable_by_key(|child| {
            self.procs
                .get(child)
                .map_or((u64::MAX, *child), |p| (p.start, p.pid))
        });
        children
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
                for child in self.children_by_age(pid) {
                    queue.push_back((child, depth + 1));
                }
            }
        }
        out
    }

    /// The process and its descendants, parents immediately before their children, with each
    /// process's depth below `root`; and whether the walk hit a bound with processes left out.
    pub fn subtree_with_depth(&self, root: u32) -> (Vec<(&Proc, usize)>, bool) {
        let mut out = Vec::new();
        let mut truncated = false;
        let mut stack = vec![(root, 0usize)];
        while let Some((pid, depth)) = stack.pop() {
            if out.len() >= MAX_WALK_NODES {
                truncated = true;
                break;
            }
            let Some(p) = self.procs.get(&pid) else {
                continue;
            };
            out.push((p, depth));
            let children = self.children_by_age(pid);
            if depth < MAX_WALK_DEPTH {
                for &child in children.iter().rev() {
                    stack.push((child, depth + 1));
                }
            } else if !children.is_empty() {
                truncated = true;
            }
        }
        (out, truncated)
    }
}

/// Finds a program on `PATH`, or in `~/.local/bin` and `~/bin`, which a service's minimal `PATH`
/// often lacks. Relative folders on `PATH` (an empty entry, `.`) are skipped: they would name
/// a program by mobimux's working folder. The path returned is absolute.
pub fn find_program(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .chain(home.iter().map(|h| h.join(".local/bin")))
        .chain(home.iter().map(|h| h.join("bin")))
        .filter(|d| d.is_absolute())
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

/// The process's full command line as text, where argument boundaries cannot be trusted.
/// Linux reads `/proc/<pid>/cmdline` exactly and does not need this.
#[cfg(target_os = "macos")]
pub fn command_line(pid: u32) -> Option<String> {
    platform::command_line(pid)
}

/// Whether this is mobimux's own helper: the `mobimux mcp` an agent starts to reach the owner's
/// connections and boards. Every connected agent has one for as long as it runs, so it is not work
/// the agent started. Arguments are read only for a process with mobimux's name.
pub fn is_own_helper(p: &Proc) -> bool {
    p.comm == env!("CARGO_PKG_NAME")
        && args(p.pid).is_some_and(|args| args.get(1).is_some_and(|a| a == "mcp"))
}

/// Ends a process and what it started, with SIGTERM: its whole process group when it leads one,
/// else it and its descendants one by one (never a group it only belongs to, which may hold its
/// parent).
pub fn terminate(table: &ProcTable, pid: u32) -> std::io::Result<()> {
    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, getpgid, kill_process, kill_process_group};
    let as_pid = |pid: u32| i32::try_from(pid).ok().and_then(Pid::from_raw);
    let id = as_pid(pid).ok_or(std::io::ErrorKind::InvalidInput)?;
    let sent = if getpgid(Some(id)) == Ok(id) {
        kill_process_group(id, Signal::TERM)
    } else {
        table
            .subtree(pid)
            .iter()
            .filter_map(|p| as_pid(p.pid))
            .map(|p| kill_process(p, Signal::TERM))
            // One that has exited meanwhile is ended already.
            .find(|r| r.is_err_and(|e| e != Errno::SRCH))
            .unwrap_or(Ok(()))
    };
    match sent {
        Err(e) if e != Errno::SRCH => Err(e.into()),
        _ => Ok(()),
    }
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
        assert_eq!(p.ppid, std::os::unix::process::parent_id());
        assert!(!p.comm.is_empty());
        // SAFETY: getuid has no preconditions and cannot fail.
        assert_eq!(owner(me), Some(rustix::process::getuid().as_raw()));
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
        let (with_depth, truncated) = t.subtree_with_depth(1);
        let depths: Vec<(u32, usize)> = with_depth.iter().map(|(p, d)| (p.pid, *d)).collect();
        assert_eq!(depths, vec![(1, 0), (2, 1), (3, 2), (4, 1)]);
        assert!(!truncated);
    }

    #[test]
    fn subtree_order_is_stable_and_nested_by_start_then_pid() {
        let mk = |pid, ppid, start| Proc {
            pid,
            ppid,
            comm: format!("p{pid}"),
            start,
        };
        let build = |order: &[u32]| {
            let mut t = ProcTable::default();
            for &pid in order {
                let (ppid, start) = match pid {
                    1 => (0, 0),
                    10 => (1, 10),
                    30 => (1, 10),
                    40 => (1, 20),
                    20 => (30, 11),
                    50 => (20, 5),
                    _ => unreachable!(),
                };
                t.insert(mk(pid, ppid, start));
            }
            t
        };
        let expected = vec![(1, 0), (10, 1), (30, 1), (20, 2), (50, 3), (40, 1)];
        for order in [
            &[1, 10, 30, 40, 20, 50],
            &[40, 50, 20, 30, 10, 1],
            &[30, 1, 50, 10, 40, 20],
        ] {
            let t = build(order);
            let depth: Vec<(u32, usize)> = t
                .subtree_with_depth(1)
                .0
                .into_iter()
                .map(|(p, depth)| (p.pid, depth))
                .collect();
            assert_eq!(depth, expected, "insertion order {order:?}");
            let ids: Vec<u32> = t.subtree(1).into_iter().map(|p| p.pid).collect();
            assert_eq!(
                ids,
                vec![1, 10, 30, 40, 20, 50],
                "insertion order {order:?}"
            );
        }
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
        assert_eq!(t.ancestor_pids(12), HashSet::from([12, 11, 10, 1]));
        assert_eq!(t.ancestor_pids(21), HashSet::from([21, 20, 1]));
        assert!(t.ancestor_pids(99).is_empty());
    }

    #[test]
    fn terminates_a_group_leader_with_its_group_and_else_one_by_one() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        use std::process::Command;
        let ended = |child: &mut std::process::Child| {
            crate::testutil::until_sync(std::time::Duration::from_secs(10), || {
                child
                    .try_wait()
                    .ok()
                    .flatten()
                    .is_some_and(|status| status.signal() == Some(15))
            })
        };
        // Leads its own group: the group gets SIGTERM.
        let mut leader = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        terminate(&ProcTable::scan(), leader.id()).unwrap();
        assert!(ended(&mut leader));
        // In the tests' group: only it (and what it started) gets SIGTERM, not the group.
        let mut member = Command::new("sleep").arg("30").spawn().unwrap();
        terminate(&ProcTable::scan(), member.id()).unwrap();
        assert!(ended(&mut member));
        // Gone already: nothing to do, not an error.
        terminate(&ProcTable::scan(), leader.id()).unwrap();
    }
}
