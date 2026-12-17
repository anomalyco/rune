//! Timed property tracks ([`Track`]), keyframe interpolation curves ([`TrackEasing`]),
//! perceptual interpolation ([`VectorLerp`]), and flat-hold activity queries ([`TrackActivity`])
//! for retained vector scenes.

use rune_motion::{Easing, Spring};

use rune_core::color::Color;
use rune_shape::{Gradient as ShapeGradient, GradientKind, Path};

use super::morph::morph_paths;
use super::transform::Transform2D;

const TIME_EPS: f64 = 1e-9;
const STOP_DEDUP_EPS: f32 = 1e-4;
const MAX_GRADIENT_STOPS: usize = 64;

/// Tolerance absorbing `f32`-to-`f64` rounding on `TrackKey::time` comparisons at any magnitude.
#[inline]
pub(super) fn f32_time_eps(reference: f64) -> f64 {
    (reference.abs() * 1e-7).max(1e-7)
}

#[inline]
fn norm_time(time: f32) -> f32 {
    if time.is_finite() && time > 0.0 { time } else { 0.0 }
}

/// Clamps a finite keyframe time to `>= 0.0` but keeps a non-finite one, so
/// [`Track::try_from_keys`] can still skip it.
#[inline]
fn key_time(time: f32) -> f32 {
    if time.is_finite() { time.max(0.0) } else { time }
}

#[inline]
fn in_srgb_unit(c: Color) -> bool {
    (0.0..=1.0).contains(&c.r) && (0.0..=1.0).contains(&c.g) && (0.0..=1.0).contains(&c.b)
}

#[inline]
fn clean_lerp_color(c: Color) -> Color {
    let channel = |x: f32| if x.is_finite() { x } else if x > 0.0 { 1.0 } else { 0.0 };
    let a = if c.a.is_nan() { 0.0 } else { c.a.clamp(0.0, 1.0) };
    Color { r: channel(c.r), g: channel(c.g), b: channel(c.b), a }
}

/// Linear interpolation trait for animated vector scene properties.
///
/// `t` is nominally in `0.0..=1.0`, though overshoot easings and underdamped springs may pass
/// values slightly outside that range. Types such as [`Color`] clamp output alpha to `0.0..=1.0`.
pub trait VectorLerp: Clone {
    /// Interpolates between `self` (`t = 0.0`) and `other` (`t = 1.0`).
    fn lerp(&self, other: &Self, t: f32) -> Self;
}

impl VectorLerp for f32 {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        if !t.is_finite() || t == 0.0 {
            *self
        } else if t == 1.0 {
            *other
        } else {
            self + (other - self) * t
        }
    }
}

impl VectorLerp for [f32; 2] {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        [self[0].lerp(&other[0], t), self[1].lerp(&other[1], t)]
    }
}

impl VectorLerp for [f32; 4] {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        [
            self[0].lerp(&other[0], t),
            self[1].lerp(&other[1], t),
            self[2].lerp(&other[2], t),
            self[3].lerp(&other[3], t),
        ]
    }
}

impl VectorLerp for Color {
    /// Interpolates in **premultiplied OKLab**, avoiding muddy grey midpoints on hue changes and
    /// avoiding darkening toward black when fading to [`Color::TRANSPARENT`]. Wide-gamut (e.g.
    /// Display P3) colours remain unclamped when either endpoint lies outside sRGB `[0, 1]`.
    fn lerp(&self, other: &Self, t: f32) -> Self {
        let c0 = clean_lerp_color(*self);
        let c1 = clean_lerp_color(*other);
        if !t.is_finite() || t <= 0.0 || c0 == c1 {
            return c0;
        }
        if t >= 1.0 {
            return c1;
        }
        let a0 = c0.a;
        let a1 = c1.a;
        let a = (a0 + (a1 - a0) * t).clamp(0.0, 1.0);
        if a <= 1e-6 {
            return Color::TRANSPARENT;
        }
        let lab0 = c0.to_oklab();
        let lab1 = c1.to_oklab();
        let inv_a = 1.0 / a;
        let l = (lab0[0] * a0 + (lab1[0] * a1 - lab0[0] * a0) * t) * inv_a;
        let ca = (lab0[1] * a0 + (lab1[1] * a1 - lab0[1] * a0) * t) * inv_a;
        let cb = (lab0[2] * a0 + (lab1[2] * a1 - lab0[2] * a0) * t) * inv_a;
        if in_srgb_unit(c0) && in_srgb_unit(c1) {
            Color::from_oklab([l, ca, cb, a])
        } else {
            Color::from_oklab_unclamped([l, ca, cb, a])
        }
    }
}

