//! Phased trackpad panning, elastic edge rubber-band, and release momentum for hosts without
//! OS-supplied trackpad momentum (Linux and BSDs: Wayland `wl_pointer` finger/continuous scroll
//! on both regular windows and layer-shell overlays).
//!
//! While fingers are on the trackpad (`GesturePhase::Began` .. `GesturePhase::Ended`), unclaimed
//! precise scroll deltas drive Rune's touch-scroll rubber-band and momentum machinery
//! (`runtime/scroll/touch.rs`), tracking recent travel in a fixed rolling window so lifting in
//! motion coasts with exponential deceleration (`SCROLL_DECAY`), overshoots and rebounds cleanly
//! at list ends, and stops dead when the fingers rest before lifting or under reduced motion.

#[doc(hidden)] pub mod host;
mod touch_fling;
pub(crate) mod web_phase;

use super::*;
use crate::machine::{Attempt, Effects};

/// Native hosts without OS-supplied trackpad momentum or edge bounce (Linux, BSDs, and iOS).
/// macOS AppKit sends its own momentum phases; Windows precision touchpads and web browsers do
/// not send phased trackpad scroll pairs here.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const NATIVE_DEFAULT: bool =
    cfg!(all(unix, not(target_os = "macos"), not(target_os = "android")));

/// Rolling window (seconds) over which release velocity is measured before finger lift.
const VELOCITY_WINDOW: f64 = 0.06;
/// Fingers held still this long (seconds) before lifting release with zero momentum.
#[doc(hidden)] pub const FLING_HOLD: f64 = 0.10;
/// Minimum release speed (points per second) required to engage momentum coasting.
const MIN_COAST_VELOCITY: f32 = 40.0;
/// Maximum release speed (points per second), matching `TouchEffect::Fling`.
#[doc(hidden)] pub const MAX_COAST_VELOCITY: f32 = 8000.0;
/// Minimum opposite-sign travel (points) from the running extremum required to trim prior
/// history as a genuine reversal rather than finger-lift micro-jitter.
#[doc(hidden)] pub const REVERSAL_HYSTERESIS: f32 = 6.0;
/// Minimum elapsed time (seconds) from the turning point before opposite-sign travel trims prior
/// history as a genuine reversal, so a brief finger-lift pullback (e.g. a few-millisecond centroid
/// shift on release) stays inside the rolling OLS window instead of flipping release velocity.
#[doc(hidden)] pub const REVERSAL_MIN_SPAN: f64 = 0.012;
/// Timestamps within this tolerance (seconds) coalesce into the latest sample slot.
#[doc(hidden)] pub const TIME_EPS: f64 = 1e-9;
/// Minimum sample time span (seconds) required to compute a finite release velocity.
const MIN_TIME_SPAN: f64 = 1e-6;
/// Minimum centered time variance (seconds^2) required to divide in OLS regression.
const MIN_TIME_VAR: f64 = 1e-13;
/// Capacity of the fixed inline velocity ring buffer (power of two for mask indexing).
#[doc(hidden)] pub const SAMPLES: usize = 16;

const _: () = assert!(SAMPLES.is_power_of_two() && SAMPLES <= u8::MAX as usize);

#[inline]
fn delta_sign(delta: f32) -> i8 {
    if delta > 0.0 { 1 } else if delta < 0.0 { -1 } else { 0 }
}
#[inline] fn clamp_0_max(v: f64, max: f64) -> f64 { let hi = if max.is_finite() && max > 0.0 { max } else { 0.0 }; if v.is_finite() { v.clamp(0.0, hi) } else { 0.0 } }
#[inline] #[doc(hidden)] pub fn add_travel(travel: f32, delta: f32) -> f32 { let next = travel + delta; if next.is_finite() { next } else if delta >= 0.0 { f32::MAX } else { f32::MIN } }

#[cfg(any(test, feature = "test-helpers"))]
use super::scroll_touch::{RUBBER_COEFF, RUBBER_DIM};
#[doc(hidden)] pub use super::scroll_touch::inv_rubber_band;

