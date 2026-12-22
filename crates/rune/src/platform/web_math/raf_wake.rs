//! Explicit rAF wake, visibility pacing, and covered-wake sustained-trim state machines for
//! `platform::web` (tested natively off `wasm32`).
//!
//! Tracks whether a browser `requestAnimationFrame` redraw is currently armed, whether the canvas
//! is occluded (`WindowEvent::Occluded(true)` from tab hide or `IntersectionObserver`), whether an
//! unoccluded canvas still owes a catch-up reveal redraw after `hidden || suspended` clears,
//! whether an unseen `on_rest` hook is still owed after DOM-first hiding, and whether sustained
//! covered wakes (such as background-tab SSE streaming) owe a 30 s `TrimUnused` sweep without
//! waking `rAF` or the GPU.

use std::time::Duration;

use rune_present::pacing::frame_cap::{FrameCap, FrameCapDecision};

use crate::machine::Effects;
use crate::time::Instant;
use crate::window::{Rest, RestEffect, RestEvent, rest};

/// How long an armed `requestAnimationFrame` on a visible, unoccluded canvas may go undelivered
/// before rAF is treated as stalled (matching native `TIMER_FRAME_STALL` / `OCCLUDED_RETRY`).
pub(crate) const WEB_RAF_STALL: Duration = Duration::from_millis(250);

/// Explicit rAF wake and occlusion phase for one web canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WebRafPhase {
    /// Visible, unoccluded canvas with no pending rAF redraw: timers must arm
    /// `ControlFlow::WaitUntil`.
    #[default]
    Idle,
    /// Visible, unoccluded canvas with a pending rAF redraw requested at `since`: the next vsync
    /// will run `about_to_wait` again, so own-canvas `WaitUntil` timers are redundant and
    /// suppressed (`ControlFlow::Wait`) until `since + WEB_RAF_STALL`.
    Armed { since: Instant },
    /// Unoccluded (`Occluded(false)` arrived while still `hidden || suspended`) with a deferred
    /// catch-up redraw obligation that fires as soon as `!hidden && !suspended`.
    PendingReveal,
    /// Occluded or hidden canvas (`WindowEvent::Occluded(true)` or hidden startup): browsers may
    /// pause or throttle rAF, so timers MUST arm `ControlFlow::WaitUntil` and wakes step via
    /// `covered_wake()`. When `dirty` is true, unoccluding (`Occluded(false)`) emits
    /// [`WebRafEffect::NeedsRedraw`] so changes landed while covered paint on reveal.
    Occluded { dirty: bool },
    /// Visible, unoccluded canvas whose armed rAF went undelivered past [`WEB_RAF_STALL`] (for
    /// example a backgrounded Electron `<webview>` whose `document.visibilityState` stays
    /// `"visible"`). Routed through `covered_wake()` and `ControlFlow::WaitUntil` like
    /// [`Self::Occluded`] while keeping the browser rAF armed so `RedrawRequested` recovers.
    Stalled { dirty: bool },
}

/// Explicit state machine tracking 30 s sustained active cache trims (`RuntimeCore::trim_unused` +
/// `App::on_active_trim`) while a web canvas is covered (hidden, occluded, or suspended) and
/// background wakes (such as SSE streaming) keep mutating state without drawing frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CoveredTrim {
    /// No covered-wake activity since the canvas last drew, became visible, or finished a quiet
    /// trim cycle. Zero background timers are armed.
    #[default]
    Idle,
    /// At least one covered wake ran while covered; arm `ControlFlow::WaitUntil(due)`
    /// (`first_wake + SUSTAINED_TRIM_AFTER`) to sweep caches without waking `rAF` or GPU.
    Armed { due: Instant },
}

/// Tracks whether the primary app has drawn since its last unseen `App::on_rest` invocation so
/// `on_rest` runs exactly once whether `document.hidden` (`commit_hidden`) or `Occluded(true)`
/// arrives first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UnseenRestHook {
    /// Never drew yet, or unseen `on_rest` already ran for the current unseen transition.
    #[default]
    Rested,
    /// At least one visible frame drew since the last unseen `on_rest`.
    Pending,
}

