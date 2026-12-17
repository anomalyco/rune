//! Explicit bounded backoff state machine for retrying transient popup swapchain acquire misses
//! when no `wl_surface.frame` callback is armed.
//!
//! All deadlines use the host runtime's monotonic `f64` clock seconds (`Tx::clock` / `Tx::wake_at`)
//! so transitions are pure, deterministic, and portable across native and `wasm32` targets without
//! reading any OS wall or monotonic clock directly.

use crate::machine::Effects;

/// Initial retry delay after a transient popup acquire miss (8 ms, roughly one 120 Hz frame).
pub const INITIAL_FRAME_RETRY_SECS: f64 = 0.008;

/// Upper cap on a single popup acquire-miss retry backoff step (250 ms).
pub const MAX_FRAME_RETRY_SECS: f64 = 0.25;

/// Maximum consecutive acquire-miss retries scheduled before pausing until new popup work, a
/// `wl_surface.frame` callback, or a successful present resets the state machine.
pub const MAX_FRAME_RETRY_ATTEMPTS: u32 = 8;

/// Explicit retry phase for transient popup GPU acquire misses (`Timeout`, `Occluded`, or
/// post-reconfigure `Outdated`/`Lost` on a live GPU before any `wl_surface.frame` callback is
/// armed).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FrameRetryState {
    /// No popup requires a timer-driven acquire retry (either idle/clean, or all pending popups
    /// already have a `wl_surface.frame` callback armed).
    #[default]
    Idle,
    /// A bounded retry wake is scheduled at `due` (in `Tx::clock()` seconds). `attempt` is
    /// 1-based (`1..=MAX_FRAME_RETRY_ATTEMPTS`).
    Scheduled { attempt: u32, due: f64 },
    /// Reached [`MAX_FRAME_RETRY_ATTEMPTS`] consecutive misses without progress; stops scheduling
    /// wakes until new frame work, `FrameReady`, or a successful present resets the machine.
    Exhausted,
}

impl FrameRetryState {
    /// Returns the currently scheduled deadline in `Tx::clock()` seconds, if any.
    pub const fn due(self) -> Option<f64> {
        match self {
            Self::Scheduled { due, .. } => Some(due),
            Self::Idle | Self::Exhausted => None,
        }
    }

    /// Returns the 1-based attempt number while [`Self::Scheduled`].
    pub const fn attempt(self) -> Option<u32> {
        match self {
            Self::Scheduled { attempt, .. } => Some(attempt),
            Self::Idle | Self::Exhausted => None,
        }
    }
}

/// Inputs driving [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum FrameRetryEvent {
    /// Caller queried the next retry deadline at `now` (`Tx::clock()` seconds) after polling;
    /// `has_retryable` is `true` only when at least one open popup still has a pending frame
    /// without an armed `wl_surface.frame` callback.
    Sync { now: f64, has_retryable: bool },
    /// Progress occurred (`Presented`, `FrameReady`), fresh work arrived (`Configured`, content
    /// invalidation, input), or the last popup closed; resets backoff to [`FrameRetryState::Idle`].
    Reset,
}

/// Side effect emitted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum FrameRetryEffect {
    /// Schedule a host wake at `due` (`Tx::wake_at(due)`).
    WakeAt(f64),
}

/// Computes the exponential backoff delay in seconds for zero-based retry index `prior_attempts`.
#[doc(hidden)] pub fn backoff_delay_secs(prior_attempts: u32) -> f64 {
    let shift = prior_attempts.min(16);
    let factor = f64::from(1u32 << shift);
    (INITIAL_FRAME_RETRY_SECS * factor).min(MAX_FRAME_RETRY_SECS)
}

/// Advances [`FrameRetryState`] on `event` and returns any wake deadline effect to schedule.
#[doc(hidden)] pub fn step(
    state: &mut FrameRetryState,
    event: FrameRetryEvent,
) -> Effects<FrameRetryEffect> {
    let now = match event {
        FrameRetryEvent::Sync { now, has_retryable } if has_retryable => now,
        FrameRetryEvent::Sync { .. } | FrameRetryEvent::Reset => {
            *state = FrameRetryState::Idle;
            return Effects::none();
        }
    };
    if !now.is_finite() || now < 0.0 {
        return Effects::none();
    }
    // `None` while idle; the attempt already made while scheduled and past due.
    let attempt = match *state {
        FrameRetryState::Idle => None,
        FrameRetryState::Scheduled { due, .. } if now < due => {
            return Effects::one(FrameRetryEffect::WakeAt(due));
        }
        FrameRetryState::Scheduled { attempt, .. } => Some(attempt),
        FrameRetryState::Exhausted => return Effects::none(),
    };
    let due = now + backoff_delay_secs(attempt.unwrap_or(0));
    if attempt.is_some_and(|a| a >= MAX_FRAME_RETRY_ATTEMPTS) || !due.is_finite() {
        if attempt.is_some() {
            *state = FrameRetryState::Exhausted;
        }
        return Effects::none();
    }
    let attempt = attempt.map_or(1, |a| a + 1);
    *state = FrameRetryState::Scheduled { attempt, due };
    Effects::one(FrameRetryEffect::WakeAt(due))
}
