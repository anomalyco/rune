//! Cross-platform user-steering tracker (`Steering`) and Windows/Linux redraw rate limiter
//! (`FrameCap`) enforcing [`App::ambient_fps`](crate::App::ambient_fps) and
//! [`App::unfocused_fps`](crate::App::unfocused_fps).
//!
//! macOS enforces both caps inside its hardware `DisplayLink` (`platform::display_link_machine`),
//! sharing the exact [`Steering`] state machine and timing constants defined here. On Windows and
//! Linux/BSD, [`FrameCap`] gates `RedrawEffect::Request` transitions and clamps high-rate poll and
//! motion deadlines onto `ControlFlow::WaitUntil` so unsteered streaming UIs and visible unfocused
//! windows sleep between capped frames while live user input, focus gain, resizes, and urgent
//! frames wake immediately at full refresh rate.

use std::time::Duration;

#[cfg(any(test, target_os = "macos"))]
use crate::machine::Effects;
use crate::time::Instant;

/// How long after the last live user input motion stays at full display rate even if no
/// unbroken run of presents started immediately after that input.
pub(crate) const STEERED_IDLE: Duration = Duration::from_millis(600);
/// Maximum gap between the last input and the first present of a steered run, and between
/// consecutive presents in that run.
pub(crate) const STEERED_RUN_GAP: Duration = Duration::from_millis(100);
/// Maximum total duration after the last input that an unbroken run of presents keeps full
/// display rate before an opt-in ambient cap applies.
pub(crate) const STEERED_RUN_MAX: Duration = Duration::from_secs(2);

/// Whether an unbroken run of presented frames followed the last live input closely enough to
/// stay at full display rate past [`STEERED_IDLE`] (up to [`STEERED_RUN_MAX`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteeredRun {
    /// No unbroken run started within [`STEERED_RUN_GAP`] of `last_input`, or the run paused.
    None,
    /// An unbroken run of presents started within [`STEERED_RUN_GAP`] of `last_input` and last
    /// presented at `last_present`.
    Active { last_present: Instant },
}

/// Whether recent user input is steering this window's motion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Steering {
    /// No recent user input is steering motion; an opt-in ambient frame-rate cap applies.
    #[default]
    Ambient,
    /// Live user input arrived at `last_input`, optionally followed by an unbroken run of
    /// presents.
    Steered { last_input: Instant, run: SteeredRun },
}

impl Steering {
    /// Whether motion at `now` is steered by recent user input: true within [`STEERED_IDLE`]
    /// (600 ms) of `last_input`, or within [`STEERED_RUN_MAX`] (2 s) while an unbroken run of
    /// presents started within [`STEERED_RUN_GAP`] (100 ms) of `last_input` and has not paused
    /// for more than [`STEERED_RUN_GAP`].
    pub(crate) fn is_steered(&self, now: Instant) -> bool {
        match *self {
            Self::Ambient => false,
            Self::Steered { last_input, run } => {
                let since_input = now.saturating_duration_since(last_input);
                if since_input <= STEERED_IDLE {
                    return true;
                }
                since_input <= STEERED_RUN_MAX
                    && matches!(
                        run,
                        SteeredRun::Active { last_present }
                            if now.saturating_duration_since(last_present) <= STEERED_RUN_GAP
                    )
            }
        }
    }
}

/// What happens to [`Steering`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteeringEvent {
    /// Live user input (key, pointer, wheel, touch, gesture, or file drag/drop) reached the
    /// window at `at`.
    Input { at: Instant },
    /// A frame finished submitting/presenting at `at`.
    Presented { at: Instant },
    /// The window lost keyboard/active focus; drop any prior steered window immediately so
    /// ambient, unfocused, and thermal caps engage without waiting out the idle tail.
    FocusLost,
}

/// Effects emitted by [`step_steering`] (none today; kept uniform with `rune::machine`).
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteeringEffect {}