impl VectorLerp for Transform2D {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        if !t.is_finite() || t == 0.0 {
            return *self;
        }
        if t == 1.0 {
            return *other;
        }
        Self {
            translate: self.translate.lerp(&other.translate, t),
            scale: self.scale.lerp(&other.scale, t),
            rotate: self.rotate.lerp(&other.rotate, t),
            skew: self.skew.lerp(&other.skew, t),
            pivot: self.pivot.lerp(&other.pivot, t),
        }
    }
}

impl VectorLerp for ShapeGradient {
    fn lerp(&self, other: &Self, t: f32) -> Self {
        if !t.is_finite() || t <= 0.0 || self == other {
            return self.clone();
        }
        if t >= 1.0 {
            return other.clone();
        }
        if self.is_empty() {
            return other.with_alpha(t);
        }
        if other.is_empty() {
            return self.with_alpha(1.0 - t);
        }
        let kind = match (self.kind(), other.kind()) {
            (
                GradientKind::Linear { start: s0, end: e0 },
                GradientKind::Linear { start: s1, end: e1 },
            ) => GradientKind::Linear {
                start: s0.lerp(&s1, t),
                end: e0.lerp(&e1, t),
            },
            (GradientKind::LinearAngle { angle: a0 }, GradientKind::LinearAngle { angle: a1 }) => {
                GradientKind::LinearAngle { angle: a0.lerp(&a1, t) }
            }
            (
                GradientKind::Radial { center: c0, radius: r0, rotation: rot0 },
                GradientKind::Radial { center: c1, radius: r1, rotation: rot1 },
            ) => GradientKind::Radial {
                center: c0.lerp(&c1, t),
                radius: [r0[0].lerp(&r1[0], t).max(1e-4), r0[1].lerp(&r1[1], t).max(1e-4)],
                rotation: rot0.lerp(&rot1, t),
            },
            (k0, k1) => {
                if t < 0.5 { k0 } else { k1 }
            }
        };

        let s0 = self.stops();
        let s1 = other.stops();
        let stops: Vec<(f32, Color)> = if s0.len() == s1.len() {
            s0.iter()
                .zip(s1.iter())
                .map(|(&(p0, c0), &(p1, c1))| (p0.lerp(&p1, t).clamp(0.0, 1.0), c0.lerp(&c1, t)))
                .collect()
        } else {
            let mut positions = Vec::with_capacity(s0.len() + s1.len());
            for &(p, _) in s0 {
                positions.push(p);
            }
            for &(p, _) in s1 {
                positions.push(p);
            }
            rune_core::sort::small_sort_unstable_by(&mut positions, |a, b| a.total_cmp(b).is_lt());
            let mut unique: Vec<f32> = Vec::with_capacity(positions.len().min(MAX_GRADIENT_STOPS));
            for p in positions {
                if unique.last().is_none_or(|&prev| (p - prev).abs() > STOP_DEDUP_EPS) {
                    unique.push(p);
                    if unique.len() >= MAX_GRADIENT_STOPS {
                        break;
                    }
                }
            }
            unique
                .into_iter()
                .map(|p| (p, self.sample(p).lerp(&other.sample(p), t)))
                .collect()
        };
        ShapeGradient::from_kind_and_stops(kind, &stops)
    }
}

impl VectorLerp for Path {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        morph_paths(self, other, t)
    }
}

/// Interpolation curve used on the outgoing segment from one [`TrackKey`] to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TrackEasing {
    /// Hold the starting keyframe value until the next keyframe timestamp (step discontinuity).
    Hold,
    /// Constant-speed linear interpolation.
    #[default]
    Linear,
    /// CSS timing curve ([`Easing::CubicBezier`], [`Easing::Steps`], [`Easing::Piecewise`], etc.).
    Curve(Easing),
    /// Closed-form SwiftUI-style [`Spring`] evaluated over the segment's elapsed seconds.
    Spring(Spring),
}