/// Fixed-capacity `Copy` ring buffer of `(time, cumulative_travel)` samples for touch,
/// trackpad, and drag velocity tracking. Estimates release velocity with shifted-time ordinary
/// least squares (OLS) linear regression and trims history to the turning point only once
/// opposite-direction travel reaches `REVERSAL_HYSTERESIS` over at least `REVERSAL_MIN_SPAN`, so
/// brief finger-lift pullbacks cannot cancel, reverse, or amplify momentum.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct VelocityTrack {
    #[doc(hidden)] pub t: [f64; SAMPLES],
    #[doc(hidden)] pub x: [f32; SAMPLES],
    /// Extremum position reached along `dir`.
    #[doc(hidden)] pub peak: f32,
    /// Next slot index to write (`0..SAMPLES`).
    head: u8,
    /// Number of valid samples retained (`0..=SAMPLES`).
    #[doc(hidden)] pub len: u8,
    /// Number of samples from the turning point `peak` through the newest sample (`0..=len`).
    peak_age: u8,
    /// Dominant travel sign (`-1`, `0`, or `+1`).
    #[doc(hidden)] pub dir: i8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VelocityTrack>() == 200);

impl VelocityTrack {
    const EMPTY: Self = Self {
        t: [0.0; SAMPLES],
        x: [0.0; SAMPLES],
        peak: 0.0,
        head: 0,
        len: 0,
        peak_age: 0,
        dir: 0,
    };