fn advance_steering(state: &mut Steering, event: SteeringEvent) {
    match (*state, event) {
        (Steering::Steered { run: SteeredRun::Active { last_present }, .. }, SteeringEvent::Input { at }) => {
            let run = if at.saturating_duration_since(last_present) <= STEERED_RUN_GAP {
                SteeredRun::Active { last_present }
            } else {
                SteeredRun::None
            };
            *state = Steering::Steered { last_input: at, run };
        }
        (_, SteeringEvent::Input { at }) => {
            *state = Steering::Steered { last_input: at, run: SteeredRun::None };
        }
        (_, SteeringEvent::FocusLost) => {
            *state = Steering::Ambient;
        }
        (Steering::Ambient, SteeringEvent::Presented { .. }) => {}
        (Steering::Steered { last_input, run }, SteeringEvent::Presented { at }) => {
            let next_run = match run {
                SteeredRun::None => {
                    if at.saturating_duration_since(last_input) <= STEERED_RUN_GAP {
                        SteeredRun::Active { last_present: at }
                    } else {
                        SteeredRun::None
                    }
                }
                SteeredRun::Active { last_present } => {
                    if at.saturating_duration_since(last_present) <= STEERED_RUN_GAP {
                        SteeredRun::Active { last_present: at }
                    } else {
                        SteeredRun::None
                    }
                }
            };
            let candidate = Steering::Steered { last_input, run: next_run };
            *state = if candidate.is_steered(at) { candidate } else { Steering::Ambient };
        }
    }
}

/// Pure transition for [`Steering`].
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn step_steering(
    state: &mut Steering,
    event: SteeringEvent,
) -> Effects<SteeringEffect> {
    advance_steering(state, event);
    Effects::none()
}

/// Outcome of asking [`FrameCap`] whether a redraw may be submitted to the OS at `now`.
#[cfg(any(
    test,
    target_os = "windows",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameCapDecision {
    /// Submit `Window::request_redraw` now.
    Allow,
    /// Defer the redraw until `until` (`ControlFlow::WaitUntil`).
    Defer { until: Instant },
}

/// Pure, clock-injected redraw rate cap for Windows and Linux/BSD windows.
#[cfg(any(
    test,
    target_os = "windows",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameCap {
    ambient_period: Option<Duration>,
    unfocused_period: Option<Duration>,
    focused: bool,
    steering: Steering,
    last_frame: Option<Instant>,
    deferred: bool,
    urgent: bool,
}

#[cfg(any(
    test,
    target_os = "windows",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
impl Default for FrameCap {
    fn default() -> Self {
        Self::new(None, None, true)
    }
}

#[cfg(any(
    test,
    target_os = "windows",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
impl FrameCap {
    /// Creates a rate limiter from optional normalized frame periods (`None` or zero = uncapped).
    pub(crate) fn new(
        ambient_period: Option<Duration>,
        unfocused_period: Option<Duration>,
        focused: bool,
    ) -> Self {
        Self {
            ambient_period: ambient_period.filter(|p| !p.is_zero()),
            unfocused_period: unfocused_period.filter(|p| !p.is_zero()),
            focused,
            steering: Steering::Ambient,
            last_frame: None,
            deferred: false,
            urgent: false,
        }
    }

    /// Whether either `ambient_fps` or `unfocused_fps` is configured.
    #[inline]
    pub(crate) fn enabled(&self) -> bool {
        self.ambient_period.is_some() || self.unfocused_period.is_some()
    }

    /// Whether a redraw request is currently deferred waiting for its cap deadline.
    #[cfg(test)]
    #[inline]
    pub(crate) fn deferred(&self) -> bool {
        self.deferred
    }

    /// Current keyboard/active focus state tracked by the cap.
    #[cfg(test)]
    #[inline]
    pub(crate) fn focused(&self) -> bool {
        self.focused
    }

    /// Current user-steering state.
    #[cfg(test)]
    #[inline]
    pub(crate) fn steering(&self) -> Steering {
        self.steering
    }

