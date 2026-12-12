//! Explicit rAF wake & visibility pacing state machine for `platform::web` (tested natively off
//! `wasm32`).
//!
//! Tracks whether a browser `requestAnimationFrame` redraw is currently armed and whether the
//! canvas is occluded (`WindowEvent::Occluded(true)` from tab hide or `IntersectionObserver`), so
//! `about_to_wait` keeps `ControlFlow::Wait` during continuous rAF instead of churning
//! `ControlFlow::WaitUntil` (`setTimeout` / `AbortController`) at 120 Hz, while arming
//! `ControlFlow::WaitUntil` immediately on idle settle, tab hide, suspension, or occlusion.

use rune_present::pacing::frame_cap::{FrameCap, FrameCapDecision};

use crate::machine::Effects;
use crate::time::Instant;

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

/// Requests a browser rAF redraw gated by `cap` (`App::ambient_fps` / `App::unfocused_fps`).
///
/// While `raf` is `Idle`, `FrameCap::request_at(now)` either admits the redraw immediately
/// (transitioning `Idle -> Armed` and returning `WebRafEffect::RequestRedraw`) or defers it
/// (`cap.deferred() == true`, returning no effect so `about_to_wait` arms `ControlFlow::WaitUntil`).
/// Duplicate asks while `Armed` or `Occluded` bypass the cap without overwriting deferral state.
#[inline]
pub(crate) fn request_web_redraw_capped(
    raf: &mut WebRafState,
    cap: &mut FrameCap,
    now: Instant,
) -> Effects<WebRafEffect> {
    if *raf == WebRafState::Idle && matches!(cap.request_at(now), FrameCapDecision::Defer { .. }) {
        return Effects::none();
    }
    step_web_raf(raf, WebRafEvent::RequestRedraw)
}

/// Evaluates how `about_to_wait` should schedule one canvas's wake deadline when `FrameCap`
/// deferral and visible `Rest` idle-trim deadlines are present alongside runtime timers.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn plan_canvas_wake_with_cap(
    raf: WebRafState,
    hidden: bool,
    suspended: bool,
    runtime_deadline: Option<f64>,
    cap_deadline: Option<f64>,
    rest_deadline: Option<f64>,
    cap_next_allowed: Option<f64>,
    elapsed: f64,
    polled_at: f64,
) -> CanvasWakeAction {
    if web_timer_wake_covered(raf, hidden, suspended) {
        return match runtime_deadline {
            Some(d) => CanvasWakeAction::WaitUntil(super::web_hidden_timer_target(d, polled_at)),
            None => CanvasWakeAction::WaitOnly,
        };
    }
    match raf {
        WebRafState::Armed => CanvasWakeAction::WaitOnly,
        WebRafState::Idle => {
            if cap_deadline.is_some_and(|d| d <= elapsed) {
                return CanvasWakeAction::RequestRedraw;
            }
            let clamped_runtime = runtime_deadline.map(|d| match cap_next_allowed {
                Some(next) if next > d => next,
                _ => d,
            });
            if clamped_runtime.is_some_and(|d| d <= elapsed) {
                return CanvasWakeAction::RequestRedraw;
            }
            let earliest = [clamped_runtime, cap_deadline, rest_deadline]
                .into_iter()
                .flatten()
                .min_by(f64::total_cmp);
            match earliest {
                Some(target) => CanvasWakeAction::WaitUntil(target),
                None => CanvasWakeAction::WaitOnly,
            }
        }
        WebRafState::Occluded { .. } => unreachable!("handled by web_timer_wake_covered"),
    }
}

/// What `new_events(ResumeTimeReached)` should do for a visible, unoccluded canvas after stepping
/// `Rest` and checking `FrameCap::take_due`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebTimerWakeAction {
    /// Only `Rest` fired or a resting `poll_alone` reported no change: skip rAF completely.
    NoRedraw,
    /// A deferred `FrameCap` deadline arrived: request rAF immediately (uncapped).
    RequestRedrawUncapped,
    /// Runtime work or a non-quiet poll wants a frame: request rAF through `FrameCap`.
    RequestRedrawCapped,
}