/// Inputs driving [`step_covered_trim`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoveredTrimEvent {
    /// A covered wake (`Wake::App`, shared-state sync, or due covered timer) ran at `now` while
    /// hidden, occluded, or suspended.
    CoveredWake { now: Instant },
    /// Event loop woke at `now` while covered (`ResumeTimeReached` or `about_to_wait`).
    Tick { now: Instant },
    /// Canvas returned to visible drawing (or retired); clear any covered-trim deadline so
    /// visible [`Rest`] owns trim cadence again.
    Visible,
}

/// Side effects requested by [`step_covered_trim`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoveredTrimEffect {
    /// Run one soft cache sweep (`RuntimeCore::trim_unused` + `App::on_active_trim`, plus
    /// in-canvas windows) without waking `rAF` or touching the GPU.
    TrimUnused,
}

impl CoveredTrim {
    /// Returns the armed 30 s covered-trim deadline, or `None` when idle.
    #[inline]
    pub(crate) const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Idle => None,
            Self::Armed { due } => Some(due),
        }
    }
}

/// Pure transition function for [`CoveredTrim`].
#[inline]
pub(crate) fn step_covered_trim(
    state: &mut CoveredTrim,
    event: CoveredTrimEvent,
) -> Effects<CoveredTrimEffect> {
    match (*state, event) {
        (CoveredTrim::Idle, CoveredTrimEvent::CoveredWake { now }) => {
            *state = CoveredTrim::Armed {
                due: now + rest::SUSTAINED_TRIM_AFTER,
            };
            Effects::none()
        }
        (CoveredTrim::Armed { due }, CoveredTrimEvent::CoveredWake { now }) if now >= due => {
            *state = CoveredTrim::Armed {
                due: now + rest::SUSTAINED_TRIM_AFTER,
            };
            Effects::one(CoveredTrimEffect::TrimUnused)
        }
        (CoveredTrim::Armed { .. }, CoveredTrimEvent::CoveredWake { .. }) => Effects::none(),
        (CoveredTrim::Armed { due }, CoveredTrimEvent::Tick { now }) if now >= due => {
            *state = CoveredTrim::Idle;
            Effects::one(CoveredTrimEffect::TrimUnused)
        }
        (CoveredTrim::Idle | CoveredTrim::Armed { .. }, CoveredTrimEvent::Tick { .. }) => {
            Effects::none()
        }
        (_, CoveredTrimEvent::Visible) => {
            *state = CoveredTrim::Idle;
            Effects::none()
        }
    }
}

/// Combined per-canvas rAF wake pacing, covered-wake sustained-trim, unseen-rest hook, and
/// same-turn draw-latch state held on `Running`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebRafState {
    pub(crate) phase: WebRafPhase,
    pub(crate) covered_trim: CoveredTrim,
    pub(crate) unseen_rest_hook: UnseenRestHook,
    /// Set when [`RestEvent::Drew`] stepped during the current event-loop turn so the trailing
    /// `about_to_wait` skips emitting [`RestEvent::Woke`] on that same turn.
    pub(crate) rest_drew_this_turn: bool,
}

impl WebRafState {
    #[inline]
    pub(crate) const fn is_idle(self) -> bool {
        matches!(self.phase, WebRafPhase::Idle)
    }

    #[inline]
    pub(crate) const fn is_armed(self) -> bool {
        matches!(self.phase, WebRafPhase::Armed { .. })
    }

    #[inline]
    pub(crate) const fn is_occluded(self) -> bool {
        matches!(self.phase, WebRafPhase::Occluded { .. })
    }
}

/// Initial [`WebRafState`] when a canvas starts running.
///
/// Starting occluded or in a hidden document begins in [`WebRafPhase::Occluded`] so initial
/// redraw requests never suppress `ControlFlow::WaitUntil` timers before the tab becomes visible.
#[inline]
pub(crate) const fn initial_web_raf_state(occluded: bool, hidden: bool) -> WebRafState {
    WebRafState {
        phase: if occluded || hidden {
            WebRafPhase::Occluded { dirty: false }
        } else {
            WebRafPhase::Idle
        },
        covered_trim: CoveredTrim::Idle,
        unseen_rest_hook: UnseenRestHook::Rested,
        rest_drew_this_turn: false,
    }
}

