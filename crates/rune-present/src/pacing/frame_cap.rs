//! Cross-platform user-steering tracker (`Steering`) and Windows/Linux redraw rate limiter
//! (`FrameCap`) enforcing `App::ambient_fps` and
//! `App::unfocused_fps`.
//!
//! macOS enforces both caps inside its hardware `DisplayLink` (`platform::display_link_machine`),
//! sharing the exact [`Steering`] state machine and timing constants defined here. On Windows and
//! Linux/BSD, [`FrameCap`] gates `RedrawEffect::Request` transitions and clamps high-rate poll and
//! motion deadlines onto `ControlFlow::WaitUntil` so unsteered streaming UIs and visible unfocused
//! windows sleep between capped frames while live user input, focus gain, resizes, and urgent
//! frames wake immediately at full refresh rate.

use std::time::Duration;

use rune_core::machine::Effects;
use rune_core::time::Instant;

/// How long after the last live user input motion stays at full display rate even if no
/// unbroken run of presents started immediately after that input.
pub const STEERED_IDLE: Duration = Duration::from_millis(600);
/// Maximum gap between the last input and the first present of a steered run, and between
/// consecutive presents in that run.
pub const STEERED_RUN_GAP: Duration = Duration::from_millis(100);
/// Maximum total duration after the last input that an unbroken run of presents keeps full
/// display rate before an opt-in ambient cap applies.
pub const STEERED_RUN_MAX: Duration = Duration::from_secs(2);

/// Whether an unbroken run of presented frames followed the last live input closely enough to
/// stay at full display rate past [`STEERED_IDLE`] (up to [`STEERED_RUN_MAX`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteeredRun {
    /// No unbroken run started within [`STEERED_RUN_GAP`] of `last_input`, or the run paused.
    None,
    /// An unbroken run of presents started within [`STEERED_RUN_GAP`] of `last_input` and last
    /// presented at `last_present`.
    Active { last_present: Instant },
}

/// Whether recent user input is steering this window's motion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Steering {
    /// No recent user input is steering motion; an opt-in ambient frame-rate cap applies.
    #[default]
    Ambient,
    /// Live user input arrived at `last_input`, optionally followed by an unbroken run of
    /// presents.
    Steered {
        last_input: Instant,
        run: SteeredRun,
    },
}