    /// Starts a velocity history anchored at `(at, pos)`. Non-finite inputs produce an empty
    /// tracker that anchors on the first subsequent finite sample.
    #[doc(hidden)] pub fn new(at: f64, pos: f32) -> Self {
        Self::anchored(at, pos, 0)
    }

    /// Starts a velocity history anchored at `(at, delta)` with initial direction from `delta`.
    #[doc(hidden)] pub fn seeded(at: f64, delta: f32) -> Self {
        Self::anchored(at, delta, delta_sign(delta))
    }

    #[inline]
    fn anchored(at: f64, pos: f32, dir: i8) -> Self {
        if !at.is_finite() || !pos.is_finite() {
            return Self::EMPTY;
        }
        let mut out = Self::EMPTY;
        out.t[0] = at;
        out.x[0] = pos;
        out.peak = pos;
        out.head = 1;
        out.len = 1;
        out.peak_age = u8::from(dir != 0);
        out.dir = dir;
        out
    }

    /// Ring-buffer slot index of the `offset`-th sample backwards from newest (`0` = newest).
    #[inline]
    fn back_idx(&self, offset: usize) -> usize {
        (self.head as usize).wrapping_sub(1 + offset) & (SAMPLES - 1)
    }

    #[inline]
    fn push_slot(&mut self, at: f64, pos: f32) {
        let slot = self.head as usize;
        self.t[slot] = at;
        self.x[slot] = pos;
        self.head = ((slot + 1) & (SAMPLES - 1)) as u8;
        if (self.len as usize) < SAMPLES {
            self.len += 1;
        }
    }

    /// Records a movement of `delta` arriving at `at` reaching cumulative `pos`.
    /// Non-finite and out-of-order samples are ignored without corrupting retained history.
    #[doc(hidden)] pub fn record(&mut self, at: f64, delta: f32, pos: f32) {
        if !at.is_finite() || !delta.is_finite() || !pos.is_finite() {
            return;
        }
        if self.len == 0 {
            *self = Self::anchored(at, pos, delta_sign(delta));
            return;
        }
        let last_idx = self.back_idx(0);
        let last_t = self.t[last_idx];
        if at < last_t - TIME_EPS {
            return;
        }
        if at - last_t >= FLING_HOLD {
            *self = Self::anchored(at, pos, delta_sign(delta));
            return;
        }
        let same_ts = at - last_t <= TIME_EPS;
        let mut pullback = false;
        if self.dir == 0 {
            let sign = delta_sign(delta);
            if sign != 0 {
                self.dir = sign;
                self.peak = pos;
                self.peak_age = 1;
            }
        } else {
            // Widen to f64 so extreme finite f32 positions never overflow subtraction.
            let shift = (f64::from(pos) - f64::from(self.peak)) * f64::from(self.dir);
            if shift >= 0.0 {
                self.peak = pos;
                self.peak_age = 1;
            } else {
                let keep = self.peak_age.clamp(1, self.len);
                let peak_t = self.t[self.back_idx(keep as usize - 1)];
                if -shift >= f64::from(REVERSAL_HYSTERESIS)
                    && at - peak_t + TIME_EPS >= REVERSAL_MIN_SPAN
                    && delta_sign(delta) == -self.dir
                {
                    // O(1) ring trim: retain only samples from the turning point onwards.
                    self.len = keep;
                    self.dir = -self.dir;
                    self.peak = pos;
                    self.peak_age = 1;
                } else {
                    pullback = true;
                }
            }
        }
        if same_ts {
            self.x[last_idx] = pos;
        } else {
            self.push_slot(at, pos);
            if pullback {
                self.peak_age = self.peak_age.saturating_add(1).min(self.len);
            }
        }
    }

    /// Release speed (points per second) when fingers lift at `now`, or `0.0` when fingers
    /// rested for at least `FLING_HOLD`, moved slower than `MIN_COAST_VELOCITY`, or had no
    /// measurable time span.
    #[doc(hidden)] pub fn release_velocity(&self, now: f64) -> f32 {
        if !now.is_finite() || self.len < 2 {
            return 0.0;
        }
        let newest_idx = self.back_idx(0);
        let t_last = self.t[newest_idx];
        if now - t_last >= FLING_HOLD {
            return 0.0;
        }
        let len = self.len as usize;
        let mut count = 1usize;
        while count < len && t_last - self.t[self.back_idx(count)] <= VELOCITY_WINDOW {
            count += 1;
        }
        if count < 2 {
            // Single slow interval between `VELOCITY_WINDOW` and `FLING_HOLD`.
            if t_last - self.t[self.back_idx(1)] < FLING_HOLD {
                count = 2;
            } else {
                return 0.0;
            }
        }
        let span = t_last - self.t[self.back_idx(count - 1)];
        if !span.is_finite() || span <= MIN_TIME_SPAN {
            return 0.0;
        }

        // Shift both axes to the latest sample so large clock epochs (e.g. t = 1e6 s) and long
        // cumulative travel retain full f64 precision in variance and covariance.
        let x_last = f64::from(self.x[newest_idx]);
        let mut sum_dt = 0.0_f64;
        let mut sum_dx = 0.0_f64;
        for k in 0..count {
            let i = self.back_idx(k);
            sum_dt += self.t[i] - t_last;
            sum_dx += f64::from(self.x[i]) - x_last;
        }
        let inv_n = 1.0 / count as f64;
        let mean_dt = sum_dt * inv_n;
        let mean_dx = sum_dx * inv_n;

        let mut var_t = 0.0_f64;
        let mut cov_tx = 0.0_f64;
        for k in 0..count {
            let i = self.back_idx(k);
            let dt = (self.t[i] - t_last) - mean_dt;
            let dx = (f64::from(self.x[i]) - x_last) - mean_dx;
            var_t += dt * dt;
            cov_tx += dt * dx;
        }
        if !var_t.is_finite() || var_t <= MIN_TIME_VAR {
            return 0.0;
        }
        let slope = cov_tx / var_t;
        if !slope.is_finite() || slope.abs() < f64::from(MIN_COAST_VELOCITY) {
            0.0
        } else {
            slope.clamp(f64::from(-MAX_COAST_VELOCITY), f64::from(MAX_COAST_VELOCITY)) as f32
        }
    }
}

/// Phase of a synthesized-momentum trackpad pan gesture.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum PanState {
    #[default]
    Idle,
    Armed { at: f64 },
    Panning { id: NodeId, horizontal: bool, travel: f32, vel: VelocityTrack },
}

/// Combined trackpad state: synthesized pan machine (Linux/BSD) plus host-momentum flag and
/// macOS AppKit elastic overscroll state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct State {
    pan: PanState,
    host_momentum: bool,
    host: host::HostOverscroll,
}

impl State {
    #[allow(non_upper_case_globals)]
    #[doc(hidden)] pub const Idle: Self = Self { pan: PanState::Idle, host_momentum: false, host: host::HostOverscroll::IDLE };