impl TrackEasing {
    /// Evaluates segment progress for local normalized position `u` in `0.0..=1.0` over a segment
    /// lasting `seg_duration` seconds (`> 0.0`).
    #[inline]
    pub fn eval(self, u: f64, seg_duration: f64) -> f32 {
        let u = if u.is_finite() { u.clamp(0.0, 1.0) } else { 0.0 };
        match self {
            Self::Hold => {
                if u >= 1.0 { 1.0 } else { 0.0 }
            }
            Self::Linear => u as f32,
            Self::Curve(easing) => easing.eval(u as f32),
            Self::Spring(spring) => {
                if u <= 0.0 {
                    0.0
                } else if u >= 1.0 || !seg_duration.is_finite() || seg_duration <= 0.0 {
                    1.0
                } else {
                    spring.sample(0.0, 0.0, 1.0, (u * seg_duration) as f32).0
                }
            }
        }
    }
}

impl From<Easing> for TrackEasing {
    #[inline]
    fn from(easing: Easing) -> Self {
        match easing {
            Easing::Linear => Self::Linear,
            other => Self::Curve(other),
        }
    }
}

impl From<Spring> for TrackEasing {
    #[inline]
    fn from(spring: Spring) -> Self {
        Self::Spring(spring)
    }
}

/// One timed keyframe in a [`Track`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackKey<T> {
    /// Timestamp in seconds (`>= 0.0`; a non-finite time is skipped by [`Track::try_from_keys`]).
    pub time: f32,
    /// Value at `time`.
    pub value: T,
    /// Interpolation curve used from this keyframe to the next keyframe.
    pub easing: TrackEasing,
}

impl<T> TrackKey<T> {
    /// Creates a keyframe at `time` seconds with [`TrackEasing::Linear`] outgoing curve.
    #[inline]
    pub fn new(time: f32, value: T) -> Self {
        Self { time: key_time(time), value, easing: TrackEasing::Linear }
    }

    /// Creates a keyframe at `time` seconds with an explicit outgoing curve.
    #[inline]
    pub fn with_easing(time: f32, value: T, easing: impl Into<TrackEasing>) -> Self {
        Self { time: key_time(time), value, easing: easing.into() }
    }
}

/// Whether a track or scene is changing at a clip timestamp or sleeping on a flat hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrackActivity {
    /// Constant for the remainder of the timeline in the active playback direction.
    Static,
    /// Constant until clip timestamp `until_secs`, when the next change occurs.
    HoldUntil(f64),
    /// Actively interpolating at the queried timestamp.
    Changing,
}

