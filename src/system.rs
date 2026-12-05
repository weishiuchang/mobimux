//! How the machine and mobimux itself are doing, for the status page. Read each time it is asked
//! for: from `/proc` on Linux, from the Mach host statistics, `sysctl` and libproc on macOS.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;

/// How long CPU use is measured over.
const CPU_SAMPLE: Duration = Duration::from_millis(250);

#[derive(Serialize)]
pub struct System {
    /// Share of all CPU time spent busy, 0 to 100.
    pub cpu: Option<f64>,
    pub cores: usize,
    /// Share of memory in use (not available), 0 to 100.
    pub memory: Option<f64>,
    pub memory_total_mb: Option<u64>,
    /// Load averages over 1, 5, and 15 minutes.
    pub load: Option<[f64; 3]>,
    pub uptime_s: Option<u64>,
}

/// What mobimux itself uses.
#[derive(Serialize)]
pub struct Process {
    /// Share of one core, 0 to 100 per core.
    pub cpu: Option<f64>,
    pub rss_mb: Option<f64>,
    pub threads: Option<u64>,
    pub open_files: Option<usize>,
    /// The program file and the store, on disk.
    pub binary_mb: Option<f64>,
    pub state_kb: Option<f64>,
}

#[derive(Serialize)]
pub struct Sample {
    pub system: System,
    pub process: Process,
}

/// CPU time mobimux has used (user plus system), in seconds.
fn self_cpu_secs() -> Option<f64> {
    let mut ru = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: the buffer is a rusage.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, ru.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: filled in, as getrusage succeeded.
    let ru = unsafe { ru.assume_init() };
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    Some(secs(ru.ru_utime) + secs(ru.ru_stime))
}

/// Load averages over 1, 5, and 15 minutes.
fn load() -> Option<[f64; 3]> {
    let mut load = [0f64; 3];
    // SAFETY: the buffer holds three doubles.
    (unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } == 3).then_some(load)
}

fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// Measures the machine and mobimux over a moment. `state` is the store's file.
pub async fn sample(state: &Path) -> Sample {
    let before = platform::cpu_times();
    let (self_before, started) = (self_cpu_secs(), Instant::now());
    tokio::time::sleep(CPU_SAMPLE).await;
    let after = platform::cpu_times();
    let self_cpu = match (self_before, self_cpu_secs()) {
        (Some(b), Some(a)) => Some((a - b).max(0.0) * 100.0 / started.elapsed().as_secs_f64()),
        _ => None,
    };
    let cpu = match (before, after) {
        (Some((b0, t0)), Some((b1, t1))) if t1 > t0 => {
            Some(b1.saturating_sub(b0) as f64 * 100.0 / (t1 - t0) as f64)
        }
        _ => None,
    };
    let (total, available) = platform::memory_kb().unzip();
    let memory = match (total, available) {
        (Some(t), Some(a)) if t > 0 => Some((t - a.min(t)) as f64 * 100.0 / t as f64),
        _ => None,
    };
    let (rss_kb, threads) = platform::own_memory_kb_and_threads();
    let system = System {
        cpu,
        cores: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory,
        memory_total_mb: total.map(|t| t / 1024),
        load: load(),
        uptime_s: platform::uptime_s(),
    };
    let process = Process {
        cpu: self_cpu,
        rss_mb: rss_kb.map(|k| k as f64 / 1024.0),
        threads,
        open_files: std::fs::read_dir("/dev/fd").ok().map(|d| d.count()),
        binary_mb: std::env::current_exe()
            .ok()
            .and_then(|p| file_size(&p))
            .map(|b| b as f64 / (1 << 20) as f64),
        state_kb: file_size(state).map(|b| b as f64 / 1024.0),
    };
    Sample { system, process }
}

/// Linux: `/proc`.
#[cfg(target_os = "linux")]
mod platform {
    /// Busy and total jiffies from the first line of /proc/stat.
    pub fn cpu_times() -> Option<(u64, u64)> {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        cpu_times_of(stat.lines().next()?)
    }

    pub fn cpu_times_of(line: &str) -> Option<(u64, u64)> {
        let nums: Vec<u64> = line
            .strip_prefix("cpu ")?
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect();
        let total: u64 = nums.iter().take(8).sum();
        // idle + iowait
        let idle = nums.get(3)? + nums.get(4).copied().unwrap_or(0);
        Some((total - idle, total))
    }

    /// A field of /proc/meminfo or /proc/self/status, in kB.
    pub fn kb_field(text: &str, name: &str) -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }

    /// Total and available memory.
    pub fn memory_kb() -> Option<(u64, u64)> {
        let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
        Some((
            kb_field(&meminfo, "MemTotal")?,
            kb_field(&meminfo, "MemAvailable")?,
        ))
    }

    pub fn uptime_s() -> Option<u64> {
        let u = std::fs::read_to_string("/proc/uptime").ok()?;
        u.split_whitespace()
            .next()?
            .parse::<f64>()
            .ok()
            .map(|s| s as u64)
    }

    /// mobimux's resident memory and its threads.
    pub fn own_memory_kb_and_threads() -> (Option<u64>, Option<u64>) {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let threads = status
            .lines()
            .find_map(|l| l.strip_prefix("Threads:"))
            .and_then(|v| v.trim().parse().ok());
        (kb_field(&status, "VmRSS"), threads)
    }
}