    #[inline]
    #[doc(hidden)] pub fn panning(&self) -> Option<(NodeId, bool)> {
        match self.pan { PanState::Panning { id, horizontal, .. } => Some((id, horizontal)), _ => None }
    }
    #[inline] #[doc(hidden)] pub fn is_pan_idle(&self) -> bool { matches!(self.pan, PanState::Idle) }
    #[inline] #[doc(hidden)] pub fn is_active(&self) -> bool { !matches!(self.pan, PanState::Idle) || self.host.is_active() }
    #[inline] #[doc(hidden)] pub fn host_momentum(&self) -> bool { self.host_momentum }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline] #[doc(hidden)] pub fn set_host_momentum(&mut self, yes: bool) { self.host_momentum = yes; }
    #[inline] fn host(&self) -> &host::HostOverscroll { &self.host }
    #[inline] fn host_mut(&mut self) -> &mut host::HostOverscroll { &mut self.host }
    #[inline] pub(super) fn host_state(&self) -> host::HostOverscroll { self.host }
    #[inline] pub(super) fn pan_velocity(&self, id: NodeId, h: bool, now: f64) -> Option<f32> { match self.pan { PanState::Panning { id: pid, horizontal, vel, .. } if pid == id && horizontal == h => Some(vel.release_velocity(now)), _ => None } }
    #[inline] pub(super) fn host_active_id(&self) -> Option<NodeId> { self.host.active_id() }
    #[inline] pub(super) fn clear_host(&mut self) { self.host = host::HostOverscroll::IDLE; }
    #[inline]
    #[doc(hidden)] pub fn holds_viewport(&self, id: NodeId, horizontal: bool, touch: Option<scroll_touch::TouchScroll>) -> bool {
        let synth = match self.pan {
            PanState::Panning { id: tp_id, horizontal: tp_h, .. } => tp_id == id && tp_h == horizontal,
            PanState::Armed { .. } => matches!(touch, Some(scroll_touch::TouchScroll::Held { id: tid, horizontal: th, .. }) if tid == id && th == horizontal),
            PanState::Idle => false,
        };
        synth || self.host.holds_viewport(id, horizontal, touch)
    }
}

impl requests::ScrollTables {
    #[inline]
    #[doc(hidden)] pub fn host_trackpad_momentum(&self) -> bool { self.trackpad_state().host_momentum() }
}

/// Events fed into the trackpad pan state machine.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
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
#[doc(hidden)] pub enum Effect {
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
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    if let Event::Delta { delta, now, .. } = event && (!delta.is_finite() || !now.is_finite()) {
        return Effects::none();
    }
    match (state.pan, event) {
        (PanState::Idle, Event::Began { now }) => {
            state.pan = PanState::Armed { at: now };
            Effects::one(Effect::Catch)
        }
        (PanState::Armed { at }, Event::Began { now }) => {
            if (now - at).abs() > 1e-9 {
                state.pan = PanState::Armed { at: now };
            }
            Effects::none()
        }
        (PanState::Panning { id, horizontal, .. }, Event::Began { now }) => {
            state.pan = PanState::Armed { at: now };
            Effects::two(Effect::End { id, horizontal, velocity: 0.0 }, Effect::Catch)
        }
        (PanState::Idle, Event::Delta { id, horizontal, delta, now }) => {
            let vel = VelocityTrack::seeded(now, delta);
            state.pan = PanState::Panning { id, horizontal, travel: delta, vel };
            Effects::two(Effect::StartPan { id, horizontal }, Effect::Pan { id, horizontal, travel: delta })
        }
        (PanState::Armed { at }, Event::Delta { id, horizontal, delta, now }) => {
            let vel = if now - at > TIME_EPS {
                let mut v = VelocityTrack::new(at, 0.0);
                v.record(now, delta, delta);
                v
            } else {
                VelocityTrack::seeded(now, delta)
            };
            state.pan = PanState::Panning { id, horizontal, travel: delta, vel };
            Effects::two(Effect::StartPan { id, horizontal }, Effect::Pan { id, horizontal, travel: delta })
        }
        (PanState::Panning { id: cur, horizontal: cur_h, mut travel, mut vel }, Event::Delta { id, horizontal, delta, now }) => {
            if cur == id && cur_h == horizontal {
                travel = add_travel(travel, delta);
                vel.record(now, delta, travel);
                state.pan = PanState::Panning { id: cur, horizontal: cur_h, travel, vel };
                Effects::one(Effect::Pan { id: cur, horizontal: cur_h, travel })
            } else {
                let next_vel = VelocityTrack::seeded(now, delta);
                state.pan = PanState::Panning { id, horizontal, travel: delta, vel: next_vel };
                let mut effects = Effects::none();
                effects.push(Effect::End { id: cur, horizontal: cur_h, velocity: 0.0 });
                effects.push(Effect::StartPan { id, horizontal });
                effects.push(Effect::Pan { id, horizontal, travel: delta });
                effects
            }
        }
        (PanState::Idle, Event::Ended { .. } | Event::Lost) => Effects::none(),
        (PanState::Armed { .. }, Event::Ended { .. } | Event::Lost) => {
            state.pan = PanState::Idle;
            Effects::one(Effect::ReleaseCatch)
        }
        (PanState::Panning { id, horizontal, vel, .. }, Event::Ended { now }) => {
            let velocity = vel.release_velocity(now);
            state.pan = PanState::Idle;
            Effects::one(Effect::End { id, horizontal, velocity })
        }
        (PanState::Panning { id, horizontal, .. }, Event::Lost) => {
            state.pan = PanState::Idle;
            Effects::one(Effect::End { id, horizontal, velocity: 0.0 })
        }
    }
}