/// Records a [`RestEvent`] in `raf`: [`RestEvent::Drew`] marks the DOM-first unseen `on_rest` hook
/// pending and sets the same-turn draw latch so the trailing `about_to_wait` skips emitting
/// [`RestEvent::Woke`] on the same event-loop turn (preventing immediate
/// [`RestEffect::GiveBackUnused`] when `rest_after` is `Duration::ZERO`), while
/// [`RestEvent::Woke`] and [`RestEvent::Unseen`] clear the latch.
#[inline]
pub(crate) fn note_web_rest_event(raf: &mut WebRafState, event: RestEvent) {
    match event {
        RestEvent::Drew { .. } => {
            raf.unseen_rest_hook = UnseenRestHook::Pending;
            raf.rest_drew_this_turn = true;
        }
        RestEvent::AmbientDrew { .. } => {
            raf.unseen_rest_hook = UnseenRestHook::Pending;
        }
        RestEvent::CheckSustainedTrim { .. } => {}
        RestEvent::Woke { .. } | RestEvent::Unseen => {
            raf.rest_drew_this_turn = false;
        }
    }
}

/// Consumes the same-turn post-draw latch during `about_to_wait`, returning `true` when the canvas
/// should emit [`RestEvent::Woke`] (it did not already step [`RestEvent::Drew`] during this turn).
///
/// Call unconditionally once per canvas before branching on `covered` or `should_end` so a canvas
/// that became occluded after drawing never carries a stale latch into a later turn.
#[inline]
pub(crate) fn take_about_to_wait_rest_wake(raf: &mut WebRafState) -> bool {
    !std::mem::replace(&mut raf.rest_drew_this_turn, false)
}

/// Consumes a pending unseen `App::on_rest` obligation when `Rest` is already `Rest::Rested`
/// (for example after DOM `visibilitychange -> hidden` stepped `RestEvent::Unseen` before
/// `Occluded(true)` or `about_to_wait`).
#[inline]
pub(crate) fn take_pending_unseen_rest(raf: &mut WebRafState, rest_state: Rest) -> bool {
    if rest_state == Rest::Rested && raf.unseen_rest_hook == UnseenRestHook::Pending {
        raf.unseen_rest_hook = UnseenRestHook::Rested;
        true
    } else {
        false
    }
}

/// Whether a timer wake for a canvas should run `covered_wake()` directly instead of calling
/// `request_redraw()`.
///
/// True when hidden, suspended, [`WebRafPhase::Occluded`], or [`WebRafPhase::Stalled`] (where
/// throttle `requestAnimationFrame`), preventing infinite overdue `WaitUntil` rearm loops.
#[inline]
pub(crate) fn web_timer_wake_covered(raf: WebRafState, hidden: bool, suspended: bool) -> bool {
    super::web_wake_covered(hidden, suspended)
        || matches!(raf.phase, WebRafPhase::Occluded { .. } | WebRafPhase::Stalled { .. })
}

/// Whether a canvas wake (`Wake::App`, shared-state sync, or due timer) should run
/// `covered_wake()` directly instead of calling `request_redraw()`.
///
/// True when hidden, suspended, [`WebRafPhase::Occluded`], or [`WebRafPhase::Stalled`] (where
/// throttle `requestAnimationFrame`), so app updates and timers never stall waiting for a
/// suppressed rAF callback.
#[inline]
pub(crate) fn web_canvas_wake_covered(raf: WebRafState, hidden: bool, suspended: bool) -> bool {
    web_timer_wake_covered(raf, hidden, suspended)
}