    /// Longest active frame-period cap at `now` (`ambient_period`, composed monotonically with
    /// `unfocused_period` while unfocused), or `None` when uncapped or steered by recent input.
    pub(crate) fn cap_period_at(&self, now: Instant) -> Option<Duration> {
        if self.steering.is_steered(now) {
            return None;
        }
        let unfocused = (!self.focused).then_some(self.unfocused_period).flatten();
        match (self.ambient_period, unfocused) {
            (Some(a), Some(u)) => Some(a.max(u)),
            (Some(a), None) => Some(a),
            (None, Some(u)) => Some(u),
            (None, None) => None,
        }
    }

    /// Earliest instant strictly after `now` at which the next unsteered frame may draw, or `None`
    /// when a frame may draw immediately.
    pub(crate) fn next_allowed_at(&self, now: Instant) -> Option<Instant> {
        if self.urgent {
            return None;
        }
        let last = self.last_frame?;
        let period = self.cap_period_at(now)?;
        let due = last.checked_add(period)?;
        (due > now).then_some(due)
    }

    /// Decides whether a redraw asked for at `now` may submit immediately or must be deferred.
    pub(crate) fn request_at(&mut self, now: Instant) -> FrameCapDecision {
        if self.urgent {
            self.urgent = false;
            self.deferred = false;
            return FrameCapDecision::Allow;
        }
        match self.next_allowed_at(now) {
            Some(until) => {
                self.deferred = true;
                FrameCapDecision::Defer { until }
            }
            None => {
                self.deferred = false;
                FrameCapDecision::Allow
            }
        }
    }

    /// `ControlFlow::WaitUntil` deadline while a redraw is deferred, or `None` when idle.
    /// Returns `Some(now)` if a deferred redraw is already due so the loop never stalls asleep.
    pub(crate) fn deadline(&self, now: Instant) -> Option<Instant> {
        if !self.deferred {
            return None;
        }
        Some(self.next_allowed_at(now).unwrap_or(now))
    }

    /// Consumes a deferred redraw whose deadline has arrived (or whose cap was lifted).
    pub(crate) fn take_due(&mut self, now: Instant) -> bool {
        if !self.deferred || self.next_allowed_at(now).is_some() {
            return false;
        }
        self.deferred = false;
        true
    }

    /// Records live user input at `at`, lifting any active cap immediately. Returns `true` when a
    /// previously deferred redraw should be requested now.
    pub(crate) fn note_input(&mut self, at: Instant) -> bool {
        advance_steering(&mut self.steering, SteeringEvent::Input { at });
        if self.deferred {
            self.deferred = false;
            true
        } else {
            false
        }
    }

    /// Updates window focus state. Losing focus drops any stale steered run immediately so
    /// ambient and unfocused caps take effect without waiting out the idle tail. Regaining focus
    /// arms one-shot urgent admission so active chrome/focus updates and any deferred redraw wake
    /// immediately without entering `Steered` (subsequent unsteered frames pace at `ambient_fps`).
    /// Returns `true` when a previously deferred redraw should be requested now.
    pub(crate) fn set_focused(&mut self, focused: bool) -> bool {
        let gained = !self.focused && focused;
        self.focused = focused;
        if !focused {
            self.urgent = false;
            advance_steering(&mut self.steering, SteeringEvent::FocusLost);
            return false;
        }
        if gained && self.enabled() {
            self.urgent = true;
            if self.deferred {
                self.deferred = false;
                return true;
            }
        }
        false
    }

    /// Arms one-shot bypass of the cap (e.g. resize, scale change, reveal, `Tx::urgent_frame`).
    /// Returns `true` when a previously deferred redraw should be requested now.
    pub(crate) fn admit_once(&mut self) -> bool {
        if !self.enabled() {
            return false;
        }
        self.urgent = true;
        if self.deferred {
            self.deferred = false;
            true
        } else {
            false
        }
    }

    /// Arms one-shot bypass without releasing a deferred redraw (used when the caller itself is
    /// about to call `request_redraw` or draw synchronously, e.g. inside `resize_surface`).
    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    pub(crate) fn arm_urgent(&mut self) {
        if self.enabled() {
            self.urgent = true;
        }
    }