impl RuntimeCore {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_host_trackpad_momentum(&mut self, yes: bool) {
        self.scroll.trackpad_mut().set_host_momentum(yes);
    }
    #[inline]
    #[doc(hidden)] pub fn host_trackpad_momentum(&self) -> bool { self.scroll.host_trackpad_momentum() }
    #[inline]
    #[doc(hidden)] pub fn uses_host_trackpad(&self) -> bool {
        self.scroll.trackpad_momentum() && self.host_trackpad_momentum()
    }

    pub(super) fn trackpad_began_synth(&mut self, now: f64) {
        self.scroll.trackpad_mut().clear_host();
        let effects = step(self.scroll.trackpad_mut(), Event::Began { now });
        self.apply_trackpad_effects(effects);
    }
    pub(super) fn trackpad_ended_synth(&mut self, now: f64) {
        let effects = step(self.scroll.trackpad_mut(), Event::Ended { now });
        self.apply_trackpad_effects(effects);
    }
    pub(super) fn trackpad_lost_synth(&mut self) {
        let effects = step(self.scroll.trackpad_mut(), Event::Lost);
        self.apply_trackpad_effects(effects);
    }

    #[doc(hidden)] pub fn trackpad_began(&mut self, now: f64) {
        if self.host_trackpad_momentum() {
            self.host_trackpad_began(self.input_clock(), self.scroll.wheel_momentum());
        } else {
            self.trackpad_began_synth(now);
        }
    }

    #[doc(hidden)] pub fn trackpad_ended(&mut self, now: f64) {
        if !self.scroll.trackpad_state().is_pan_idle() {
            self.trackpad_ended_synth(now);
        } else if self.scroll.host_trackpad_momentum() {
            self.host_trackpad_ended(self.input_clock(), false, self.scroll.wheel_momentum());
        }
    }

    #[doc(hidden)] pub fn trackpad_lost(&mut self) {
        if !self.scroll.trackpad_state().is_pan_idle() { self.trackpad_lost_synth(); }
        if self.scroll.host_trackpad_momentum() { self.host_trackpad_lost(); }
    }

    #[inline]
    #[doc(hidden)] pub fn has_active_trackpad_scroll(&self) -> bool {
        self.scroll.trackpad_state().is_active() || self.pointer.touch_scroll().is_some()
    }

    /// Cancels an active trackpad pan, held catch, or coast/rebound (clamping overscroll).
    #[doc(hidden)] pub fn cancel_trackpad_pan_clamped(&mut self) {
        if self.scroll.host_trackpad_momentum() {
            self.cancel_host_trackpad_clamped();
        }
        if let Some((id, horizontal)) = self.scroll.trackpad_state().panning() {
            self.scroll.trackpad_mut().pan = PanState::Idle;
            self.interrupt_scroll_coast(Some((id, horizontal)));
        } else if matches!(self.scroll.trackpad_state().pan, PanState::Armed { .. }) {
            self.scroll.trackpad_mut().pan = PanState::Idle;
            if let Some(t) = self.pointer.touch_scroll() {
                self.interrupt_scroll_coast(Some((t.id(), t.horizontal())));
            }
        } else if let Some(scroll_touch::TouchScroll::Coasting { id, horizontal, .. }) = self.pointer.touch_scroll() {
            self.interrupt_scroll_coast(Some((id, horizontal)));
        }
    }

    /// Interrupts in-flight touch/trackpad coasting on a new mouse press (`target == None`) or
    /// when a mouse wheel / programmatic scroll takes over a specific viewport (`Some((id, h))`).
    /// A pointer press over an overscrolled viewport zeroes momentum so the edge spring finishes
    /// returning to bounds without leaving the viewport stranded past its end.
    #[doc(hidden)] pub fn interrupt_scroll_coast(&mut self, target: Option<(NodeId, bool)>) {
        match target {
            None => {
                if let Some(current) = self.pointer.touch_scroll()
                    && matches!(current, scroll_touch::TouchScroll::Coasting { .. })
                {
                    let (id, horizontal) = (current.id(), current.horizontal());
                    self.scroll.physics.clear_for(id, horizontal);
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
                        crate::runtime::hooks::paint::settle_rigid(&mut self.paint, id);
                    }
                }
                let mut settled_ids = Vec::new();
                for (&id, st) in &mut self.scroll.scrolls {
                    let mut settled = false;
                    if st.coast_elastic[0] {
                        st.x.motion = XMotion::Rest;
                        st.coast_decel[0] = 0.0;
                        if st.x.offset >= 0.0 && st.x.offset <= st.x.max {
                            st.coast_elastic[0] = false;
                            st.coast_keep_reduced[0] = false;
                            settled = true;
                        }
                    } else if st.fling_snap[0] {
                        st.fling_snap[0] = false;
                        if matches!(st.x.motion, XMotion::Glide { snap: true, .. }) {
                            st.x.motion = XMotion::Rest;
                            settled = true;
                        }
                    }
                    if st.coast_elastic[1] {
                        st.halt();
                        st.coast_decel[1] = 0.0;
                        if st.offset >= 0.0 && st.offset <= st.max {
                            st.coast_elastic[1] = false;
                            st.coast_keep_reduced[1] = false;
                            settled = true;
                        }
                    } else if st.fling_snap[1] {
                        st.fling_snap[1] = false;
                        if matches!(st.mode, ScrollMode::Glide { to: GlideTo::Snap(_), .. }) {
                            st.halt();
                            settled = true;
                        }
                    }
                    if settled {
                        settled_ids.push(id);
                    }
                }
                if self.paint.pixel_snap.as_slot().is_some() {
                    for id in settled_ids {
                        crate::runtime::hooks::paint::settle_rigid(&mut self.paint, id);
                    }
                }
            }
            Some((id, horizontal)) => {
                self.scroll.physics.clear_for(id, horizontal);
                self.pointer.scroll_drag.cancel_for(id, horizontal);
                let mut interrupted = false;
                if let Some(current) = self.pointer.touch_scroll()
                    && current.id() == id
                    && current.horizontal() == horizontal
                {
                    *self.pointer.touch_scroll_mut() = None;
                    interrupted = true;
                }
                let axis = if horizontal { 0 } else { 1 };
                if let Some(st) = self.scroll.scrolls.get_mut(&id)
                    && (interrupted || st.coast_elastic[axis] || st.fling_snap[axis])
                {
                    if horizontal {
                        st.x.offset = clamp_0_max(st.x.offset, st.x.max);
                        st.x.motion = XMotion::Rest;
                    } else {
                        st.offset = clamp_0_max(st.offset, st.max);
                        st.halt();
                    }
                    st.clear_fling_axis(axis);
                    interrupted = true;
                }
                if interrupted {
                    if self.reduced_motion || self.settled || !self.scroll.trackpad_momentum() {
                        if horizontal {
                            crate::runtime::hooks::paint::snap_rigid_x(&mut self.paint, id);
                        } else {
                            crate::runtime::hooks::paint::snap_rigid_y(&mut self.paint, id);
                        }
                    } else {
                        crate::runtime::hooks::paint::settle_rigid(&mut self.paint, id);
                    }
                }
                if self.scroll.trackpad_state().panning() == Some((id, horizontal)) {
                    self.scroll.trackpad_mut().pan = PanState::Idle;
                }
                self.scroll.trackpad_mut().host_mut().on_interrupted(id, horizontal);
            }
        }
    }

    /// Routes an unclaimed phased precise trackpad delta on a host without OS momentum through
    /// the trackpad pan state machine, supporting elastic rubber-band past scroll ends and
    /// velocity-driven coasting on lift.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn trackpad_pan_delta(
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
        if !delta.is_finite() || delta == 0.0 {
            return;
        }
        self.wheel_input_begins();
        let now = self.now_clock();
        let live_id = |rt: &Self, id: NodeId, h: bool| {
            rt.tree.slot_of_id(id).is_some_and(|i| rt.is_wheel_scroll_viewport(i, h))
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
        if !horizontal { self.cancel_glide_reveal_for(id); }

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
        if let Some(scroll_touch::TouchScroll::Coasting { id, horizontal, .. }) = self.pointer.touch_scroll() {
            self.scroll.physics.clear_for(id, horizontal);
            let stretcher = self.stretcher_for(id, horizontal, scroll_touch::StretchCurve::Touch);
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                let origin = if horizontal {
                    st.x.motion = XMotion::Rest;
                    stretcher.inv_stretch(st.x.offset, st.x.max)
                } else {
                    st.fold_slack();
                    st.halt();
                    stretcher.inv_stretch(st.offset, st.max)
                };
                *self.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Held { id, origin, horizontal, curve: scroll_touch::StretchCurve::Touch });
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
            if overscrolled
                && (self.scroll.trackpad_momentum() || self.scroll_physics_for(id).is_some())
                && self.allows_rubber_band(id, horizontal)
                && !self.reduced_motion
                && !self.settled
            {
                *self.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Coasting { id, horizontal, touch_origin: false, curve: scroll_touch::StretchCurve::Touch });
            } else {
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    if horizontal {
                        st.x.offset = clamp_0_max(st.x.offset, st.x.max);
                        st.x.motion = XMotion::Rest;
                    } else {
                        st.offset = clamp_0_max(st.offset, st.max);
                        st.halt();
                    }
                }
                *self.pointer.touch_scroll_mut() = None;
                self.snap_at_rest(id, horizontal);
            }
        }
    }

    fn trackpad_start_pan(&mut self, id: NodeId, horizontal: bool) {
        if let Some(prev) = self.pointer.touch_scroll()
            && (prev.id() != id || prev.horizontal() != horizontal)
            && let Some(st) = self.scroll.scrolls.get_mut(&prev.id())
        {
            if prev.horizontal() {
                st.x.offset = clamp_0_max(st.x.offset, st.x.max);
                st.x.motion = XMotion::Rest;
            } else {
                st.offset = clamp_0_max(st.offset, st.max);
                st.halt();
            }
        }
        if let Some(prev) = self.pointer.touch_scroll() { self.scroll.physics.clear_for(prev.id(), prev.horizontal()); }
        self.scroll.physics.clear_for(id, horizontal);
        let stretcher = self.stretcher_for(id, horizontal, scroll_touch::StretchCurve::Touch);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            *self.pointer.touch_scroll_mut() = None;
            return;
        };
        let origin = if horizontal {
            st.x.motion = XMotion::Rest;
            stretcher.inv_stretch(st.x.offset, st.x.max)
        } else {
            st.fold_slack();
            st.mode = st.mode.to_rest();
            stretcher.inv_stretch(st.offset, st.max)
        };
        *self.pointer.touch_scroll_mut() = Some(scroll_touch::TouchScroll::Dragging { id, origin, horizontal, curve: scroll_touch::StretchCurve::Touch });
    }

    fn trackpad_end_pan(&mut self, id: NodeId, horizontal: bool, velocity: f32) {
        if self.reduced_motion || self.settled {
            self.interrupt_scroll_coast(Some((id, horizontal)));
            self.snap_at_rest(id, horizontal);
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
                let stick = self.tree.slot_of_id(id)
                    .and_then(|i| self.tree.node(i).scroll)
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
            self.snap_at_rest(id, horizontal);
            return;
        }
        self.trackpad_scroll_end(Some(id), velocity);
    }
}
