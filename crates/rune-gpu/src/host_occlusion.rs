//! Host-controlled occlusion override state for native Metal surfaces.

#![cfg_attr(feature = "test-gpu-noop", allow(dead_code))]

use std::sync::atomic::{AtomicU8, Ordering};

/// Explicit occlusion override state stored atomically per native Metal surface.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// No active override: main-thread acquires consult AppKit's live `NSWindow.occlusionState`,
    /// and off-main-thread leases report not occluded without touching AppKit.
    Auto = 0,
    /// Host marked the surface not occluded (`false` / `Some(false)`): main-thread acquires
    /// proceed even while AppKit still reports the window occluded, and automatically return to
    /// [`Self::Auto`] the first time AppKit reports the window visible.
    Visible = 1,
    /// Host marked the surface occluded (`true` / `Some(true)`): off-main-thread leases report
    /// occluded without touching AppKit, while main-thread acquires still consult live AppKit
    /// state so a stale host flag cannot freeze a visible window.
    Occluded = 2,
}

impl State {
    #[inline]
    const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Visible,
            2 => Self::Occluded,
            _ => Self::Auto,
        }
    }
}

/// Host-controlled occlusion override for a native Metal surface.
#[derive(Debug, Default)]
pub(crate) struct HostOcclusion {
    state: AtomicU8,
}

impl HostOcclusion {
    pub(crate) const fn new() -> Self {
        Self { state: AtomicU8::new(State::Auto as u8) }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline]
    fn load(&self) -> State {
        State::from_u8(self.state.load(Ordering::Acquire))
    }

    pub(crate) fn set(&self, occluded: Option<bool>) {
        let next = match occluded {
            None => State::Auto,
            Some(false) => State::Visible,
            Some(true) => State::Occluded,
        };
        self.state.store(next as u8, Ordering::Release);
    }

    pub(crate) fn reset_relaxed(&self) {
        self.state.store(State::Auto as u8, Ordering::Relaxed);
    }

    /// Resolves whether a macOS surface should treat itself as occluded.
    ///
    /// - While `off_main_lease` is active, never invokes `query_appkit` and returns `true` only
    ///   when explicitly set to `Some(true)`.
    /// - On the main thread (`off_main_lease == false`), `query_appkit()` returns `Some(occluded)`
    ///   from AppKit (or `None` if called off-main without a lease, which reports non-occluded
    ///   without changing state):
    ///   - `Visible` (`Some(false)`) allows acquisition even when AppKit reports occluded, and
    ///     atomically returns to `Auto` via CAS the first time AppKit reports the window visible.
    ///   - `Auto` (`None`) and `Occluded` (`Some(true)`) follow live AppKit state so a stale
    ///     `true` never freezes a visible window.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn resolve_macos(
        &self,
        off_main_lease: bool,
        query_appkit: impl FnOnce() -> Option<bool>,
    ) -> bool {
        let state = self.load();
        if off_main_lease {
            return state == State::Occluded;
        }
        let Some(appkit_occluded) = query_appkit() else {
            return false;
        };
        if state == State::Visible {
            if !appkit_occluded {
                self.state
                    .compare_exchange(
                        State::Visible as u8,
                        State::Auto as u8,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .ok();
            }
            return false;
        }
        appkit_occluded
    }
}

#[cfg(test)]
#[path = "host_occlusion_tests.rs"]
mod tests;