/// Inputs driving [`step_web_raf`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebRafEvent {
    /// Host asked to schedule a browser rAF redraw (`Window::request_redraw`) at `now`.
    RequestRedraw { now: Instant },
    /// A covered wake mutated or invalidated view state while the canvas was occluded or stalled,
    /// so reveal must trigger one catch-up redraw.
    CoveredDirty,
    /// Browser delivered `WindowEvent::RedrawRequested` (the armed rAF fired).
    RedrawDelivered,
    /// Browser delivered `WindowEvent::Occluded(occluded)` (`visibilitychange` or
    /// `IntersectionObserver`).
    Occluded(bool),
    /// Checks at `now` whether an armed rAF has waited at least [`WEB_RAF_STALL`].
    CheckStall { now: Instant },
    /// Canvas or host retired; drop any armed, occluded, stalled, or covered-trim state.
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
    /// Armed rAF crossed [`WEB_RAF_STALL`] (`Armed -> Stalled { dirty: true }`): host should run
    /// enter-stall pause/rest side effects once and route wakes through `covered_wake()`.
    EnteredStall,
    /// Stalled rAF delivered (`Stalled -> Idle`): host should reset frame pacing /
    /// [`CoveredTrim`], settle reveal tracks, and paint a full catch-up frame.
    RecoveredFromStall,
}

/// Pure transition function for [`WebRafState`]'s rAF phase.
#[inline]
pub(crate) fn step_web_raf(state: &mut WebRafState, event: WebRafEvent) -> Effects<WebRafEffect> {
    match (state.phase, event) {
        (WebRafPhase::Idle | WebRafPhase::PendingReveal, WebRafEvent::RequestRedraw { now }) => {
            state.phase = WebRafPhase::Armed { since: now };
            Effects::one(WebRafEffect::RequestRedraw)
        }
        (WebRafPhase::Armed { .. } | WebRafPhase::Occluded { .. }, WebRafEvent::RequestRedraw { .. }) => {
            Effects::one(WebRafEffect::RequestRedraw)
        }
        (WebRafPhase::Stalled { .. }, WebRafEvent::RequestRedraw { .. }) => {
            state.phase = WebRafPhase::Stalled { dirty: true };
            Effects::one(WebRafEffect::RequestRedraw)
        }
        (WebRafPhase::Occluded { .. }, WebRafEvent::CoveredDirty) => {
            state.phase = WebRafPhase::Occluded { dirty: true };
            Effects::none()
        }
        (WebRafPhase::Stalled { .. }, WebRafEvent::CoveredDirty) => {
            state.phase = WebRafPhase::Stalled { dirty: true };
            Effects::none()
        }
        (WebRafPhase::PendingReveal | WebRafPhase::Idle | WebRafPhase::Armed { .. }, WebRafEvent::CoveredDirty) => {
            Effects::none()
        }
        (WebRafPhase::Armed { .. } | WebRafPhase::PendingReveal, WebRafEvent::RedrawDelivered) => {
            state.phase = WebRafPhase::Idle;
            Effects::none()
        }
        (WebRafPhase::Stalled { .. }, WebRafEvent::RedrawDelivered) => {
            state.phase = WebRafPhase::Idle;
            Effects::one(WebRafEffect::RecoveredFromStall)
        }
        (WebRafPhase::Occluded { .. }, WebRafEvent::RedrawDelivered) => {
            state.phase = WebRafPhase::Occluded { dirty: false };
            Effects::none()
        }
        (WebRafPhase::Idle, WebRafEvent::RedrawDelivered) => Effects::none(),
        (WebRafPhase::Occluded { dirty }, WebRafEvent::Occluded(true)) => {
            state.phase = WebRafPhase::Occluded { dirty };
            Effects::none()
        }
        (WebRafPhase::PendingReveal | WebRafPhase::Stalled { .. }, WebRafEvent::Occluded(true)) => {
            state.phase = WebRafPhase::Occluded { dirty: true };
            Effects::none()
        }
        (WebRafPhase::Idle | WebRafPhase::Armed { .. }, WebRafEvent::Occluded(true)) => {
            state.phase = WebRafPhase::Occluded { dirty: false };
            Effects::none()
        }
        (WebRafPhase::Occluded { dirty: true }, WebRafEvent::Occluded(false)) => {
            state.phase = WebRafPhase::Idle;
            Effects::one(WebRafEffect::NeedsRedraw)
        }
        (WebRafPhase::Occluded { dirty: false }, WebRafEvent::Occluded(false)) => {
            state.phase = WebRafPhase::Idle;
            Effects::none()
        }
        (
            WebRafPhase::Idle
            | WebRafPhase::Armed { .. }
            | WebRafPhase::PendingReveal
            | WebRafPhase::Stalled { .. },
            WebRafEvent::Occluded(false),
        ) => Effects::none(),
        (WebRafPhase::Armed { since }, WebRafEvent::CheckStall { now }) => {
            if now.saturating_duration_since(since) >= WEB_RAF_STALL {
                state.phase = WebRafPhase::Stalled { dirty: true };
                Effects::one(WebRafEffect::EnteredStall)
            } else {
                Effects::none()
            }
        }
        (_, WebRafEvent::CheckStall { .. }) => Effects::none(),
        (_, WebRafEvent::Reset) => {
            *state = WebRafState::default();
            Effects::none()
        }
    }
}

