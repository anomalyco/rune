//! Desktop OS memory-pressure detection driving [`crate::window::rest::low_memory`] and
//! [`crate::App::on_memory_warning`] across macOS, Linux, and Windows.
//!
//! - **macOS:** GCD `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` (`NORMAL`, `WARN`, `CRITICAL`),
//!   updating an atomic low-memory flag and waking the event loop on pressure entry/escalation.
//! - **Linux:** Throttled reads of `/proc/pressure/memory` (PSI), `/proc/meminfo`, and (when
//!   running inside a memory-limited cgroup v2) cgroup `memory.pressure` / `memory.current` +
//!   `memory.max`.
//! - **Windows:** Throttled `QueryMemoryResourceNotification(LowMemoryResourceNotification)`
//!   feeding the same edge-triggered hysteresis/cooldown gate so `low_memory()` and
//!   `App::on_memory_warning` stay synchronized without firing every frame.

use std::time::Duration;

use crate::time::Instant;

#[cfg(target_os = "linux")]
#[path = "memory_pressure/linux.rs"]
mod linux;
#[cfg(target_os = "macos")]
#[path = "memory_pressure/macos.rs"]
mod macos;
#[cfg(target_os = "windows")]
#[path = "memory_pressure/win32.rs"]
mod win32;

/// Normalized OS memory pressure level across desktop platforms.
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "linux")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
#[doc(hidden)] pub enum MemoryPressure {
    /// Normal memory availability.
    #[default]
    Normal = 0,
    /// System is short on available memory (macOS `WARN`, Linux moderate PSI / low
    /// `MemAvailable`, Windows `LowMemoryResourceNotification`).
    Warning = 1,
    /// System is critically short on memory (macOS `CRITICAL`, Linux high PSI / very low
    /// `MemAvailable`).
    Critical = 2,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
impl MemoryPressure {
    #[doc(hidden)] pub const fn is_low(self) -> bool {
        !matches!(self, Self::Normal)
    }
}

/// Apple `<dispatch/source.h>` `DISPATCH_MEMORYPRESSURE_NORMAL`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const DISPATCH_MEMORYPRESSURE_NORMAL: u64 = 0x01;
/// Apple `<dispatch/source.h>` `DISPATCH_MEMORYPRESSURE_WARN`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const DISPATCH_MEMORYPRESSURE_WARN: u64 = 0x02;
/// Apple `<dispatch/source.h>` `DISPATCH_MEMORYPRESSURE_CRITICAL`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const DISPATCH_MEMORYPRESSURE_CRITICAL: u64 = 0x04;

/// Classifies the coalesced bitmask from `dispatch_source_get_data` for
/// `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`. Highest severity wins when multiple flags coalesce.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const fn classify_macos_flags(flags: u64) -> Option<MemoryPressure> {
    if (flags & DISPATCH_MEMORYPRESSURE_CRITICAL) != 0 {
        Some(MemoryPressure::Critical)
    } else if (flags & DISPATCH_MEMORYPRESSURE_WARN) != 0 {
        Some(MemoryPressure::Warning)
    } else if (flags & DISPATCH_MEMORYPRESSURE_NORMAL) != 0 {
        Some(MemoryPressure::Normal)
    } else {
        None
    }
}

/// Linux PSI `some avg10` percentage threshold for [`MemoryPressure::Warning`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub const PSI_SOME_WARN: f32 = 10.0;
/// Linux PSI `some avg10` percentage threshold for [`MemoryPressure::Critical`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub const PSI_SOME_CRITICAL: f32 = 40.0;
/// Linux PSI `full avg10` percentage threshold for [`MemoryPressure::Warning`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub const PSI_FULL_WARN: f32 = 2.0;
/// Linux PSI `full avg10` percentage threshold for [`MemoryPressure::Critical`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub const PSI_FULL_CRITICAL: f32 = 10.0;

/// Linux `/proc/meminfo` available/total percentage below which [`MemoryPressure::Warning`] triggers.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub const MEMINFO_WARN_PERCENT: u64 = 10;
/// Linux `/proc/meminfo` available/total percentage below which [`MemoryPressure::Critical`] triggers.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub const MEMINFO_CRITICAL_PERCENT: u64 = 5;

/// Parsed 10-second stall averages from Linux `/proc/pressure/memory` (or cgroup `memory.pressure`).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct PsiMemory {
    #[doc(hidden)] pub some_avg10: f32,
    #[doc(hidden)] pub full_avg10: f32,
}

