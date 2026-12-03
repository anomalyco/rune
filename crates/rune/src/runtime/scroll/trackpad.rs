//! Phased trackpad panning, elastic edge rubber-band, and release momentum for hosts without
//! OS-supplied trackpad momentum (Linux and BSDs: Wayland `wl_pointer` finger/continuous scroll
//! on both regular windows and layer-shell overlays).
//!
//! While fingers are on the trackpad (`GesturePhase::Began` .. `GesturePhase::Ended`), unclaimed
//! precise scroll deltas drive Rune's touch-scroll rubber-band and momentum machinery
//! (`runtime/scroll/touch.rs`), tracking recent travel in a fixed rolling window so lifting in
//! motion coasts with exponential deceleration (`SCROLL_DECAY`), overshoots and rebounds cleanly
//! at list ends, and stops dead when the fingers rest before lifting or under reduced motion.

use super::*;
use crate::machine::{Attempt, Effects};

/// Native desktop hosts without OS-supplied trackpad momentum or edge bounce (Linux and BSDs).
/// macOS AppKit sends its own momentum phases; Windows precision touchpads and web browsers do
/// not send phased trackpad scroll pairs here.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const NATIVE_DEFAULT: bool =
    cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")));

/// Rolling window (seconds) over which release velocity is measured before finger lift.
const VELOCITY_WINDOW: f64 = 0.06;
/// Fingers held still this long (seconds) before lifting release with zero momentum, matching
/// `runtime/input/touch_machine.rs::FLING_HOLD`.
const FLING_HOLD: f64 = 0.10;
/// Minimum release speed (points per second) required to engage momentum coasting.
const MIN_COAST_VELOCITY: f32 = 40.0;
/// Maximum release speed (points per second), matching `TouchEffect::Fling`.
const MAX_COAST_VELOCITY: f32 = 8000.0;
/// Capacity of the fixed inline velocity sample buffer.
const SAMPLES: usize = 16;

/// Rubber-band resistance coefficient and asymptote dimension, matching `TouchEffect::Pan`.
const RUBBER_COEFF: f64 = 0.55;
const RUBBER_DIM: f64 = 300.0;

/// Inverse of `TouchEffect::Pan`'s rubber-band curve (`edge + over * c / (1 + |over| * c / d)`),
/// so catching an overscrolled viewport mid-bounce starts panning from its current visual offset
/// with zero jump.
pub(in crate::runtime) fn inv_rubber_band(offset: f64, max: f64) -> f64 {
    let edge = offset.clamp(0.0, max);
    let pulled = offset - edge;
    if pulled == 0.0 {
        return offset;
    }
    let abs_p = pulled.abs().min(RUBBER_DIM * 0.99);
    let over = abs_p / (RUBBER_COEFF * (1.0 - abs_p / RUBBER_DIM));
    edge + pulled.signum() * over
}

/// Fixed-capacity inline rolling history of `(time, cumulative_travel)` samples for a trackpad
/// pan. Resets its anchor when travel reverses direction so a quick back-and-forth flings in the
/// final direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct VelocityTrack {
    buf: [(f64, f32); SAMPLES],
    len: u8,
    dir: i8,
}

impl VelocityTrack {
    /// Starts a velocity history anchored at `(at, pos)`.
    fn new(at: f64, pos: f32) -> Self {
        let mut buf = [(0.0, 0.0); SAMPLES];
        buf[0] = (at, pos);
        Self { buf, len: 1, dir: 0 }
    }

    /// Records a movement of `delta` arriving at `at` reaching cumulative `pos`.
    fn record(&mut self, at: f64, delta: f32, pos: f32) {
        let sign = if delta > 0.0 { 1 } else if delta < 0.0 { -1 } else { 0 };
        if sign != 0 && self.dir != 0 && sign != self.dir && self.len > 0 {
            let anchor = self.buf[self.len as usize - 1];
            self.buf[0] = anchor;
            self.len = 1;
        }
        if sign != 0 {
            self.dir = sign;
        }
        let n = self.len as usize;
        if n > 0 && (at - self.buf[n - 1].0).abs() <= 1e-9 {
            self.buf[n - 1].1 = pos;
            return;
        }
        if n < SAMPLES {
            self.buf[n] = (at, pos);
            self.len += 1;
        } else {
            self.buf.copy_within(1.., 0);
            self.buf[SAMPLES - 1] = (at, pos);
        }
    }

