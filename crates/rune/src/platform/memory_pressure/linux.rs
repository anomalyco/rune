//! Linux memory-pressure probe reading `/proc/pressure/memory` (PSI), `/proc/meminfo`, and
//! (when inside a memory-limited cgroup v2) cgroup `memory.pressure` / `memory.current` +
//! `memory.max`, throttled cleanly and gated with hysteresis + cooldown.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::time::Instant;

use super::{
    MemoryPressure, POLL_RECOVERY_HOLD, PressureGate, WARNING_COOLDOWN, classify_cgroup_memory,
    classify_meminfo, classify_psi_memory, parse_cgroup_v2_path, parse_proc_meminfo,
    parse_proc_pressure_memory,
};

/// Minimum interval between procfs / cgroupfs memory-pressure reads.
const LINUX_POLL_INTERVAL: Duration = Duration::from_secs(2);

struct LinuxState {
    last_probe: Option<Instant>,
    gate: PressureGate,
    pending_warning: bool,
}

impl LinuxState {
    const fn new() -> Self {
        Self {
            last_probe: None,
            gate: PressureGate::new(WARNING_COOLDOWN, POLL_RECOVERY_HOLD),
            pending_warning: false,
        }
    }

    fn refresh(&mut self, now: Instant) {
        if self
            .last_probe
            .is_some_and(|prev| now.saturating_duration_since(prev) < LINUX_POLL_INTERVAL)
        {
            return;
        }
        self.last_probe = Some(now);
        let sample = probe_linux_memory();
        let outcome = self.gate.observe(sample, now);
        if outcome.fire_warning {
            self.pending_warning = true;
        }
    }
}

static STATE: Mutex<LinuxState> = Mutex::new(LinuxState::new());
static CGROUP_V2_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

fn cgroup_v2_dir() -> Option<&'static Path> {
    CGROUP_V2_DIR
        .get_or_init(|| {
            let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
            let rel = parse_cgroup_v2_path(&text)?;
            let dir = PathBuf::from(format!("/sys/fs/cgroup{rel}"));
            dir.is_dir().then_some(dir)
        })
        .as_deref()
}

fn probe_psi_file(path: &Path) -> MemoryPressure {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| parse_proc_pressure_memory(&text))
        .map(classify_psi_memory)
        .unwrap_or(MemoryPressure::Normal)
}

fn probe_linux_memory() -> MemoryPressure {
    let psi = probe_psi_file(Path::new("/proc/pressure/memory"));
    let meminfo = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| parse_proc_meminfo(&text))
        .map(classify_meminfo)
        .unwrap_or(MemoryPressure::Normal);
    let mut level = psi.max(meminfo);
    if let Some(dir) = cgroup_v2_dir() {
        level = level.max(probe_psi_file(&dir.join("memory.pressure")));
        if let (Ok(current), Ok(max)) = (
            std::fs::read_to_string(dir.join("memory.current")),
            std::fs::read_to_string(dir.join("memory.max")),
        ) && let Some(cgroup_level) = classify_cgroup_memory(&current, &max)
        {
            level = level.max(cgroup_level);
        }
    }
    level
}

pub(super) fn low_memory() -> bool {
    let now = crate::time::now();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.refresh(now);
    state.gate.is_low()
}

pub(super) fn take_pending_warning(now: Instant) -> bool {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.refresh(now);
    std::mem::take(&mut state.pending_warning)
}

pub(super) fn reset() {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    *state = LinuxState::new();
}
