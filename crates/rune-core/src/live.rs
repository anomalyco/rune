//! Latest-wins property values. Sources outlive views and may be shared by windows.
use crate::Color;
use crate::sync::lock_unpoisoned;
use portable_atomic::AtomicU128;
use rune_motion::{Anim, AnimExt, Spring};
use std::marker::PhantomData;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

mod handles;
mod source;
pub use handles::{LiveRev, LiveShape};
pub use source::{Source, Subscription, Wake, WakeSuppressGuard};

/// A linear, render-time track. Keep it in app state and bind it like a `Live` value.
/// Starts on first attachment to each runtime; rebuilds and remounts retain elapsed time.
/// No producer ticks, app wake requests or hidden-window sampling are needed.
pub struct Tween<T: LiveValue> {
    live: Live<T>,
}
impl<T: LiveValue> Clone for Tween<T> {
    fn clone(&self) -> Self {
        Self {
            live: self.live.clone(),
        }
    }
}
impl<T: LiveValue> Tween<T> {
    pub fn linear(from: T, to: T, duration: std::time::Duration) -> Self {
        let mut live = Live::new(to);
        Arc::get_mut(&mut live.source).unwrap().linear = Some(Linear {
            from: from.encode().unwrap_or(0),
            duration: duration.as_secs_f64(),
            starts: Mutex::new(Vec::new()),
        });
        Self { live }
    }
}
impl<T: LiveValue> From<&Tween<T>> for Binding<T> {
    fn from(tween: &Tween<T>) -> Self {
        Self {
            live: tween.live.clone(),
            enter: None,
            leave: None,
            rest_within: None,
        }
    }
}

struct Linear {
    from: u128,
    duration: f64,
    // The shared Tween owns each runtime clock's start, even while no element binds it.
    // Weak clock identities also keep independent headless runs deterministic.
    starts: Mutex<Vec<(Weak<()>, f64)>>,
}
impl Linear {
    fn start(&self, clock: &Arc<()>, now: f64) -> f64 {
        let mut starts = lock_unpoisoned(&self.starts);
        starts.retain(|(clock, _)| clock.strong_count() > 0);
        let clock = Arc::downgrade(clock);
        if let Some((_, start)) = starts.iter().find(|(c, _)| c.ptr_eq(&clock)) {
            return *start;
        }
        starts.push((clock, now));
        now
    }
    fn peek_start(&self, clock: &Arc<()>, now: f64) -> f64 {
        let starts = lock_unpoisoned(&self.starts);
        let clock = Arc::downgrade(clock);
        starts
            .iter()
            .find(|(c, _)| c.ptr_eq(&clock))
            .map_or(now, |&(_, s)| s)
    }
    fn sample(&self, to: u128, elapsed: f64) -> (u128, bool) {
        let t = if self.duration == 0.0 {
            1.0
        } else {
            (elapsed / self.duration).clamp(0.0, 1.0)
        };
        if t >= 1.0 {
            return (to, false);
        }
        if t == 0.0 {
            return (self.from, true);
        }
        let mut bits = 0;
        for lane in 0..4 {
            let a = f32::decode(self.from >> (32 * lane)) as f64;
            let b = f32::decode(to >> (32 * lane)) as f64;
            bits |= ((a * (1.0 - t) + b * t) as f32).encode().unwrap_or(0) << (32 * lane);
        }
        (bits, true)
    }
}

mod sealed {
    pub trait Sealed {}
}