    /// Release speed (points per second) when fingers lift at `now`, or `0.0` when fingers
    /// rested for at least `FLING_HOLD`, moved slower than `MIN_COAST_VELOCITY`, or had no
    /// measurable time span.
    pub(in crate::runtime) fn release_velocity(&self, now: f64) -> f32 {
        let n = self.len as usize;
        if n < 2 {
            return 0.0;
        }
        let newest = self.buf[n - 1];
        if now - newest.0 >= FLING_HOLD {
            return 0.0;
        }
        let cutoff = newest.0 - VELOCITY_WINDOW;
        let mut oldest_idx = n - 1;
        while oldest_idx > 0 && self.buf[oldest_idx - 1].0 >= cutoff {
            oldest_idx -= 1;
        }
        if oldest_idx == n - 1 {
            // Single slow interval between `VELOCITY_WINDOW` and `FLING_HOLD`.
            if newest.0 - self.buf[n - 2].0 < FLING_HOLD {
                oldest_idx = n - 2;
            } else {
                return 0.0;
            }
        }
        let oldest = self.buf[oldest_idx];
        let dt = newest.0 - oldest.0;
        if dt <= 1e-6 {
            return 0.0;
        }
        let v = (newest.1 - oldest.1) / dt as f32;
        if !v.is_finite() || v.abs() < MIN_COAST_VELOCITY {
            0.0
        } else {
            v.clamp(-MAX_COAST_VELOCITY, MAX_COAST_VELOCITY)
        }
    }
}

/// Phase of a synthesized-momentum trackpad pan gesture.
/// Kept `Copy` with `VelocityTrack` inline (one instance per runtime) to avoid allocating on pan start.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) enum State {
    /// No trackpad pan is active.
    #[default]
    Idle,
    /// `GesturePhase::Began` arrived at `at`, waiting for the first unclaimed non-zero delta
    /// to pick the scroll viewport and axis.
    Armed { at: f64 },
    /// Fingers are actively panning viewport `id` along `horizontal` with cumulative `travel`
    /// and rolling velocity history `vel`.
    Panning {
        id: NodeId,
        horizontal: bool,
        travel: f32,
        vel: VelocityTrack,
    },
}

impl State {
    /// The viewport and axis currently being panned, while fingers are down.
    pub(in crate::runtime) fn panning(&self) -> Option<(NodeId, bool)> {
        match *self {
            State::Panning { id, horizontal, .. } => Some((id, horizontal)),
            State::Idle | State::Armed { .. } => None,
        }
    }
}

/// Events fed into the trackpad pan state machine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum Event {
    /// Fingers touched down to start a phased trackpad gesture (`GesturePhase::Began`).
    Began { now: f64 },
    /// An unclaimed precise scroll delta `delta` arrived for viewport `id` on `horizontal`.
    Delta { id: NodeId, horizontal: bool, delta: f32, now: f64 },
    /// Fingers lifted (`GesturePhase::Ended` / `Cancelled`).
    Ended { now: f64 },
    /// Pointer left, window lost focus, or gesture was cancelled externally.
    Lost,
}

/// Side effects requested by [`step`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum Effect {
    /// Halt any in-flight coasting momentum (holding an overscrolled viewport where caught).
    Catch,
    /// Release a caught viewport when the gesture ended without panning so any overscroll settles.
    ReleaseCatch,
    /// Begin panning viewport `id` on `horizontal` from its current unstretched offset.
    StartPan { id: NodeId, horizontal: bool },
    /// Apply cumulative `travel` points to viewport `id` on `horizontal` (with rubber-band).
    Pan { id: NodeId, horizontal: bool, travel: f32 },
    /// End panning on viewport `id` and coast/rebound with release `velocity` (points/sec).
    End { id: NodeId, horizontal: bool, velocity: f32 },
}

