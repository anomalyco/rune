//! Windows memory-pressure monitor backed by `CreateMemoryResourceNotification` /
//! `QueryMemoryResourceNotification(LowMemoryResourceNotification)`, throttled cleanly and
//! gated with hysteresis + cooldown.

#![allow(unsafe_code)]

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::time::Instant;

use super::{MemoryPressure, POLL_RECOVERY_HOLD, PressureGate, WARNING_COOLDOWN};

/// Minimum interval between `QueryMemoryResourceNotification` probes.
const WINDOWS_POLL_INTERVAL: Duration = Duration::from_secs(1);

struct Win32State {
    last_probe: Option<Instant>,
    gate: PressureGate,
    pending_warning: bool,
}

impl Win32State {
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
            .is_some_and(|prev| now.saturating_duration_since(prev) < WINDOWS_POLL_INTERVAL)
        {
            return;
        }
        self.last_probe = Some(now);
        let sample = if query_low_memory() {
            MemoryPressure::Warning
        } else {
            MemoryPressure::Normal
        };
        let outcome = self.gate.observe(sample, now);
        if outcome.fire_warning {
            self.pending_warning = true;
        }
    }
}

static STATE: Mutex<Win32State> = Mutex::new(Win32State::new());

fn query_low_memory() -> bool {
    use rune_win32::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };
    static EVENT: OnceLock<usize> = OnceLock::new();
    // SAFETY: the notification handle is created once and lives for the process lifetime.
    let event = *EVENT.get_or_init(|| {
        (unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) }) as usize
    });
    let mut low = 0;
    // SAFETY: `event` is a valid low-memory resource notification handle and `low` is a writable BOOL.
    event != 0 && unsafe { QueryMemoryResourceNotification(event as _, &mut low) } != 0 && low != 0
}

#[doc(hidden)] pub fn low_memory() -> bool {
    let now = crate::time::now();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.refresh(now);
    state.gate.is_low()
}

#[doc(hidden)] pub fn current_level() -> MemoryPressure {
    let now = crate::time::now();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.refresh(now);
    state.gate.level()
}

#[doc(hidden)] pub fn take_pending_warning(now: Instant) -> bool {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.refresh(now);
    std::mem::take(&mut state.pending_warning)
}

#[doc(hidden)] pub fn reset() {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    *state = Win32State::new();
}