/// Latest-wins text for a fixed (`El::live_text`) or reflowing (`El::live_text_reflow`) box.
/// Equal strings do not wake subscribers. Unlike numeric `Live` publication, text publication
/// takes a short mutex and may allocate.
#[derive(Clone)]
pub struct LiveText {
    text: Arc<Mutex<Arc<str>>>,
    #[doc(hidden)]
    pub source: Arc<Source>,
}
impl std::fmt::Debug for LiveText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveText").finish_non_exhaustive()
    }
}
impl LiveText {
    pub fn new(text: impl Into<Arc<str>>) -> Self {
        let source = Source::new(0);
        source.seq.store(KIND_SNAP, Ordering::Relaxed);
        Self {
            text: Arc::new(Mutex::new(text.into())),
            source,
        }
    }
    pub fn get(&self) -> Arc<str> {
        lock_unpoisoned(&self.text).clone()
    }
    pub fn set(&self, text: impl Into<Arc<str>>) -> bool {
        self.write(text.into(), false)
    }
    /// Replaces the text without motion: an `El::live_text_reflow` binding lands its new layout
    /// in the next frame instead of running its layout spring (and snaps an in-flight spring if
    /// the previous write used [`Self::set`]). Plain fixed-box `El::live_text` bindings treat
    /// this identically to [`Self::set`]. Equal strings do not wake subscribers once instant.
    pub fn set_instant(&self, text: impl Into<Arc<str>>) -> bool {
        self.write(text.into(), true)
    }
    fn write(&self, text: Arc<str>, instant: bool) -> bool {
        let kind = if instant { KIND_SNAP } else { KIND_SET };
        {
            let mut current = lock_unpoisoned(&self.text);
            let same_kind = (self.source.seq.load(Ordering::Acquire) & KIND_MASK) == kind;
            if *current == text && (!instant || same_kind) {
                return false;
            }
            *current = text;
            self.source.bump_seq(kind);
            self.source.value.fetch_add(1, Ordering::Release);
        }
        self.source.notify();
        true
    }
    #[doc(hidden)]
    #[inline]
    pub fn is_dirty(&self, seen: Option<u128>) -> bool {
        seen != Some(self.source.value.load(Ordering::Acquire))
    }
    #[doc(hidden)]
    pub fn read(&self, seen: &mut Option<u128>) -> Option<Arc<str>> {
        self.read_mode(seen).map(|(text, _)| text)
    }
    /// Reads the latest text when dirty alongside whether a reflowing binding should land
    /// immediately (`true` on initial attach or after [`Self::set_instant`]).
    #[doc(hidden)]
    pub fn read_mode(&self, seen: &mut Option<u128>) -> Option<(Arc<str>, bool)> {
        if *seen == Some(self.source.value.load(Ordering::Acquire)) {
            return None;
        }
        let initial = seen.is_none();
        let text = lock_unpoisoned(&self.text);
        let rev = self.source.value.load(Ordering::Acquire);
        let instant = initial || (self.source.seq.load(Ordering::Acquire) & KIND_MASK) == KIND_SNAP;
        *seen = Some(rev);
        Some((text.clone(), instant))
    }
}

/// The small, atomically published values supported by [`Live`].
pub trait LiveValue: sealed::Sealed + Copy + Send + Sync + 'static {
    /// `None` when any lane is NaN. ±inf clamps to ±`f32::MAX` and -0.0 becomes 0.0, so producers
    /// (audio callbacks) never panic and equal values never wake.
    #[doc(hidden)]
    fn encode(self) -> Option<u128>;
    #[doc(hidden)]
    fn decode(bits: u128) -> Self;
}
impl sealed::Sealed for f32 {}
impl LiveValue for f32 {
    fn encode(self) -> Option<u128> {
        if self.is_nan() {
            return None;
        }
        let x = if self == 0.0 {
            0.0
        } else {
            self.clamp(-f32::MAX, f32::MAX)
        };
        Some(x.to_bits() as u128)
    }
    fn decode(bits: u128) -> Self {
        f32::from_bits(bits as u32)
    }
}
impl sealed::Sealed for [f32; 2] {}
impl LiveValue for [f32; 2] {
    fn encode(self) -> Option<u128> {
        Some(self[0].encode()? | (self[1].encode()? << 32))
    }
    fn decode(bits: u128) -> Self {
        [f32::decode(bits), f32::decode(bits >> 32)]
    }
}
impl sealed::Sealed for Color {}
impl sealed::Sealed for [f32; 4] {}
impl LiveValue for [f32; 4] {
    fn encode(self) -> Option<u128> {
        Some(
            self[0].encode()?
                | (self[1].encode()? << 32)
                | (self[2].encode()? << 64)
                | (self[3].encode()? << 96),
        )
    }
    fn decode(bits: u128) -> Self {
        [
            f32::decode(bits),
            f32::decode(bits >> 32),
            f32::decode(bits >> 64),
            f32::decode(bits >> 96),
        ]
    }
}
impl LiveValue for Color {
    fn encode(self) -> Option<u128> {
        [self.r, self.g, self.b, self.a].encode()
    }
    fn decode(bits: u128) -> Self {
        let [r, g, b, a] = <[f32; 4]>::decode(bits);
        Self { r, g, b, a }
    }
}

