//! Process memory and CPU usage counters across platforms.

use std::time::Duration;

#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) mod linux;
#[cfg(windows)]
pub(crate) mod windows;

/// This process's memory, open files, and CPU time, each `None` where it can't be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Usage {
    /// Physical footprint, as in [`crate::Snapshot::footprint`] (macOS `ri_phys_footprint`).
    pub footprint: Option<u64>,
    /// Lifetime peak of [`Self::footprint`] (macOS `ri_lifetime_max_phys_footprint`).
    pub footprint_peak: Option<u64>,
    /// Resident memory / working set in bytes.
    pub resident: Option<u64>,
    /// Lifetime peak of [`Self::resident`] (Windows `PeakWorkingSetSize`, Linux / Android `VmHWM`).
    pub resident_peak: Option<u64>,
    /// Committed private memory in bytes (Windows `PrivateUsage`).
    pub private_commit: Option<u64>,
    /// Private/anonymous resident memory in bytes.
    ///
    /// - Windows: `PrivateWorkingSetSize` from `PROCESS_MEMORY_COUNTERS_EX2` (matches Task
    ///   Manager's Memory column; resident pages private to the process, including private
    ///   copy-on-write dirtied pages in addition to private anonymous allocations). `None` on
    ///   older Windows builds without `EX2`.
    /// - Linux / Android: `RssAnon` from `/proc/self/status` (anonymous resident pages, excluding
    ///   file-backed mappings; may still include fork-shared copy-on-write anonymous pages).
    /// - macOS: `None` (use [`Self::footprint`]).
    pub anonymous_resident: Option<u64>,
    /// Open file descriptors, when available without walking threads.
    pub fds: Option<u32>,
    /// User plus kernel CPU time over this process's lifetime, exited threads included.
    pub cpu_time: Option<Duration>,
}

/// Process memory, CPU time, and (on macOS) open file counts without walking threads or heap
/// counters.
///
/// - macOS: `footprint`, `footprint_peak`, `resident`, `cpu_time`, and `fds` via libproc
///   (`proc_pid_rusage` / `RUSAGE_INFO_V4` and `PROC_PIDLISTFDS`).
/// - Windows: `resident` (working set), `resident_peak`, `private_commit` (`PrivateUsage`), and
///   `anonymous_resident` (`PrivateWorkingSetSize` via `PROCESS_MEMORY_COUNTERS_EX2`, falling
///   back to `PROCESS_MEMORY_COUNTERS_EX` with `anonymous_resident: None` on older Windows) via
///   `K32GetProcessMemoryInfo`, plus `cpu_time` via `GetProcessTimes`.
/// - Linux / Android: `resident` (`VmRSS`), `resident_peak` (`VmHWM`), and `anonymous_resident`
///   (`RssAnon`) from `/proc/self/status`, plus `cpu_time` via `getrusage(RUSAGE_SELF)`.
/// - Other targets (including `wasm32` and iOS): all fields `None`.
///
/// Each counter is read independently; a failed read leaves its fields `None`.
pub fn usage() -> Usage {
    #[cfg(target_os = "macos")]
    {
        crate::macos_usage()
    }
    #[cfg(windows)]
    {
        windows::usage()
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        linux::usage()
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux", target_os = "android")))]
    {
        Usage::default()
    }
}

/// Process memory counters only, skipping open file descriptor enumeration and CPU-time syscalls.
///
/// Leaves `fds` and `cpu_time` as `None` on every platform:
/// - macOS: `footprint`, `footprint_peak`, and `resident` via a single `proc_pid_rusage`
///   (`RUSAGE_INFO_V4`) call (zero `PROC_PIDLISTFDS` syscalls and zero heap allocations).
/// - Windows: `resident`, `resident_peak`, `private_commit`, and `anonymous_resident` via
///   `K32GetProcessMemoryInfo` (skips `GetProcessTimes`).
/// - Linux / Android: `resident` (`VmRSS`), `resident_peak` (`VmHWM`), and `anonymous_resident`
///   (`RssAnon`) from `/proc/self/status` (skips `getrusage(RUSAGE_SELF)`).
/// - Other targets (including `wasm32` and iOS): all fields `None`.
pub fn memory_usage() -> Usage {
    #[cfg(target_os = "macos")]
    {
        crate::macos_memory_usage()
    }
    #[cfg(windows)]
    {
        windows::memory_usage()
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        linux::memory_usage()
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux", target_os = "android")))]
    {
        Usage::default()
    }
}

/// Converts mach `rusage_info` user and system tick counts to a [`Duration`] using a
/// `(numer, denom)` ratio from `mach_timebase_info` (`nanos = ticks * numer / denom`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn duration_from_mach_ticks(
    user_ticks: u64,
    system_ticks: u64,
    numer: u32,
    denom: u32,
) -> Option<Duration> {
    if numer == 0 || denom == 0 {
        return None;
    }
    let total_ticks = u128::from(user_ticks) + u128::from(system_ticks);
    let nanos = total_ticks * u128::from(numer) / u128::from(denom);
    let secs = u64::try_from(nanos / 1_000_000_000).ok()?;
    let subsec_nanos = (nanos % 1_000_000_000) as u32;
    Some(Duration::new(secs, subsec_nanos))
}