/// Promotes [`WebRafPhase::Armed`] to [`WebRafPhase::Stalled`] when `now` reaches
/// `since + WEB_RAF_STALL` on a visible, non-suspended canvas. Returns `true` only on the
/// transition into `Stalled` so enter-stall side effects run once.
#[inline]
pub(crate) fn check_web_raf_stall(
    state: &mut WebRafState,
    hidden: bool,
    suspended: bool,
    now: Instant,
) -> bool {
    !hidden
        && !suspended
        && step_web_raf(state, WebRafEvent::CheckStall { now })
            .into_iter()
            .any(|e| e == WebRafEffect::EnteredStall)
}

/// Remaining wait until an armed visible, non-suspended canvas reaches [`WEB_RAF_STALL`], or
/// `None` when no stall watchdog is needed. Returns `Some(Duration::ZERO)` when overdue.
#[inline]
pub(crate) fn web_raf_stall_remaining(
    state: WebRafState,
    hidden: bool,
    suspended: bool,
    now: Instant,
) -> Option<Duration> {
    if hidden || suspended {
        return None;
    }
    match state.phase {
        WebRafPhase::Armed { since } => {
            Some(WEB_RAF_STALL.saturating_sub(now.saturating_duration_since(since)))
        }
        _ => None,
    }
}

/// Outcome of stepping a web canvas's [`WebRafState`], [`FrameCap`], and [`Rest`] machines on
/// `WindowEvent::Occluded(occluded)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebOccludedOutcome {
    /// [`RestEffect`]s emitted by stepping [`Rest`] (`RestEffect::GiveBackAll` when
    /// `occluded == true` and [`Rest`] was `Drawing` or `Idle`).
    pub(crate) rest_effects: Effects<RestEffect>,
    /// True when `occluded == true` cleared a deferred [`FrameCap`] redraw and marked the
    /// occluded state dirty for catch-up paint on reveal.
    pub(crate) had_deferred: bool,
    /// True when `occluded == false` uncovered a dirty canvas while `!hidden && !suspended`.
    pub(crate) reveal_redraw: bool,
}

/// Pure transition combining [`WebRafState`], [`FrameCap`], and [`Rest`] on
/// `WindowEvent::Occluded(occluded)`.
///
/// On `Occluded(true)`: clears any deferred `FrameCap` wait, transitions `raf.phase` to
/// `Occluded`, preserves `had_deferred` as `CoveredDirty`, and steps `rest` with
/// [`RestEvent::Unseen`] so `Rest::Drawing` never freezes while covered wakes suppress visible
/// `Rest`. On `Occluded(false)`: when still `hidden || suspended`, defers any catch-up redraw in
/// [`WebRafPhase::PendingReveal`] without waking `rAF`; once `!hidden && !suspended`, resets
/// `FrameCap` timing and [`CoveredTrim`] and returns `reveal_redraw = true` if dirty.
#[inline]
pub(crate) fn step_web_occluded(
    raf: &mut WebRafState,
    cap: &mut FrameCap,
    rest_state: &mut Rest,
    occluded: bool,
    hidden: bool,
    suspended: bool,
) -> WebOccludedOutcome {
    let had_deferred = cap.deferred();
    if occluded {
        cap.clear_deferred();
        raf.rest_drew_this_turn = false;
        let _ = step_web_raf(raf, WebRafEvent::Occluded(true));
        if had_deferred {
            let _ = step_web_raf(raf, WebRafEvent::CoveredDirty);
        }
        let rest_effects = rest::step(rest_state, RestEvent::Unseen);
        WebOccludedOutcome {
            rest_effects,
            had_deferred,
            reveal_redraw: false,
        }
    } else {
        let needs_reveal = step_web_raf(raf, WebRafEvent::Occluded(false))
            .into_iter()
            .any(|e| e == WebRafEffect::NeedsRedraw);
        if hidden || suspended || matches!(raf.phase, WebRafPhase::Stalled { .. }) {
            if needs_reveal {
                raf.phase = WebRafPhase::PendingReveal;
            }
            WebOccludedOutcome {
                rest_effects: Effects::none(),
                had_deferred: false,
                reveal_redraw: false,
            }
        } else {
            cap.reset_timing();
            let _ = step_covered_trim(&mut raf.covered_trim, CoveredTrimEvent::Visible);
            WebOccludedOutcome {
                rest_effects: Effects::none(),
                had_deferred: false,
                reveal_redraw: needs_reveal,
            }
        }
    }
}

