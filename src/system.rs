//! How the machine and mobimux itself are doing, for the status page. Read each time it is asked
//! for: from `/proc` on Linux, from sysinfo on macOS.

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
fn self_cpu_secs() -> f64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// Measures the machine and mobimux over a moment. `state` is the store's file.
pub async fn sample(state: &Path) -> Sample {
    let machine = platform::cpu_start();
    let (self_before, started) = (self_cpu_secs(), Instant::now());
    tokio::time::sleep(CPU_SAMPLE).await;
    let cpu = platform::cpu_busy(machine);
    let self_cpu =
        (self_cpu_secs() - self_before).max(0.0) * 100.0 / started.elapsed().as_secs_f64();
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
        load: platform::load(),
        uptime_s: platform::uptime_s(),
    };
    let process = Process {
        cpu: Some(self_cpu),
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
    /// Where the machine's CPU stood as a measurement began: busy and total jiffies.
    pub type CpuStart = Option<(u64, u64)>;

    pub fn cpu_start() -> CpuStart {
        cpu_times()
    }

    /// Share of all CPU time spent busy since `start`, 0 to 100.
    pub fn cpu_busy(start: CpuStart) -> Option<f64> {
        let ((b0, t0), (b1, t1)) = (start?, cpu_times()?);
        (t1 > t0).then(|| b1.saturating_sub(b0) as f64 * 100.0 / (t1 - t0) as f64)
    }

    /// Load averages over 1, 5, and 15 minutes, from /proc/loadavg.
    pub fn load() -> Option<[f64; 3]> {
        load_of(&std::fs::read_to_string("/proc/loadavg").ok()?)
    }

    pub fn load_of(text: &str) -> Option<[f64; 3]> {
        let mut n = text.split_whitespace().map(|v| v.parse::<f64>().ok());
        Some([n.next()??, n.next()??, n.next()??])
    }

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

/// macOS: sysinfo (which reads the Mach host statistics, `sysctl` and libproc).
#[cfg(target_os = "macos")]
mod platform {
    use sysinfo::{
        CpuRefreshKind, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind,
        System,
    };

    /// The machine's CPU as a measurement began.
    pub type CpuStart = Option<System>;

    pub fn cpu_start() -> CpuStart {
        System::new_with_specifics(
            RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing().with_usage()),
        )
        .ok()
    }

    /// Share of all CPU time spent busy since `start`, 0 to 100.
    pub fn cpu_busy(start: CpuStart) -> Option<f64> {
        let mut s = start?;
        s.refresh_cpu_usage();
        Some(f64::from(s.global_cpu_usage()))
    }

    /// Load averages over 1, 5, and 15 minutes.
    pub fn load() -> Option<[f64; 3]> {
        System::load_average()
            .ok()
            .map(|l| [l.one, l.five, l.fifteen])
    }

    /// Total memory, and what can be had without swapping.
    pub fn memory_kb() -> Option<(u64, u64)> {
        let mut s = System::new().ok()?;
        s.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
        let total = s.total_memory();
        (total > 0).then(|| (total / 1024, s.available_memory() / 1024))
    }

    pub fn uptime_s() -> Option<u64> {
        System::uptime().ok()
    }

    /// mobimux's resident memory; sysinfo does not count a macOS process's threads.
    pub fn own_memory_kb_and_threads() -> (Option<u64>, Option<u64>) {
        let me = Pid::from_u32(std::process::id());
        let Ok(mut s) = System::new() else {
            return (None, None);
        };
        s.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[me]),
            false,
            ProcessRefreshKind::nothing()
                .with_memory()
                .without_cwd()
                .without_root(),
        );
        (s.process(me).map(|p| p.memory() / 1024), None)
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
        #[cfg(target_os = "linux")]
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
        assert_eq!(
            platform::load_of("0.52 0.58 0.59 2/913 12345\n"),
            Some([0.52, 0.58, 0.59])
        );
        assert_eq!(platform::load_of("0.52"), None);
    }
}