/// Decides whether a visible `ResumeTimeReached` timer wake needs a browser rAF redraw.
///
/// `resting_poll` is `Some(wants_frame)` when the canvas was resting and `RuntimeCore::resting_wake`
/// ran pre-rAF `poll_alone`, or `None` when non-resting work (animation, loop, live value, input)
/// or no due runtime timer was present.
#[inline]
pub(crate) const fn decide_web_timer_wake(
    cap_due: bool,
    rest_needs_redraw: bool,
    runtime_due: bool,
    resting_poll: Option<bool>,
) -> WebTimerWakeAction {
    if cap_due {
        return WebTimerWakeAction::RequestRedrawUncapped;
    }
    if rest_needs_redraw {
        return WebTimerWakeAction::RequestRedrawCapped;
    }
    if !runtime_due {
        return WebTimerWakeAction::NoRedraw;
    }
    match resting_poll {
        Some(false) => WebTimerWakeAction::NoRedraw,
        Some(true) | None => WebTimerWakeAction::RequestRedrawCapped,
    }
}

/// Inputs classifying a `Wake::App` / `Wake::Start` / `Wake::Ready` turn for `QuietOrigin::App`
/// parity (avoiding unconditional `commit.dirty = true` and rAF churn when `app.poll()` has no diff).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebAppWakeInput {
    /// True only for `Wake::App` (false for `Wake::Start` / `Wake::Ready`).
    pub(crate) is_app_wake: bool,
    /// Whether the canvas is hidden, suspended, or occluded.
    pub(crate) covered: bool,
    /// External host-side change arrived (subtree readback, clipboard, capture, share, in-canvas,
    /// color scheme, arrived fonts, native-view focus, or configure retry).
    pub(crate) host_changed: bool,
    /// At least one `AppHandle::update` / `update_if` closure was drained.
    pub(crate) had_updates: bool,
    /// Drained updates dirtied view/patch/commit state (or runtime was already stale).
    pub(crate) updates_changed: bool,
    /// An explicit `AppHandle::wake()` (`requests.woken`) arrived and may have coalesced with a
    /// no-op `update_if` in `WakeGate`; must still reach `poll()`.
    pub(crate) explicit_wake: bool,
    /// A custom compositor is actively animating.
    pub(crate) compositor_animating: bool,
}

/// Execution plan for a `Wake::App` turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebAppWakePlan {
    /// Only no-op `update_if` closures ran with no explicit `AppHandle::wake()`: flush host
    /// requests and pending wakes without invalidating, touching `frame_touch`, or requesting rAF.
    QuietNoOp,
    /// Visible `Wake::App` (or coalesced `explicit_wake`) with no host change or dirty update:
    /// run `RuntimeCore::app_wake` (`poll_alone`) first and skip invalidation, `frame_touch`, and
    /// rAF when it returns `Some(false)`.
    TryQuietAppPoll,
    /// Real work arrived: mark `frame_touch` full, invalidate only when `invalidate` is true, and
    /// schedule a redraw (or run `covered_wake` when covered).
    Redraw { invalidate: bool },
}

/// Classifies a `Wake::App` turn without unconditionally setting `commit.dirty = true` and while
/// preserving explicit producer wakes (`requests.woken`) coalesced with no-op `update_if` calls.
#[inline]
pub(crate) const fn plan_web_app_wake(input: WebAppWakeInput) -> WebAppWakePlan {
    if input.host_changed || input.compositor_animating || !input.is_app_wake {
        return WebAppWakePlan::Redraw {
            invalidate: input.host_changed && !input.had_updates,
        };
    }
    if input.updates_changed {
        return WebAppWakePlan::Redraw { invalidate: false };
    }
    if input.had_updates && !input.explicit_wake {
        return WebAppWakePlan::QuietNoOp;
    }
    if input.covered {
        return WebAppWakePlan::Redraw { invalidate: false };
    }
    WebAppWakePlan::TryQuietAppPoll
}

#[cfg(test)]
#[path = "raf_wake_tests.rs"]
mod tests;