/// Whether `Live` 128-bit atomic storage is supported on a target.
///
/// WebAssembly has no 128-bit atomic instructions, so `AtomicU128::is_lock_free()` is always
/// `false` there — both single-threaded and under `target_feature = "atomics"`. Allowing wasm
/// unconditionally is safe because `portable-atomic`'s `fallback` implementation uses a striped,
/// tear-free, spin-only seqlock (`spin_loop_hint`, plus `yield_now` when its `std` feature is
/// enabled) with no `memory.atomic.wait` / `Atomics.wait`, so it cannot tear across worker
/// threads or trap on the browser main thread. Real-time/wait-free native desktop and mobile
/// threads (such as audio callbacks) still require `AtomicU128::is_lock_free()`.
#[inline]
const fn supports_live_atomics(is_wasm: bool, is_lock_free: bool) -> bool {
    is_wasm || is_lock_free
}

/// Cloneable, thread-safe, coherent latest value. Equal bit patterns do not wake a window.
/// NaN is ignored (`set` returns false; `new` starts at zero), ±inf clamps to ±`f32::MAX`. Opacity is clamped by presentation; scale must be nonnegative.
/// Publication is lock-free on supported desktop CPUs (on WebAssembly, `portable-atomic`'s
/// spin-only seqlock fallback keeps 128-bit reads and writes tear-free without blocking waits).
/// Window notification is coalesced; its platform callback is not a hard-real-time API.
pub struct Live<T: LiveValue> {
    #[doc(hidden)]
    pub source: Arc<Source>,
    _t: PhantomData<T>,
}
impl<T: LiveValue> Clone for Live<T> {
    fn clone(&self) -> Self {
        Self {
            source: self.source.clone(),
            _t: PhantomData,
        }
    }
}
impl<T: LiveValue> std::fmt::Debug for Live<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live").finish_non_exhaustive()
    }
}
impl<T: LiveValue> Live<T> {
    pub fn new(value: T) -> Self {
        assert!(
            supports_live_atomics(cfg!(target_family = "wasm"), AtomicU128::is_lock_free()),
            "Rune Live requires lock-free 128-bit atomics on this CPU"
        );
        Self {
            source: Source::new(value.encode().unwrap_or(0)),
            _t: PhantomData,
        }
    }
    /// Returns whether the published bit pattern changed. No allocation, including first use
    /// on a producer thread. Concurrent producers publish whole values, never torn lanes.
    pub fn set(&self, value: T) -> bool {
        let Some(bits) = value.encode() else {
            return false;
        };
        let s = self.source.seq.load(Ordering::Acquire);
        if s & KIND_MASK == KIND_SET {
            if self.source.value.swap(bits, Ordering::AcqRel) == bits {
                return false;
            }
            self.source.notify();
            return true;
        }
        let prev = self.source.value.swap(bits, Ordering::AcqRel);
        if s & KIND_MASK == KIND_SNAP && prev == bits {
            return false;
        }
        self.source.bump_seq(KIND_SET);
        self.source.notify();
        true
    }
    /// [`Self::set`], with the velocity (units per second) a smoothed binding's spring starts at
    /// instead of the one it has: a motion handed over to a new value, as a flight picked up
    /// mid-way in a new frame of reference, or a gesture's release. Unsmoothed bindings land as
    /// with `set`, and so do colour (`El::live_fill` and the like), `El::live_range_value` and
    /// `El::live_rect` bindings, whose motion has no velocity to start from.
    pub fn set_with_velocity(&self, value: T, velocity: T) -> bool {
        let (Some(bits), Some(vel)) = (value.encode(), velocity.encode()) else {
            return false;
        };
        self.source.value.store(bits, Ordering::Release);
        self.source.active.store(vel, Ordering::Release);
        self.source.bump_seq(KIND_MOVING);
        self.source.notify();
        true
    }
    /// Publishes `value` to land immediately on bound elements without running a
    /// [`Self::smooth`] spring, cancelling any running or delayed motion on that property.
    pub fn snap(&self, value: T) -> bool {
        let Some(bits) = value.encode() else {
            return false;
        };
        let s = self.source.seq.load(Ordering::Acquire);
        let prev = self.source.value.swap(bits, Ordering::AcqRel);
        if s & KIND_MASK == KIND_SNAP && prev == bits {
            return false;
        }
        self.source.bump_seq(KIND_SNAP);
        self.source.notify();
        true
    }
    /// Moves smoothed bindings to `active`, holds for `hold` while the window sleeps, then moves
    /// to `rest`. [`Self::get`] and unsmoothed bindings read `rest`.
    pub fn pulse(&self, active: T, rest: T, hold: std::time::Duration) -> bool {
        let (Some(active_bits), Some(rest_bits)) = (active.encode(), rest.encode()) else {
            return false;
        };
        self.source.value.store(rest_bits, Ordering::Release);
        self.source.active.store(active_bits, Ordering::Release);
        let nanos = hold.as_nanos().min(u64::MAX as u128) as u64;
        self.source.hold_ns.store(nanos, Ordering::Release);
        self.source.bump_seq(KIND_PULSE);
        self.source.notify();
        true
    }
    /// Stores `value` into the latest value slot without bumping `seq` or waking windows.
    /// Used when declarative scroll-chrome synchronization already landed the frame in `Scene`.
    #[doc(hidden)]
    pub fn store_quiet(&self, value: T) {
        if let Some(bits) = value.encode() {
            self.source.value.store(bits, Ordering::Release);
        }
    }
    pub fn get(&self) -> T {
        T::decode(self.source.value.load(Ordering::Acquire))
    }
    /// Smooth this binding with an interruptible rune-motion spring; the source stays 1:1.
    pub fn smooth(&self, spring: Spring) -> Binding<T> {
        self.smooth_with(spring)
    }
    /// [`Self::smooth`] with any rune-motion animation, such as a CSS transition's
    /// `Curve::tween(0.2, Easing::EASE)`.
    pub fn smooth_with(&self, anim: impl Into<Anim>) -> Binding<T> {
        Binding {
            live: self.clone(),
            enter: Some(anim.into()),
            leave: None,
            rest_within: None,
        }
    }
}

