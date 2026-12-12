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
    /// pause or throttle rAF, so timers MUST arm `ControlFlow::WaitUntil` and step via
    /// `covered_wake()` even if a redraw was requested.
    Occluded,
}

/// Initial [`WebRafState`] when a canvas starts running.
///
/// Starting occluded or in a hidden document begins in [`WebRafState::Occluded`] so initial
/// redraw requests never suppress `ControlFlow::WaitUntil` timers before the tab becomes visible.
#[inline]
pub(crate) const fn initial_web_raf_state(occluded: bool, hidden: bool) -> WebRafState {
    if occluded || hidden {
        WebRafState::Occluded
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
    super::web_wake_covered(hidden, suspended) || raf == WebRafState::Occluded
}

/// Inputs driving [`step_web_raf`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebRafEvent {
    /// Host asked to schedule a browser rAF redraw (`Window::request_redraw`).
    RequestRedraw,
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
}

/// Pure transition function for [`WebRafState`].
#[inline]
pub(crate) fn step_web_raf(state: &mut WebRafState, event: WebRafEvent) -> Effects<WebRafEffect> {
    match (*state, event) {
        (WebRafState::Idle, WebRafEvent::RequestRedraw) => {
            *state = WebRafState::Armed;
            Effects::one(WebRafEffect::RequestRedraw)
        }
        (WebRafState::Armed | WebRafState::Occluded, WebRafEvent::RequestRedraw) => {
            Effects::one(WebRafEffect::RequestRedraw)
        }
        (WebRafState::Armed, WebRafEvent::RedrawDelivered) => {
            *state = WebRafState::Idle;
            Effects::none()
        }
        (WebRafState::Idle | WebRafState::Occluded, WebRafEvent::RedrawDelivered) => {
            Effects::none()
        }
        (_, WebRafEvent::Occluded(true)) => {
            *state = WebRafState::Occluded;
            Effects::none()
        }
        (WebRafState::Occluded, WebRafEvent::Occluded(false)) => {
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
        WebRafState::Occluded => unreachable!("handled by web_timer_wake_covered"),
    }
}

/// What one web canvas should do when `StartCause::ResumeTimeReached` wakes the event loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebTimerResumeAction {
    /// Neither a frame/app timer nor a dirty `on_rest` hook needs a wake: stay idle (zero rAF).
    Idle,
    /// Canvas is hidden, suspended, or occluded and has a due timer wake: step `covered_wake()`.
    CoveredWake,
    /// Canvas is visible and either has a due timer wake or `on_rest` dirtied the view: arm rAF.
    RequestRedraw,
}

/// Decides how one web canvas responds to `StartCause::ResumeTimeReached` after stepping
/// `RestEvent::Woke { now }` (`rest_dirty` is whether `App::on_rest` / `App::on_active_trim`
/// marked the view stale).
///
/// When only the 10 s visible-idle `Rest` deadline expired and `on_rest` returned `false` (with no
/// frame or app timer due), returns [`WebTimerResumeAction::Idle`] so idle VRAM reclamation
/// completes silently with zero spurious `requestAnimationFrame` redraws.
#[inline]
pub(crate) fn plan_timer_resume(
    raf: WebRafState,
    hidden: bool,
    suspended: bool,
    frame_deadline: Option<f64>,
    elapsed: f64,
    polled_at: f64,
    rest_dirty: bool,
) -> WebTimerResumeAction {
    let covered = web_timer_wake_covered(raf, hidden, suspended);
    let frame_due = frame_deadline.is_some_and(|deadline| {
        let target = if covered {
            super::web_hidden_timer_target(deadline, polled_at)
        } else {
            deadline
        };
        target <= elapsed + 1e-4
    });
    if covered {
        if frame_due {
            WebTimerResumeAction::CoveredWake
        } else {
            WebTimerResumeAction::Idle
        }
    } else if frame_due || rest_dirty {
        WebTimerResumeAction::RequestRedraw
    } else {
        WebTimerResumeAction::Idle
    }
}

/// Merges an optional `Rest::wake_deadline` (`Instant`) into an optional earliest `Instant`.
#[inline]
pub(crate) fn merge_earliest_instant(
    earliest: Option<crate::time::Instant>,
    candidate: Option<crate::time::Instant>,
) -> Option<crate::time::Instant> {
    match (earliest, candidate) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
#[path = "raf_wake_tests.rs"]
mod tests;
