//! Opt-in gesture-phase inference for unphased, point-precise browser `wheel` events.
//!
//! Browsers emit `DOM_DELTA_PIXEL` `wheel` events without finger-down, finger-up, or momentum
//! phases. When enabled on a full-page macOS canvas (`App::web_trackpad_bounce`), this state
//! machine infers `Began` / `Moved` / `momentum` / idle-end transitions from the arriving deltas
//! alone and feeds Rune's existing host-momentum trackpad path (`trackpad/host.rs`) so in-bounds
//! scrolling stays 1:1 with the browser's own momentum (no double-coasting) while pulls past a
//! vertical edge stretch and spring back with [`WebTrackpadScrollPhysics`](crate::WebTrackpadScrollPhysics)
//! (or any custom [`ScrollPhysics`](crate::ScrollPhysics) configured by the app).

use super::super::*;
use crate::runtime::gesture_dispatch::WheelStart;
use crate::{GesturePhase, SharedScrollPhysics, WheelEvent};

/// Seconds without a delta after which an inferred web trackpad gesture ends.
pub(crate) const IDLE_GAP: f64 = 0.10;
/// Sub-microsecond slack matching `WheelLock`'s `PHASED_HOLD_SLACK` to prevent `dt = 0` wake spins.
const IDLE_SLACK: f64 = 1e-6;
/// Consecutive non-growing deltas (after at least one strict decrease) needed to infer coasting.
const DECAY_RUN: u8 = 3;
/// Required drop below the swipe's peak delta magnitude before entering inferred momentum.
const DECAY_PEAK_RATIO: f32 = 0.85;
/// Minimum peak delta magnitude (logical points) eligible to transition into inferred momentum.
const MIN_PEAK_FOR_COAST: f32 = 4.0;
/// Multiplicative jump above the last momentum delta treated as a fresh finger swipe.
const REACCEL_RATIO: f32 = 1.25;
/// Additive margin (logical points) above the last momentum delta treated as a fresh finger swipe.
const REACCEL_MIN: f32 = 2.0;
/// Pure perpendicular delta below this threshold (logical points) is treated as trackpad wobble.
const PERP_WOBBLE_MAX: f32 = 4.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    #[default]
    Idle,
    Finger {
        last_at: f64,
        dir: i8,
        horizontal: bool,
        peak: f32,
        last_mag: f32,
        shrink_run: u8,
    },
    Momentum {
        last_at: f64,
        dir: i8,
        horizontal: bool,
        last_mag: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Delta { now: f64, dx: f32, dy: f32 },
    Tick { now: f64 },
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    BeginFinger { cancel_prev: bool },
    ContinueFinger,
    BeginMomentum,
    ContinueMomentum,
    EndIdle,
}

#[inline]
fn sign_of(v: f32) -> i8 {
    if v > 0.0 { 1 } else if v < 0.0 { -1 } else { 0 }
}

#[inline]
fn start_finger(state: &mut State, now: f64, dx: f32, dy: f32, cancel_prev: bool) -> Effect {
    let horizontal = dx.abs() > dy.abs();
    let primary = if horizontal { dx } else { dy };
    let mag = primary.abs();
    *state = State::Finger {
        last_at: now,
        dir: sign_of(primary),
        horizontal,
        peak: mag,
        last_mag: mag,
        shrink_run: 0,
    };
    Effect::BeginFinger { cancel_prev }
}

