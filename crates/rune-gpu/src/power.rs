//! Process-wide startup GPU adapter power preference.
//!
//! Lets apps request `wgpu::PowerPreference::HighPerformance` or `wgpu::PowerPreference::LowPower`
//! without mutating `WGPU_POWER_PREF` via `unsafe` `std::env::set_var`, while preserving user
//! environment overrides (`WGPU_ADAPTER_NAME` and `WGPU_POWER_PREF`) and leaving the default
//! (`wgpu::PowerPreference::None`) unchanged.

use std::sync::atomic::{AtomicU8, Ordering};

const NONE: u8 = 0;
const LOW_POWER: u8 = 1;
const HIGH_PERFORMANCE: u8 = 2;

static PREFERENCE: AtomicU8 = AtomicU8::new(NONE);

const fn encode(preference: crate::PowerPreference) -> u8 {
    match preference {
        crate::PowerPreference::None => NONE,
        crate::PowerPreference::LowPower => LOW_POWER,
        crate::PowerPreference::HighPerformance => HIGH_PERFORMANCE,
    }
}

const fn decode(raw: u8) -> crate::PowerPreference {
    match raw {
        LOW_POWER => crate::PowerPreference::LowPower,
        HIGH_PERFORMANCE => crate::PowerPreference::HighPerformance,
        _ => crate::PowerPreference::None,
    }
}

/// Sets the process-wide startup GPU power preference for adapters chosen from now on.
///
/// Returns `true` when the preference changed, so a caller with a prewarmed or parked GPU built
/// under the previous preference can restart or discard it. Passing
/// [`wgpu::PowerPreference::None`] restores Rune's default automatic selection.
pub fn choose(preference: crate::PowerPreference) -> bool {
    let next = encode(preference);
    PREFERENCE.swap(next, Ordering::AcqRel) != next
}

/// Returns the currently configured process-wide startup GPU power preference
/// (`wgpu::PowerPreference::None` by default).
pub fn current() -> crate::PowerPreference {
    decode(PREFERENCE.load(Ordering::Acquire))
}

/// Returns the active explicit app power preference (`Some(LowPower)` or
/// `Some(HighPerformance)`), or `None` when the app left adapter selection at its default
/// (`wgpu::PowerPreference::None`).
pub fn preferred() -> Option<crate::PowerPreference> {
    match current() {
        crate::PowerPreference::None => None,
        preference => Some(preference),
    }
}

/// Resets the process-wide startup GPU power preference back to `wgpu::PowerPreference::None`.
#[doc(hidden)]
pub fn clear() {
    PREFERENCE.store(NONE, Ordering::Release);
}

#[cfg(test)]
#[path = "power_tests.rs"]
mod tests;