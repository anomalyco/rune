//! Covered-window screen-reader refresh pacing state machine (`#6935`).
//!
//! When a shown window is covered or minimized and an active system screen reader is listening,
//! ordinary poll-driven state changes still skip immediate rebuilds while coalescing into a
//! bounded 1 Hz non-drawing refresh (reusing [`crate::a11y::throttle::MOTION_MAX_DEFER`]) so
//! assistive clients observe background updates without waiting for the window to uncover.
//! Once the due build runs—or when the window uncovers, deactivates accessibility, loses its
//! screen reader, or takes an immediate exception build—the state returns cleanly to `Idle`
//! with no trailing timer.

use crate::machine::Effects;

/// Coalescing interval (seconds on the runtime logical clock) for covered screen-reader refreshes.
/// Reuses [`crate::a11y::throttle::MOTION_MAX_DEFER`] (`1.0` s).
#[doc(hidden)] pub const INTERVAL_SECS: f64 = crate::a11y::throttle::MOTION_MAX_DEFER.as_secs_f64();

/// Pacing state for covered-window screen-reader tree refreshes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum State {
    /// No covered refresh is scheduled.
    #[default]
    Idle,
    /// A dirty covered update armed a one-shot non-drawing build at logical clock `due`.
    Armed { due: f64 },
}

impl State {
    /// Wake deadline on the runtime logical clock (`f64` seconds), or `None` when idle.
    #[inline]
    #[doc(hidden)] pub fn deadline(&self) -> Option<f64> {
        match *self {
            Self::Idle => None,
            Self::Armed { due } => Some(due),
        }
    }

    /// Disarms any pending covered refresh deadline via [`Event::Reset`].
    #[inline]
    #[doc(hidden)] pub fn reset(&mut self) {
        let effects = step(self, Event::Reset);
        debug_assert!(effects.is_empty());
    }
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    /// End of a covered wake at logical clock `now`. `eligible_dirty` is true when accessibility
    /// is active, an OS screen reader is active, and the runtime needs a commit.
    CoveredWake { now: f64, eligible_dirty: bool },
    /// Uncovered, deactivated accessibility, lost screen reader, or ran an immediate build.
    Reset,
}

/// Side effect emitted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Run one non-drawing covered build now so the accessibility tree catches up.
    BuildNow,
}

/// Pure transition for [`State`].
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Reset | Event::CoveredWake { eligible_dirty: false, .. } => {
            *state = State::Idle;
            Effects::none()
        }
        Event::CoveredWake { now, eligible_dirty: true } => match *state {
            State::Idle => {
                *state = State::Armed { due: now + INTERVAL_SECS };
                Effects::none()
            }
            State::Armed { due } if now >= due => {
                *state = State::Idle;
                Effects::one(Effect::BuildNow)
            }
            State::Armed { .. } => Effects::none(),
        },
    }
}