fn step(state: &mut State, event: Event) -> Option<Effect> {
    match event {
        Event::Reset => {
            let was_active = !matches!(state, State::Idle);
            *state = State::Idle;
            was_active.then_some(Effect::EndIdle)
        }
        Event::Tick { now } => {
            let last_at = match *state {
                State::Idle => return None,
                State::Finger { last_at, .. } | State::Momentum { last_at, .. } => last_at,
            };
            if !now.is_finite() || now + IDLE_SLACK >= last_at + IDLE_GAP {
                *state = State::Idle;
                Some(Effect::EndIdle)
            } else {
                None
            }
        }
        Event::Delta { now, dx, dy } => {
            if !now.is_finite() || !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
                return None;
            }
            match *state {
                State::Idle => Some(start_finger(state, now, dx, dy, false)),
                State::Finger { last_at, dir, horizontal, peak, last_mag, shrink_run } => {
                    let gap = now - last_at;
                    if !gap.is_finite() || gap >= IDLE_GAP {
                        return Some(start_finger(state, now, dx, dy, true));
                    }
                    let (primary, perp) = if horizontal { (dx, dy) } else { (dy, dx) };
                    let at = now.max(last_at);
                    if primary == 0.0 {
                        if perp.abs() < PERP_WOBBLE_MAX {
                            *state = State::Finger { last_at: at, dir, horizontal, peak, last_mag, shrink_run };
                            return Some(Effect::ContinueFinger);
                        }
                        return Some(start_finger(state, now, dx, dy, true));
                    }
                    if sign_of(primary) != dir {
                        return Some(start_finger(state, now, dx, dy, true));
                    }
                    let mag = primary.abs();
                    if mag > last_mag {
                        *state = State::Finger {
                            last_at: at,
                            dir,
                            horizontal,
                            peak: peak.max(mag),
                            last_mag: mag,
                            shrink_run: 0,
                        };
                        return Some(Effect::ContinueFinger);
                    }
                    let next_run = if mag < last_mag || shrink_run > 0 {
                        shrink_run.saturating_add(1)
                    } else {
                        0
                    };
                    if next_run >= DECAY_RUN
                        && peak >= MIN_PEAK_FOR_COAST
                        && mag <= peak * DECAY_PEAK_RATIO
                    {
                        *state = State::Momentum { last_at: at, dir, horizontal, last_mag: mag };
                        Some(Effect::BeginMomentum)
                    } else {
                        *state = State::Finger {
                            last_at: at,
                            dir,
                            horizontal,
                            peak,
                            last_mag: mag,
                            shrink_run: next_run,
                        };
                        Some(Effect::ContinueFinger)
                    }
                }
                State::Momentum { last_at, dir, horizontal, last_mag } => {
                    let gap = now - last_at;
                    if !gap.is_finite() || gap >= IDLE_GAP {
                        return Some(start_finger(state, now, dx, dy, true));
                    }
                    let (primary, perp) = if horizontal { (dx, dy) } else { (dy, dx) };
                    let at = now.max(last_at);
                    if primary == 0.0 {
                        if perp.abs() < PERP_WOBBLE_MAX {
                            *state = State::Momentum { last_at: at, dir, horizontal, last_mag };
                            return Some(Effect::ContinueMomentum);
                        }
                        return Some(start_finger(state, now, dx, dy, true));
                    }
                    let mag = primary.abs();
                    if sign_of(primary) != dir || mag > last_mag * REACCEL_RATIO + REACCEL_MIN {
                        return Some(start_finger(state, now, dx, dy, true));
                    }
                    *state = State::Momentum { last_at: at, dir, horizontal, last_mag: mag };
                    Some(Effect::ContinueMomentum)
                }
            }
        }
    }
}

/// Runtime-owned web wheel phase inference configuration and active gesture state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct WebWheelPhase {
    requested: bool,
    enabled: bool,
    state: State,
}

impl WebWheelPhase {
    #[inline]
    pub(crate) fn requested(&self) -> bool {
        self.requested
    }

    #[inline]
    pub(crate) fn set_requested(&mut self, yes: bool) {
        self.requested = yes;
    }

    #[inline]
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    #[inline]
    pub(crate) fn set_enabled(&mut self, yes: bool) -> bool {
        self.enabled = yes;
        if yes {
            false
        } else {
            self.reset()
        }
    }

    #[inline]
    pub(crate) fn deadline(&self) -> Option<f64> {
        if !self.enabled {
            return None;
        }
        match self.state {
            State::Idle => None,
            State::Finger { last_at, .. } | State::Momentum { last_at, .. } => {
                Some(last_at + IDLE_GAP)
            }
        }
    }

    #[inline]
    pub(crate) fn due(&self, now: f64) -> bool {
        self.deadline().is_some_and(|due| now + IDLE_SLACK >= due)
    }

    #[inline]
    pub(crate) fn reset(&mut self) -> bool {
        step(&mut self.state, Event::Reset).is_some()
    }

    #[inline]
    pub(crate) fn on_delta(&mut self, now: f64, dx: f32, dy: f32) -> Option<Effect> {
        step(&mut self.state, Event::Delta { now, dx, dy })
    }

    #[inline]
    pub(crate) fn expire(&mut self, now: f64) -> bool {
        self.enabled && step(&mut self.state, Event::Tick { now }).is_some()
    }
}

impl RuntimeCore {
    /// Whether opt-in web trackpad phase inference and elastic edge bounce are active.
    #[inline]
    #[doc(hidden)]
    pub fn web_trackpad_bounce(&self) -> bool {
        self.scroll.web_wheel_phase.enabled()
    }

