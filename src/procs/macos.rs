//! The process table on macOS: libproc for each process, `sysctl(KERN_PROCARGS2)` for its
//! arguments and environment.

use std::mem::{MaybeUninit, size_of};
use std::path::PathBuf;

use super::Proc;

/// Every process the system lists, named as `ps` names them.
pub fn all() -> Vec<Proc> {
    // SAFETY: a null buffer asks only for the number of processes.
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(n) = usize::try_from(n) else {
        return Vec::new();
    };
    // Room for processes started between the two calls.
    let mut pids: Vec<libc::pid_t> = vec![0; n + 64];
    let bytes = libc::c_int::try_from(pids.len() * size_of::<libc::pid_t>()).unwrap_or(0);
    // SAFETY: the buffer holds `bytes` bytes of pids.
    let n = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(usize::try_from(n).unwrap_or(0));
    let mut args = Vec::new();
    pids.into_iter()
        .filter(|&pid| pid > 0)
        .filter_map(|pid| {
            let info = bsd_info(pid)?;
            // The name a process gives itself (Node's and Bun's `process.title`) is in its first
            // argument; the kernel's names keep the program file's.
            let comm = procargs(pid, &mut args)
                .and_then(|raw| split_procargs(raw)?.argv.first().map(|a| title(a)))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| c_text(&info.pbi_name))
                .to_string();
            Some(Proc {
                pid: info.pbi_pid,
                ppid: info.pbi_ppid,
                comm,
                start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
            })
        })
        .collect()
}

/// The user id owning the process.
pub fn owner(pid: u32) -> Option<u32> {
    bsd_info(pid_t(pid)?).map(|i| i.pbi_uid)
}

/// The process's working directory.
pub fn cwd(pid: u32) -> Option<PathBuf> {
    let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: the buffer is a proc_vnodepathinfo of the size given.
    let n = unsafe {
        libc::proc_pidinfo(
            pid_t(pid)?,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    // SAFETY: filled in whole, as the size came back.
    let info = unsafe { info.assume_init() };
    let path = info.pvi_cdir.vip_path.as_flattened();
    let path = c_text(path);
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The process's arguments, as it was started.
pub fn args(pid: u32) -> Option<Vec<String>> {
    let mut buf = Vec::new();
    let raw = procargs(pid_t(pid)?, &mut buf)?;
    Some(
        split_procargs(raw)?
            .argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

/// One variable from the process's environment as it was at exec.
pub fn env_var(pid: u32, key: &str) -> Option<String> {
    let mut buf = Vec::new();
    let raw = procargs(pid_t(pid)?, &mut buf)?;
    split_procargs(raw)?.env.iter().find_map(|kv| {
        let kv = std::str::from_utf8(kv).ok()?;
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

/// Microseconds since the Unix epoch, in seconds.
pub fn start_unix_secs(start: u64) -> f64 {
    start as f64 / 1e6
}

/// The start as agents record it here: `ps -o lstart= -p <pid>` with `LC_ALL=C` and `TZ=UTC`.
pub fn start_label(start: u64) -> String {
    lstart((start / 1_000_000) as i64)
}

fn pid_t(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok()
}

fn bsd_info(pid: libc::pid_t) -> Option<libc::proc_bsdinfo> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is a proc_bsdinfo of the size given.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    // SAFETY: filled in whole, as the size came back.
    (n == size).then(|| unsafe { info.assume_init() })
}

/// The process's `KERN_PROCARGS2` block, read into `buf` (sized once to the system's limit and
/// reused). Only the user's own processes can be read.
fn procargs(pid: libc::pid_t, buf: &mut Vec<u8>) -> Option<&[u8]> {
    if buf.is_empty() {
        let mut max: libc::c_int = 0;
        let mut len = size_of::<libc::c_int>();
        let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: `max` is an int of the size given.
        let r = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                (&raw mut max).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 || max <= 0 {
            return None;
        }
        buf.resize(max as usize, 0);
    }
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut len = buf.len();
    // SAFETY: the buffer holds `len` bytes; sysctl writes at most that and says how many.
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (r == 0).then(|| &buf[..len.min(buf.len())])
}

/// A process's arguments and environment (`NAME=value` each).
struct ProcArgs<'a> {
    argv: Vec<&'a [u8]>,
    env: Vec<&'a [u8]>,
}

/// Splits a `KERN_PROCARGS2` block into the arguments and the environment: argc (a native int),
/// the program's path, NUL padding, then argc arguments and the environment, each NUL-ended,
/// the environment ending at an empty string.
fn split_procargs(raw: &[u8]) -> Option<ProcArgs<'_>> {
    let argc = usize::try_from(i32::from_ne_bytes(raw.get(..4)?.try_into().ok()?)).ok()?;
    let rest = raw.get(4..)?;
    let path_end = rest.iter().position(|&b| b == 0)?;
    let first = path_end + rest[path_end..].iter().position(|&b| b != 0)?;
    let mut strings = rest[first..].split(|&b| b == 0);
    let argv: Vec<&[u8]> = strings.by_ref().take(argc).collect();
    let env = strings.take_while(|s| !s.is_empty()).collect();
    Some(ProcArgs { argv, env })
}

/// The last part of a first argument: `/usr/local/bin/claude` → `claude`.
fn title(arg0: &[u8]) -> &str {
    let s = std::str::from_utf8(arg0).unwrap_or("");
    s.rsplit('/').next().unwrap_or(s)
}

/// A C string in a fixed buffer, up to its NUL.
fn c_text(chars: &[libc::c_char]) -> &str {
    // SAFETY: c_char and u8 have the same size and alignment.
    let bytes = unsafe { std::slice::from_raw_parts(chars.as_ptr().cast::<u8>(), chars.len()) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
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
    fn splits_the_arguments_from_the_environment() {
        let mut raw = 3i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(
            b"/usr/local/bin/node\0\0\0\0pi\0\0--flag\0HOME=/Users/u\0A=1\0\0junk",
        );
        let args = split_procargs(&raw).unwrap();
        assert_eq!(args.argv, [&b"pi"[..], b"", b"--flag"]);
        assert_eq!(args.env, [&b"HOME=/Users/u"[..], b"A=1"]);
        assert_eq!(title(b"/usr/local/bin/claude"), "claude");
        assert_eq!(title(b"pi"), "pi");
    }
}