impl Steering {
    /// Whether motion at `now` is steered by recent user input: true within [`STEERED_IDLE`]
    /// (600 ms) of `last_input`, or within [`STEERED_RUN_MAX`] (2 s) while an unbroken run of
    /// presents started within [`STEERED_RUN_GAP`] (100 ms) of `last_input` and has not paused
    /// for more than [`STEERED_RUN_GAP`].
    pub fn is_steered(&self, now: Instant) -> bool {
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
pub enum SteeringEvent {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteeringEffect {}

fn advance_steering(state: &mut Steering, event: SteeringEvent) {
    match (*state, event) {
        (
            Steering::Steered {
                run: SteeredRun::Active { last_present },
                ..
            },
            SteeringEvent::Input { at },
        ) => {
            let run = if at.saturating_duration_since(last_present) <= STEERED_RUN_GAP {
                SteeredRun::Active { last_present }
            } else {
                SteeredRun::None
            };
            *state = Steering::Steered {
                last_input: at,
                run,
            };
        }
        (_, SteeringEvent::Input { at }) => {
            *state = Steering::Steered {
                last_input: at,
                run: SteeredRun::None,
            };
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
            let candidate = Steering::Steered {
                last_input,
                run: next_run,
            };
            *state = if candidate.is_steered(at) {
                candidate
            } else {
                Steering::Ambient
            };
        }
    }
}

/// Pure transition for [`Steering`].
pub fn step_steering(state: &mut Steering, event: SteeringEvent) -> Effects<SteeringEffect> {
    advance_steering(state, event);
    Effects::none()
}

/// Outcome of asking [`FrameCap`] whether a redraw may be submitted to the OS at `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameCapDecision {
    /// Submit `Window::request_redraw` now.
    Allow,
    /// Defer the redraw until `until` (`ControlFlow::WaitUntil`).
    Defer { until: Instant },
}

/// Pure, clock-injected redraw rate cap for Windows and Linux/BSD windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameCap {
    ambient_period: Option<Duration>,
    unfocused_period: Option<Duration>,
    focused: bool,
    steering: Steering,
    last_frame: Option<Instant>,
    deferred: bool,
    urgent: bool,
}

impl Default for FrameCap {
    fn default() -> Self {
        Self::new(None, None, true)
    }
}

impl FrameCap {
    /// Creates a rate limiter from optional normalized frame periods (`None` or zero = uncapped).
    pub fn new(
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
    pub fn enabled(&self) -> bool {
        self.ambient_period.is_some() || self.unfocused_period.is_some()
    }

    /// Whether a redraw request is currently deferred waiting for its cap deadline.
    #[doc(hidden)]
    #[inline]
    pub fn deferred(&self) -> bool {
        self.deferred
    }

    /// Current keyboard/active focus state tracked by the cap.
    #[doc(hidden)]
    #[inline]
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Current user-steering state.
    #[doc(hidden)]
    #[inline]
    pub fn steering(&self) -> Steering {
        self.steering
    }

    /// Longest active frame-period cap at `now` (`ambient_period`, composed monotonically with
    /// `unfocused_period` while unfocused), or `None` when uncapped or steered by recent input.
    pub fn cap_period_at(&self, now: Instant) -> Option<Duration> {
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
    pub fn next_allowed_at(&self, now: Instant) -> Option<Instant> {
        if self.urgent {
            return None;
        }
        let last = self.last_frame?;
        let period = self.cap_period_at(now)?;
        let due = last.checked_add(period)?;
        (due > now).then_some(due)
    }

    /// Decides whether a redraw asked for at `now` may submit immediately or must be deferred.
    pub fn request_at(&mut self, now: Instant) -> FrameCapDecision {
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
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        if !self.deferred {
            return None;
        }
        Some(self.next_allowed_at(now).unwrap_or(now))
    }

    /// Consumes a deferred redraw whose deadline has arrived (or whose cap was lifted).
    pub fn take_due(&mut self, now: Instant) -> bool {
        if !self.deferred || self.next_allowed_at(now).is_some() {
            return false;
        }
        self.deferred = false;
        true
    }

    /// Records live user input at `at`, lifting any active cap immediately. Returns `true` when a
    /// previously deferred redraw should be requested now.
    pub fn note_input(&mut self, at: Instant) -> bool {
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
    pub fn set_focused(&mut self, focused: bool) -> bool {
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
    pub fn admit_once(&mut self) -> bool {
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

    /// Whether a one-shot urgent bypass is currently armed on this cap.
    #[inline]
    pub fn is_urgent(&self) -> bool {
        self.urgent
    }

    /// Arms one-shot bypass without releasing a deferred redraw (used when the caller itself is
    /// about to call `request_redraw` or draw synchronously, e.g. inside `resize_surface`).
    pub fn arm_urgent(&mut self) {
        if self.enabled() {
            self.urgent = true;
        }
    }

    fn advance_anchor(&mut self, frame_start: Instant) {
        self.urgent = false;
        self.deferred = false;
        let next_anchor = if let (Some(prev), Some(period)) =
            (self.last_frame, self.cap_period_at(frame_start))
        {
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
    }

    /// Records a presented visible frame. Preserves target phase when `frame_start` lands within
    /// `period / 4` past the previous target (absorbing small OS timer jitter) and resets to
    /// `frame_start` after idle gaps, stalls, or early urgent frames so no catch-up burst fires.
    pub fn note_presented(&mut self, frame_start: Instant, submitted: Instant) {
        if !self.enabled() {
            return;
        }
        self.advance_anchor(frame_start);
        advance_steering(
            &mut self.steering,
            SteeringEvent::Presented { at: submitted },
        );
    }

    /// Records an active frame that skipped presenting identical pixels (such as offscreen text
    /// shaping). Clears `urgent`/`deferred` and phase-locks `last_frame` within `period / 4` so
    /// `ambient_fps`/`unfocused_fps` still pace follow-up ticks, without pushing
    /// `SteeringEvent::Presented` so recent user steering still expires after [`STEERED_IDLE`].
    pub fn note_unchanged_active(&mut self, frame_start: Instant) {
        if !self.enabled() {
            return;
        }
        self.advance_anchor(frame_start);
    }

    /// Drops any deferred redraw without forgetting `last_frame` (e.g. an unchanged quiet frame
    /// settling idle).
    pub fn clear_deferred(&mut self) {
        self.deferred = false;
    }

    /// Resets frame timing across hide/uncover while preserving configured periods and focus so
    /// the first revealed frame draws immediately.
    pub fn reset_timing(&mut self) {
        self.last_frame = None;
        self.deferred = false;
        self.urgent = false;
    }

    /// Clamps a shown, uncovered desktop window's poll and motion timer deadlines so per-frame
    /// polls (`due - polled < sub_frame_threshold`) and visual motion loops sleep straight to the
    /// active frame-cap boundary instead of waking at full display rate, while leaving slower app
    /// timers (`Tx::wake_after`) untouched when no redraw is already deferred.
    pub fn clamp_runtime_deadline(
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