/// Pure transition function for trackpad pan, rubber-band, and momentum release.
pub(in crate::runtime) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::Idle, Event::Began { now }) => {
            *state = State::Armed { at: now };
            Effects::one(Effect::Catch)
        }
        (State::Armed { at }, Event::Began { now }) => {
            if (now - at).abs() > 1e-9 {
                *state = State::Armed { at: now };
            }
            Effects::none()
        }
        (State::Panning { id, horizontal, .. }, Event::Began { now }) => {
            *state = State::Armed { at: now };
            Effects::two(Effect::End { id, horizontal, velocity: 0.0 }, Effect::Catch)
        }
        (State::Idle, Event::Delta { id, horizontal, delta, now }) => {
            let mut vel = VelocityTrack::new(now, delta);
            vel.dir = if delta > 0.0 { 1 } else if delta < 0.0 { -1 } else { 0 };
            *state = State::Panning { id, horizontal, travel: delta, vel };
            Effects::two(
                Effect::StartPan { id, horizontal },
                Effect::Pan { id, horizontal, travel: delta },
            )
        }
        (State::Armed { at }, Event::Delta { id, horizontal, delta, now }) => {
            let vel = if (now - at).abs() > 1e-9 {
                let mut v = VelocityTrack::new(at, 0.0);
                v.record(now, delta, delta);
                v
            } else {
                let mut v = VelocityTrack::new(now, delta);
                v.dir = if delta > 0.0 { 1 } else if delta < 0.0 { -1 } else { 0 };
                v
            };
            *state = State::Panning { id, horizontal, travel: delta, vel };
            Effects::two(
                Effect::StartPan { id, horizontal },
                Effect::Pan { id, horizontal, travel: delta },
            )
        }
        (State::Panning { id: cur, horizontal: cur_h, mut travel, mut vel }, Event::Delta { id, horizontal, delta, now }) => {
            if cur == id && cur_h == horizontal {
                travel += delta;
                vel.record(now, delta, travel);
                *state = State::Panning { id: cur, horizontal: cur_h, travel, vel };
                Effects::one(Effect::Pan { id: cur, horizontal: cur_h, travel })
            } else {
                let mut next_vel = VelocityTrack::new(now, delta);
                next_vel.dir = if delta > 0.0 { 1 } else if delta < 0.0 { -1 } else { 0 };
                *state = State::Panning { id, horizontal, travel: delta, vel: next_vel };
                let mut effects = Effects::none();
                effects.push(Effect::End { id: cur, horizontal: cur_h, velocity: 0.0 });
                effects.push(Effect::StartPan { id, horizontal });
                effects.push(Effect::Pan { id, horizontal, travel: delta });
                effects
            }
        }
        (State::Idle, Event::Ended { .. } | Event::Lost) => Effects::none(),
        (State::Armed { .. }, Event::Ended { .. } | Event::Lost) => {
            *state = State::Idle;
            Effects::one(Effect::ReleaseCatch)
        }
        (State::Panning { id, horizontal, vel, .. }, Event::Ended { now }) => {
            let velocity = vel.release_velocity(now);
            *state = State::Idle;
            Effects::one(Effect::End { id, horizontal, velocity })
        }
        (State::Panning { id, horizontal, .. }, Event::Lost) => {
            *state = State::Idle;
            Effects::one(Effect::End { id, horizontal, velocity: 0.0 })
        }
    }
}

impl RuntimeCore {
    /// Fingers touched down for a phased trackpad gesture on a host without OS momentum.
    pub(in crate::runtime) fn trackpad_began(&mut self, now: f64) {
        let effects = step(self.scroll.trackpad_mut(), Event::Began { now });
        self.apply_trackpad_effects(effects);
    }

    /// Fingers lifted from a phased trackpad gesture on a host without OS momentum.
    pub(in crate::runtime) fn trackpad_ended(&mut self, now: f64) {
        let effects = step(self.scroll.trackpad_mut(), Event::Ended { now });
        self.apply_trackpad_effects(effects);
    }

    /// Pointer left, focus was lost, or a phased trackpad gesture was cancelled mid-flight.
    pub(in crate::runtime) fn trackpad_lost(&mut self) {
        let effects = step(self.scroll.trackpad_mut(), Event::Lost);
        self.apply_trackpad_effects(effects);
    }

    /// Whether a synthesized trackpad pan, held catch, or coast/rebound is currently active.
    #[inline]
    pub(in crate::runtime) fn has_active_trackpad_scroll(&self) -> bool {
        !matches!(self.scroll.trackpad_state(), State::Idle) || self.pointer.touch_scroll().is_some()
    }