pub struct Binding<T: LiveValue> {
    live: Live<T>,
    enter: Option<Anim>,
    leave: Option<Anim>,
    rest_within: Option<f32>,
}
impl<T: LiveValue> Binding<T> {
    /// Use `leave` when returning to a [`Live::pulse`]'s resting value or moving downward.
    pub fn rest(self, leave: Spring) -> Self {
        self.rest_with(leave)
    }
    /// [`Self::rest`] with any rune-motion animation.
    pub fn rest_with(mut self, leave: impl Into<Anim>) -> Self {
        let mut anim = leave.into();
        if anim.rest_within.is_none() {
            anim.rest_within = self.rest_within;
        }
        self.leave = Some(anim);
        self
    }
    /// Set the settle position threshold in property units (position-only future envelope; never
    /// snaps early on overshoots or zero-crossings). Applies to `enter` and `leave` regardless of
    /// order relative to [`Self::rest`]; invalid values restore the default. No-op if unsmoothed.
    pub fn rest_within(mut self, pos: f32) -> Self {
        let threshold = Anim::INSTANT.rest_within(pos).rest_within;
        self.rest_within = threshold;
        if let Some(a) = &mut self.enter {
            a.rest_within = threshold;
        }
        if let Some(a) = &mut self.leave {
            a.rest_within = threshold;
        }
        self
    }
}
impl<T: LiveValue> From<&Live<T>> for Binding<T> {
    fn from(live: &Live<T>) -> Self {
        Self {
            live: live.clone(),
            enter: None,
            leave: None,
            rest_within: None,
        }
    }
}

const KIND_MASK: u64 = 0b11;
const KIND_SET: u64 = 0;
const KIND_SNAP: u64 = 1;
const KIND_PULSE: u64 = 2;
const KIND_MOVING: u64 = 3;

#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum LatchOp {
    Snap(u128),
    Set(u128),
    Pulse {
        active: u128,
        rest: u128,
        hold: f64,
    },
    /// `Live::set_with_velocity`: `to`, its spring starting at `velocity`.
    Moving {
        to: u128,
        velocity: u128,
    },
}