/// What `about_to_wait` should do for one canvas given its [`WebRafState`], coverage flags, and
/// earliest merged wake deadline (`seconds` since `wall_start`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CanvasWakeAction {
    /// No timer needed (no deadline, or visible unoccluded canvas already has a rAF armed).
    WaitOnly,
    /// Deadline is already due (or a deferred reveal is pending) on a visible, unoccluded,
    /// non-suspended canvas: request a rAF redraw and keep `ControlFlow::Wait`.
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
    if web_timer_wake_covered(raf, hidden, suspended) {
        return match deadline {
            Some(d) => CanvasWakeAction::WaitUntil(super::web_hidden_timer_target(d, polled_at)),
            None => CanvasWakeAction::WaitOnly,
        };
    }
    match raf.phase {
        WebRafPhase::Armed { .. } => CanvasWakeAction::WaitOnly,
        WebRafPhase::PendingReveal => CanvasWakeAction::RequestRedraw,
        WebRafPhase::Idle => match deadline {
            None => CanvasWakeAction::WaitOnly,
            Some(d) if d <= elapsed => CanvasWakeAction::RequestRedraw,
            Some(d) => CanvasWakeAction::WaitUntil(d),
        },
        WebRafPhase::Occluded { .. } | WebRafPhase::Stalled { .. } => {
            unreachable!("handled by web_timer_wake_covered")
        }
    }
}

/// Requests a browser rAF redraw gated by `cap` (`App::ambient_fps` / `App::unfocused_fps`).
///
/// While `raf` is `Idle`, `FrameCap::request_at(now)` either admits the redraw immediately
/// (transitioning `Idle -> Armed` and returning `WebRafEffect::RequestRedraw`) or defers it
/// (`cap.deferred() == true`, returning no effect so `about_to_wait` arms `ControlFlow::WaitUntil`).
/// Duplicate asks while `Armed`, `PendingReveal`, or `Occluded` bypass the cap without overwriting
/// deferral state.
#[inline]
pub(crate) fn request_web_redraw_capped(
    raf: &mut WebRafState,
    cap: &mut FrameCap,
    now: Instant,
) -> Effects<WebRafEffect> {
    if raf.is_idle() && matches!(cap.request_at(now), FrameCapDecision::Defer { .. }) {
        return Effects::none();
    }
    step_web_raf(raf, WebRafEvent::RequestRedraw { now })
}