    /// Enables or disables web trackpad phase inference and elastic edge bounce on this runtime.
    ///
    /// Turning it on enables host-momentum trackpad handling (so browser-supplied momentum deltas
    /// scroll 1:1 without double-coasting) and installs
    /// [`SharedScrollPhysics::web_trackpad`](crate::SharedScrollPhysics::web_trackpad) when no
    /// app-wide [`ScrollPhysics`](crate::ScrollPhysics) is already configured.
    #[doc(hidden)]
    pub fn set_web_trackpad_bounce(&mut self, on: bool) {
        if on {
            self.scroll.web_wheel_phase.set_enabled(true);
            self.scroll.physics.set_trackpad_disabled(false);
            self.scroll.set_trackpad_momentum(true);
            self.set_host_trackpad_momentum(true);
            if self.scroll_physics().is_none() {
                self.set_scroll_physics(Some(SharedScrollPhysics::web_trackpad()));
            }
        } else if self.scroll.web_wheel_phase.set_enabled(false) {
            self.wheel_cancelled();
            self.cancel_trackpad_pan_clamped();
        }
    }

    /// Activates `App::web_trackpad_bounce` when requested by
    /// the app, running on a full-page macOS web canvas, and not explicitly opted out via
    /// `App::trackpad_momentum(false)`.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-helpers")), allow(dead_code))]
    #[doc(hidden)]
    pub fn apply_web_trackpad_bounce(&mut self, full_page: bool, is_mac: bool) {
        if self.scroll.web_wheel_phase.requested()
            && full_page
            && is_mac
            && !self.scroll.physics.trackpad_disabled()
        {
            self.set_web_trackpad_bounce(true);
        }
    }

    /// Marks whether the app requested `App::web_trackpad_bounce` (for host setup and tests).
    #[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
    #[inline]
    #[doc(hidden)]
    pub fn set_web_trackpad_bounce_requested(&mut self, yes: bool) {
        self.scroll.web_wheel_phase.set_requested(yes);
    }

    /// Rewrites an unphased, point-precise browser `WheelEvent` with inferred gesture phases when
    /// `web_trackpad_bounce` is enabled. Explicitly phased or `momentum` events pass through
    /// untouched and reset any inferred gesture.
    pub(crate) fn infer_web_wheel_phase(
        &mut self,
        ev: WheelEvent,
        now: f64,
        source_known: bool,
    ) -> WheelEvent {
        if !self.scroll.web_wheel_phase.enabled() {
            return ev;
        }
        if ev.phase != GesturePhase::Moved || ev.momentum {
            self.scroll.web_wheel_phase.reset();
            return ev;
        }
        let moved = (ev.dx.is_finite() && ev.dx != 0.0) || (ev.dy.is_finite() && ev.dy != 0.0);
        if !moved {
            return ev;
        }
        let would_notch = self.scroll.wheel_would_be_notched(now, ev.notch, source_known);
        if !ev.precise || would_notch || ev.page {
            if self.scroll.web_wheel_phase.reset() {
                self.wheel_cancelled();
            }
            return ev;
        }
        let (dx, dy) = crate::runtime::scroll_x::shift_scroll_delta(ev);
        match self.scroll.web_wheel_phase.on_delta(now, dx, dy) {
            Some(Effect::BeginFinger { cancel_prev }) => {
                if cancel_prev {
                    self.wheel_cancelled();
                }
                ev.phase(GesturePhase::Began).momentum(false)
            }
            Some(Effect::ContinueFinger) => ev.phase(GesturePhase::Moved).momentum(false),
            Some(Effect::BeginMomentum) => {
                self.wheel_ended();
                ev.phase(GesturePhase::Began).momentum(true)
            }
            Some(Effect::ContinueMomentum) => ev.phase(GesturePhase::Moved).momentum(true),
            Some(Effect::EndIdle) | None => ev,
        }
    }

    /// Whether a vertical web wheel delta starting at a viewport's edge should be claimed so it
    /// can stretch and bounce. Sideways edge swipes are intentionally excluded so the browser
    /// keeps back/forward navigation.
    pub(crate) fn can_web_trackpad_bounce_y(
        &self,
        x: f32,
        y: f32,
        ev: WheelEvent,
        phased: bool,
        start: WheelStart,
    ) -> bool {
        let active = self.scroll.web_wheel_phase.enabled()
            || (phased && self.scroll.host_trackpad_momentum() && self.scroll.trackpad_momentum());
        active
            && ev.precise
            && !ev.notch
            && !self.reduced_motion
            && !self.settled
            && self
                .scroll_at_axis_from(x, y, false, start)
                .is_some_and(|id| self.allows_rubber_band(id, false))
    }

    /// Ends an active inferred web trackpad gesture once its idle gap expires, releasing any
    /// stretched edge with zero lift velocity so it springs smoothly back to bounds.
    pub(crate) fn fire_web_wheel_phase_timeout(&mut self) {
        if self.scroll.web_wheel_phase.expire(self.clock) {
            self.wheel_cancelled();
        }
    }
}
