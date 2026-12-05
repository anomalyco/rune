//! Process memory usage counters across platforms.

#[cfg(any(target_os = "linux", test))]
pub(crate) mod linux;
#[cfg(windows)]
pub(crate) mod windows;

/// This process's memory and open files, each `None` where it can't be read.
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
}

/// Process memory (and on macOS, open file) counts without walking threads or heap counters.
///
/// - macOS: `footprint`, `footprint_peak`, `resident`, and `fds` via libproc.
/// - Windows: `resident` (working set), `resident_peak`, and `private_commit` via
///   `K32GetProcessMemoryInfo`.
/// - Linux: `resident` (`VmRSS`), `resident_peak` (`VmHWM`), and `anonymous_resident` (`RssAnon`)
///   from `/proc/self/status`.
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