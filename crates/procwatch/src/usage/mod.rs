//! Process memory and CPU usage counters across platforms.

use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", test))]
pub(crate) mod linux;
#[cfg(windows)]
pub(crate) mod windows;

/// This process's memory, CPU time, and open files, each `None` where it can't be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Usage {
    /// Physical footprint, as in [`crate::Snapshot::footprint`] (macOS `ri_phys_footprint`).
    pub footprint: Option<u64>,
    /// Lifetime peak of [`Self::footprint`] (macOS `ri_lifetime_max_phys_footprint`).
    pub footprint_peak: Option<u64>,
    /// Resident memory / working set in bytes.
    pub resident: Option<u64>,
    /// Lifetime peak of [`Self::resident`] (Windows `PeakWorkingSetSize`, Linux `VmHWM`).
    pub resident_peak: Option<u64>,
    /// Committed private memory in bytes (Windows `PrivateUsage`).
    pub private_commit: Option<u64>,
    /// Anonymous resident memory in bytes (Linux `RssAnon`).
    pub anonymous_resident: Option<u64>,
    /// Open file descriptors, when available without walking threads.
    pub fds: Option<u32>,
    /// Cumulative user + kernel CPU time over the process's life, exited threads included.
    pub cpu_time: Option<Duration>,
}

impl Usage {
    /// The platform's primary memory figure in bytes, matching what each OS task manager reports:
    ///
    /// - macOS: [`Self::footprint`] (Activity Monitor "Memory").
    /// - Windows: [`Self::private_commit`] (committed private bytes; falls back to
    ///   [`Self::resident`] if private commit was unavailable).
    /// - Linux: [`Self::resident`] (`VmRSS`).
    ///
    /// Returns `None` when none of those counters are present.
    pub fn native_memory(&self) -> Option<u64> {
        self.footprint.or(self.private_commit).or(self.resident)
    }
}

/// Process memory, cumulative CPU time, and (on macOS) open file counts without walking threads
/// or heap counters.
///
/// - macOS: `footprint`, `footprint_peak`, `resident`, `cpu_time` (user + kernel, exited threads
///   included), and `fds` via libproc (`proc_pid_rusage` / `proc_pidinfo`).
/// - Windows: `resident` (working set), `resident_peak`, and `private_commit` via
///   `K32GetProcessMemoryInfo`, plus `cpu_time` (user + kernel) via `GetProcessTimes`.
/// - Linux: `resident` (`VmRSS`), `resident_peak` (`VmHWM`), and `anonymous_resident` (`RssAnon`)
///   from `/proc/self/status`, plus `cpu_time` (user + kernel) via `CLOCK_PROCESS_CPUTIME_ID`.
/// - Other targets (including `wasm32` and iOS): all fields `None`.
///
/// A failed read leaves its fields `None`.
pub fn usage() -> Usage {
    #[cfg(target_os = "macos")]
    {
        crate::macos_usage()
    }
    #[cfg(windows)]
    {
        windows::usage()
    }
    #[cfg(target_os = "linux")]
    {
        linux::usage()
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        Usage::default()
    }
}

/// Turns consecutive [`Usage::cpu_time`] readings into average CPU usage as a percentage
/// (`0.0..=100.0`) of available logical cores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuMeter {
    cores: usize,
    last: Option<(Instant, Duration)>,
}

impl Default for CpuMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuMeter {
    /// Creates a meter normalized by [`std::thread::available_parallelism`] (falling back to `1`).
    pub fn new() -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self::with_cores(cores)
    }

    /// Creates a meter normalized by `cores` (clamped to at least `1`).
    pub fn with_cores(cores: usize) -> Self {
        Self { cores: cores.max(1), last: None }
    }

    /// Number of logical cores this meter normalizes by (always at least `1`).
    pub fn cores(&self) -> usize {
        self.cores
    }

    /// Clears the baseline sample so the next reading starts a fresh interval.
    pub fn reset(&mut self) {
        self.last = None;
    }

    /// Records `usage.cpu_time` at the current monotonic instant and returns average CPU usage
    /// over the interval since the previous sample as a percentage (`0.0..=100.0`) of
    /// [`Self::cores`].
    ///
    /// Returns `None` on the first sample, when `usage.cpu_time` is `None`, on `wasm32`, or if
    /// no wall time has elapsed since the previous sample.
    pub fn sample(&mut self, usage: Usage) -> Option<f64> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = usage;
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let cpu_time = usage.cpu_time?;
            self.observe(crate::now(), cpu_time)
        }
    }

    /// Records a cumulative `cpu_time` reading taken at monotonic instant `at`, returning
    /// average CPU usage since the previous reading as a percentage (`0.0..=100.0`) of
    /// [`Self::cores`].
    ///
    /// Returns `None` on the first reading or when `at` is not strictly after the previous
    /// reading (leaving the previous baseline intact).
    pub fn observe(&mut self, at: Instant, cpu_time: Duration) -> Option<f64> {
        let Some((prev_at, prev_cpu)) = self.last else {
            self.last = Some((at, cpu_time));
            return None;
        };
        let wall = at.checked_duration_since(prev_at)?;
        if wall.is_zero() {
            return None;
        }
        self.last = Some((at, cpu_time));
        let cpu_delta = cpu_time.saturating_sub(prev_cpu);
        let pct = 100.0 * cpu_delta.as_secs_f64() / (wall.as_secs_f64() * self.cores as f64);
        Some(pct.clamp(0.0, 100.0))
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn mach_ticks_to_duration(ticks: u128, numer: u32, denom: u32) -> Duration {
    let numer = u128::from(if numer == 0 { 1 } else { numer });
    let denom = u128::from(denom.max(1));
    let nanos = ticks.saturating_mul(numer) / denom;
    let secs = (nanos / 1_000_000_000).min(u128::from(u64::MAX)) as u64;
    let subsec_nanos = (nanos % 1_000_000_000) as u32;
    Duration::new(secs, subsec_nanos)
}

#[cfg(any(windows, test))]
pub(crate) fn filetimes_100ns_to_duration(
    kernel_low: u32,
    kernel_high: u32,
    user_low: u32,
    user_high: u32,
) -> Duration {
    let kernel = (u128::from(kernel_high) << 32) | u128::from(kernel_low);
    let user = (u128::from(user_high) << 32) | u128::from(user_low);
    let ticks_100ns = kernel + user;
    let secs = (ticks_100ns / 10_000_000).min(u128::from(u64::MAX)) as u64;
    let subsec_nanos = ((ticks_100ns % 10_000_000) * 100) as u32;
    Duration::new(secs, subsec_nanos)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn timespec_to_duration(tv_sec: i64, tv_nsec: i64) -> Option<Duration> {
    if tv_sec < 0 || !(0..1_000_000_000).contains(&tv_nsec) {
        return None;
    }
    Some(Duration::new(tv_sec as u64, tv_nsec as u32))
}