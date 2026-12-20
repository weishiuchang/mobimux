//! The process table on Linux, from `/proc`.

use std::fs;
#[cfg(test)]
use std::path::PathBuf;

use super::Proc;

/// Reads every `/proc/<pid>/stat`: one open, one read and one close each, into one buffer, as
/// this runs for every process on the machine at every scan.
pub fn all() -> Vec<Proc> {
    use std::io::Read;
    let Ok(dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    // A stat line is a few hundred bytes; the name in it is at most 15.
    let mut buf = [0u8; 1024];
    dir.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            let n = fs::File::open(format!("/proc/{pid}/stat"))
                .and_then(|mut f| f.read(&mut buf))
                .ok()?;
            parse_stat(std::str::from_utf8(&buf[..n]).ok()?)
        })
        .collect()
}

/// Parses `/proc/<pid>/stat`. The name sits in parentheses and may itself hold spaces and `)`,
/// so fields are counted from the last `)`.
fn parse_stat(s: &str) -> Option<Proc> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let pid = s[..open].trim().parse().ok()?;
    let comm = s[open + 1..close].to_string();
    let rest: Vec<&str> = s[close + 1..].split_whitespace().collect();
    // rest[0] is field 3 (state), so field N is rest[N - 3]. A zombie has exited and is only
    // waiting to be reaped: it is not a live process and cannot be ended.
    if matches!(rest.first().copied(), Some("Z" | "X")) {
        return None;
    }
    let ppid = rest.get(1)?.parse().ok()?;
    let start = rest.get(19)?.parse().ok()?;
    Some(Proc {
        pid,
        ppid,
        comm,
        start,
    })
}

/// The process's parent.
pub fn parent(pid: u32) -> Option<u32> {
    parse_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?).map(|p| p.ppid)
}

/// The user id owning the process.
pub fn owner(pid: u32) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(format!("/proc/{pid}")).ok().map(|m| m.uid())
}

/// The process's working directory.
#[cfg(test)]
pub fn cwd(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// The process's arguments, as it was started.
pub fn args(pid: u32) -> Option<Vec<String>> {
    let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let raw = raw.strip_suffix(&[0]).unwrap_or(&raw);
    Some(
        raw.split(|&c| c == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

/// One variable from the process's environment as it was at exec.
pub fn env_var(pid: u32, key: &str) -> Option<String> {
    let raw = fs::read(format!("/proc/{pid}/environ")).ok()?;
    raw.split(|&c| c == 0).find_map(|kv| {
        let kv = std::str::from_utf8(kv).ok()?;
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

/// Clock ticks since boot, in seconds since the Unix epoch.
pub fn start_unix_secs(start: u64) -> f64 {
    boot_time() as f64 + start as f64 / clock_ticks_per_sec() as f64
}

/// The ticks themselves, as agents read them from `/proc`.
pub fn start_label(start: u64) -> String {
    start.to_string()
}

fn boot_time() -> u64 {
    fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("btime ").map(|v| v.trim().parse().ok()))
                .flatten()
        })
        .unwrap_or(0)
}

fn clock_ticks_per_sec() -> u64 {
    rustix::param::clock_ticks_per_second()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stat_with_spaces_and_parens_in_name() {
        let s =
            "4242 (we ird) name) S 17 4242 4242 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 1 1";
        let p = parse_stat(s).unwrap();
        assert_eq!(p.pid, 4242);
        assert_eq!(p.comm, "we ird) name");
        assert_eq!(p.ppid, 17);
        assert_eq!(p.start, 987654);
    }

    #[test]
    fn a_zombie_is_not_a_live_process() {
        let s = "4242 (sleep) Z 17 4242 4242 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 1 1";
        assert!(parse_stat(s).is_none());
    }
}