/// macOS: the Mach host statistics, `sysctl` and libproc.
#[cfg(target_os = "macos")]
mod platform {
    use std::mem::{MaybeUninit, size_of};

    // libSystem's, declared here: the libc crate deprecates its copy in favour of the mach2
    // crate, a dependency for this one call.
    unsafe extern "C" {
        fn mach_host_self() -> libc::mach_port_t;
    }

    /// Busy and total CPU ticks since boot, over all cores.
    pub fn cpu_times() -> Option<(u64, u64)> {
        let mut info = MaybeUninit::<libc::host_cpu_load_info>::zeroed();
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        // SAFETY: the buffer is a host_cpu_load_info, `count` integers long.
        let r = unsafe {
            libc::host_statistics(
                mach_host_self(),
                libc::HOST_CPU_LOAD_INFO,
                info.as_mut_ptr().cast(),
                &mut count,
            )
        };
        if r != libc::KERN_SUCCESS {
            return None;
        }
        // SAFETY: filled in, as the call succeeded.
        let t = unsafe { info.assume_init() }.cpu_ticks.map(u64::from);
        let idle = t[libc::CPU_STATE_IDLE as usize];
        let total: u64 = t.iter().sum();
        Some((total - idle, total))
    }

    /// Total memory, and what is free, inactive or speculative (what can be had without
    /// swapping, roughly as Linux's MemAvailable).
    pub fn memory_kb() -> Option<(u64, u64)> {
        let total = sysctl_u64(c"hw.memsize")?;
        let mut vm = MaybeUninit::<libc::vm_statistics64>::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // SAFETY: the buffer is a vm_statistics64, `count` integers long.
        let r = unsafe {
            libc::host_statistics64(
                mach_host_self(),
                libc::HOST_VM_INFO64,
                vm.as_mut_ptr().cast(),
                &mut count,
            )
        };
        if r != libc::KERN_SUCCESS {
            return None;
        }
        // SAFETY: filled in, as the call succeeded.
        let vm = unsafe { vm.assume_init() };
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = u64::try_from(page).ok()?;
        let pages = u64::from(vm.free_count)
            + u64::from(vm.inactive_count)
            + u64::from(vm.speculative_count);
        Some((total / 1024, pages * page / 1024))
    }

    pub fn uptime_s() -> Option<u64> {
        let mut boot = MaybeUninit::<libc::timeval>::zeroed();
        let mut len = size_of::<libc::timeval>();
        let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
        // SAFETY: the buffer is a timeval of the size given.
        let r = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                boot.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if r != 0 {
            return None;
        }
        // SAFETY: filled in, as sysctl succeeded.
        let boot = u64::try_from(unsafe { boot.assume_init() }.tv_sec).ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        now.checked_sub(boot)
    }

    /// mobimux's resident memory and its threads.
    pub fn own_memory_kb_and_threads() -> (Option<u64>, Option<u64>) {
        let mut info = MaybeUninit::<libc::proc_taskinfo>::zeroed();
        let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: the buffer is a proc_taskinfo of the size given; getpid cannot fail.
        let n = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if n != size {
            return (None, None);
        }
        // SAFETY: filled in whole, as the size came back.
        let info = unsafe { info.assume_init() };
        (
            Some(info.pti_resident_size / 1024),
            u64::try_from(info.pti_threadnum).ok(),
        )
    }

    fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
        let mut v: u64 = 0;
        let mut len = size_of::<u64>();
        // SAFETY: `v` is a u64 of the size given; the name is NUL-ended.
        let r = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&raw mut v).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (r == 0).then_some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_the_machine_and_itself() {
        let s = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(sample(Path::new("Cargo.toml")));
        assert!(s.system.cpu.is_some_and(|c| (0.0..=100.0).contains(&c)));
        assert!(s.system.memory.is_some_and(|m| (0.0..=100.0).contains(&m)));
        assert!(s.system.memory_total_mb.is_some_and(|m| m > 0));
        assert!(s.system.load.is_some());
        assert!(s.system.uptime_s.is_some_and(|u| u > 0));
        assert!(s.process.cpu.is_some());
        assert!(s.process.rss_mb.is_some_and(|r| r > 0.0));
        assert!(s.process.threads.is_some_and(|t| t > 0));
        assert!(s.process.open_files.is_some_and(|f| f > 0));
        assert!(s.process.binary_mb.is_some_and(|b| b > 0.0));
        assert!(s.process.state_kb.is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_cpu_and_memory_fields() {
        use platform::{cpu_times_of, kb_field};
        assert_eq!(
            cpu_times_of("cpu  100 0 50 800 50 0 0 0 0 0"),
            Some((150, 1000))
        );
        let meminfo = "MemTotal:       16000000 kB\nMemAvailable:    4000000 kB\n";
        assert_eq!(kb_field(meminfo, "MemTotal"), Some(16_000_000));
        assert_eq!(kb_field(meminfo, "MemAvailable"), Some(4_000_000));
        assert_eq!(kb_field(meminfo, "SwapTotal"), None);
    }
}