/// Evaluates how `about_to_wait` should schedule one canvas's wake deadline when `FrameCap`
/// deferral, visible `Rest` idle-trim deadlines, and covered-wake 30 s sustained-trim deadlines
/// are present alongside runtime timers.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn plan_canvas_wake_with_cap(
    raf: WebRafState,
    hidden: bool,
    suspended: bool,
    runtime_deadline: Option<f64>,
    cap_deadline: Option<f64>,
    rest_deadline: Option<f64>,
    covered_trim_deadline: Option<f64>,
    cap_next_allowed: Option<f64>,
    elapsed: f64,
    polled_at: f64,
) -> CanvasWakeAction {
    if web_timer_wake_covered(raf, hidden, suspended) {
        let runtime_target = runtime_deadline.map(|d| super::web_hidden_timer_target(d, polled_at));
        let trim_target = covered_trim_deadline.map(|d| d.max(elapsed));
        let earliest = [runtime_target, trim_target]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp);
        return match earliest {
            Some(target) => CanvasWakeAction::WaitUntil(target),
            None => CanvasWakeAction::WaitOnly,
        };
    }
    match raf.phase {
        WebRafPhase::Armed { .. } => CanvasWakeAction::WaitOnly,
        WebRafPhase::PendingReveal => CanvasWakeAction::RequestRedraw,
        WebRafPhase::Idle => {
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
        WebRafPhase::Occluded { .. } | WebRafPhase::Stalled { .. } => {
            unreachable!("handled by web_timer_wake_covered")
        }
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

/// Outcome of applying one classified `Wake::App` turn to a [`crate::runtime::RuntimeCore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebAppWakeOutcome {
    /// Plan selected by [`plan_web_app_wake`].
    pub(crate) plan: WebAppWakePlan,
    /// Return value of `RuntimeCore::app_wake` when `plan` was [`WebAppWakePlan::TryQuietAppPoll`].
    pub(crate) app_wake: Option<Option<bool>>,
    /// Whether the host should request a browser `rAF` redraw (`needs_redraw`).
    pub(crate) needs_redraw: bool,
    /// Whether a covered wake dirtied view/commit state for catch-up paint on reveal.
    pub(crate) covered_dirty: bool,
    /// Whether the host should mark `frame_touch` full for the upcoming redraw or covered wake.
    pub(crate) mark_frame_full: bool,
    /// Whether a non-quiet `TryQuietAppPoll` triggered an urgent frame (`take_urgent_frame`).
    pub(crate) urgent_frame: bool,
}

/// Applies the runtime side of [`plan_web_app_wake`] to `(rt, app)`, running `poll_scope` around
/// any pre-`rAF` quiet poll (`RuntimeCore::app_wake`).
///
/// Shared by `platform::web::handler`, both independent and shared island paths in
/// `platform::web::islands::control`, and native tests so wake-plan cancellation and dispatch
/// stay in one place.
pub(crate) fn apply_web_app_wake_with(
    rt: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    input: WebAppWakeInput,
    poll_scope: impl FnOnce(&mut dyn FnMut() -> Option<bool>) -> Option<bool>,
) -> WebAppWakeOutcome {
    let plan = plan_web_app_wake(input);
    if input.is_app_wake && !matches!(plan, WebAppWakePlan::QuietNoOp) {
        rt.cancel_timer_frame();
    }
    match plan {
        WebAppWakePlan::QuietNoOp => {
            rt.schedule_pending_wakes();
            WebAppWakeOutcome {
                plan,
                app_wake: None,
                needs_redraw: false,
                covered_dirty: false,
                mark_frame_full: false,
                urgent_frame: false,
            }
        }
        WebAppWakePlan::TryQuietAppPoll => {
            let mut run = || rt.app_wake(&mut *app);
            let poll = poll_scope(&mut run);
            let needs_redraw = !matches!(poll, Some(false));
            let urgent_frame = needs_redraw && rt.take_urgent_frame();
            WebAppWakeOutcome {
                plan,
                app_wake: Some(poll),
                needs_redraw,
                covered_dirty: false,
                mark_frame_full: needs_redraw,
                urgent_frame,
            }
        }
        WebAppWakePlan::Redraw { invalidate } => {
            if invalidate {
                rt.invalidate();
            }
            if input.covered {
                let covered_dirty = rt.covered_wake(app) || rt.needs_commit();
                WebAppWakeOutcome {
                    plan,
                    app_wake: None,
                    needs_redraw: false,
                    covered_dirty,
                    mark_frame_full: true,
                    urgent_frame: false,
                }
            } else {
                WebAppWakeOutcome {
                    plan,
                    app_wake: None,
                    needs_redraw: true,
                    covered_dirty: false,
                    mark_frame_full: true,
                    urgent_frame: false,
                }
            }
        }
    }
}

/// Calls [`apply_web_app_wake_with`] without an extra host panic/phase guard.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn apply_web_app_wake(
    rt: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    input: WebAppWakeInput,
) -> WebAppWakeOutcome {
    apply_web_app_wake_with(rt, app, input, |poll| poll())
}

#[cfg(test)]
#[path = "raf_wake_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "raf_wake_stall_tests.rs"]
mod stall_tests;
