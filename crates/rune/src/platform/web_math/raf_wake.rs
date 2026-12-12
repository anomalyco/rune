//! Explicit rAF wake & visibility pacing state machine for `platform::web` (tested natively off
//! `wasm32`).
//!
//! Tracks whether a browser `requestAnimationFrame` redraw is currently armed and whether the
//! canvas is occluded (`WindowEvent::Occluded(true)` from tab hide or `IntersectionObserver`), so
//! `about_to_wait` keeps `ControlFlow::Wait` during continuous rAF instead of churning
//! `ControlFlow::WaitUntil` (`setTimeout` / `AbortController`) at 120 Hz, while arming
//! `ControlFlow::WaitUntil` immediately on idle settle, tab hide, suspension, or occlusion.

use crate::machine::Effects;

/// Explicit rAF wake and occlusion state for one web canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WebRafState {
    /// Visible, unoccluded canvas with no pending rAF redraw: timers must arm
    /// `ControlFlow::WaitUntil`.
    #[default]
    Idle,
    /// Visible, unoccluded canvas with a pending rAF redraw: the next vsync will run
    /// `about_to_wait` again, so own-canvas `WaitUntil` timers are redundant and suppressed
    /// (`ControlFlow::Wait`).
    Armed,
    /// Occluded or hidden canvas (`WindowEvent::Occluded(true)` or hidden startup): browsers may
    /// pause or throttle rAF, so timers MUST arm `ControlFlow::WaitUntil` and wakes step via
    /// `covered_wake()`. When `dirty` is true, unoccluding (`Occluded(false)`) emits
    /// [`WebRafEffect::NeedsRedraw`] so changes landed while covered paint on reveal.
    Occluded { dirty: bool },
}

/// Initial [`WebRafState`] when a canvas starts running.
///
/// Starting occluded or in a hidden document begins in [`WebRafState::Occluded`] so initial
/// redraw requests never suppress `ControlFlow::WaitUntil` timers before the tab becomes visible.
#[inline]
pub(crate) const fn initial_web_raf_state(occluded: bool, hidden: bool) -> WebRafState {
    if occluded || hidden {
        WebRafState::Occluded { dirty: false }
    } else {
        WebRafState::Idle
    }
}

/// Whether a timer wake for a canvas should run `covered_wake()` directly instead of calling
/// `request_redraw()`.
///
/// True when hidden, suspended, or [`WebRafState::Occluded`] (where browsers may pause or
/// throttle `requestAnimationFrame`), preventing infinite overdue `WaitUntil` rearm loops.
#[inline]
pub(crate) fn web_timer_wake_covered(raf: WebRafState, hidden: bool, suspended: bool) -> bool {
    super::web_wake_covered(hidden, suspended) || matches!(raf, WebRafState::Occluded { .. })
}

/// Whether a canvas wake (`Wake::App`, shared-state sync, or due timer) should run
/// `covered_wake()` directly instead of calling `request_redraw()`.
///
/// True when hidden, suspended, or [`WebRafState::Occluded`] (where browsers may pause or
/// throttle `requestAnimationFrame`), so app updates and timers never stall waiting for a
/// suppressed rAF callback.
#[inline]
pub(crate) fn web_canvas_wake_covered(raf: WebRafState, hidden: bool, suspended: bool) -> bool {
    web_timer_wake_covered(raf, hidden, suspended)
}

/// Inputs driving [`step_web_raf`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebRafEvent {
    /// Host asked to schedule a browser rAF redraw (`Window::request_redraw`).
    RequestRedraw,
    /// A covered wake mutated or invalidated view state while the canvas was occluded, so reveal
    /// must trigger one catch-up redraw.
    CoveredDirty,
    /// Browser delivered `WindowEvent::RedrawRequested` (the armed rAF fired).
    RedrawDelivered,
    /// Browser delivered `WindowEvent::Occluded(occluded)` (`visibilitychange` or
    /// `IntersectionObserver`).
    Occluded(bool),
    /// Canvas or host retired; drop any armed or occluded state.
    Reset,
}

