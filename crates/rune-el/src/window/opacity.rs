//! Window opacity state machine, sanitization, and closed-form spring/tween stepping for
//! [`Tx::set_window_opacity`](crate::Tx::set_window_opacity),
//! [`WindowHandle::set_opacity`](crate::WindowHandle::set_opacity), and
//! [`WindowHandle::bind_opacity`](crate::WindowHandle::bind_opacity).

use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::Ordering;

use rune_core::live::{Bound, LatchOp, LiveValue};
#[cfg(not(target_arch = "wasm32"))]
use rune_core::live::{Subscription, Wake};
use rune_motion::{Anim, Curve, Easing, Spring};

/// Settle threshold matching `PropClass::Opacity.eps()` (well below 1/255 and `± 0.005`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const OPACITY_EPSILON: f32 = 1.0 / 1024.0;
/// Minimal non-zero alpha used on macOS to lift WindowServer's alpha-zero occlusion when fading up
/// from exact `0.0`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub const OPACITY_WAKE_FLOOR: f32 = 1.0 / 1024.0;
/// XOR mask encoding `1.0_f32` as `0u32` so `#[derive(Default)]` atomics start opaque losslessly.
const DEFAULT_OPACITY_BITS: u32 = 1.0_f32.to_bits();

/// Clamps opacity into `[0.0, 1.0]`: `NaN` -> `1.0`, `+∞` -> `1.0`, `-∞`/`-0.0` -> `0.0`.
#[inline]
#[doc(hidden)] pub fn clamp_opacity(opacity: f32) -> f32 {
    if opacity.is_nan() || opacity >= 1.0 { 1.0 } else if opacity <= 0.0 { 0.0 } else { opacity }
}

/// Converts a window opacity scalar into a rounded 8-bit alpha byte in `0..=255`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn opacity_to_alpha_u8(opacity: f32) -> u8 { (clamp_opacity(opacity) * 255.0).round() as u8 }

/// Encodes a clamped opacity into `NativeWindow::opacity_xor` bits (`1.0` -> `0`).
#[inline]
#[doc(hidden)] pub fn encode_opacity_xor(opacity: f32) -> u32 { clamp_opacity(opacity).to_bits() ^ DEFAULT_OPACITY_BITS }

/// Decodes `NativeWindow::opacity_xor` bits back into a clamped opacity (`0` -> `1.0`).
#[inline]
#[doc(hidden)] pub fn decode_opacity_xor(raw: u32) -> f32 { clamp_opacity(f32::from_bits(raw ^ DEFAULT_OPACITY_BITS)) }

/// A resolved window opacity request queued from `Tx::set_window_opacity` or `WindowHandle::set_opacity`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct OpacityRequest {
    pub target: f32,
    pub spring: Option<Spring>,
}

impl OpacityRequest {
    #[inline]
    #[doc(hidden)] pub fn new(opacity: f32, spring: Option<Spring>) -> Self {
        Self { target: clamp_opacity(opacity), spring: spring.filter(|s| *s != Spring::NONE) }
    }
}

/// Resolves the spring for `Tx::set_window_opacity`: `Tx::motion`, else `Tx::color_motion`, else
/// `tok::motion::DEFAULT`. `Tx::instant` (`snaps`), Reduce Motion, and `Spring::NONE` return `None`.
#[inline]
#[doc(hidden)] pub fn resolve_tx_opacity_spring(snaps: bool, reduced_motion: bool, motion: Option<Spring>, color_motion: Option<Spring>) -> Option<Spring> {
    if snaps || reduced_motion { return None; }
    let spring = motion.or(color_motion).unwrap_or(crate::tok::motion::DEFAULT);
    (spring != Spring::NONE).then_some(spring)
}

