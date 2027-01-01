//! Monotonic popup motion clock and explicit per-popup animation / timed-wake pacing state
//! machine for [`super::PopupHost`].

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::time::{Instant, now as system_now};

/// Unpaced fallback animation step cadence (~120 Hz) for continuously animating popups on
/// platforms without an in-flight Wayland `wl_surface.frame` callback.
#[doc(hidden)] pub const MOTION_FRAME_STEP_SECS: f64 = 0.008;

/// Monotonic clock driving popup animation deltas and timed wake deadlines.
#[derive(Clone, Default)]
#[doc(hidden)] pub enum PopupClock {
    #[default]
    System,
    /// Caller-pinned monotonic clock installed via [`PopupHost::set_clock`](super::PopupHost::set_clock).
    Pinned(Rc<Cell<Instant>>),
    /// Monotonic clock anchored to a connected headless parent runtime's logical clock.
    #[cfg(not(target_arch = "wasm32"))]
    Parent {
        origin: Instant,
        base_secs: f64,
        now: Instant,
    },
}

impl PopupClock {
    #[inline]
    #[doc(hidden)] pub fn now(&self) -> Instant {
        match self {
            Self::System => system_now(),
            Self::Pinned(cell) => cell.get(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Parent { now, .. } => *now,
        }
    }

    /// Advances a simulated host's clock to match a connected parent runtime's logical clock
    /// without overriding an explicit [`Self::Pinned`] clock or ever stepping backwards.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn sync_parent_clock(&mut self, parent_secs: f64) {
        if !parent_secs.is_finite() {
            return;
        }
        match self {
            Self::System => {
                let origin = system_now();
                *self = Self::Parent {
                    origin,
                    base_secs: parent_secs,
                    now: origin,
                };
            }
            Self::Parent { origin, base_secs, now } => {
                let delta = (parent_secs - *base_secs).max(0.0);
                if let Ok(dur) = Duration::try_from_secs_f64(delta)
                    && let Some(next) = origin.checked_add(dur)
                    && next > *now
                {
                    *now = next;
                }
            }
            Self::Pinned(_) => {}
        }
    }
}

/// Explicit per-popup motion pacing state (no raw boolean animating flags).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PopupMotionState {
    /// No active animation or scheduled timer wake in the popup's retained `Runtime`.
    #[default]
    Idle,
    /// Continuously animating (`Runtime::animating() == true`); paced by `wl_surface.frame` on
    /// Wayland or [`MOTION_FRAME_STEP_SECS`] on unpaced platforms.
    Running { last: Instant },
    /// Quiescent between frames, waiting for a scheduled timer / caret blink / delayed wake at
    /// `due` (`Runtime::next_wake() == Some(delay)`).
    Waiting { last: Instant, due: Instant },
}

impl PopupMotionState {
    /// Elapsed wall seconds since the previous frame, or `0.0` when waking from [`Self::Idle`]
    /// so freshly started animations never jump across idle time.
    #[doc(hidden)] pub fn gap_for_frame(self, now: Instant) -> f64 {
        match self {
            Self::Idle => 0.0,
            Self::Running { last } | Self::Waiting { last, .. } => {
                now.saturating_duration_since(last).as_secs_f64()
            }
        }
    }

    /// True when the popup needs a motion or timed-wake frame at `now`.
    #[doc(hidden)] pub fn is_due(self, now: Instant) -> bool {
        match self {
            Self::Idle => false,
            Self::Running { last } => now > last,
            Self::Waiting { due, .. } => now >= due,
        }
    }

    /// Updates motion pacing state from the popup runtime's post-frame `animating` and
    /// `next_wake` reports at `now`.
    #[doc(hidden)] pub fn record_after_frame(
        &mut self,
        now: Instant,
        animating: bool,
        next_wake: Option<Duration>,
    ) {
        *self = if animating {
            Self::Running { last: now }
        } else if let Some(delay) = next_wake {
            match now.checked_add(delay) {
                Some(due) => Self::Waiting { last: now, due },
                None => Self::Idle,
            }
        } else {
            Self::Idle
        };
    }

    /// Delay in seconds until the next motion/wake frame should run, or `None` when idle or when
    /// an active Wayland `wl_surface.frame` callback already paces the next frame.
    #[doc(hidden)] pub fn next_delay(self, now: Instant, frame_pending: bool) -> Option<f64> {
        if frame_pending {
            return None;
        }
        match self {
            Self::Idle => None,
            Self::Running { .. } => Some(MOTION_FRAME_STEP_SECS),
            Self::Waiting { due, .. } => Some(due.saturating_duration_since(now).as_secs_f64()),
        }
    }
}