    /// Cancels an active trackpad pan, held catch, or in-flight coast/rebound cleanly (clamping
    /// any overscroll back into bounds) when reduced motion or trackpad momentum opt-out turns on.
    pub(in crate::runtime) fn cancel_trackpad_pan_clamped(&mut self) {
        if let Some((id, horizontal)) = self.scroll.trackpad_state().panning() {
            *self.scroll.trackpad_mut() = State::Idle;
            self.interrupt_scroll_coast(Some((id, horizontal)));
        } else if matches!(self.scroll.trackpad_state(), State::Armed { .. }) {
            *self.scroll.trackpad_mut() = State::Idle;
            if let Some(t) = self.pointer.touch_scroll() {
                self.interrupt_scroll_coast(Some((t.id(), t.horizontal())));
            }
        } else if let Some(scroll_touch::TouchScroll::Coasting { id, horizontal }) = self.pointer.touch_scroll() {
            self.interrupt_scroll_coast(Some((id, horizontal)));
        }
    }

    /// Interrupts in-flight touch/trackpad coasting on a new mouse press (`target == None`) or
    /// when a mouse wheel / programmatic scroll takes over a specific viewport (`Some((id, h))`).
    /// A pointer press over an overscrolled viewport zeroes momentum so the edge spring finishes
    /// returning to bounds without leaving the viewport stranded past its end.
    pub(in crate::runtime) fn interrupt_scroll_coast(&mut self, target: Option<(NodeId, bool)>) {
        let Some(current) = self.pointer.touch_scroll() else { return };
        match target {
            None => {
                if !matches!(current, scroll_touch::TouchScroll::Coasting { .. }) {
                    return;
                }
                let (id, horizontal) = (current.id(), current.horizontal());
                let in_bounds = if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    if horizontal {
                        st.x.motion = XMotion::Rest;
                        st.x.offset >= 0.0 && st.x.offset <= st.x.max
                    } else {
                        st.halt();
                        st.offset >= 0.0 && st.offset <= st.max
                    }
                } else {
                    true
                };
                if in_bounds {
                    *self.pointer.touch_scroll_mut() = None;
                }
            }
            Some((id, horizontal)) => {
                if current.id() == id && current.horizontal() == horizontal {
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        if horizontal {
                            st.x.offset = st.x.offset.clamp(0.0, st.x.max);
                            st.x.motion = XMotion::Rest;
                        } else {
                            st.offset = st.offset.clamp(0.0, st.max);
                            st.halt();
                        }
                    }
                    *self.pointer.touch_scroll_mut() = None;
                }
                if self.scroll.trackpad_state().panning() == Some((id, horizontal)) {
                    *self.scroll.trackpad_mut() = State::Idle;
                }
            }
        }
    }

    /// Routes an unclaimed phased precise trackpad delta on a host without OS momentum through
    /// the trackpad pan state machine, supporting elastic rubber-band past scroll ends and
    /// velocity-driven coasting on lift.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn trackpad_pan_delta(
        &mut self,
        gesture: Attempt,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        mods: crate::Mods,
        horizontal: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) {
        let delta = if horizontal { dx } else { dy };
        if delta == 0.0 {
            return;
        }
        self.scroll_input_begins();
        let now = self.now_clock();
        let live_id = |rt: &Self, id: NodeId, h: bool| {
            rt.tree.node_index.get(&id).is_some_and(|&i| rt.is_scroll_viewport(i, h))
        };
        let latched_pan = self.scroll.trackpad_state().panning()
            .filter(|&(id, h)| h == horizontal && live_id(self, id, h))
            .map(|(id, _)| id);

        let (id, held) = if let Some(id) = latched_pan {
            (id, true)
        } else if horizontal {
            let latched = match self.scroll.wheel_owner_of(gesture) {
                Some(scroll_x::WheelOwner::Horizontal(id)) if live_id(self, *id, true) => Some(*id),
                _ => None,
            };
            let Some(id) = latched.or_else(|| self.scroll_at_axis_from(x, y, true, start)) else {
                return;
            };
            (id, latched.is_some())
        } else {
            let held = self.scroll.wheel_vertical_run(now, x, y, dy, mods, true)
                .filter(|&id| live_id(self, id, false));
            let picked = held.map(|id| (id, true))
                .or_else(|| self.wheel_target(x, y, dy, start).map(|id| (id, false)))
                // When already at an end and no outer ancestor has room, pick the innermost
                // scrollable viewport so pulling past the top or bottom rubber-bands cleanly.
                .or_else(|| self.scroll_at_axis_from(x, y, false, start).map(|id| (id, false)));
            let Some((id, held)) = picked else {
                self.scroll.end_wheel_vertical();
                return;
            };
            (id, held)
        };

        let effects = step(
            self.scroll.trackpad_mut(),
            Event::Delta { id, horizontal, delta, now },
        );
        self.apply_trackpad_effects(effects);
        if horizontal {
            log_event!(self, "trackpad-x {dx:.1}");
        } else {
            log_event!(self, "trackpad {dy:.1}");
            self.scroll.ran_wheel_vertical(id, now, x, y, dy, mods, true, true, held);
        }
    }

    fn apply_trackpad_effects(&mut self, effects: Effects<Effect>) {
        for effect in effects {
            match effect {
                Effect::Catch => self.trackpad_catch(),
                Effect::ReleaseCatch => self.trackpad_release_catch(),
                Effect::StartPan { id, horizontal } => self.trackpad_start_pan(id, horizontal),
                Effect::Pan { id, horizontal: _, travel } => self.touch_scroll_move(id, travel),
                Effect::End { id, horizontal, velocity } => self.trackpad_end_pan(id, horizontal, velocity),
            }
        }
    }

    fn trackpad_catch(&mut self) {
        if let Some(scroll_touch::TouchScroll::Coasting { id, horizontal }) = self.pointer.touch_scroll() {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                let origin = if horizontal {
                    st.x.motion = XMotion::Rest;
                    inv_rubber_band(st.x.offset, st.x.max)
                } else {
                    st.fold_slack();
                    st.halt();
                    inv_rubber_band(st.offset, st.max)
                };
                *self.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Held { id, origin, horizontal });
            } else {
                *self.pointer.touch_scroll_mut() = None;
            }
        }
    }

    fn trackpad_release_catch(&mut self) {
        if let Some(scroll_touch::TouchScroll::Held { id, horizontal, .. }) = self.pointer.touch_scroll() {
            let overscrolled = self.scroll.scrolls.get(&id).is_some_and(|st| {
                if horizontal {
                    st.x.offset < 0.0 || st.x.offset > st.x.max
                } else {
                    st.offset < 0.0 || st.offset > st.max
                }
            });
            if overscrolled && self.scroll.trackpad_momentum() && !self.reduced_motion && !self.settled {
                *self.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting { id, horizontal });
            } else {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    if horizontal {
                        st.x.offset = st.x.offset.clamp(0.0, st.x.max);
                        st.x.motion = XMotion::Rest;
                    } else {
                        st.offset = st.offset.clamp(0.0, st.max);
                        st.halt();
                    }
                }
                *self.pointer.touch_scroll_mut() = None;
            }
        }
    }

    fn trackpad_start_pan(&mut self, id: NodeId, horizontal: bool) {
        if let Some(prev) = self.pointer.touch_scroll()
            && (prev.id() != id || prev.horizontal() != horizontal)
            && let Some(st) = self.scroll.scrolls.get_mut(&prev.id())
        {
            if prev.horizontal() {
                st.x.offset = st.x.offset.clamp(0.0, st.x.max);
                st.x.motion = XMotion::Rest;
            } else {
                st.offset = st.offset.clamp(0.0, st.max);
                st.halt();
            }
        }
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            *self.pointer.touch_scroll_mut() = None;
            return;
        };
        let origin = if horizontal {
            st.x.motion = XMotion::Rest;
            inv_rubber_band(st.x.offset, st.x.max)
        } else {
            st.fold_slack();
            st.mode = st.mode.to_rest();
            inv_rubber_band(st.offset, st.max)
        };
        *self.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Dragging { id, origin, horizontal });
    }

    fn trackpad_end_pan(&mut self, id: NodeId, horizontal: bool, velocity: f32) {
        if self.reduced_motion || self.settled {
            self.interrupt_scroll_coast(Some((id, horizontal)));
            return;
        }
        let overscrolled = self.scroll.scrolls.get(&id).is_some_and(|st| {
            if horizontal {
                st.x.offset < 0.0 || st.x.offset > st.x.max
            } else {
                st.offset < 0.0 || st.offset > st.max
            }
        });
        if velocity == 0.0 && !overscrolled {
            if !horizontal {
                let stick = self.tree.node_index.get(&id)
                    .and_then(|&i| self.tree.nodes[i].scroll)
                    .is_some_and(|s| s.stick_bottom);
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.land(stick);
                }
            } else if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.x.motion = XMotion::Rest;
            }
            if self.pointer.touch_scroll().is_some_and(|t| t.id() == id && t.horizontal() == horizontal) {
                *self.pointer.touch_scroll_mut() = None;
            }
            return;
        }
        self.touch_scroll_end(Some(id), velocity);
    }
}

#[cfg(test)]
#[path = "trackpad_tests.rs"]
mod tests;