/// Whether `Occluded(true)` should snap an active opacity fade (preserves upward fades out of `0.0`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn should_land_opacity_on_occlude(current: f32, target: f32, animating: bool) -> bool {
    animating && !(current <= OPACITY_WAKE_FLOOR && target > current)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum OpacityTrack {
    Spring { spring: Spring, start: f64, from: f32, velocity: f32, to: f32, end: f64 },
    Tween { duration: f32, easing: Easing, start: f64, from: f32, to: f32 },
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl OpacityTrack {
    fn from_spring(spring: Spring, now: f64, from: f32, velocity: f32, to: f32, eps: f32) -> Option<Self> {
        if spring == Spring::NONE { return None; }
        let vel = if velocity.is_finite() { velocity } else { 0.0 };
        let settle = spring.settling_duration_from(from, vel, to, eps);
        (settle > 0.0).then_some(Self::Spring { spring, start: now, from, velocity: vel, to, end: now + f64::from(settle) })
    }
    fn from_anim(anim: Anim, now: f64, from: f32, velocity: f32, to: f32) -> Option<Self> {
        let eps = anim.rest_within.filter(|e| e.is_finite() && *e > 0.0).unwrap_or(OPACITY_EPSILON);
        let delay = if anim.delay.is_finite() && anim.delay > 0.0 { f64::from(anim.delay) } else { 0.0 };
        let start = now + delay;
        match anim.curve {
            Curve::Spring(spring) => Self::from_spring(spring, start, from, velocity, to, eps),
            Curve::Tween { duration, easing } if duration.is_finite() && duration > 0.0 => {
                ((from - to).abs() > eps).then_some(Self::Tween { duration, easing, start, from, to })
            }
            Curve::Hermite { duration, .. } if duration.is_finite() && duration > 0.0 => {
                ((from - to).abs() > eps).then_some(Self::Tween { duration, easing: Easing::EASE_IN_OUT, start, from, to })
            }
            Curve::Instant | Curve::Tween { .. } | Curve::Hermite { .. } | Curve::Decay(_) => None,
        }
    }
    fn to(self) -> f32 { match self { Self::Spring { to, .. } | Self::Tween { to, .. } => to } }
    fn sample(self, now: f64) -> (f32, f32) {
        match self {
            Self::Spring { spring, start, from, velocity, to, end } => {
                if now <= start { (from, velocity) }
                else if now >= end { (to, 0.0) }
                else { spring.sample(from, velocity, to, (now - start) as f32) }
            }
            Self::Tween { duration, easing, start, from, to } => {
                if now <= start { return (from, 0.0); }
                let t = ((now - start) as f32 / duration).min(1.0);
                if t >= 1.0 { return (to, 0.0); }
                let (y, slope) = easing.eval_with_slope(t);
                let delta = to - from;
                (from + delta * y, delta * slope / duration)
            }
        }
    }
    fn done(self, now: f64) -> bool {
        match self {
            Self::Spring { end, .. } => now >= end,
            Self::Tween { start, duration, .. } => now >= start + f64::from(duration),
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum OpacityMode { Idle, Animating(OpacityTrack) }

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug)]
struct PendingPulse { due: f64, rest: f32, leave: Option<Anim> }

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct OpacityBinding {
    bound: Bound,
    clock: Arc<()>,
    pulse: Option<PendingPulse>,
    tween_active: bool,
    #[cfg(not(target_arch = "wasm32"))] wake: Option<Arc<Wake>>,
    #[cfg(not(target_arch = "wasm32"))] subscription: Option<Arc<Subscription>>,
}

impl Drop for OpacityBinding {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(sub) = self.subscription.take() { sub.active.store(false, Ordering::Release); }
    }
}

/// Per-window opacity state machine shared by native hosts and `--desktop` virtual desktops.
#[doc(hidden)] pub struct WindowOpacity {
    current: f32,
    mode: OpacityMode,
    binding: Option<OpacityBinding>,
    dirty_native: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    live_dirty: bool,
    touched: bool,
    last_step: Option<f64>,
}