    /// Records a presented visible frame. Preserves target phase when `frame_start` lands within
    /// `period / 4` past the previous target (absorbing small OS timer jitter) and resets to
    /// `frame_start` after idle gaps, stalls, or early urgent frames so no catch-up burst fires.
    pub(crate) fn note_presented(&mut self, frame_start: Instant, submitted: Instant) {
        if !self.enabled() {
            return;
        }
        self.urgent = false;
        self.deferred = false;
        let next_anchor =
            if let (Some(prev), Some(period)) = (self.last_frame, self.cap_period_at(frame_start)) {
                match prev.checked_add(period) {
                    Some(target)
                        if frame_start >= target
                            && frame_start.saturating_duration_since(target) <= period / 4 =>
                    {
                        target
                    }
                    _ => frame_start,
                }
            } else {
                frame_start
            };
        self.last_frame = Some(next_anchor);
        advance_steering(&mut self.steering, SteeringEvent::Presented { at: submitted });
    }

    /// Drops any deferred redraw without forgetting `last_frame` (e.g. an unchanged quiet frame
    /// settling idle).
    pub(crate) fn clear_deferred(&mut self) {
        self.deferred = false;
    }

    /// Resets frame timing across hide/uncover while preserving configured periods and focus so
    /// the first revealed frame draws immediately.
    pub(crate) fn reset_timing(&mut self) {
        self.last_frame = None;
        self.deferred = false;
        self.urgent = false;
    }

    /// Clamps a shown, uncovered desktop window's poll and motion timer deadlines so per-frame
    /// polls (`due - polled < sub_frame_threshold`) and visual motion loops sleep straight to the
    /// active frame-cap boundary instead of waking at full display rate, while leaving slower app
    /// timers (`Tx::wake_after`) untouched when no redraw is already deferred.
    pub(crate) fn clamp_runtime_deadline(
        &self,
        now: Instant,
        poll: Option<(Option<Instant>, Instant)>,
        poll_deadline: Option<Instant>,
        motion_deadline: Option<Instant>,
        sub_frame_threshold: Duration,
    ) -> Option<Instant> {
        let allowed = self.next_allowed_at(now);
        let sub_frame = matches!(
            poll,
            Some((Some(polled), due)) if due.saturating_duration_since(polled) < sub_frame_threshold
        );
        let clamped_poll = poll_deadline.map(|d| match allowed {
            Some(at) if self.deferred || sub_frame => d.max(at),
            _ => d,
        });
        let clamped_motion = motion_deadline.map(|d| match allowed {
            Some(at) => d.max(at),
            None => d,
        });
        clamped_poll.into_iter().chain(clamped_motion).min()
    }
}

/// Applies `Redraw::step` and defers newly requested frames when `cap` holds the window back.
/// Duplicate asks while a paint is already queued (`Redraw::Asked`) and Windows starvation paints
/// (`RedrawEffect::PaintNow`) pass through untouched.
#[cfg(all(
    not(target_arch = "wasm32"),
    any(
        test,
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ),
))]
pub(in crate::window) fn gate_redraw(
    current: super::Redraw,
    event: super::RedrawEvent,
    cap: &mut FrameCap,
) -> (super::Redraw, super::RedrawEffect) {
    let (next, effect) = current.step(event);
    if effect != super::RedrawEffect::Request || matches!(current, super::Redraw::Asked { .. }) {
        return (next, effect);
    }
    let now = match event {
        super::RedrawEvent::Ask(now) | super::RedrawEvent::TurnEnds { now, .. } => now,
        _ => return (next, effect),
    };
    match cap.request_at(now) {
        FrameCapDecision::Allow => (next, effect),
        FrameCapDecision::Defer { .. } => (super::Redraw::Idle, super::RedrawEffect::None),
    }
}

#[cfg(any(
    target_os = "windows",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