#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Opacity,
    Offset,
    Scale,
    Rotation,
    RotateY,
    RotateX,
    Fill,
    Rect,
    Blur,
    MotionBlur,
    MotionBlurAffine,
    Trim,
    TextColor,
    Border,
    Shadow,
    GradientTop,
    GradientBottom,
    ConicAngle,
    DashPhase,
    RangeValue,
    IconProgress,
    WidthFrac,
    HeightFrac,
    Width,
    Height,
}
impl Property {
    /// A colour: it moves paint only, never geometry.
    pub fn is_color(self) -> bool {
        matches!(
            self,
            Property::Fill
                | Property::TextColor
                | Property::Border
                | Property::Shadow
                | Property::GradientTop
                | Property::GradientBottom
        )
    }
    /// A layout dimension (`El::live_width` / `El::live_height`): patches the node's Taffy style
    /// and runs an in-place relayout without rebuilding the view.
    pub fn is_layout_size(self) -> bool {
        matches!(self, Property::Width | Property::Height)
    }
}
#[doc(hidden)]
#[derive(Clone)]
pub struct Bound {
    pub source: Arc<Source>,
    pub property: Property,
    /// How the bound value moves to a new value; `None` lands it at once.
    pub enter: Option<Anim>,
    /// How it returns to a pulse's resting value or moves downward, when not as `enter`.
    pub leave: Option<Anim>,
    pub seen: Option<(u128, u64)>,
}
impl Bound {
    pub fn new<T: LiveValue>(binding: impl Into<Binding<T>>, property: Property) -> Self {
        let b = binding.into();
        Self {
            source: b.live.source,
            property,
            enter: b.enter,
            leave: b.leave,
            seen: None,
        }
    }
    pub fn attach(&self, clock: &Arc<()>, now: f64) {
        if let Some(linear) = &self.source.linear {
            linear.start(clock, now);
        }
    }
    /// Current resting scalar value for a non-tween `f32` binding, without advancing `seen`.
    pub fn peek_f32(&self) -> Option<f32> {
        self.source
            .linear
            .is_none()
            .then(|| f32::decode(self.source.value.load(Ordering::Acquire)))
    }
    /// Current scalar value for an `f32` binding, sampling linear tweens at `now` without
    /// mutating start times or advancing `seen`.
    pub fn peek_f32_at(&self, clock: &Arc<()>, now: f64) -> f32 {
        let bits = self.source.value.load(Ordering::Acquire);
        if let Some(linear) = &self.source.linear {
            let (sampled, _) = linear.sample(bits, now - linear.peek_start(clock, now));
            return f32::decode(sampled);
        }
        f32::decode(bits)
    }
    /// Whether this binding is backed by a linear [`Tween`].
    #[inline]
    pub fn is_tween(&self) -> bool {
        self.source.linear.is_some()
    }
    /// Read-only twin of [`Self::read`]: checks whether a new op is waiting or a linear tween is
    /// still active at `now` without starting the tween clock or advancing `self.seen`.
    pub fn peek_read(&self, clock: &Arc<()>, now: f64) -> (Option<LatchOp>, bool) {
        let (seq, bits) = self.load_seq_bits();
        if let Some(linear) = &self.source.linear {
            let (bits, active) = linear.sample(bits, now - linear.peek_start(clock, now));
            return (
                (self.seen != Some((bits, seq))).then_some(LatchOp::Snap(bits)),
                active,
            );
        }
        if self.seen == Some((bits, seq)) {
            return (None, false);
        }
        let op = if self.seen.is_none() {
            LatchOp::Snap(bits)
        } else {
            self.decode_op(seq, bits)
        };
        (Some(op), false)
    }
    fn load_seq_bits(&self) -> (u64, u128) {
        let mut seq = self.source.seq.load(Ordering::Acquire);
        let mut bits = self.source.value.load(Ordering::Acquire);
        let seq2 = self.source.seq.load(Ordering::Acquire);
        if seq2 != seq {
            seq = seq2;
            bits = self.source.value.load(Ordering::Acquire);
        }
        (seq, bits)
    }
    fn decode_op(&self, seq: u64, bits: u128) -> LatchOp {
        match seq & KIND_MASK {
            KIND_SNAP => LatchOp::Snap(bits),
            KIND_SET => LatchOp::Set(bits),
            KIND_MOVING => LatchOp::Moving {
                to: bits,
                velocity: self.source.active.load(Ordering::Acquire),
            },
            _ => LatchOp::Pulse {
                active: self.source.active.load(Ordering::Acquire),
                rest: bits,
                hold: self.source.hold_ns.load(Ordering::Acquire) as f64 * 1e-9,
            },
        }
    }
    pub fn read(&mut self, clock: &Arc<()>, now: f64) -> (Option<LatchOp>, bool) {
        let (seq, bits) = self.load_seq_bits();
        if let Some(linear) = &self.source.linear {
            let (bits, active) = linear.sample(bits, now - linear.start(clock, now));
            if self.seen == Some((bits, seq)) {
                return (None, active);
            }
            self.seen = Some((bits, seq));
            return (Some(LatchOp::Snap(bits)), active);
        }
        if self.seen == Some((bits, seq)) {
            return (None, false);
        }
        let initial = self.seen.is_none();
        self.seen = Some((bits, seq));
        (
            Some(if initial {
                LatchOp::Snap(bits)
            } else {
                self.decode_op(seq, bits)
            }),
            false,
        )
    }
}

#[cfg(test)]
#[path = "live/rest_within_tests.rs"]
mod rest_within_tests;
#[cfg(test)]
#[path = "live/wake_tests.rs"]
mod wake_tests;

#[cfg(test)]
#[path = "live/tests.rs"]
mod tests;