/// Parses Linux `/proc/pressure/memory` (or cgroup v2 `memory.pressure`) `avg10` percentages.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn parse_proc_pressure_memory(text: &str) -> Option<PsiMemory> {
    let mut some_avg10: Option<f32> = None;
    let mut full_avg10: Option<f32> = None;
    for line in text.lines() {
        let mut tokens = line.split_whitespace();
        let Some(kind) = tokens.next() else {
            continue;
        };
        let avg10 = tokens
            .find_map(|tok| tok.strip_prefix("avg10="))
            .and_then(|val| val.parse::<f32>().ok())
            .filter(|val| val.is_finite() && *val >= 0.0);
        let Some(avg10) = avg10 else {
            continue;
        };
        match kind {
            "some" => some_avg10 = Some(avg10),
            "full" => full_avg10 = Some(avg10),
            _ => {}
        }
    }
    if some_avg10.is_none() && full_avg10.is_none() {
        return None;
    }
    Some(PsiMemory {
        some_avg10: some_avg10.unwrap_or(0.0),
        full_avg10: full_avg10.unwrap_or(0.0),
    })
}

/// Classifies parsed Linux PSI memory averages into a [`MemoryPressure`] level.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn classify_psi_memory(psi: PsiMemory) -> MemoryPressure {
    if psi.full_avg10 >= PSI_FULL_CRITICAL || psi.some_avg10 >= PSI_SOME_CRITICAL {
        MemoryPressure::Critical
    } else if psi.full_avg10 >= PSI_FULL_WARN || psi.some_avg10 >= PSI_SOME_WARN {
        MemoryPressure::Warning
    } else {
        MemoryPressure::Normal
    }
}

/// Parsed `MemTotal` and `MemAvailable` counts (in KiB) from Linux `/proc/meminfo`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct MemInfo {
    #[doc(hidden)] pub total_kb: u64,
    #[doc(hidden)] pub available_kb: u64,
}

/// Parses `MemTotal` and `MemAvailable` from Linux `/proc/meminfo`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn parse_proc_meminfo(text: &str) -> Option<MemInfo> {
    let mut total_kb: Option<u64> = None;
    let mut available_kb: Option<u64> = None;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let kb = rest
            .split_whitespace()
            .next()
            .and_then(|val| val.parse::<u64>().ok());
        let Some(kb) = kb else {
            continue;
        };
        match key {
            "MemTotal" => total_kb = Some(kb),
            "MemAvailable" => available_kb = Some(kb),
            _ => {}
        }
        if total_kb.is_some() && available_kb.is_some() {
            break;
        }
    }
    let total_kb = total_kb.filter(|&total| total > 0)?;
    let available_kb = available_kb?.min(total_kb);
    Some(MemInfo {
        total_kb,
        available_kb,
    })
}

/// Classifies Linux `MemAvailable / MemTotal` into a [`MemoryPressure`] level.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn classify_meminfo(info: MemInfo) -> MemoryPressure {
    let avail = u128::from(info.available_kb) * 100;
    let total = u128::from(info.total_kb);
    if avail < total * u128::from(MEMINFO_CRITICAL_PERCENT) {
        MemoryPressure::Critical
    } else if avail < total * u128::from(MEMINFO_WARN_PERCENT) {
        MemoryPressure::Warning
    } else {
        MemoryPressure::Normal
    }
}

/// Extracts the cgroup v2 path from Linux `/proc/self/cgroup` (`0::<path>`), including
/// namespace-root `"/"`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn parse_cgroup_v2_path(text: &str) -> Option<&str> {
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("0::") {
            let path = path.trim();
            if path.starts_with('/') && !path.split('/').any(|seg| seg == "..") {
                return Some(path);
            }
        }
    }
    None
}

/// Classifies Linux cgroup v2 `memory.current` and `memory.max` files into a [`MemoryPressure`]
/// level. Returns `None` when `memory.max` is `"max"` (unlimited) or unparseable.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn classify_cgroup_memory(current_text: &str, max_text: &str) -> Option<MemoryPressure> {
    let max_bytes = max_text.trim().parse::<u64>().ok().filter(|&m| m > 0)?;
    let current_bytes = current_text.trim().parse::<u64>().ok()?;
    let available_bytes = max_bytes.saturating_sub(current_bytes);
    Some(classify_meminfo(MemInfo {
        total_kb: max_bytes,
        available_kb: available_bytes,
    }))
}

/// Minimum interval between consecutive `App::on_memory_warning` firings on pressure re-entry.
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
#[doc(hidden)] pub const WARNING_COOLDOWN: Duration = Duration::from_secs(10);

/// Consecutive `Normal` duration required before a polled source clears low-memory pressure.
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
#[doc(hidden)] pub const POLL_RECOVERY_HOLD: Duration = Duration::from_secs(5);

/// Result of feeding one OS pressure observation into [`PressureGate`].
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PressureOutcome {
    /// Current effective low-memory state (drives `rest::low_memory()`).
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    #[doc(hidden)] pub low_memory: bool,
    /// Whether this observation should trigger `App::on_memory_warning` and Rune's pressure trim.
    #[doc(hidden)] pub fire_warning: bool,
}

