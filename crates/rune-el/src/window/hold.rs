//! Non-blocking frame redraw hold (`Tx::hold_frame`).
//!
//! When an idle native window or overlay handles an immediate input event or off-thread update
//! whose handler asks another thread for a reply, `Tx::hold_frame(max)` defers the redraw until
//! the reply wakes the host, another immediate reason to paint arrives, or `max` elapses.

use std::time::Duration;

use crate::machine::Effects;
use crate::time::Instant;

/// Upper safety bound on a single [`Tx::hold_frame`](crate::Tx::hold_frame) hold so an oversized
/// or `Duration::MAX` argument can neither overflow `Instant` arithmetic nor stall presentation
/// indefinitely.
#[doc(hidden)] pub const MAX_FRAME_HOLD: Duration = Duration::from_secs(1);

/// Folds a requested hold duration into an optional pending hold for the same turn, keeping the
/// shortest non-zero duration clamped to [`MAX_FRAME_HOLD`]. `Duration::ZERO` is a no-op.
#[doc(hidden)] pub fn merge_hold_duration(current: Option<Duration>, asked: Duration) -> Option<Duration> {
    if asked.is_zero() {
        return current;
    }
    let clamped = asked.min(MAX_FRAME_HOLD);
    Some(match current {
        Some(prev) => prev.min(clamped),
        None => clamped,
    })
}

/// Host conditions determining whether an off-draw dispatch may defer its redraw.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct HoldFacts {
    /// Host is shown, uncovered, and not minimized / fading / frameless.
    #[doc(hidden)] pub drawable: bool,
    /// Host is waiting on a missed-frame backoff, swap-chain slot, or async Wayland resize.
    #[doc(hidden)] pub waiting: bool,
    /// Display link is actively driving redraws (macOS).
    #[doc(hidden)] pub paced: bool,
    /// Runtime animations, compositor animations, or window frame moves are active.
    #[doc(hidden)] pub animating: bool,
    /// A `Tx::resize_window` frame request is pending.
    #[doc(hidden)] pub window_frame_pending: bool,
    /// The host settled idle on its last presented frame.
    #[doc(hidden)] pub idle: bool,
    /// A previous idle dispatch is already holding its redraw (not yet drawn).
    #[doc(hidden)] pub already_holding: bool,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl HoldFacts {
    /// Returns `true` when the host may honor a non-zero `Tx::hold_frame` request.
    #[doc(hidden)] pub const fn can_hold(self) -> bool {
        self.drawable
            && !self.waiting
            && !self.paced
            && !self.animating
            && !self.window_frame_pending
            && (self.idle || self.already_holding)
    }
}

/// Lifecycle state of a deferred redraw hold on a native window or overlay host.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum FrameHoldState {
    /// No redraw is currently being held.
    #[default]
    Idle,
    /// A redraw is deferred until `until` unless released earlier.
    Holding { until: Instant },
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl FrameHoldState {
    /// Whether a redraw is currently held back waiting for a reply or deadline.
    #[doc(hidden)] pub const fn is_holding(self) -> bool {
        matches!(self, Self::Holding { .. })
    }

    /// The host clock deadline when the active hold expires, for `wake_deadline`.
    #[doc(hidden)] pub const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Holding { until } => Some(until),
            Self::Idle => None,
        }
    }
}

/// Events driving [`FrameHoldState`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FrameHoldEvent {
    /// An off-draw dispatch (immediate input or non-quiet update) finished and wants to paint.
    ///
    /// When `can_hold` is true and `asked` is a non-zero duration, arms (or re-arms) `Holding`
    /// and emits no redraw. Otherwise transitions to `Idle` and emits
    /// [`FrameHoldEffect::RequestRedraw`].
    Arm {
        asked: Option<Duration>,
        can_hold: bool,
        now: Instant,
    },
    /// A release trigger arrived (non-quiet wake / `Live` change, new non-rearming user input,
    /// resize, scale-factor, focus, or uncover). Transitions `Holding` to `Idle` and emits
    /// [`FrameHoldEffect::RequestRedraw`]; does nothing when `Idle`.
    Release,
    /// The host clock reached `now`. If `Holding { until }` and `now >= until`, transitions to
    /// `Idle` and emits [`FrameHoldEffect::RequestRedraw`].
    Tick { now: Instant },
    /// A draw started, or the host closed, hid, minimized, became covered, or lost its GPU.
    /// Clears any hold without emitting a redraw.
    Reset,
}

/// Side effect produced by [`step`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FrameHoldEffect {
    /// Release the deferred draw and request a redraw now.
    RequestRedraw,
}

/// Pure transition function for [`FrameHoldState`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut FrameHoldState, event: FrameHoldEvent) -> Effects<FrameHoldEffect> {
    match (*state, event) {
        (_, FrameHoldEvent::Arm { asked: Some(max), can_hold: true, now }) if !max.is_zero() => {
            let clamped = max.min(MAX_FRAME_HOLD);
            match now.checked_add(clamped) {
                Some(until) => {
                    *state = FrameHoldState::Holding { until };
                    Effects::none()
                }
                None => {
                    *state = FrameHoldState::Idle;
                    Effects::one(FrameHoldEffect::RequestRedraw)
                }
            }
        }
        (_, FrameHoldEvent::Arm { .. }) => {
            *state = FrameHoldState::Idle;
            Effects::one(FrameHoldEffect::RequestRedraw)
        }
        (FrameHoldState::Holding { .. }, FrameHoldEvent::Release) => {
            *state = FrameHoldState::Idle;
            Effects::one(FrameHoldEffect::RequestRedraw)
        }
        (FrameHoldState::Idle, FrameHoldEvent::Release) => Effects::none(),
        (FrameHoldState::Holding { until }, FrameHoldEvent::Tick { now }) if now >= until => {
            *state = FrameHoldState::Idle;
            Effects::one(FrameHoldEffect::RequestRedraw)
        }
        (FrameHoldState::Holding { .. } | FrameHoldState::Idle, FrameHoldEvent::Tick { .. }) => {
            Effects::none()
        }
        (_, FrameHoldEvent::Reset) => {
            *state = FrameHoldState::Idle;
            Effects::none()
        }
    }
}