impl super::Win {
    pub(in crate::window) fn set_frame_cap(&self, cap: FrameCap) {
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn frame_cap_enabled(&self) -> bool {
        self.native.frame_cap.get().enabled()
    }

    pub(in crate::window) fn frame_cap_deadline(&self, now: Instant) -> Option<Instant> {
        self.native.frame_cap.get().deadline(now)
    }

    pub(in crate::window) fn clear_frame_cap_deferred(&self) {
        let mut cap = self.native.frame_cap.get();
        cap.clear_deferred();
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn reset_frame_cap(&self) {
        let mut cap = self.native.frame_cap.get();
        cap.reset_timing();
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn arm_frame_cap_urgent(&self) {
        let mut cap = self.native.frame_cap.get();
        cap.arm_urgent();
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn admit_frame_cap_once(&mut self) {
        let mut cap = self.native.frame_cap.get();
        let wake = cap.admit_once();
        self.native.frame_cap.set(cap);
        if wake {
            let now = crate::time::now();
            self.refresh_stalled_timer_frame(now);
            self.redraw_step(super::RedrawEvent::Ask(now));
        }
    }

    pub(in crate::window) fn note_frame_cap_input(&mut self, at: Instant) {
        let mut cap = self.native.frame_cap.get();
        if !cap.enabled() {
            return;
        }
        let wake = cap.note_input(at);
        self.native.frame_cap.set(cap);
        if wake {
            self.refresh_stalled_timer_frame(at);
            self.redraw_step(super::RedrawEvent::Ask(at));
        }
    }

    pub(in crate::window) fn set_frame_cap_focused(&mut self, focused: bool) {
        let mut cap = self.native.frame_cap.get();
        let wake = cap.set_focused(focused);
        self.native.frame_cap.set(cap);
        if wake {
            let now = crate::time::now();
            self.refresh_stalled_timer_frame(now);
            self.redraw_step(super::RedrawEvent::Ask(now));
        }
    }

    pub(in crate::window) fn advance_redraw_capped(
        &self,
        event: super::RedrawEvent,
    ) -> (super::Redraw, super::RedrawEffect) {
        let mut cap = self.native.frame_cap.get();
        let out = gate_redraw(self.redraw.get(), event, &mut cap);
        self.native.frame_cap.set(cap);
        out
    }

    pub(in crate::window) fn note_desktop_frame_presented(
        &self,
        frame_start: Instant,
        submitted: Instant,
    ) {
        let mut cap = self.native.frame_cap.get();
        cap.note_presented(frame_start, submitted);
        self.native.frame_cap.set(cap);
    }

    pub(in crate::window) fn flush_due_frame_cap(&mut self, now: Instant) {
        let mut cap = self.native.frame_cap.get();
        if !cap.take_due(now) {
            return;
        }
        self.native.frame_cap.set(cap);
        self.refresh_stalled_timer_frame(now);
        self.redraw_step(super::RedrawEvent::Ask(now));
    }

    pub(in crate::window) fn paced_poll_deadline(
        &self,
        rt: &crate::runtime::RuntimeCore,
        active: bool,
        now: Instant,
    ) -> Option<Instant> {
        if !active {
            return super::timer_deadline_core(rt);
        }
        let cap = self.native.frame_cap.get();
        if !cap.enabled() {
            return self.native.poll_pace.deadline_for(rt, true);
        }
        cap.clamp_runtime_deadline(
            now,
            super::poll_wake_wall_core(rt),
            self.native.poll_pace.poll_only_deadline(rt),
            super::motion_wake_wall_core(rt),
            super::TIMER_FRAME,
        )
    }

    fn refresh_stalled_timer_frame(&mut self, now: Instant) {
        // A quiet timer whose redraw was deferred longer than `TIMER_FRAME_STALL` (e.g.
        // `unfocused_fps(1.0)`) is only now submitting to the OS; renew its stall timestamp so
        // `new_events` does not immediately treat it as a stalled frame and run `covered_wake`.
        if self.timer_frame.stalled(now) {
            self.timer_frame.stalled_again(now);
        }
    }
}

#[cfg(test)]
#[path = "frame_cap_tests.rs"]
mod tests;