/// Side effects requested by [`step_web_raf`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebRafEffect {
    /// Call `Window::request_redraw()` on the canvas.
    RequestRedraw,
    /// A dirty occluded canvas just became visible (`Occluded { dirty: true } -> Idle`): host
    /// should schedule one catch-up redraw.
    NeedsRedraw,
}

/// Pure transition function for [`WebRafState`].
#[inline]
pub(crate) fn step_web_raf(state: &mut WebRafState, event: WebRafEvent) -> Effects<WebRafEffect> {
    match (*state, event) {
        (WebRafState::Idle, WebRafEvent::RequestRedraw) => {
            *state = WebRafState::Armed;
            Effects::one(WebRafEffect::RequestRedraw)
        }
        (WebRafState::Armed | WebRafState::Occluded { .. }, WebRafEvent::RequestRedraw) => {
            Effects::one(WebRafEffect::RequestRedraw)
        }
        (WebRafState::Occluded { .. }, WebRafEvent::CoveredDirty) => {
            *state = WebRafState::Occluded { dirty: true };
            Effects::none()
        }
        (WebRafState::Idle | WebRafState::Armed, WebRafEvent::CoveredDirty) => Effects::none(),
        (WebRafState::Armed, WebRafEvent::RedrawDelivered) => {
            *state = WebRafState::Idle;
            Effects::none()
        }
        (WebRafState::Occluded { .. }, WebRafEvent::RedrawDelivered) => {
            *state = WebRafState::Occluded { dirty: false };
            Effects::none()
        }
        (WebRafState::Idle, WebRafEvent::RedrawDelivered) => Effects::none(),
        (WebRafState::Occluded { dirty }, WebRafEvent::Occluded(true)) => {
            *state = WebRafState::Occluded { dirty };
            Effects::none()
        }
        (WebRafState::Idle | WebRafState::Armed, WebRafEvent::Occluded(true)) => {
            *state = WebRafState::Occluded { dirty: false };
            Effects::none()
        }
        (WebRafState::Occluded { dirty: true }, WebRafEvent::Occluded(false)) => {
            *state = WebRafState::Idle;
            Effects::one(WebRafEffect::NeedsRedraw)
        }
        (WebRafState::Occluded { dirty: false }, WebRafEvent::Occluded(false)) => {
            *state = WebRafState::Idle;
            Effects::none()
        }
        (WebRafState::Idle | WebRafState::Armed, WebRafEvent::Occluded(false)) => Effects::none(),
        (_, WebRafEvent::Reset) => {
            *state = WebRafState::Idle;
            Effects::none()
        }
    }
}

/// What `about_to_wait` should do for one canvas given its [`WebRafState`], coverage flags, and
/// earliest merged wake deadline (`seconds` since `wall_start`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CanvasWakeAction {
    /// No timer needed (no deadline, or visible unoccluded canvas already has a rAF armed).
    WaitOnly,
    /// Deadline is already due on a visible, unoccluded, non-suspended idle canvas: request a rAF
    /// redraw (transitioning `Idle -> Armed`) and keep `ControlFlow::Wait`.
    RequestRedraw,
    /// Arm `ControlFlow::WaitUntil` at this target time (`seconds` since `wall_start`).
    WaitUntil(f64),
}

/// Evaluates how `about_to_wait` should schedule one canvas's wake deadline.
#[inline]
pub(crate) fn plan_canvas_wake(
    raf: WebRafState,
    hidden: bool,
    suspended: bool,
    deadline: Option<f64>,
    elapsed: f64,
    polled_at: f64,
) -> CanvasWakeAction {
    let Some(deadline) = deadline else {
        return CanvasWakeAction::WaitOnly;
    };
    if web_timer_wake_covered(raf, hidden, suspended) {
        return CanvasWakeAction::WaitUntil(super::web_hidden_timer_target(deadline, polled_at));
    }
    match raf {
        WebRafState::Armed => CanvasWakeAction::WaitOnly,
        WebRafState::Idle => {
            if deadline <= elapsed {
                CanvasWakeAction::RequestRedraw
            } else {
                CanvasWakeAction::WaitUntil(deadline)
            }
        }
        WebRafState::Occluded { .. } => unreachable!("handled by web_timer_wake_covered"),
    }
}

#[cfg(test)]
#[path = "raf_wake_tests.rs"]
mod tests;