/// Edge-triggered memory-pressure gate with recovery hysteresis and warning cooldown.
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct PressureGate {
    #[doc(hidden)] pub level: MemoryPressure,
    #[doc(hidden)] pub peak_level: MemoryPressure,
    #[doc(hidden)] pub normal_since: Option<Instant>,
    #[doc(hidden)] pub last_warning: Option<Instant>,
    #[doc(hidden)] pub cooldown: Duration,
    #[doc(hidden)] pub recovery_hold: Duration,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "macos", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
impl PressureGate {
    #[doc(hidden)] pub const fn new(cooldown: Duration, recovery_hold: Duration) -> Self {
        Self {
            level: MemoryPressure::Normal,
            peak_level: MemoryPressure::Normal,
            normal_since: None,
            last_warning: None,
            cooldown,
            recovery_hold,
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[doc(hidden)] pub const fn is_low(&self) -> bool {
        self.level.is_low()
    }

    #[doc(hidden)] pub const fn level(&self) -> MemoryPressure {
        self.level
    }

    #[doc(hidden)] pub fn observe(&mut self, sample: MemoryPressure, now: Instant) -> PressureOutcome {
        match sample {
            MemoryPressure::Normal => {
                if self.level == MemoryPressure::Normal {
                    self.normal_since = None;
                    return PressureOutcome {
                        low_memory: false,
                        fire_warning: false,
                    };
                }
                let since = *self.normal_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= self.recovery_hold {
                    self.level = MemoryPressure::Normal;
                    self.peak_level = MemoryPressure::Normal;
                    self.normal_since = None;
                }
                PressureOutcome {
                    low_memory: self.level.is_low(),
                    fire_warning: false,
                }
            }
            MemoryPressure::Warning | MemoryPressure::Critical => {
                self.normal_since = None;
                let entered_from_normal = self.level == MemoryPressure::Normal;
                let escalated_peak = !entered_from_normal && sample > self.peak_level;
                self.level = sample;
                if sample > self.peak_level {
                    self.peak_level = sample;
                }
                let cooldown_ready = self
                    .last_warning
                    .is_none_or(|prev| now.saturating_duration_since(prev) >= self.cooldown);
                let fire_warning = (entered_from_normal && cooldown_ready) || escalated_peak;
                if fire_warning {
                    self.last_warning = Some(now);
                }
                PressureOutcome {
                    low_memory: true,
                    fire_warning,
                }
            }
        }
    }
}

/// Current normalized desktop OS memory-pressure severity (`Normal`, `Warning`, or `Critical`).
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub fn current_level() -> MemoryPressure {
    #[cfg(target_os = "macos")]
    {
        macos::current_level()
    }
    #[cfg(target_os = "linux")]
    {
        linux::current_level()
    }
    #[cfg(target_os = "windows")]
    {
        win32::current_level()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        MemoryPressure::Normal
    }
}

/// Whether the operating system currently reports low memory / memory pressure.
#[doc(hidden)] pub fn low_memory() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::low_memory()
    }
    #[cfg(target_os = "linux")]
    {
        linux::low_memory()
    }
    #[cfg(target_os = "windows")]
    {
        win32::low_memory()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

/// Event-loop subsystem owning the desktop OS memory-pressure monitor.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct MemoryPressureWatch {
    active: bool,
    #[cfg(target_os = "macos")]
    _macos: Option<macos::MacMemoryPressureWatch>,
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl MemoryPressureWatch {
    /// Starts the platform memory-pressure monitor once the event loop resumes.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    #[doc(hidden)] pub fn start(
        &mut self,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        if self.active {
            return;
        }
        self.active = true;
        #[cfg(target_os = "macos")]
        {
            let wake_proxy = proxy.clone();
            let emit = std::sync::Arc::new(move || {
                wake_proxy
                    .send_event(crate::window::WakeEvent::MemoryWarning)
                    .ok();
            });
            self._macos = macos::MacMemoryPressureWatch::new(emit);
        }
        #[cfg(target_os = "linux")]
        linux::reset();
        #[cfg(target_os = "windows")]
        win32::reset();
    }

    /// Checks throttled Linux / Windows memory-pressure probes on active event-loop turns and
    /// returns `true` when an edge-triggered warning transition occurred. No-op on macOS (which
    /// wakes asynchronously via `WakeEvent::MemoryWarning`).
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "windows")),
        allow(unused_variables)
    )]
    #[doc(hidden)] pub fn poll(&self, now: Instant) -> bool {
        if !self.active {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            linux::take_pending_warning(now)
        }
        #[cfg(target_os = "windows")]
        {
            win32::take_pending_warning(now)
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            false
        }
    }

    /// Cancels and releases the platform monitor before the event loop exits.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.active = false;
        #[cfg(target_os = "macos")]
        {
            self._macos = None;
        }
        #[cfg(target_os = "linux")]
        linux::reset();
        #[cfg(target_os = "windows")]
        win32::reset();
    }
}
