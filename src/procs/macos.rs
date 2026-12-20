//! The process table on macOS, from sysinfo (which reads libproc and `sysctl(KERN_PROCARGS2)`).

#[cfg(test)]
use std::path::PathBuf;

use sysinfo::{
    Pid, Process, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind,
};

use super::Proc;

/// Every live process the system lists, named as `ps` names them; zombies have exited and are
/// left out.
pub fn all() -> Vec<Proc> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .without_cwd()
            .without_root(),
    );
    sys.processes()
        .values()
        .filter(|p| p.pid().as_u32() > 0 && p.status() != ProcessStatus::Zombie)
        .map(|p| Proc {
            pid: p.pid().as_u32(),
            ppid: p.parent().map_or(0, Pid::as_u32),
            // The name a process gives itself (Node's and Bun's `process.title`) is in its first
            // argument; the kernel's names keep the program file's.
            comm: p
                .cmd()
                .first()
                .map(|a| title(&a.to_string_lossy()).to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| p.name().to_string_lossy().into_owned()),
            start: p.start_time(),
        })
        .collect()
}

/// Reads one process, refreshing only `kind` of it.
fn one<T>(
    pid: u32,
    kind: ProcessRefreshKind,
    read: impl FnOnce(&Process) -> Option<T>,
) -> Option<T> {
    let pid = Pid::from_u32(pid);
    let mut sys = System::new().ok()?;
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, kind);
    read(sys.process(pid)?)
}

/// The process's parent.
pub fn parent(pid: u32) -> Option<u32> {
    one(pid, ProcessRefreshKind::nothing(), |p| {
        p.parent().map(Pid::as_u32)
    })
}

/// The user id owning the process.
pub fn owner(pid: u32) -> Option<u32> {
    one(
        pid,
        ProcessRefreshKind::nothing()
            .with_user(UpdateKind::Always)
            .without_cwd()
            .without_root(),
        |p| p.user_id().map(|u| **u),
    )
}

/// The process's working directory.
#[cfg(test)]
pub fn cwd(pid: u32) -> Option<PathBuf> {
    one(
        pid,
        ProcessRefreshKind::nothing()
            .with_cwd(UpdateKind::Always)
            .without_root(),
        |p| {
            p.cwd()
                .filter(|c| !c.as_os_str().is_empty())
                .map(PathBuf::from)
        },
    )
}

/// The process's arguments, as it was started.
pub fn args(pid: u32) -> Option<Vec<String>> {
    one(
        pid,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .without_cwd()
            .without_root(),
        |p| {
            Some(
                p.cmd()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            )
        },
    )
}

/// One variable from the process's environment as it was at exec.
pub fn env_var(pid: u32, key: &str) -> Option<String> {
    one(
        pid,
        ProcessRefreshKind::nothing()
            .with_environ(UpdateKind::Always)
            .without_cwd()
            .without_root(),
        |p| {
            p.environ()
                .iter()
                .map(|kv| kv.to_string_lossy())
                .find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    (k == key).then(|| v.to_string())
                })
        },
    )
}

/// The full command line as text. `KERN_PROCARGS2` can drop empty arguments and shift the
/// environment into `cmd`, so the details view uses this when argument boundaries are unreliable.
/// `ps` prints the kernel's argument bytes without environment entries.
pub fn command_line(pid: u32) -> Option<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-ww", "-o", "args=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string(),
    )
}

/// Seconds since the Unix epoch, already.
pub fn start_unix_secs(start: u64) -> f64 {
    start as f64
}

/// The start as agents record it here: `ps -o lstart= -p <pid>` with `LC_ALL=C` and `TZ=UTC`.
pub fn start_label(start: u64) -> String {
    lstart(i64::try_from(start).unwrap_or(i64::MAX))
}

/// The last part of a first argument: `/usr/local/bin/claude` → `claude`.
fn title(arg0: &str) -> &str {
    arg0.rsplit('/').next().unwrap_or(arg0)
}

/// Seconds since the Unix epoch as `ps -o lstart` prints them in the C locale in UTC:
/// `Thu Dec  4 23:47:02 2026`.
fn lstart(secs: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = secs.div_euclid(86_400);
    let s = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{} {} {day:>2} {:02}:{:02}:{:02} {year}",
        DAYS[days.rem_euclid(7) as usize],
        MONTHS[month as usize - 1],
        s / 3600,
        s % 3600 / 60,
        s % 60,
    )
}

/// The date of a day counted from 1970-01-01, in the proleptic Gregorian calendar
/// (<https://howardhinnant.github.io/date_algorithms.html#civil_from_days>).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_start_as_ps_does() {
        assert_eq!(lstart(0), "Thu Jan  1 00:00:00 1970");
        assert_eq!(lstart(951_782_400), "Tue Feb 29 00:00:00 2000");
        assert_eq!(lstart(1_796_428_022), "Fri Dec  4 23:47:02 2026");
        assert_eq!(lstart(1_798_761_599), "Thu Dec 31 23:59:59 2026");
    }

    #[test]
    fn this_process_starts_as_ps_says() {
        let me = std::process::id();
        let p = crate::procs::ProcTable::scan()
            .all()
            .find(|p| p.pid == me)
            .cloned()
            .unwrap();
        let out = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &me.to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .unwrap();
        assert_eq!(
            start_label(p.start),
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }

    #[test]
    fn names_a_process_by_its_first_argument() {
        assert_eq!(title("/usr/local/bin/claude"), "claude");
        assert_eq!(title("pi"), "pi");
    }
}