impl Default for WindowOpacity { fn default() -> Self { Self::new() } }

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl WindowOpacity {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { current: 1.0, mode: OpacityMode::Idle, binding: None, dirty_native: false, live_dirty: false, touched: false, last_step: None }
    }
    #[inline] #[doc(hidden)] pub const fn current(&self) -> f32 { self.current }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline] #[doc(hidden)] pub const fn is_touched(&self) -> bool { self.touched }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline] #[doc(hidden)] pub fn is_zero_alpha(&self) -> bool { self.current <= 0.0 }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn target(&self) -> f32 {
        if let Some(b) = &self.binding && let Some(p) = b.pulse { return p.rest; }
        match self.mode { OpacityMode::Idle => self.current, OpacityMode::Animating(t) => t.to() }
    }
    #[inline]
    #[doc(hidden)] pub fn is_animating(&self) -> bool {
        matches!(self.mode, OpacityMode::Animating(_))
            || self.binding.as_ref().is_some_and(|b| b.pulse.is_some() || b.tween_active)
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn take_wake(&mut self) -> bool {
        let fired = self.binding.as_ref().and_then(|b| b.wake.as_ref()).is_some_and(|w| w.take_visible());
        if fired { self.live_dirty = true; }
        fired
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn has_pending_live(&self) -> bool {
        self.live_dirty || self.binding.as_ref().and_then(|b| b.wake.as_ref()).is_some_and(|w| w.visible_pending())
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn set_wake_visible(&self, visible: bool) {
        if let Some(wake) = self.binding.as_ref().and_then(|b| b.wake.as_ref()) { wake.visible(visible); }
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline] #[doc(hidden)] pub fn mark_native_dirty(&mut self) { if self.touched { self.dirty_native = true; } }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline] #[doc(hidden)] pub fn take_native_dirty(&mut self) -> bool { std::mem::take(&mut self.dirty_native) }
    pub fn set(&mut self, request: OpacityRequest, now: f64, reduced_motion: bool, painting: bool) {
        self.binding = None;
        self.live_dirty = false;
        let first = !std::mem::replace(&mut self.touched, true);
        let target = clamp_opacity(request.target);
        let prev = self.current;
        let (from, vel) = self.raw_state(self.clamp_step_time(now));
        let spring = request.spring.filter(|s| painting && !reduced_motion && *s != Spring::NONE);
        if let Some(s) = spring && let Some(track) = OpacityTrack::from_spring(s, now, from, vel, target, OPACITY_EPSILON) {
            self.mode = OpacityMode::Animating(track);
            self.current = clamp_opacity(track.sample(now).0);
        } else {
            self.mode = OpacityMode::Idle;
            self.current = target;
        }
        if first || self.current.to_bits() != prev.to_bits() { self.dirty_native = true; }
    }
    #[doc(hidden)] pub fn bind(&mut self, bound: Bound, now: f64, reduced_motion: bool, painting: bool, #[cfg(not(target_arch = "wasm32"))] wake: Option<Arc<Wake>>) {
        let clock = Arc::new(());
        bound.attach(&clock, now);
        #[cfg(not(target_arch = "wasm32"))]
        let subscription = wake.as_ref().map(|w| bound.source.subscribe(w));
        self.binding = Some(OpacityBinding {
            bound, clock, pulse: None, tween_active: false,
            #[cfg(not(target_arch = "wasm32"))] wake,
            #[cfg(not(target_arch = "wasm32"))] subscription,
        });
        let first = !std::mem::replace(&mut self.touched, true);
        self.poll_binding(now, reduced_motion, painting);
        if first { self.dirty_native = true; }
    }
    /// Clamps a candidate step timestamp so opacity never samples backward past the last stepped
    /// instant (for example, when an immediate redraw follows a future display-link target).
    #[inline]
    #[doc(hidden)] pub fn clamp_step_time(&self, now: f64) -> f64 {
        match self.last_step {
            Some(last) if now.is_nan() || now < last => last,
            _ => now,
        }
    }
    #[doc(hidden)] pub fn step(&mut self, now: f64, reduced_motion: bool, painting: bool) -> Option<f32> {
        let now = self.clamp_step_time(now);
        if !self.touched { return None; }
        self.last_step = Some(now);
        let prev = self.current;
        self.poll_binding(now, reduced_motion, painting);
        if let OpacityMode::Animating(track) = self.mode {
            if reduced_motion || !painting || track.done(now) {
                self.current = track.to();
                self.mode = OpacityMode::Idle;
            } else {
                self.current = clamp_opacity(track.sample(now).0);
            }
        }
        (self.take_native_dirty() || self.current.to_bits() != prev.to_bits()).then_some(self.current)
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn land(&mut self) -> Option<f32> {
        let prev = self.current;
        if let Some(b) = &mut self.binding && let Some(p) = b.pulse.take() {
            self.current = p.rest;
            self.mode = OpacityMode::Idle;
        } else if let OpacityMode::Animating(track) = self.mode {
            self.current = track.to();
            self.mode = OpacityMode::Idle;
        }
        (self.take_native_dirty() || self.current.to_bits() != prev.to_bits()).then_some(self.current)
    }
    fn raw_state(&self, now: f64) -> (f32, f32) {
        match self.mode { OpacityMode::Idle => (self.current, 0.0), OpacityMode::Animating(t) => t.sample(now) }
    }
    fn apply_anim(&mut self, anim: Option<Anim>, now: f64, velocity: Option<f32>, target: f32, reduced: bool, painting: bool) {
        let target = clamp_opacity(target);
        let (from, cur_vel) = self.raw_state(now);
        let vel = velocity.filter(|v| v.is_finite()).unwrap_or(cur_vel);
        if painting && !reduced && let Some(a) = anim && let Some(t) = OpacityTrack::from_anim(a, now, from, vel, target) {
            self.mode = OpacityMode::Animating(t);
            self.current = clamp_opacity(t.sample(now).0);
        } else {
            self.mode = OpacityMode::Idle;
            self.current = target;
        }
    }
    fn poll_binding(&mut self, now: f64, reduced: bool, painting: bool) {
        self.live_dirty = false;
        let (op, enter, leave, expired) = {
            let Some(b) = &mut self.binding else { return };
            let (op, tween_active) = b.bound.read(&b.clock, now);
            b.tween_active = tween_active;
            if op.is_some() { b.pulse = None; }
            let expired = b.pulse.filter(|p| now >= p.due || reduced || !painting);
            if expired.is_some() { b.pulse = None; }
            (op, b.bound.enter, b.bound.leave, expired)
        };
        match (op, expired) {
            (Some(LatchOp::Snap(bits)), _) => { self.mode = OpacityMode::Idle; self.current = clamp_opacity(f32::decode(bits)); }
            (Some(LatchOp::Set(bits)), _) => {
                let to = clamp_opacity(f32::decode(bits));
                self.apply_anim(if to < self.current { leave.or(enter) } else { enter }, now, None, to, reduced, painting);
            }
            (Some(LatchOp::Moving { to, velocity }), _) => {
                let to = clamp_opacity(f32::decode(to));
                self.apply_anim(if to < self.current { leave.or(enter) } else { enter }, now, Some(f32::decode(velocity)), to, reduced, painting);
            }
            (Some(LatchOp::Pulse { active, rest, hold }), _) => {
                let (active, rest) = (clamp_opacity(f32::decode(active)), clamp_opacity(f32::decode(rest)));
                if reduced || !painting { self.mode = OpacityMode::Idle; self.current = rest; return; }
                self.apply_anim(enter, now, None, active, false, true);
                let hold = if hold.is_finite() && hold > 0.0 { hold } else { 0.0 };
                if let Some(b) = &mut self.binding { b.pulse = Some(PendingPulse { due: now + hold, rest, leave: leave.or(enter) }); }
            }
            (None, Some(p)) => self.apply_anim(p.leave, now, None, p.rest, reduced, painting),
            (None, None) => {}
        }
    }
}