impl TrackActivity {
    /// Combines two activities in the given playback direction (`forward == true` selects the
    /// earliest upcoming wake; `forward == false` selects the latest preceding wake).
    #[inline]
    pub fn merge(self, other: Self, forward: bool) -> Self {
        match (self, other) {
            (Self::Changing, _) | (_, Self::Changing) => Self::Changing,
            (Self::HoldUntil(a), Self::HoldUntil(b)) => {
                Self::HoldUntil(if forward { a.min(b) } else { a.max(b) })
            }
            (Self::HoldUntil(t), Self::Static) | (Self::Static, Self::HoldUntil(t)) => {
                Self::HoldUntil(t)
            }
            (Self::Static, Self::Static) => Self::Static,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum TrackInner<T> {
    Constant(T),
    Keyframes { head: TrackKey<T>, tail: Vec<TrackKey<T>> },
}

/// A non-empty property value or timed keyframe track for a [`VectorScene`](super::VectorScene).
///
/// Constant tracks carry zero heap allocation and report [`TrackActivity::Static`].
/// Any `T` converts directly into a constant `Track<T>` via [`From`].
#[derive(Clone, Debug, PartialEq)]
pub struct Track<T> {
    inner: TrackInner<T>,
}

impl<T> From<T> for Track<T> {
    #[inline]
    fn from(value: T) -> Self {
        Self::constant(value)
    }
}

impl<T> Track<T> {
    /// A track holding `value` forever with zero heap allocation.
    #[inline]
    pub const fn constant(value: T) -> Self {
        Self { inner: TrackInner::Constant(value) }
    }

    /// Starts a keyframed track with its first keyframe at `time` seconds (`>= 0.0`).
    #[inline]
    pub fn at(time: f32, value: T) -> Self {
        Self {
            inner: TrackInner::Keyframes {
                head: TrackKey::new(norm_time(time), value),
                tail: Vec::new(),
            },
        }
    }

    /// Builds a sorted track from `keys`. Keys with non-finite timestamps are skipped, negative
    /// timestamps clamp to `0.0`, and ties preserve input order (supporting step discontinuities).
    /// Returns `None` when no finite-time keyframe is supplied.
    pub fn try_from_keys(keys: impl IntoIterator<Item = TrackKey<T>>) -> Option<Self> {
        let mut list: Vec<TrackKey<T>> = keys
            .into_iter()
            .filter(|k| k.time.is_finite())
            .map(|mut k| {
                if k.time < 0.0 {
                    k.time = 0.0;
                }
                k
            })
            .collect();
        if list.is_empty() {
            return None;
        }
        rune_core::sort::sort_by_u64_key_stable(&mut list, |k| {
            u64::from(rune_core::sort::f32_sort_key(k.time))
        });
        let mut iter = list.into_iter();
        let head = iter.next()?;
        Some(Self {
            inner: TrackInner::Keyframes { head, tail: iter.collect() },
        })
    }

    /// Appends a keyframe at `time` seconds reached from the preceding keyframe with `easing`.
    ///
    /// If `self` is [`Self::constant`], the constant value is anchored at `t = 0.0`.
    #[inline]
    pub fn to(self, time: f32, value: T, easing: impl Into<TrackEasing>) -> Self {
        self.to_inner(time, value, easing.into())
    }

    fn to_inner(self, time: f32, value: T, easing: TrackEasing) -> Self {
        let time = norm_time(time);
        match self.inner {
            TrackInner::Constant(prev) => Self {
                inner: TrackInner::Keyframes {
                    head: TrackKey { time: 0.0, value: prev, easing },
                    tail: vec![TrackKey::new(time, value)],
                },
            },
            TrackInner::Keyframes { mut head, mut tail } => {
                let last_time = tail.last().map_or(head.time, |k| k.time);
                if time >= last_time {
                    if let Some(last) = tail.last_mut() {
                        last.easing = easing;
                    } else {
                        head.easing = easing;
                    }
                    tail.push(TrackKey::new(time, value));
                    Self { inner: TrackInner::Keyframes { head, tail } }
                } else {
                    let mut all = Vec::with_capacity(tail.len() + 2);
                    all.push(head);
                    all.extend(tail);
                    let pos = all.partition_point(|k| k.time <= time);
                    if pos > 0 {
                        all[pos - 1].easing = easing;
                    }
                    all.insert(pos, TrackKey::new(time, value));
                    let mut iter = all.into_iter();
                    let Some(new_head) = iter.next() else {
                        unreachable!("inserted at least one keyframe");
                    };
                    Self {
                        inner: TrackInner::Keyframes { head: new_head, tail: iter.collect() },
                    }
                }
            }
        }
    }

    /// Appends a linearly interpolated keyframe at `time` seconds.
    #[inline]
    pub fn linear(self, time: f32, value: T) -> Self {
        self.to(time, value, TrackEasing::Linear)
    }

    /// Appends an eased keyframe at `time` seconds using a CSS [`Easing`] curve.
    #[inline]
    pub fn eased(self, time: f32, value: T, easing: Easing) -> Self {
        self.to(time, value, TrackEasing::Curve(easing))
    }

    /// Appends a closed-form [`Spring`] keyframe at `time` seconds.
    #[inline]
    pub fn spring(self, time: f32, value: T, spring: Spring) -> Self {
        self.to(time, value, TrackEasing::Spring(spring))
    }

    /// Holds the previous value until `time` seconds, then jumps to `value`.
    #[inline]
    pub fn hold(self, time: f32, value: T) -> Self {
        self.to(time, value, TrackEasing::Hold)
    }

    /// Returns the constant value if constructed with [`Self::constant`].
    #[inline]
    pub fn as_constant(&self) -> Option<&T> {
        match &self.inner {
            TrackInner::Constant(v) => Some(v),
            TrackInner::Keyframes { .. } => None,
        }
    }

    /// Number of stored keyframes (`0` for a [`Self::constant`] track).
    #[inline]
    pub fn key_count(&self) -> usize {
        match &self.inner {
            TrackInner::Constant(_) => 0,
            TrackInner::Keyframes { tail, .. } => 1 + tail.len(),
        }
    }

    /// Iterates over all keyframes in ascending timestamp order (empty for constants).
    pub fn iter_keys(&self) -> impl Iterator<Item = &TrackKey<T>> {
        let (head, tail) = match &self.inner {
            TrackInner::Constant(_) => (None, [].as_slice()),
            TrackInner::Keyframes { head, tail } => (Some(head), tail.as_slice()),
        };
        head.into_iter().chain(tail.iter())
    }

    /// Timestamp of the last keyframe in seconds (`0.0` for constant tracks).
    #[inline]
    pub fn duration(&self) -> f32 {
        match &self.inner {
            TrackInner::Constant(_) => 0.0,
            TrackInner::Keyframes { head, tail } => tail.last().map_or(head.time, |k| k.time),
        }
    }

    #[inline]
    fn key_at(&self, index: usize) -> Option<&TrackKey<T>> {
        match &self.inner {
            TrackInner::Constant(_) => None,
            TrackInner::Keyframes { head, tail } => {
                if index == 0 {
                    Some(head)
                } else {
                    tail.get(index - 1)
                }
            }
        }
    }
}

impl<T: PartialEq> Track<T> {
    /// True when the track produces the same value for every timestamp.
    pub fn is_constant(&self) -> bool {
        match &self.inner {
            TrackInner::Constant(_) => true,
            TrackInner::Keyframes { head, tail } => tail.iter().all(|k| k.value == head.value),
        }
    }

    /// Classifies whether this track is changing at `time_secs` or resting on a flat hold in the
    /// given playback direction, enabling exact idle-sleep wakes.
    pub fn activity_at(&self, time_secs: f64, forward: bool) -> TrackActivity {
        let TrackInner::Keyframes { head, tail } = &self.inner else {
            return TrackActivity::Static;
        };
        if tail.is_empty() || tail.iter().all(|k| k.value == head.value) {
            return TrackActivity::Static;
        }
        let n = 1 + tail.len();
        let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
        let first_t = head.time as f64;
        let last_t = tail[tail.len() - 1].time as f64;

        if forward {
            if t + f32_time_eps(first_t) < first_t {
                return TrackActivity::HoldUntil(first_t);
            }
            if t + f32_time_eps(last_t) >= last_t {
                return TrackActivity::Static;
            }
            // Locate the last key whose timestamp <= t (handles same-timestamp step pairs).
            let mut seg = 0usize;
            while seg + 1 < n {
                if let Some(next_k) = self.key_at(seg + 1)
                    && (next_k.time as f64) <= t + f32_time_eps(next_k.time as f64)
                {
                    seg += 1;
                    continue;
                }
                break;
            }
            let (Some(k0), Some(k1)) = (self.key_at(seg), self.key_at(seg + 1)) else {
                return TrackActivity::Static;
            };
            let t0 = k0.time as f64;
            let t1 = k1.time as f64;
            if k0.value != k1.value {
                match k0.easing {
                    TrackEasing::Hold => return TrackActivity::HoldUntil(t1),
                    TrackEasing::Curve(easing) => {
                        let span = t1 - t0;
                        if span > TIME_EPS {
                            let u = ((t - t0) / span).clamp(0.0, 1.0);
                            if let Some(u_end) = easing.flat_segment_end(u) {
                                return TrackActivity::HoldUntil(t0 + u_end * span);
                            }
                        }
                        return TrackActivity::Changing;
                    }
                    TrackEasing::Linear | TrackEasing::Spring(_) => return TrackActivity::Changing,
                }
            }
            // Flat equal-value span: scan forward for the next real value change.
            let mut j = seg + 1;
            while j + 1 < n {
                let (Some(a), Some(b)) = (self.key_at(j), self.key_at(j + 1)) else {
                    break;
                };
                if a.value != b.value {
                    let wake = if matches!(a.easing, TrackEasing::Hold) {
                        b.time as f64
                    } else {
                        a.time as f64
                    };
                    return TrackActivity::HoldUntil(wake);
                }
                j += 1;
            }
            TrackActivity::Static
        } else {
            if t > last_t + f32_time_eps(last_t) {
                return TrackActivity::HoldUntil(last_t);
            }
            if t + f32_time_eps(first_t) <= first_t {
                return TrackActivity::Static;
            }
            // Locate the last keyframe active at `t` using the same `<= t + f32_time_eps` rule as
            // `Track::sample`, so reverse playback detects `Hold` and same-timestamp step jumps.
            let mut hi = 0usize;
            while hi + 1 < n {
                if let Some(next_k) = self.key_at(hi + 1)
                    && (next_k.time as f64) <= t + f32_time_eps(next_k.time as f64)
                {
                    hi += 1;
                    continue;
                }
                break;
            }
            let Some(k_hi) = self.key_at(hi) else {
                return TrackActivity::Static;
            };
            let t_hi = k_hi.time as f64;
            let eps = f32_time_eps(t_hi);
            if t_hi <= t + eps && t <= t_hi + eps {
                if t_hi <= 0.0 || t <= 0.0 {
                    return TrackActivity::Static;
                }
                let mut lo = hi;
                while lo > 0 {
                    if let Some(prev) = self.key_at(lo - 1) && prev.time == k_hi.time {
                        lo -= 1;
                        continue;
                    }
                    break;
                }
                let Some(k_lo) = self.key_at(lo) else {
                    return TrackActivity::Static;
                };
                if k_lo.value != k_hi.value {
                    return TrackActivity::Changing;
                }
                if lo > 0
                    && let Some(prev) = self.key_at(lo - 1)
                    && prev.value != k_hi.value
                {
                    return TrackActivity::Changing;
                }
                return self.scan_backward_change(lo, &k_hi.value);
            }
            let Some(k_next) = self.key_at(hi + 1) else {
                return TrackActivity::Static;
            };
            if k_hi.value != k_next.value && !matches!(k_hi.easing, TrackEasing::Hold) {
                return TrackActivity::Changing;
            }
            self.scan_backward_change(hi, &k_hi.value)
        }
    }

    fn scan_backward_change(&self, mut idx: usize, held: &T) -> TrackActivity {
        while idx > 0 {
            let (Some(prev), Some(cur)) = (self.key_at(idx - 1), self.key_at(idx)) else {
                break;
            };
            if &prev.value != held || &cur.value != held {
                return TrackActivity::HoldUntil(cur.time as f64);
            }
            idx -= 1;
        }
        TrackActivity::Static
    }
}

impl<T: VectorLerp> Track<T> {
    /// Samples the track at `time_secs` (`>= 0.0`).
    ///
    /// Non-finite or negative timestamps sample at `0.0`. Timestamps before the first keyframe
    /// hold the first keyframe's value; timestamps at or past the last keyframe hold the last
    /// keyframe's value.
    pub fn sample(&self, time_secs: f64) -> T {
        let TrackInner::Keyframes { head, tail } = &self.inner else {
            let TrackInner::Constant(v) = &self.inner else {
                unreachable!("covered by let-else above")
            };
            return v.clone();
        };
        if tail.is_empty() {
            return head.value.clone();
        }
        let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
        let first_t = head.time as f64;
        if t + f32_time_eps(first_t) <= first_t {
            return head.value.clone();
        }
        let last = &tail[tail.len() - 1];
        let last_t = last.time as f64;
        if t + f32_time_eps(last_t) >= last_t {
            return last.value.clone();
        }
        let n = 1 + tail.len();
        // Advance past any zero-length (same-timestamp) pairs so `t == k.time` selects the last
        // keyframe at that instant, matching SVG/CSS step-jump semantics.
        let mut seg = 0usize;
        while seg + 1 < n {
            if let Some(next_k) = self.key_at(seg + 1)
                && (next_k.time as f64) <= t + f32_time_eps(next_k.time as f64)
            {
                seg += 1;
                continue;
            }
            break;
        }
        let (Some(k0), Some(k1)) = (self.key_at(seg), self.key_at(seg + 1)) else {
            return last.value.clone();
        };
        let span = (k1.time as f64) - (k0.time as f64);
        if span <= TIME_EPS {
            return k1.value.clone();
        }
        let u = ((t - k0.time as f64) / span).clamp(0.0, 1.0);
        let eased = k0.easing.eval(u, span);
        k0.value.lerp(&k1.value, eased)
    }
}